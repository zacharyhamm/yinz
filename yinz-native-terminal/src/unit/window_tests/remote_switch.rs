//! A switch to a running session on another SSH host: opened beside the session on screen,
//! released off the window thread wherever it ends, and adopted with its own forward. The
//! `native_hooks_` tests check that every launched window can open one and releases it.
use super::*;
use crate::prepared_tests::{stub_ssh, Fixture, Mode};
use crate::window::local_entry_test::{drive, route};
use crate::window::recovery::{RecoveryEvent, RecoveryObserver};
use std::sync::atomic::AtomicBool;
use yinz_test_support::{default_timeout, Watched};
use yinz_types::data::BareKey;
use yinz_types::input::native_terminal::RemoteTransport;

/// A window attached to its source, and that session's end of the attachment.
struct Source {
    app: App,
    wakes: Receiver<u64>,
    peer: RemotePeer,
    /// The sequence number of the last frame the source sent.
    drawn: u64,
    remote: Option<(Fixture, Arc<crate::remote::Attachment>)>,
    _root: tempfile::TempDir,
}

/// Attach `app` to a local session over a socket pair and show its first frame.
fn attach_local(app: &mut App, wakes: &Receiver<u64>) -> RemotePeer {
    use interprocess::os::unix::uds_local_socket::Stream;
    let (local, remote) = std::os::unix::net::UnixStream::pair().unwrap();
    let sender = yinz_ipc::ipc::IpcSenderWithContext::new(Stream::from(local).into());
    app.connection_geometry.received_frame = false;
    app.splash = None;
    app.awaiting_live_presentation = false;
    app.args.session_name = Some("source".into());
    app.open_connection(
        Some(session::Connection {
            receiver: sender.get_receiver().unwrap(),
            sender: Arc::new(Mutex::new(sender)),
            endpoint: session::Endpoint::Local,
            name: "source".into(),
            write_timeout: None,
            indexed: false,
            named_startup: false,
        }),
        Host::Embedding,
    )
    .unwrap();
    app.handshake = session::Handshake::Selected(Default::default(), None);
    let mut peer = RemotePeer::new(remote);
    peer.send(destination_frame());
    pump_wakes(app, wakes, "the source's first frame", |app| {
        app.connection_geometry.received_frame
    });
    while !matches!(peer.recv(), ClientToServerMsg::RenderFrameAck { seq: 9 }) {}
    peer
}

fn frame(seq: u64) -> ServerToClientMsg {
    use yinz_types::structured_render::{FrameBuilder, WireCell};
    let mut frame = FrameBuilder::new(18, 2, seq);
    frame.set_full_repaint(true);
    frame.push_row(
        0,
        0,
        &[WireCell {
            ch: drawn_char(seq) as u32,
            ..WireCell::BLANK
        }],
    );
    ServerToClientMsg::RenderFrame {
        frame: frame.finish(),
    }
}

fn drawn_char(seq: u64) -> char {
    char::from(b'a' + u8::try_from(seq % 26).unwrap())
}

impl Source {
    fn local() -> Self {
        let (root, paths) = own_paths();
        let mut app = switch_app(CliArgs::default());
        let (wake, wakes) = mpsc::channel();
        app.wake_reader = Arc::new(move |id| wake.send(id).is_ok());
        app.paths = paths;
        app.hooks = Some(route::HOOKS);
        let peer = attach_local(&mut app, &wakes);
        Self {
            app,
            wakes,
            peer,
            drawn: 9,
            remote: None,
            _root: root,
        }
    }

    /// A window on the session "work" of "host", over a forward in `mode` that recovery
    /// replaces from `replacements`.
    fn remote(test: &str, mode: Mode, replacements: &Replacements) -> Self {
        let (root, paths) = own_paths();
        let (window, _) = RemoteWindow::attach_over(mode, test, true, replacements, |app| {
            app.paths = paths;
            app.hooks = Some(route::HOOKS);
        });
        let RemoteWindow {
            app,
            attachment,
            worker,
            wakes,
            fixture,
            peer,
        } = window;
        worker.unwrap().join().unwrap();
        Self {
            app,
            wakes,
            peer: peer.unwrap(),
            drawn: 9,
            remote: Some((fixture, attachment)),
            _root: root,
        }
    }

