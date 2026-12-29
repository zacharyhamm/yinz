//! How long new text takes to appear on a slow link, through Yinz's own remote bootstrap and
//! forward. Measure applied echoes and Ctrl-C during a flood and a portable image transfer.
//! Run with:
//! cargo x remote-test --build
//! cargo x remote-test --test -- --exact tests::native_pacing_ssh::sequential_ssh::ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds
//! cargo x remote-test --test -- --exact tests::native_pacing_ssh::sequential_ssh::typed_text_appears_while_an_image_loads
//!
//! The matching QUIC cases live under `native_terminal_remote_ssh::sequential_ssh::quic_continuous_typing`.
//! The `sequential_ssh` module name routes the tests to the root binary's remote suite.

pub(super) mod sequential_ssh {
    use prost::Message;
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use yinz_client::remote_sessions::{
        prepare_remote, PreparedRemote, QuicTunnel, RemoteTarget, CONNECT_BUDGET,
    };
    use yinz_ipc::{
        client_server_contract::client_server_contract as wire,
        ipc::{ClientToServerMsg as Client, PixelDimensions, ServerToClientMsg as Server},
    };
    use yinz_native_terminal::emulation::terminal::TerminalState;
    use yinz_test_support::{
        remote_fixture::{Identity, Lease},
        remote_link::{LinkProfile, Profile},
        Watched,
    };
    use yinz_types::{
        envs::EnvironmentVariables,
        input::cli_assets::CliAssets,
        keys::{BareKey, KeyWithModifier},
        pane_size::{Size, SizeInPixels},
        render_negotiation as caps,
        structured_render::{decode, GraphicsRecord},
    };

    const HOST: &str = "yinz-remote-pane";
    /// The ignored tests' paths as `cargo x remote-test --test -- --exact` selects them.
    const LATENCY_TEST: &str = "tests::native_pacing_ssh::sequential_ssh::ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds";
    const IMAGE_TEST: &str =
        "tests::native_pacing_ssh::sequential_ssh::typed_text_appears_while_an_image_loads";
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
        for (name, test) in [
            (
                "ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds",
                LATENCY_TEST,
            ),
            ("typed_text_appears_while_an_image_loads", IMAGE_TEST),
        ] {
            assert_eq!(format!("{path}::{name}"), test);
            assert!(test.contains("::sequential_ssh::"));
        }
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

    fn send(input: &Mutex<UnixStream>, tag: Option<&[u8]>, message: Client) -> std::io::Result<()> {
        let mut envelope = wire::ClientToServerMsg::try_from(message).unwrap();
        envelope.attachment_generation = tag.map(<[u8]>::to_vec);
        let bytes = envelope.encode_to_vec();
        // The frame reader can ACK an unrelated repaint while the driver sends a key.
        let mut stream = input.lock().unwrap();
        stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
        stream.write_all(&bytes)
    }

