//! How long a prompt takes to appear after a Ctrl-C that interrupts a flood, on a slow link and
//! through Yinz's own remote bootstrap and forward. Run with:
//! cargo x remote-test --build
//! cargo x remote-test --test -- --exact tests::native_pacing_ssh::sequential_ssh::ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds
//!
//! The `sequential_ssh` module name routes the test to the root binary's remote suite.

pub(super) mod sequential_ssh {
    use prost::Message;
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use yinz_ipc::{
        client_server_contract::client_server_contract as wire,
        ipc::{ClientToServerMsg as Client, ServerToClientMsg as Server},
    };
    use yinz_native_terminal::emulation::terminal::TerminalState;
    use yinz_test_support::{
        remote_fixture::{Identity, Lease},
        remote_link::{LinkProfile, Profile},
        Watched,
    };
    use yinz_types::{
        input::cli_assets::CliAssets,
        keys::{BareKey, KeyWithModifier},
        pane_size::Size,
        render_negotiation as caps,
    };

    const HOST: &str = "yinz-remote-pane";
    /// The ignored test's path as `cargo x remote-test --test -- --exact` selects it.
    const LATENCY_TEST: &str = "tests::native_pacing_ssh::sequential_ssh::ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds";
    const TIMEOUT: Duration = Duration::from_secs(60);
    const TARGET: Duration = Duration::from_secs(2);
    const SIZES: [Size; 2] = [
        Size {
            cols: 100,
            rows: 30,
        },
        Size {
            cols: 200,
            rows: 50,
        },
    ];
    /// How long the flood runs on after it is first seen, one entry per press. The first lets
    /// the window fill; the others land at different points between two repaints.
    const PHASES: [Duration; 5] = [
        Duration::from_millis(1000),
        Duration::from_millis(1130),
        Duration::from_millis(1290),
        Duration::from_millis(1370),
        Duration::from_millis(1510),
    ];

    #[test]
    fn routes_to_the_sequential_remote_suite() {
        // `cargo x remote-test --test` sends tests whose path contains this marker to
        // `-p yinz --bin yinz`, where the module path drops the crate name.
        let (_, path) = module_path!().split_once("::").unwrap();
        assert_eq!(
            format!("{path}::ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds"),
            LATENCY_TEST
        );
        assert!(LATENCY_TEST.contains("::sequential_ssh::"));
    }