    fn stage(&mut self, reattach: crate::remote::Reattach) -> u64 {
        route::stage_remote(&mut self.app, reattach)
    }

    fn pump(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        pump_wakes(&mut self.app, &self.wakes, what, done);
    }

    fn key(&mut self, key: Key) {
        self.app
            .key_pressed(&keyboard::Press::new(key, ModifiersState::empty()), false)
            .unwrap();
    }

    fn assert_received(&mut self, expected: BareKey) {
        let message = self.peer.recv();
        assert!(
            matches!(&message, ClientToServerMsg::Key { key, .. } if key.bare_key == expected),
            "{message:?}"
        );
    }

    /// A key reaches the source, and the window draws what the source sends.
    fn assert_live(&mut self) {
        self.key(Key::Character("k".into()));
        self.assert_received(BareKey::Char('k'));
        self.drawn += 1;
        let drawn = self.drawn;
        self.peer.send(frame(drawn));
        self.pump("a frame of the source", |app| {
            app.state.screen().cell(0, 0).character() == drawn_char(drawn)
        });
        let ack = self.peer.recv();
        assert!(
            matches!(ack, ClientToServerMsg::RenderFrameAck { seq } if seq == drawn),
            "{ack:?}"
        );
    }

    /// What the next draw shows over the pane.
    fn overlay(&mut self) -> Option<RowScene> {
        self.app.switch_overlay((768, 384), (0, 0))
    }

    fn assert_notice(&mut self, text: &str) {
        let expected = notice_scene(
            Notice::Text(text),
            &mut self.app.cache,
            (768, 384),
            (0, 0),
            crate::render::scene::Margins::default(),
        );
        assert_eq!(self.overlay(), Some(expected), "expected {text:?}");
    }

    fn escape(&mut self) {
        self.key(Key::Named(NamedKey::Escape));
    }

    /// The switch is gone and left its source attached, with no error on it.
    fn assert_unswitched(&mut self) {
        assert!(self.app.pending_switch.is_none());
        assert!(self.app.error.is_none() && self.app.startup_error.is_none());
        self.assert_live();
    }

    fn finish(mut self) {
        match self.remote.take() {
            Some((_, attachment)) => self.app.finish_remote(&attachment, None),
            None => self.app.release_run(),
        }
    }
}

/// A forward to "work" on "other", staged but held until [`Held::release`].
struct Held {
    fixture: Fixture,
    release: mpsc::Sender<()>,
    id: u64,
}

impl Held {
    fn stage(source: &mut Source, test: &str) -> Self {
        let (fixture, prepared) = Fixture::start(test, Mode::Relay);
        let (release, held) = mpsc::channel();
        let id = source.stage(route::forward_after(prepared, move || {
            held.recv_timeout(default_timeout())
                .expect("the forward was never released");
        }));
        Self {
            fixture,
            release,
            id,
        }
    }

    fn release(&self) {
        self.release.send(()).unwrap();
    }

    /// Let the forward come up and take the session's end of the attachment it carries.
    fn open(&self, source: &mut Source) -> (RemotePeer, Size) {
        self.release();
        let mut peer = RemotePeer::new(self.fixture.accept_peer());
        let grid = peer.opened(&source.app.paints);
        source.pump("the switch to open", |app| {
            app.pending_switch
                .as_ref()
                .is_some_and(|pending| pending.opening.is_none())
        });
        (peer, grid)
    }

    fn assert_released(&self) {
        assert!(self.fixture.reaped(), "the switch left its ssh running");
        assert!(!self.fixture.socket().exists());
    }
}

fn negotiate(app: &mut App, wakes: &Receiver<u64>, staged: &mut RemotePeer) {
    staged.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    pump_wakes(app, wakes, "the switch's offer", |app| {
        matches!(
            app.pending_switch.as_ref().unwrap().handshake,
            session::Handshake::Offered(..)
        )
    });
    staged.select();
    pump_wakes(app, wakes, "the switch's selection", |app| {
        matches!(
            app.pending_switch.as_ref().unwrap().handshake,
            session::Handshake::Selected(..)
        )
    });
}