    #[test]
    fn viewer_packets_preserve_concurrent_input_and_acks() {
        let (input, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(TIMEOUT)).unwrap();
        input.set_write_timeout(Some(TIMEOUT)).unwrap();
        let input = Mutex::new(input);
        const COUNT: u64 = 256;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for seq in 1..=COUNT {
                    send(&input, Some(b"tag"), Client::RenderFrameAck { seq }).unwrap();
                }
            });
            scope.spawn(|| {
                for key in 1..=COUNT {
                    send(&input, Some(b"tag"), Client::Text(key.to_string())).unwrap();
                }
            });
            let (mut keys, mut acks) = (0, 0);
            for _ in 0..2 * COUNT {
                let mut prefix = [0; 4];
                peer.read_exact(&mut prefix).unwrap();
                let len = u32::from_le_bytes(prefix) as usize;
                assert!(len < 1024);
                let mut bytes = vec![0; len];
                peer.read_exact(&mut bytes).unwrap();
                let packet = wire::ClientToServerMsg::decode(bytes.as_slice()).unwrap();
                assert_eq!(
                    packet.attachment_generation.as_deref(),
                    Some(b"tag".as_slice())
                );
                match Client::try_from(packet).unwrap() {
                    Client::RenderFrameAck { seq } => {
                        acks += 1;
                        assert_eq!(seq, acks);
                    },
                    Client::Text(text) => {
                        keys += 1;
                        assert_eq!(text, keys.to_string());
                    },
                    _ => panic!("unexpected viewer packet"),
                }
            }
            assert_eq!((keys, acks), (COUNT, COUNT));
        });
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
        /// Bytes of chunked images received so far.
        chunk_bytes: usize,
        /// Images placed, each of them complete.
        images: usize,
        at: Instant,
        ended: Option<String>,
    }

    /// The sole native window of a session: offers what a reader offers, and acknowledges each
    /// frame once it is applied.
    struct Viewer {
        input: Arc<Mutex<UnixStream>>,
        tag: Vec<u8>,
        shown: Watched<Shown>,
        reader: Option<JoinHandle<()>>,
    }

    impl Viewer {
        fn attach(remote: &PreparedRemote, size: Size) -> Self {
            let socket = remote.socket();
            let quic = remote.over_quic();
            let mut stream = UnixStream::connect(socket).unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            stream.set_write_timeout(Some(TIMEOUT)).unwrap();
            let input = Arc::new(Mutex::new(stream.try_clone().unwrap()));
            let attach = Client::AttachClient {
                cli_assets: CliAssets {
                    terminal_window_size: size,
                    over_ssh: Some(true),
                    over_quic: Some(quic),
                    ..Default::default()
                },
                tab_number_to_focus: None,
                pane_to_focus: None,
            };
            send(&input, None, attach).unwrap();
            let tag = loop {
                if let Some(wire::server_to_client_msg::Message::Connected(connected)) =
                    read(&mut stream).unwrap().message
                {
                    assert_eq!(connected.native_render_revision, Some(1));
                    break connected.attachment_generation.unwrap();
                }
            };
            let mut offer = caps::Offer::reader(None);
            if quic {
                offer.features |= caps::QUIC_ZSTD;
            }
            let offer = Client::NativeRenderRequest(caps::Request::Offer(offer));
            send(&input, Some(&tag), offer).unwrap();
            // Programs can show images only in a session that knows its cell size.
            let pixels = Client::TerminalPixelDimensions {
                pixel_dimensions: PixelDimensions {
                    character_cell_size: Some(SizeInPixels {
                        width: 8,
                        height: 16,
                    }),
                    ..Default::default()
                },
            };
            send(&input, Some(&tag), pixels).unwrap();
            let shown = Watched::new(Shown {
                rows: vec![],
                chunk_bytes: 0,
                images: 0,
                at: Instant::now(),
                ended: None,
            });
            let reader = {
                let input = input.clone();
                let (tag, shown) = (tag.clone(), shown.clone());
                std::thread::spawn(move || {
                    let ended = follow(&mut stream, &input, &tag, size, &shown, quic);
                    shown.lock().ended = Some(ended);
                })
            };
            Self {
                input,
                tag,
                shown,
                reader: Some(reader),
            }
        }

        fn send(&mut self, message: Client) {
            send(&self.input, Some(&self.tag), message).unwrap();
        }

        /// When the frame that made `rows` satisfy `done` was applied.
        fn wait(&self, what: &str, done: impl Fn(&[String]) -> bool) -> Instant {
            self.wait_shown(what, |shown| done(&shown.rows).then_some(shown.at))
        }

        fn wait_shown<T>(&self, what: &str, ready: impl Fn(&Shown) -> Option<T>) -> T {
            self.shown.wait_until(what, TIMEOUT, |shown| {
                if let Some(ended) = &shown.ended {
                    panic!("the viewer ended before {what}: {ended}");
                }
                ready(shown)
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
            let _ = self.input.lock().unwrap().shutdown(Shutdown::Both);
            if self.reader.take().unwrap().join().is_err() {
                eprintln!("the viewer's reader panicked");
            }
        }
    }

    /// Apply and acknowledge frames until the connection ends, and return why it did.
    fn follow(
        stream: &mut UnixStream,
        input: &Mutex<UnixStream>,
        tag: &[u8],
        size: Size,
        shown: &Watched<Shown>,
        quic: bool,
    ) -> String {
        let mut state = TerminalState::new(size.rows, size.cols);
        loop {
            let packet = match read(stream) {
                Ok(packet) => packet,
                Err(error) => return format!("read: {error}"),
            };
            match Server::try_from(packet).unwrap() {
                Server::NativeRenderResult(caps::Decision::Selected(agreement)) => {
                    if (agreement.features & caps::QUIC_ZSTD != 0) != quic {
                        return format!("unexpected render compression for quic={quic}");
                    }
                    state.negotiate(agreement, None);
                },
                Server::NativeRenderResult(decision) => return format!("{decision:?}"),
                Server::Exit { exit_reason } => return format!("{exit_reason:?}"),
                Server::RenderFrame { frame } => {
                    let frame = match yinz_runtime::render_compression::decode(frame, quic) {
                        Ok(frame) => frame,
                        Err(error) => return format!("decompress: {error:#}"),
                    };
                    let seq = match state.apply_frame(&frame) {
                        Ok(applied) => applied.seq,
                        Err(error) => return format!("apply: {error:?}"),
                    };
                    let at = Instant::now();
                    if let Err(error) = send(input, Some(tag), Client::RenderFrameAck { seq }) {
                        return format!("acknowledge: {error}");
                    }
                    let chunk_bytes: usize = decode(&frame)
                        .unwrap()
                        .graphics()
                        .iter()
                        .map(|record| match record {
                            GraphicsRecord::TransferChunk { data, .. } => data.len(),
                            _ => 0,
                        })
                        .sum();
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
                    shown.chunk_bytes += chunk_bytes;
                    shown.images = state.graphics().placements().count();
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
        interrupt(viewer, number + 1)
    }

    fn interrupt(viewer: &mut Viewer, number: usize) -> Duration {
        let pressed = Instant::now();
        viewer.send(Client::Key {
            key: KeyWithModifier::new(BareKey::Char('c')).with_ctrl_modifier(),
            raw_bytes: vec![3],
            is_kitty_keyboard_protocol: false,
        });
        let prompt = format!("READY-{number}>");
        viewer.wait(&prompt, |rows| {
            rows.iter().any(|row| row.trim_end() == prompt)
        }) - pressed
    }

    /// Takes the fixture, which has to be built from this commit, and returns the environment
    /// that reaches it.
    fn fixture() -> (Option<Lease>, EnvironmentVariables) {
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
        let env = EnvironmentVariables::from_data([("PATH".into(), path)].into());
        (lease, env)
    }

    /// Forwards the session through Yinz's own remote bootstrap.
    fn forward(session: &FarSession, env: &EnvironmentVariables, quic: bool) -> PreparedRemote {
        let helper = repo().join("target/debug/yinz");
        let remote = prepare_remote(
            yinz_runtime::RuntimePaths::from_process()
                .unwrap()
                .socket_dir(),
            HOST,
            RemoteTarget::Attach(session.name.clone()),
            quic.then_some(QuicTunnel {
                helper: &helper,
                keep_alive: Default::default(),
            }),
            env,
            Instant::now() + CONNECT_BUDGET,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            remote.over_quic(),
            quic,
            "unexpected transport: {}",
            remote.diagnostics()
        );
        remote
    }

    fn report(label: &str, samples: &mut [Duration]) {
        samples.sort_unstable();
        let n = samples.len();
        let median = (samples[(n - 1) / 2] + samples[n / 2]) / 2;
        let p95 = samples[(95 * n).div_ceil(100) - 1];
        println!("{label} median={median:?} p95={p95:?} n={n}");
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn typed_text_during_a_flood() {
        flood(false);
    }

    // A changing region at 30 Hz, with a separate line for the application's exact
    // input history. Keep ISIG so Ctrl-C returns control to the numbered shell.
    pub(crate) fn flood(quic: bool) {
        let (_lease, env) = fixture();
        let session = FarSession::start();
        let script = r#"import os, random, select, sys, termios, tty
rng = random.Random(1420)
old = termios.tcgetattr(0)
typed = ''
try:
    tty.setcbreak(0)
    while True:
        rows = [''.join(rng.choices('abcdefghijklmnopqrstuvwxyz', k=80)) for _ in range(24)]
        sys.stdout.write('\033[H' + '\r\n'.join(rows) + '\r\nECHO=' + typed + '.\033[K')
        sys.stdout.flush()
        if select.select([0], [], [], 1/30)[0]:
            typed += os.read(0, 1).decode()
except KeyboardInterrupt:
    pass
finally:
    termios.tcsetattr(0, termios.TCSANOW, old)
    print("\r\n\033[K", end="", flush=True)
"#;
        let output = far(&format!(
            "printf %s {} > {}/load.py",
            quote(script),
            session.root
        ));
        assert!(output.status.success(), "{output:?}");
        let forward = forward(&session, &env, quic);
        let mut viewer = Viewer::attach(&forward, SIZES[0]);
        viewer.wait_for_prompt(1);
        let _link = LinkProfile::apply(&repo(), Profile::Rtt150).unwrap();
        let mut echoes = vec![];
        let mut prompts = vec![];
        for number in 1..=5 {
            viewer.send(Client::Text(format!("python3 {}/load.py\r", session.root)));
            viewer.wait("the flood", |rows| {
                rows.get(24).is_some_and(|row| row.starts_with("ECHO=."))
            });
            let mut typed = String::new();
            for ch in "abcdefgh".chars() {
                typed.push(ch);
                let expected = format!("ECHO={typed}.");
                let pressed = Instant::now();
                viewer.send(Client::Key {
                    key: KeyWithModifier::new(BareKey::Char(ch)),
                    raw_bytes: vec![ch as u8],
                    is_kitty_keyboard_protocol: false,
                });
                echoes.push(
                    viewer.wait(&expected, |rows| {
                        rows.get(24).is_some_and(|row| row.starts_with(&expected))
                    }) - pressed,
                );
            }
            prompts.push(interrupt(&mut viewer, number + 1));
        }
        report("flood key to applied echo", &mut echoes);
        report("flood Ctrl-C to prompt", &mut prompts);
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds() {
        let (_lease, env) = fixture();
        let mut medians = vec![];
        for size in SIZES {
            let session = FarSession::start();
            let forward = forward(&session, &env, false);
            let mut viewer = Viewer::attach(&forward, size);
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

    /// The far shell shows a 2 MiB image of random pixels, which the forward cannot compress, and
    /// keys are typed while it loads. Each has to appear before the image does.
    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn typed_text_appears_while_an_image_loads() {
        image_transfer(false);
    }

    pub(crate) fn image_transfer(quic: bool) {
        const BYTES: usize = 1024 * 512 * 4;
        const TYPED: &str = "abcdefghijkl";
        let (_lease, env) = fixture();
        let session = FarSession::start();
        let image = format!("{}/image", session.root);
        // Written beforehand, so that `cat` shows it without the time to encode it.
        let script = format!(
            "import base64, os\n\
             data = base64.b64encode(os.urandom({BYTES}))\n\
             with open('{image}', 'wb') as out:\n\
             \x20   for at in range(0, len(data), 4096):\n\
             \x20       more = int(at + 4096 < len(data))\n\
             \x20       head = 'a=T,f=32,s=1024,v=512,i=1,x=0,y=0,w=64,h=64,C=1,' if at == 0 else ''\n\
             \x20       out.write(f'\\033_G{{head}}q=2,m={{more}};'.encode() + data[at:at + 4096] + b'\\033\\\\')\n"
        );
        let output = far(&format!("python3 -c {}", quote(&script)));
        assert!(output.status.success(), "{output:?}");
        let forward = forward(&session, &env, quic);
        let mut viewer = Viewer::attach(&forward, SIZES[0]);
        viewer.wait_for_prompt(1);
        // Declared last, so the link is clean again before anything else is taken down.
        let mut link = LinkProfile::apply(&repo(), Profile::Rtt150).unwrap();
        let started = Instant::now();
        viewer.send(Client::Text(format!("cat {image}\r")));
        viewer.wait_shown("the first chunk", |shown| {
            (shown.chunk_bytes > 0).then_some(())
        });
        let prompt = viewer.wait_for_prompt(2) - started;
        println!("command to the first chunk and the prompt: {prompt:?}");
        let mut echoes = vec![];
        for typed in 1..=TYPED.len() {
            let pressed = Instant::now();
            let key = TYPED.as_bytes()[typed - 1];
            viewer.send(Client::Key {
                key: KeyWithModifier::new(BareKey::Char(key.into())),
                raw_bytes: vec![key],
                is_kitty_keyboard_protocol: false,
            });
            let line = format!("READY-2> {}", &TYPED[..typed]);
            let (at, received, images) = viewer.wait_shown(&line, |shown| {
                let echoed = shown.rows.iter().any(|row| row.starts_with(&line));
                echoed.then_some((shown.at, shown.chunk_bytes, shown.images))
            });
            echoes.push(at - pressed);
            assert!(
                images == 0 && received < BYTES,
                "the image was complete before {line:?} appeared: {echoes:?}"
            );
        }
        let received = viewer.shown.lock().chunk_bytes;
        println!("key to echo: {echoes:?}, with {received} of {BYTES} image bytes received");
        report("image key to applied echo", &mut echoes);
        // Cancelling an unsubmitted line restores the same prompt, now empty.
        let prompt = interrupt(&mut viewer, 2);
        println!("image Ctrl-C to prompt {prompt:?}");
        link.set(Profile::Clean).unwrap();
        let received = viewer.wait_shown("the complete image", |shown| {
            (shown.images == 1).then_some(shown.chunk_bytes)
        });
        assert_eq!(received, BYTES);
    }
}