    fn repo() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn shim() -> PathBuf {
        repo().join("target/remote-test/bin/ssh")
    }

    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    /// Run `script` on the far machine through the fixture's ssh.
    fn far(script: &str) -> std::process::Output {
        Command::new(shim())
            .args([HOST, script])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// A far session with one borderless shell whose prompt counts the commands it has run.
    /// Removed on success and on panic alike.
    struct FarSession {
        name: String,
        root: String,
    }

    impl FarSession {
        fn start() -> Self {
            let suffix = &uuid::Uuid::new_v4().simple().to_string()[..10];
            let session = Self {
                name: format!("native-pacing-{suffix}"),
                root: format!("/tmp/ynp-{suffix}"),
            };
            let root = &session.root;
            let layout = format!(
                "layout {{ pane borderless=true command=\"bash\" {{ args \"--noprofile\" \"--rcfile\" \"{root}/rc\" \"-i\"; }}; }}"
            );
            // A config of its own keeps the first-run wizard from taking the input.
            let output = far(&format!(
                "mkdir {root} && printf '%s\\n' {} > {root}/rc && \
                 echo 'show_startup_tips false' > {root}/config.kdl && \
                 yinz --config {root}/config.kdl --layout-string {} attach --create-background {}",
                quote("PS1='READY-\\#> '"),
                quote(&layout),
                session.name
            ));
            assert!(output.status.success(), "{output:?}");
            session
        }
    }

    impl Drop for FarSession {
        fn drop(&mut self) {
            let Self { name, root } = self;
            let output = far(&format!(
                "yinz kill-session {name}; status=$?; rm -rf {root}; exit $status"
            ));
            if !output.status.success() {
                eprintln!("could not remove {name}: {output:?}");
            }
        }
    }

    fn send(stream: &mut UnixStream, tag: Option<&[u8]>, message: Client) -> std::io::Result<()> {
        let mut envelope = wire::ClientToServerMsg::try_from(message).unwrap();
        envelope.attachment_generation = tag.map(<[u8]>::to_vec);
        let bytes = envelope.encode_to_vec();
        stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
        stream.write_all(&bytes)
    }

    fn read(stream: &mut UnixStream) -> std::io::Result<wire::ServerToClientMsg> {
        let mut prefix = [0; 4];
        stream.read_exact(&mut prefix)?;
        let length = u32::from_le_bytes(prefix) as usize;
        assert!(length <= yinz_ipc::MAX_IPC_FRAME_LEN);
        let mut bytes = vec![0; length];
        stream.read_exact(&mut bytes)?;
        Ok(wire::ServerToClientMsg::decode(bytes.as_slice()).unwrap())
    }

    /// What the viewer shows, and when it last changed.
    #[derive(Debug)]
    struct Shown {
        rows: Vec<String>,
        at: Instant,
        ended: Option<String>,
    }

    /// The sole native window of a session: offers what a reader offers, and acknowledges each
    /// frame once it is applied.
    struct Viewer {
        input: UnixStream,
        tag: Vec<u8>,
        shown: Watched<Shown>,
        reader: Option<JoinHandle<()>>,
    }

    impl Viewer {
        fn attach(socket: &Path, size: Size) -> Self {
            let mut stream = UnixStream::connect(socket).unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            stream.set_write_timeout(Some(TIMEOUT)).unwrap();
            let attach = Client::AttachClient {
                cli_assets: CliAssets {
                    terminal_window_size: size,
                    ..Default::default()
                },
                tab_number_to_focus: None,
                pane_to_focus: None,
            };
            send(&mut stream, None, attach).unwrap();
            let tag = loop {
                if let Some(wire::server_to_client_msg::Message::Connected(connected)) =
                    read(&mut stream).unwrap().message
                {
                    assert_eq!(connected.native_render_revision, Some(1));
                    break connected.attachment_generation.unwrap();
                }
            };
            let offer =
                Client::NativeRenderRequest(caps::Request::Offer(caps::Offer::reader(None)));
            send(&mut stream, Some(&tag), offer).unwrap();
            let shown = Watched::new(Shown {
                rows: vec![],
                at: Instant::now(),
                ended: None,
            });
            let reader = {
                let mut stream = stream.try_clone().unwrap();
                let (tag, shown) = (tag.clone(), shown.clone());
                std::thread::spawn(move || {
                    let ended = follow(&mut stream, &tag, size, &shown);
                    shown.lock().ended = Some(ended);
                })
            };
            Self {
                input: stream,
                tag,
                shown,
                reader: Some(reader),
            }
        }

        fn send(&mut self, message: Client) {
            send(&mut self.input, Some(&self.tag), message).unwrap();
        }

        /// When the frame that made `rows` satisfy `done` was applied.
        fn wait(&self, what: &str, done: impl Fn(&[String]) -> bool) -> Instant {
            self.shown.wait_until(what, TIMEOUT, |shown| {
                if let Some(ended) = &shown.ended {
                    panic!("the viewer ended before {what}: {ended}");
                }
                done(&shown.rows).then_some(shown.at)
            })
        }

        fn wait_for_prompt(&self, number: usize) -> Instant {
            let prompt = format!("READY-{number}>");
            self.wait(&prompt, |rows| {
                rows.iter().any(|row| row.starts_with(&prompt))
            })
        }
    }

    impl Drop for Viewer {
        fn drop(&mut self) {
            let _ = self.input.shutdown(Shutdown::Both);
            if self.reader.take().unwrap().join().is_err() {
                eprintln!("the viewer's reader panicked");
            }
        }
    }

    /// Apply and acknowledge frames until the connection ends, and return why it did.
    fn follow(stream: &mut UnixStream, tag: &[u8], size: Size, shown: &Watched<Shown>) -> String {
        let mut state = TerminalState::new(size.rows, size.cols);
        loop {
            let packet = match read(stream) {
                Ok(packet) => packet,
                Err(error) => return format!("read: {error}"),
            };
            match Server::try_from(packet).unwrap() {
                Server::NativeRenderResult(caps::Decision::Selected(agreement)) => {
                    state.negotiate(agreement, None);
                },
                Server::NativeRenderResult(decision) => return format!("{decision:?}"),
                Server::Exit { exit_reason } => return format!("{exit_reason:?}"),
                Server::RenderFrame { frame } => {
                    let seq = match state.apply_frame(&frame) {
                        Ok(applied) => applied.seq,
                        Err(error) => return format!("apply: {error:?}"),
                    };
                    let at = Instant::now();
                    if let Err(error) = send(stream, Some(tag), Client::RenderFrameAck { seq }) {
                        return format!("acknowledge: {error}");
                    }
                    let size = state.size();
                    let rows = (0..size.rows)
                        .map(|row| {
                            (0..size.cols)
                                .map(|col| state.screen().cell(row, col).character())
                                .collect()
                        })
                        .collect();
                    let mut shown = shown.lock();
                    shown.rows = rows;
                    shown.at = at;
                },
                _ => {},
            }
        }
    }

    /// Ctrl-C to prompt, for one press after the flood of command `number` has run for `phase`.
    fn press(viewer: &mut Viewer, number: usize, phase: Duration) -> Duration {
        viewer.wait_for_prompt(number);
        viewer.send(Client::Text("yes\r".into()));
        viewer.wait("the flood", |rows| {
            rows.iter().filter(|row| row.trim_end() == "y").count() + 1 >= rows.len().max(2)
        });
        // Not a wait for a condition: it decides where between two repaints the press lands.
        std::thread::sleep(phase);
        let pressed = Instant::now();
        viewer.send(Client::Key {
            key: KeyWithModifier::new(BareKey::Char('c')).with_ctrl_modifier(),
            raw_bytes: vec![3],
            is_kitty_keyboard_protocol: false,
        });
        viewer.wait_for_prompt(number + 1) - pressed
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds() {
        assert!(
            shim().exists(),
            "no ssh shim; run 'cargo x remote-test --build' first"
        );
        // Through nextest the test takes the fixture itself, and measures only its own build.
        let lease = Lease::acquire_unless_inherited().expect("another run is using the fixture");
        if let Some(lease) = &lease {
            Identity::read(&repo(), lease)
                .expect("run 'cargo x remote-test --build' at this commit first");
        }
        let path = format!(
            "{}:{}",
            shim().parent().unwrap().display(),
            std::env::var("PATH").unwrap()
        );
        let env = yinz_types::envs::EnvironmentVariables::from_data([("PATH".into(), path)].into());
        let mut medians = vec![];
        for size in SIZES {
            let session = FarSession::start();
            let forward = yinz_client::remote_sessions::connect(
                yinz_runtime::RuntimePaths::from_process()
                    .unwrap()
                    .socket_dir(),
                HOST,
                &session.name,
                false,
                &std::sync::atomic::AtomicBool::new(false),
                &env,
            )
            .unwrap();
            let mut viewer = Viewer::attach(forward.socket(), size);
            viewer.wait_for_prompt(1);
            // Declared last, so the link is clean again before anything else is taken down.
            let _link = LinkProfile::apply(&repo(), Profile::Rtt150).unwrap();
            let mut samples: Vec<Duration> = PHASES
                .iter()
                .enumerate()
                .map(|(index, phase)| press(&mut viewer, index + 1, *phase))
                .collect();
            println!("{}x{}: Ctrl-C to prompt {samples:?}", size.cols, size.rows);
            samples.sort();
            medians.push((size, samples[samples.len() / 2]));
        }
        println!("medians: {medians:?}");
        // Loss is random, and one segment can be lost repeatedly, so single presses may be late.
        assert!(
            medians.iter().all(|(_, median)| *median < TARGET),
            "{medians:?}"
        );
    }
}