/// The next message ends the attachment: the session got nothing else, no input above all. Its
/// forward's teardown has to be held meanwhile, because an `ssh` killed right after the detach
/// was written may not have relayed it. A session treats the bare close it sees then the same.
fn assert_detached_silently(teardown: &Teardown, peer: &mut RemotePeer) {
    assert!(!teardown.gate.0.lock().1, "the forward may be gone already");
    let message = peer.recv();
    assert!(
        matches!(message, ClientToServerMsg::ClientExited),
        "the session received {message:?}"
    );
}

/// What a window's openings report, and a gate that holds their teardown threads.
struct Teardown {
    gate: TeardownGate,
    events: Watched<Vec<RecoveryEvent>>,
}

impl Teardown {
    /// Watch the openings `app` stages from now on.
    fn hold(app: &mut App) -> Self {
        let gate = TeardownGate::install(app);
        let held: RecoveryObserver = app.recovery_observer.take().unwrap();
        let events = Watched::new(Vec::new());
        let seen = events.clone();
        app.recovery_observer = Some(Arc::new(move |event| {
            seen.lock().push(event);
            held(event);
        }));
        Self { gate, events }
    }

    fn open(app: &mut App) -> Self {
        let teardown = Self::hold(app);
        teardown.gate.open();
        teardown
    }

    fn wait(&self, event: RecoveryEvent) {
        self.events
            .wait_until(&format!("{event:?}"), default_timeout(), |events| {
                events.contains(&event).then_some(())
            });
    }

    fn saw(&self, event: RecoveryEvent) -> bool {
        self.events.lock().contains(&event)
    }
}

#[test]
fn a_staged_switch_leaves_its_source_working_in_every_phase() {
    const TEST: &str =
        "window::tests::remote_switch::a_staged_switch_leaves_its_source_working_in_every_phase";
    if stub_ssh() {
        return;
    }
    for remote in [false, true] {
        let mut source = if remote {
            Source::remote(TEST, Mode::Relay, &Replacements::default())
        } else {
            Source::local()
        };
        let teardown = Teardown::hold(&mut source.app);
        let input = if remote { "work" } else { "source" };
        let opening = format!("Esc cancels\nOpening: other / work\nInput: {input}");
        let held = Held::stage(&mut source, TEST);
        source.assert_notice(&opening);
        source.assert_live();

        let (mut staged, _) = held.open(&mut source);
        source.assert_notice(&opening);
        source.assert_live();

        let Source { app, wakes, .. } = &mut source;
        negotiate(app, wakes, &mut staged);
        source.assert_notice(&opening);
        source.assert_live();

        // A rename changes only what the switch is called.
        staged.send(ServerToClientMsg::RenamedSession {
            name: "renamed".into(),
        });
        source.pump("the staged rename", |app| {
            app.pending_switch.as_ref().unwrap().destination == "renamed"
        });
        source.assert_notice(&opening.replace("other / work", "other / renamed"));
        assert_eq!(source.app.args.session_name.as_deref(), Some(input));

        source.escape();
        assert_detached_silently(&teardown, &mut staged);
        teardown.gate.open();
        source.assert_unswitched();
        source.app.teardowns.join();
        held.assert_released();
        source.finish();
    }
}

/// The hook gets what the window's configuration says now, not what the window was launched with.
#[test]
fn a_switch_asks_the_launcher_for_its_host_with_the_current_settings() {
    let mut source = Source::local();
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [("SSH_AUTH_SOCK".into(), "/agent.sock".into())].into(),
    );
    source.app.inventory_env = Arc::new(env.clone());
    source.app.settings.remote_transport = Some(RemoteTransport::Quic);
    let before = Instant::now();
    source.stage(Arc::new(|name, _, _| Err(anyhow!("asked for {name}"))));
    let settings = crate::RemoteSettings {
        env,
        transport: RemoteTransport::Quic,
    };
    assert_eq!(route::asked(), [("other".to_owned(), settings)]);
    let budget = yinz_client::remote_sessions::CONNECT_BUDGET;
    let deadline = source.app.pending_switch.as_ref().unwrap().deadline;
    assert!(deadline >= before + budget && deadline <= Instant::now() + budget);
    source.pump("the refusal", |app| app.pending_switch.is_none());
    let notice = source.app.switch_notice.clone().unwrap();
    assert!(notice.contains("asked for work"), "{notice}");

    source.app.hooks = None;
    let error = PendingSwitch::stage_remote(&source.app, 9, "other".into(), "work".into())
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("without a way to reach SSH"),
        "{error:#}"
    );
    source.finish();
}

/// A local window has no recovery, which must not keep its switch at the grid it was staged with.
#[test]
fn a_switch_opens_at_the_grid_of_a_window_resized_while_it_connects() {
    const TEST: &str =
        "window::tests::remote_switch::a_switch_opens_at_the_grid_of_a_window_resized_while_it_connects";
    if stub_ssh() {
        return;
    }
    let mut source = Source::local();
    assert!(source.app.recovery.is_none());
    let held = Held::stage(&mut source, TEST);
    let resized = Size { rows: 7, cols: 41 };
    assert_ne!(source.app.switch_grid(None), resized);
    source
        .app
        .publish_geometry(Geometry {
            cell: SizeInPixels {
                width: 8,
                height: 16,
            },
            grid: resized,
        })
        .unwrap();
    source.app.recovery_tick(Instant::now(), SystemTime::now());
    let (_staged, opened) = held.open(&mut source);
    assert_eq!(opened, resized);
    source.finish();
    held.assert_released();
}

/// Esc before the forward exists, once it is up, and while the first frame is due.
#[test]
fn escape_releases_the_switch_in_every_phase() {
    const TEST: &str = "window::tests::remote_switch::escape_releases_the_switch_in_every_phase";
    if stub_ssh() {
        return;
    }
    let mut source = Source::local();
    let teardown = Teardown::open(&mut source.app);

    // The real preparation, against an `ssh` that never answers.
    let ssh = tempfile::tempdir().unwrap();
    let pidfile = ssh.path().join("pid");
    yinz_test_support::write_warm_script(
        &ssh.path().join("ssh"),
        &format!(
            "echo $$ > '{0}.new' && /bin/mv '{0}.new' '{0}'\nexec /bin/sleep 600",
            pidfile.display()
        ),
    );
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [("PATH".into(), ssh.path().to_str().unwrap().into())].into(),
    );
    let sockets = source.app.paths.socket_dir().to_owned();
    let listed = sockets.clone();
    let id = source.stage(Arc::new(move |name, cancelled, deadline| {
        yinz_client::remote_sessions::prepare_remote(
            &sockets,
            "other",
            yinz_client::remote_sessions::RemoteTarget::Attach(name.into()),
            None,
            &env,
            deadline,
            cancelled,
        )
    }));
    let limit = Instant::now() + default_timeout();
    while !pidfile.exists() {
        assert!(Instant::now() < limit, "ssh never started");
        std::thread::park_timeout(Duration::from_millis(1));
    }
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    source.escape();
    source.assert_unswitched();
    source.app.teardowns.join();
    assert!(teardown.saw(RecoveryEvent::WorkerJoined(id)));
    assert_eq!(
        nix::sys::wait::waitpid(
            nix::unistd::Pid::from_raw(pid),
            Some(nix::sys::wait::WaitPidFlag::WNOHANG)
        ),
        Err(nix::errno::Errno::ECHILD),
        "the bootstrap was not reaped"
    );
    let left = std::fs::read_dir(listed).map_or(0, |dir| dir.count());
    assert_eq!(left, 0, "the bootstrap left a socket");

    for first_frame_due in [false, true] {
        let teardown = Teardown::hold(&mut source.app);
        let held = Held::stage(&mut source, TEST);
        let mut staged = if first_frame_due {
            let (mut staged, _) = held.open(&mut source);
            let Source { app, wakes, .. } = &mut source;
            negotiate(app, wakes, &mut staged);
            staged
        } else {
            held.release();
            // The result is published before this wake, which the window does not read.
            assert_eq!(source.wakes.recv_timeout(default_timeout()), Ok(held.id));
            let pending = source.app.pending_switch.as_ref().unwrap();
            assert!(pending.opening.is_some() && pending.sender.is_none());
            let mut staged = RemotePeer::new(held.fixture.accept_peer());
            staged.opened(&source.app.paints);
            staged
        };
        source.escape();
        assert_detached_silently(&teardown, &mut staged);
        teardown.gate.open();
        source.assert_unswitched();
        source.app.teardowns.join();
        held.assert_released();
        assert!(teardown.saw(RecoveryEvent::WorkerJoined(held.id)));
        teardown.wait(RecoveryEvent::ReaderFinished(held.id));
    }
    source.finish();
}

/// While nothing can be released, Esc returns, the source works and another switch opens.
#[test]
fn a_slow_release_holds_up_neither_the_window_nor_the_next_switch() {
    const TEST: &str =
        "window::tests::remote_switch::a_slow_release_holds_up_neither_the_window_nor_the_next_switch";
    if stub_ssh() {
        return;
    }
    let mut source = Source::local();
    let teardown = Teardown::hold(&mut source.app);
    let first = Held::stage(&mut source, TEST);
    let (mut staged, _) = first.open(&mut source);
    source.escape();
    // The detach needs no teardown thread, so the session learns of it at once.
    assert_detached_silently(&teardown, &mut staged);
    teardown
        .gate
        .wait("the teardown to start", |(started, _)| *started == 1);
    source.assert_unswitched();
    assert!(first.fixture.alive() && first.fixture.socket().exists());

    let second = Held::stage(&mut source, TEST);
    let (_staged, _) = second.open(&mut source);
    assert!(first.fixture.alive());
    source.assert_live();
    teardown.gate.open();
    source.finish();
    first.assert_released();
    second.assert_released();
}

#[test]
fn a_switch_that_fails_shows_why_and_stays_on_its_source() {
    const TEST: &str =
        "window::tests::remote_switch::a_switch_that_fails_shows_why_and_stays_on_its_source";
    if stub_ssh() {
        return;
    }
    let mut source = Source::local();
    source.stage(Arc::new(|name, _, _| {
        Err(anyhow!("Session {name:?} was not found on other"))
    }));
    source.pump("the missing session", |app| app.pending_switch.is_none());
    let notice = source.app.switch_notice.take().unwrap();
    assert!(
        notice.contains("other / work") && notice.contains("Session \"work\" was not found"),
        "{notice}"
    );
    source.assert_unswitched();

    // The session ends after the attachment opened, and before it drew anything.
    let held = Held::stage(&mut source, TEST);
    let (mut staged, _) = held.open(&mut source);
    staged.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    source.pump("the ended session", |app| app.pending_switch.is_none());
    let notice = source.app.switch_notice.take().unwrap();
    assert!(
        notice.contains("other / work") && notice.contains("exited before rendering"),
        "{notice}"
    );
    source.assert_unswitched();
    source.app.teardowns.join();
    held.assert_released();
    source.finish();
}

#[test]
fn an_expired_switch_names_the_phase_it_reached() {
    const TEST: &str = "window::tests::remote_switch::an_expired_switch_names_the_phase_it_reached";
    if stub_ssh() {
        return;
    }
    let mut source = Source::local();
    for phase in [
        "preparing its forward",
        "waiting for the session to answer",
        "negotiating native rendering",
        "waiting for the first repaint",
    ] {
        let held = Held::stage(&mut source, TEST);
        let mut staged = None;
        if phase == "preparing its forward" {
            held.release();
        } else {
            let (mut peer, _) = held.open(&mut source);
            let Source { app, wakes, .. } = &mut source;
            match phase {
                "waiting for the first repaint" => negotiate(app, wakes, &mut peer),
                "negotiating native rendering" => {
                    peer.send(advertisement(Some(
                        yinz_types::render_negotiation::REVISION,
                    )));
                    pump_wakes(app, wakes, "the switch's offer", |app| {
                        matches!(
                            app.pending_switch.as_ref().unwrap().handshake,
                            session::Handshake::Offered(..)
                        )
                    });
                },
                _ => {},
            }
            staged = Some(peer);
        }
        let deadline = source.app.pending_switch.as_ref().unwrap().deadline;
        source.app.recovery_tick(deadline, SystemTime::now());
        let notice = source.app.switch_notice.take().unwrap();
        assert!(
            notice.contains(&format!(
                "opening other / work timed out after 85s while {phase}"
            )),
            "{notice}"
        );
        source.assert_unswitched();
        source.app.teardowns.join();
        held.assert_released();
        drop(staged);
    }

    // The worker already said why. Its wake is still queued when the deadline passes.
    let id = source.stage(Arc::new(|_, _, _| Err(anyhow!("Permission denied"))));
    loop {
        let woken = source.wakes.recv_timeout(default_timeout()).unwrap();
        if woken == id {
            break;
        }
    }
    let deadline = source.app.pending_switch.as_ref().unwrap().deadline;
    source.app.recovery_tick(deadline, SystemTime::now());
    let notice = source.app.switch_notice.take().unwrap();
    assert!(
        notice.contains("Permission denied") && !notice.contains("timed out"),
        "{notice}"
    );
    source.finish();
}

#[test]
fn a_lost_source_or_an_error_window_releases_the_switch() {
    const TEST: &str =
        "window::tests::remote_switch::a_lost_source_or_an_error_window_releases_the_switch";
    if stub_ssh() {
        return;
    }
    for lost in [true, false] {
        let mut source = Source::remote(TEST, Mode::Relay, &Replacements::default());
        let teardown = Teardown::hold(&mut source.app);
        let held = Held::stage(&mut source, TEST);
        let (mut staged, _) = held.open(&mut source);
        if lost {
            source.app.lose_connection("lost".into(), Instant::now());
            assert!(source.app.recovering());
        } else {
            source.app.enter_startup_error(anyhow!("broken"));
        }
        assert!(source.app.pending_switch.is_none());
        assert_detached_silently(&teardown, &mut staged);
        teardown.gate.open();
        source.app.teardowns.join();
        held.assert_released();
        source.finish();
    }
}

#[test]
fn an_adopted_switch_brings_its_own_forward_and_leaves_the_old_host() {
    const TEST: &str =
        "window::tests::remote_switch::an_adopted_switch_brings_its_own_forward_and_leaves_the_old_host";
    if stub_ssh() {
        return;
    }
    for remote in [false, true] {
        let replacements = Replacements::default();
        let mut source = if remote {
            Source::remote(TEST, Mode::Relay, &replacements)
        } else {
            Source::local()
        };
        source.app.remote_updates = Some(Default::default());
        source.app.show_errors = true;
        source
            .app
            .attachment
            .get_or_insert_with(Default::default)
            .attach();
        let teardown = Teardown::hold(&mut source.app);
        let held = Held::stage(&mut source, TEST);
        let (mut staged, _) = held.open(&mut source);
        let Source { app, wakes, .. } = &mut source;
        negotiate(app, wakes, &mut staged);
        staged.send(destination_frame());
        source.pump("the adoption", |app| app.connection_id == held.id);

        assert_detached_silently(&teardown, &mut source.peer);
        teardown.gate.open();
        let app = &mut source.app;
        assert!(app.pending_switch.is_none() && app.switch_notice.is_none());
        assert!(matches!(&app.endpoint,
            session::Endpoint::Forwarded(Some(host)) if host == "other"));
        assert_eq!(app.args.session_name.as_deref(), Some("work"));
        assert_eq!(
            app.write_timeout,
            Some(yinz_client::remote_recovery::WRITE_TIMEOUT)
        );
        assert!(app.recovery.is_none() && app.remote_updates.is_none());
        teardown.wait(RecoveryEvent::WorkerJoined(held.id));
        app.teardowns.join();
        if let Some((old, _)) = &source.remote {
            assert!(old.reaped() && !old.socket().exists());
        }
        assert!(held.fixture.alive());
        assert_eq!(
            app.prepared.as_ref().unwrap().socket(),
            held.fixture.socket()
        );
        app.send(ClientToServerMsg::Paste("typed".into())).unwrap();
        while !matches!(staged.recv(), ClientToServerMsg::Paste(text) if text == "typed") {}

        // Losing it must not reconnect to the host the window came from.
        drop(staged);
        source.pump("the loss", |app| app.startup_error.is_some());
        let app = &source.app;
        assert_eq!(app.error_title, "Yinz: lost connection to other");
        assert!(!app.recovering() && app.prepared.is_none());
        assert!(replacements.names.lock().unwrap().is_empty());
        held.assert_released();
        source.finish();
    }
}

/// The notice about a silent source replaces the opening one, because typing still goes there.
#[test]
fn lost_contact_with_the_source_outranks_the_switch() {
    const TEST: &str =
        "window::tests::remote_switch::lost_contact_with_the_source_outranks_the_switch";
    const OPENING: &str = "Esc cancels\nOpening: other / work\nInput: work";
    fn report(source: &mut Source, line: &str) {
        source.remote.as_ref().unwrap().0.tell(line);
        let lost = line == "contact-lost";
        tick_until(&mut source.app, line, |app| {
            out_of_contact_since(app).is_some() == lost
        });
    }
    fn assert_contact_notice(source: &mut Source) {
        let scene = source.overlay();
        let drawn = source.app.drawn_contact.clone().expect("a contact notice");
        assert_eq!(drawn.host, "host");
        source.assert_notice(&drawn.text(100, 12));
        assert!(scene.is_some());
    }
    if stub_ssh() {
        return;
    }
    let mut source = Source::remote(TEST, Mode::Tunnel, &Replacements::default());
    let held = Held::stage(&mut source, TEST);
    source.assert_notice(OPENING);
    report(&mut source, "contact-lost");
    assert_contact_notice(&mut source);
    source.key(Key::Character("k".into()));
    source.escape();
    source.assert_received(BareKey::Char('k'));
    source.assert_received(BareKey::Esc);
    assert_eq!(source.app.pending_switch.as_ref().unwrap().id, held.id);
    report(&mut source, "contact-restored");
    source.assert_notice(OPENING);
    source.escape();
    source.assert_unswitched();
    held.release();
    source.app.teardowns.join();
    held.assert_released();

    // A recovery attempt beside a connected source is a failed restart's reconnect, whose own
    // notice Esc cannot dismiss.
    report(&mut source, "contact-lost");
    let (never, waiting) = mpsc::channel::<()>();
    let waiting = Mutex::new(waiting);
    let attempt = PendingSwitch::stage_recovery(
        &source.app,
        Arc::new(move |_, _, _| {
            let _ = waiting.lock().unwrap().recv();
            Err(anyhow!("ended"))
        }),
        "host".into(),
        90,
        1,
        Instant::now() + default_timeout(),
        "work".into(),
    )
    .unwrap();
    source.app.pending_switch = Some(attempt);
    assert_eq!(source.app.contact_overlay(Instant::now()), None);
    drop(never);
    source.app.pending_switch = None;

    // The tunnel ends during the outage, after typing nobody can deliver.
    let held = Held::stage(&mut source, TEST);
    assert_contact_notice(&mut source);
    source.key(Key::Character("k".into()));
    source.remote.as_ref().unwrap().0.tell("exit");
    tick_until(&mut source.app, "the helper's exit", App::recovering);
    let recovery = source.app.recovery_overlay(Instant::now()).unwrap();
    let text = recovery.text(100, 12);
    assert!(text.contains("\nAny unsent typing was lost. "), "{text}");
    assert!(source
        .app
        .pending_switch
        .as_ref()
        .is_none_or(|pending| pending.remote.is_none()));
    held.release();
    source.app.teardowns.join();
    held.assert_released();
    source.finish();
}

/// SIGTERM reaches a launched window that has an SSH switch open. Its teardown is held until the
/// run waits for it, so the entry cannot return before the switch is released.
#[test]
fn a_signal_releases_the_switch_before_the_entry_returns() {
    const TEST: &str =
        "window::tests::remote_switch::a_signal_releases_the_switch_before_the_entry_returns";
    if stub_ssh() || yinz_test_support::reexec_test() {
        return;
    }
    let (_root, paths) = own_paths();
    let (fixture, prepared) = Fixture::start(TEST, Mode::Relay);
    let fixture = Arc::new(fixture);
    let (report, reported) = mpsc::channel();
    let staged = fixture.clone();
    route::enter(
        || {
            crate::run_graphical_cli_with_updates(
                paths,
                TerminalArgs::default(),
                CliArgs::default(),
                route::HOOKS,
            )
        },
        move |app, wakes| {
            let source = attach_local(app, wakes);
            let teardown = Teardown::hold(app);
            let gate = teardown.gate.clone();
            *app.teardowns.joining.lock().unwrap() = Some(Box::new(move || gate.open()));
            let id = route::stage_remote(app, route::forward_after(prepared, || {}));
            let mut peer = RemotePeer::new(staged.accept_peer());
            peer.opened(&app.paints);
            pump_wakes(app, wakes, "the switch to open", |app| {
                app.pending_switch.as_ref().unwrap().opening.is_none()
            });
            route::signal(app, wakes);
            // Only the entry releases the switch, after this returns.
            assert!(app.pending_switch.is_some() && staged.alive());
            report.send((id, teardown, source, peer)).unwrap();
        },
    )
    .unwrap();
    assert!(fixture.reaped(), "the entry returned before ssh was reaped");
    assert!(!fixture.socket().exists());
    let (id, teardown, _source, _peer) = reported.try_recv().unwrap();
    assert!(teardown.saw(RecoveryEvent::WorkerJoined(id)));
    assert_eq!(route::published(), [route::SIGTERM_STATUS]);
}

type Route = fn(Arc<yinz_runtime::RuntimePaths>) -> Result<Option<crate::Ended>>;

/// Launch through `run_remote`, whose preparation is never reached here.
pub(super) fn launch_remote(paths: Arc<yinz_runtime::RuntimePaths>) -> Result<crate::Ended> {
    crate::run_remote(
        paths,
        TerminalArgs {
            session_name: Some("work".into()),
            ..Default::default()
        },
        CliArgs {
            remote: Some("host".into()),
            ..Default::default()
        },
        "host".into(),
        Box::new(|_: &AtomicBool, _| panic!("the entry connected")),
        Arc::new(|_, _, _| panic!("the entry reconnected")),
        route::HOOKS,
        None,
    )
}

pub(super) fn launch_picker(paths: Arc<yinz_runtime::RuntimePaths>) -> Result<crate::Ended> {
    let hosts = vec!["host".to_owned()];
    let (args, opts) = (TerminalArgs::default(), CliArgs::default());
    crate::run_session_picker(paths, args, opts, hosts, route::HOOKS)
}

#[test]
fn native_hooks_reach_every_launched_window_and_a_signal_ends_it() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let local: Route = |paths| {
        let (args, opts) = (TerminalArgs::default(), CliArgs::default());
        crate::run_graphical_cli_with_updates(paths, args, opts, route::HOOKS).map(|()| None)
    };
    let picker: Route = |paths| launch_picker(paths).map(Some);
    let remote: Route = |paths| launch_remote(paths).map(Some);
    for (name, launch) in [("local", local), ("picker", picker), ("remote", remote)] {
        let (_root, paths) = own_paths();
        let ended = route::enter(
            || launch(paths.clone()),
            |app, _| {
                route::assert_hooked(app);
            },
        );
        let ended = ended.unwrap();
        assert!(
            matches!(ended, None | Some(crate::Ended::Normally)),
            "{name}: {ended:?}"
        );
        assert!(route::published().is_empty(), "{name}");

        let ended = route::enter(|| launch(paths), route::signal).unwrap();
        // A local launch reports a signal through `publish` alone.
        assert_eq!(
            ended,
            (name != "local").then_some(crate::Ended::Cancelled(route::SIGTERM_STATUS)),
            "{name}"
        );
        assert_eq!(route::published(), [route::SIGTERM_STATUS], "{name}");
    }
}

/// A host application keeps its own signal handling, and gave the window no way to other hosts.
#[test]
fn native_hooks_stay_out_of_embedded_windows() {
    use interprocess::os::unix::uds_local_socket::Stream;
    if yinz_test_support::reexec_test() {
        return;
    }
    let (_root, paths) = own_paths();
    let embedded = paths.clone();
    route::enter(
        || crate::run(embedded, TerminalArgs::default(), CliArgs::default()),
        |app, _| route::assert_unhooked(app),
    )
    .unwrap();
    let (local, _session) = std::os::unix::net::UnixStream::pair().unwrap();
    route::enter(
        || {
            crate::run_forwarded(
                paths,
                TerminalArgs::default(),
                CliArgs::default(),
                Stream::from(local).into(),
                Some("host".into()),
                "work".into(),
                &Default::default(),
            )
        },
        |app, _| route::assert_unhooked(app),
    )
    .unwrap();
}

/// The driver's error is the loop's: the run releases its window and then reports it.
#[test]
fn a_failed_loop_still_releases_the_window() {
    const TEST: &str = "window::tests::remote_switch::a_failed_loop_still_releases_the_window";
    if stub_ssh() || yinz_test_support::reexec_test() {
        return;
    }
    let (_root, paths) = own_paths();
    let (fixture, prepared) = Fixture::start(TEST, Mode::Relay);
    let error = drive(
        || launch_remote(paths),
        move |app, _, _| {
            route::stage_remote(app, route::forward_after(prepared, || {}));
            Err(anyhow!("the loop failed"))
        },
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "the loop failed");
    assert!(fixture.reaped() && !fixture.socket().exists());
}
