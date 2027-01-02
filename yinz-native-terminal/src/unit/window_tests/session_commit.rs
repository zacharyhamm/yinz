//! The commit of a prepared switch: the window leaves the session on screen, and everything tied to
//! its machine, for the prepared one. Both sessions are read from their own ends.
use super::remote_restart::{installation, recorded_state, refuse_exec, session_end};
use super::remote_switch::{
    assert_detached_silently, frame, launch_settings, negotiate, Source, Teardown,
};
use super::session_requests::{
    ask, assert_released, assert_undisturbed, cancel, draw, gone, local_ready, negotiate_local,
    other, prepare, remember_other, status, target, Answer, LocalSession,
};
use super::*;
use crate::emulation::sixel::CellSize;
use crate::prepared_tests::{stub_ssh, Fixture, Mode};
use crate::window::local_entry_test::route;
use crate::window::recovery::{RecoveryEvent, SWITCH_RELEASE_LIMIT};
use crate::window::restart::PREPARE_LIMIT;
use std::path::PathBuf;
use yinz_test_support::default_timeout;
use yinz_types::data::ClientId;
use yinz_types::input::native_terminal::RemoteTransport;
use yinz_types::session_destination::{ClientReply, ClientRequest, Destination, SwitchRequest};
use yinz_types::update_client::{NativeClaim, NativeGrant, NATIVE_RESUME_REVISION};

#[path = "bookmarks.rs"]
mod bookmark_manager;

const CLOSED_BEFORE_USE: &str = "the session closed the connection before the window could use it";

/// The grid and cell every window here last measured.
const MEASURED: Geometry = Geometry {
    cell: SizeInPixels {
        width: 8,
        height: 16,
    },
    grid: Size { rows: 2, cols: 18 },
};

/// The machines a commit moves the window between. A window that starts on an SSH host is on
/// "host", and one that ends on an SSH host is on "other".
#[derive(Clone, Copy, Debug, PartialEq)]
enum Move {
    LocalToSsh,
    SshToLocal,
    SshToOther,
}

impl Move {
    const ALL: [Self; 3] = [Self::LocalToSsh, Self::SshToLocal, Self::SshToOther];

    /// A window on the session `name` of the first machine, whose forward recovery replaces from
    /// `old`.
    fn source(self, test: &str, name: &str, old: &Replacements) -> Source {
        let mut source = if self == Self::LocalToSsh {
            let mut source = Source::unbookmarked_local();
            source.app.last_measured_geometry = Some(MEASURED);
            source
        } else {
            let mut source = Source::on_host(test, Mode::Relay, old);
            source.app.opts.remote = Some("host".into());
            source
        };
        remember_other(&source);
        source
            .peer
            .send(ServerToClientMsg::RenamedSession { name: name.into() });
        source.pump("the source's name", |app| app.session_label() == name);
        source
    }

    fn to_ssh(self) -> bool {
        self != Self::SshToLocal
    }
}

/// The session "work" on the machine a window moves to, prepared as "a" and ready.
struct Next {
    id: u64,
    peer: RemotePeer,
    /// Its forward, and what prepares each later one to the same host.
    forward: Option<Fixture>,
    forwards: Replacements,
    /// The session "work" of this machine, which runs whether or not the window moves to it.
    local: LocalSession,
}

impl Next {
    fn prepare(source: &mut Source, to: Move, test: &str) -> Self {
        let local = LocalSession::start(source, "work");
        Self::prepare_beside(source, to, test, local)
    }

    fn prepare_beside(source: &mut Source, to: Move, test: &str, local: LocalSession) -> Self {
        let forwards = Replacements::default();
        let (peer, forward) = if to.to_ssh() {
            let (forward, prepared) = Fixture::start(test, Mode::Relay);
            forwards.push(Ok(prepared));
            route::asked();
            route::answer_with(forwards.reattach());
            let answer = prepare(source, "a", target(other(), "work"));
            assert_eq!(answer, Ok(ClientReply::Pending));
            let mut peer = RemotePeer::new(forward.accept_peer());
            assert!(peer.opened_assets(&source.app.paints).defer_cli_switch);
            source.pump("the switch to open", |app| {
                app.pending_switch.as_ref().unwrap().opening.is_none()
            });
            negotiate(&mut source.app, &source.wakes, &mut peer);
            draw(source, &mut peer);
            assert_eq!(status(source, "a"), Ok(ClientReply::Ready));
            (peer, Some(forward))
        } else {
            let answer = prepare(source, "a", target(Destination::Local, "work"));
            assert_eq!(answer, Ok(ClientReply::Pending));
            let (mut peer, assets) = local.open(source);
            assert!(assets.defer_cli_switch);
            negotiate_local(source, &mut peer);
            draw(source, &mut peer);
            assert_eq!(status(source, "a"), Ok(ClientReply::Ready));
            (peer, None)
        };
        Self {
            id: source.app.pending_switch.as_ref().unwrap().id,
            peer,
            forward,
            forwards,
            local,
        }
    }

    /// The destination hears that the window shows its first frame, at the geometry it has now.
    fn assert_confirmed(&mut self, geometry: Geometry) {
        let message = self.peer.recv();
        assert!(
            matches!(
                message,
                ClientToServerMsg::HostTerminalFocusChanged { focused: true }
            ),
            "{message:?}"
        );
        let message = self.peer.recv();
        assert!(
            matches!(message, ClientToServerMsg::RenderFrameAck { seq: 9 }),
            "{message:?}"
        );
        let message = self.peer.recv();
        assert!(
            matches!(message, ClientToServerMsg::TerminalPixelDimensions { .. }),
            "{message:?}"
        );
        let message = self.peer.recv();
        assert!(
            matches!(message, ClientToServerMsg::TerminalResize { new_size }
                if new_size == geometry.grid),
            "{message:?}"
        );
        assert!(matches!(
            self.peer.receiver.recv_client_msg().msg(),
            Some((ClientToServerMsg::HostTerminalShown { focused: true }, _))
        ));
    }

    /// Wait until the stream of the held connection has said that it is over, as far as its queue
    /// lets the reader say it.
    fn wait_ended(source: &Source) {
        wait_held(source, "the held connection to end", |messages| {
            messages.ended(Duration::ZERO).is_some()
        });
    }
}

fn wait_held(source: &Source, what: &str, done: impl Fn(&ReaderMessages) -> bool) {
    let limit = Instant::now() + default_timeout();
    while !done(&source.app.pending_switch.as_ref().unwrap().messages) {
        assert!(Instant::now() < limit, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

fn commit(source: &mut Source, id: &str) -> Answer {
    ask(
        source,
        ClientRequest::Switch(SwitchRequest::Commit(id.into())),
    )
}

#[test]
fn a_new_remote_session_adopts_the_host_chosen_name_only_on_commit() {
    const TEST: &str = "window::tests::session_commit::a_new_remote_session_adopts_the_host_chosen_name_only_on_commit";
    if stub_ssh() {
        return;
    }
    let mut source = Source::local();
    let request = ClientRequest::Switch(SwitchRequest::NewRemote {
        id: "new".into(),
        host: "other".into(),
        name: None,
    });
    assert!(ask(&mut source, request.clone())
        .unwrap_err()
        .contains("not remembered"));
    remember_other(&source);
    let (forward, prepared) = Fixture::start(TEST, Mode::Relay);
    route::prepare_with(&source.app, move |target, _, _, _| {
        assert_eq!(
            target,
            yinz_client::remote_sessions::RemoteTarget::New(None)
        );
        Ok(prepared)
    });
    assert_eq!(ask(&mut source, request), Ok(ClientReply::Pending));
    let mut peer = RemotePeer::new(forward.accept_peer());
    assert!(
        peer.opened_assets(&source.app.paints)
            .supports_session_management
    );
    source.pump("the new remote session to open", |app| {
        app.pending_switch.as_ref().unwrap().opening.is_none()
    });
    negotiate(&mut source.app, &source.wakes, &mut peer);
    draw(&mut source, &mut peer);
    assert_eq!(status(&mut source, "new"), Ok(ClientReply::Ready));
    assert_eq!(source.app.session_label(), "source");
    assert_eq!(commit(&mut source, "new"), Ok(ClientReply::Complete));
    assert_eq!(source.app.session_label(), "work");
    assert_eq!(source.app.recovery.as_ref().unwrap().host, "other");
    source.finish();
}

/// Commit "a" and have `source` follow the window. Returns the end of the session it left, which
/// has read the answer and nothing after it yet.
fn moved(source: &mut Source, next: Next) -> (RemotePeer, Next) {
    let Next {
        id,
        peer,
        forward,
        forwards,
        local,
    } = next;
    assert_eq!(commit(source, "a"), Ok(ClientReply::Complete));
    assert_eq!(source.app.connection_id, id);
    let old = source.follow(peer);
    let (unused, _) = std::os::unix::net::UnixStream::pair().unwrap();
    let next = Next {
        id,
        peer: RemotePeer::new(unused),
        forward,
        forwards,
        local,
    };
    (old, next)
}

/// Everything that names a machine names the one the window moved to.
fn assert_machine(source: &Source, to: Move, next: &Next, settings: &crate::RemoteSettings) {
    let app = &source.app;
    assert_eq!(app.session_label(), "work");
    assert!(app.pending_switch.is_none() && app.switch_notice.is_none());
    assert!(app.lost.borrow().is_none());
    if !to.to_ssh() {
        assert!(matches!(app.endpoint, session::Endpoint::Local));
        assert_eq!(*app.inventory_source.machine, Destination::Local);
        assert_eq!(app.write_timeout, None);
        assert_eq!(app.opts.remote, None);
        assert!(app.prepared.is_none() && app.recovery.is_none());
        assert!(app.remote_updates.is_none());
        assert!(app.remote_target().unwrap().is_none());
        return;
    }
    assert!(matches!(&app.endpoint,
        session::Endpoint::Forwarded(Some(host)) if host == "other"));
    assert_eq!(*app.inventory_source.machine, other());
    assert_eq!(
        app.write_timeout,
        Some(yinz_client::remote_recovery::WRITE_TIMEOUT)
    );
    assert_eq!(app.opts.remote.as_deref(), Some("other"));
    let forward = next.forward.as_ref().unwrap();
    assert_eq!(app.prepared.as_ref().unwrap().socket(), forward.socket());
    let recovery = app.recovery.as_ref().expect("a recovery");
    assert_eq!(recovery.host, "other");
    assert!(recovery.healthy_since.is_some() && recovery.reconnecting.is_none());
    let recorded = app.remote_target().unwrap().expect("a remote target");
    assert_eq!(recorded.host, "other");
    assert_eq!(recorded.env, settings.env);
    assert_eq!(recorded.transport, settings.transport);
}

/// Deliver every wake that has been posted.
fn drain_wakes(source: &mut Source) {
    while let Ok(id) = source.wakes.try_recv() {
        deliver_wake(&mut source.app, id);
    }
}

fn first_cell(app: &App) -> char {
    app.state.screen().cell(0, 0).character()
}

#[test]
fn a_commit_moves_the_window_and_its_input_to_the_prepared_session() {
    const TEST: &str = "window::tests::session_commit::a_commit_moves_the_window_and_its_input_to_the_prepared_session";
    if stub_ssh() {
        return;
    }
    for to in Move::ALL {
        // "work" is then the session on both machines.
        for name in ["old", "work"] {
            let replacements = Replacements::default();
            let mut source = to.source(TEST, name, &replacements);
            source.app.settings.opacity = Some(0.8);
            source.app.settings.background_image = Some("/local.png".into());
            source.app.settings.remote_background_images = Some(
                [
                    ("host".into(), "/host.png".into()),
                    ("other".into(), "/other.png".into()),
                ]
                .into(),
            );
            let settings = source.app.remote_settings();
            let teardown = Teardown::hold(&mut source.app);
            let mut next = Next::prepare(&mut source, to, TEST);
            let before = if to == Move::LocalToSsh {
                "/local.png"
            } else {
                "/host.png"
            };
            assert_eq!(source.app.background_image(), Some(before));
            let left = source.app.connection_id;
            // Something the old session sent before it read the answer.
            let late = frame(25);
            source.app.requests.hooks.commit_check = Some(default_timeout());
            assert_eq!(first_cell(&source.app), 'D');
            source.app.state = TerminalState::new(2, 18);
            assert_ne!(first_cell(&source.app), 'D');

            assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
            assert_eq!(source.app.connection_id, next.id);
            assert_eq!(first_cell(&source.app), 'D', "{to:?}");
            assert_machine(&source, to, &next, &settings);
            let after = if to.to_ssh() {
                "/other.png"
            } else {
                "/local.png"
            };
            assert_eq!(source.app.background_image(), Some(after));
            // The answer came first, then the detach, and no input or geometry between them.
            assert_detached_silently(&teardown, &mut source.peer);

            // The window goes on while the old forward is still being released.
            next.assert_confirmed(MEASURED);
            let Next {
                peer,
                forward,
                local,
                ..
            } = next;
            let mut old = source.follow(peer);
            source.assert_live();
            if let Some(old_forward) = source.forward() {
                assert!(old_forward.alive() && old_forward.socket().exists());
                old.send(late);
            }
            deliver_wake(&mut source.app, left);
            drain_wakes(&mut source);
            assert_ne!(first_cell(&source.app), 'z');
            source.assert_live();

            // The session closes the detached attachment, and got nothing else.
            old.raw.shutdown(std::net::Shutdown::Write).unwrap();
            teardown.gate.open();
            source.app.teardowns.join();
            assert!(old.receiver.recv_client_msg().msg().is_none());
            if let Some(old_forward) = source.forward() {
                assert!(old_forward.reaped() && !old_forward.socket().exists());
            }
            assert_eq!(status(&mut source, "a"), gone());
            assert!(replacements.names.lock().unwrap().is_empty());
            assert!(local.0.try_recv().is_err(), "{to:?} attached a second time");
            source.finish();
            if let Some(forward) = forward {
                assert!(forward.reaped() && !forward.socket().exists());
            }
        }
    }
}

/// The wakes of these messages were spent while the first frame was held, and the queue was full.
#[test]
fn a_commit_draws_what_the_session_sent_while_its_first_frame_was_held() {
    const TEST: &str = "window::tests::session_commit::a_commit_draws_what_the_session_sent_while_its_first_frame_was_held";
    if stub_ssh() {
        return;
    }
    for to in [Move::LocalToSsh, Move::SshToLocal] {
        for sent in [1, 4] {
            let mut source = to.source(TEST, "old", &Replacements::default());
            let mut next = Next::prepare(&mut source, to, TEST);
            for seq in 10..10 + sent {
                next.peer.send(frame(seq));
            }
            let queued = usize::try_from(sent).unwrap().min(READER_QUEUE_CAPACITY);
            for _ in 0..queued {
                while source.wakes.recv_timeout(default_timeout()).unwrap() != next.id {}
                deliver_wake(&mut source.app, next.id);
            }
            wait_held(&source, "the queue to fill", |messages| {
                messages.queued() == queued
            });
            // The window is resized and zoomed meanwhile, which the session learns with the commit.
            let resized = Geometry {
                cell: SizeInPixels {
                    width: 9,
                    height: 20,
                },
                grid: Size { rows: 5, cols: 40 },
            };
            source.app.publish_geometry(resized).unwrap();
            while !matches!(source.peer.recv(), ClientToServerMsg::TerminalResize { .. }) {}
            let cell = |app: &App| {
                let metrics = app.cache.metrics();
                CellSize::new(metrics.width, metrics.height)
            };
            let held_cell = cell(&source.app);
            source.app.update_fonts(2.0, 1.0);
            let zoomed_cell = cell(&source.app);
            assert_ne!(zoomed_cell, held_cell);

            assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
            // The held frame keeps its own grid until the session draws at the new one.
            let held = source.app.state.size();
            assert_eq!((held.rows, held.cols), (2, 18));
            // Its images are scaled to the cell that the window draws now.
            assert_eq!(source.app.state.sixels().cell_size(), zoomed_cell);
            next.assert_confirmed(resized);
            let last = char::from(b'a' + u8::try_from((9 + sent) % 26).unwrap());
            source.pump("the queued frames", |app| first_cell(app) == last);
            for seq in 10..10 + sent {
                let ack = next.peer.recv();
                assert!(
                    matches!(ack, ClientToServerMsg::RenderFrameAck { seq: acked } if acked == seq),
                    "{ack:?}"
                );
            }
            source.finish();
        }
    }
}

#[test]
fn a_commit_to_a_session_that_ended_fails_and_the_current_one_stays() {
    const TEST: &str = "window::tests::session_commit::a_commit_to_a_session_that_ended_fails_and_the_current_one_stays";
    if stub_ssh() {
        return;
    }
    for to in [Move::LocalToSsh, Move::SshToLocal] {
        let mut source = to.source(TEST, "old", &Replacements::default());
        source.app.requests.hooks.commit_check = Some(default_timeout());
        let connection = source.app.connection_id;
        let mut local = LocalSession::start(&source, "work");
        for (end, exit_reason) in [
            ("exit", ExitReason::Normal),
            ("exit", ExitReason::NormalDetached),
            ("exit", ExitReason::KickedByHost),
            ("exit", ExitReason::Error("no space for a session".into())),
            ("exit behind a full queue", ExitReason::Normal),
            ("exit behind a full queue", ExitReason::KickedByHost),
            ("closed", ExitReason::Normal),
        ] {
            let mut next = Next::prepare_beside(&mut source, to, TEST, local);
            // The session may still run after a detach. Only an error says what failed, and the log
            // names the other reasons.
            let (said, logged) = match &exit_reason {
                ExitReason::Error(message) => (message.clone(), None),
                reason => (
                    CLOSED_BEFORE_USE.into(),
                    (end != "closed").then(|| format!("{reason:?}")),
                ),
            };
            let exit = ServerToClientMsg::Exit { exit_reason };
            let expected = match end {
                "closed" => {
                    next.peer.raw.shutdown(std::net::Shutdown::Both).unwrap();
                    Next::wait_ended(&source);
                    "the session closed the connection".into()
                },
                "exit" => {
                    next.peer.send(exit);
                    Next::wait_ended(&source);
                    said
                },
                _ => {
                    // The reader cannot queue the last message until the commit makes room.
                    next.peer.send(frame(10));
                    next.peer.send(frame(11));
                    next.peer.send(exit);
                    wait_held(&source, "the queue to fill", |messages| {
                        messages.queued() == READER_QUEUE_CAPACITY
                    });
                    said
                },
            };
            let mut answer = None;
            let warnings = logged_during(log::Level::Warn, || {
                answer = Some(commit(&mut source, "a"));
            });
            let refusal = answer.unwrap().unwrap_err();
            let reasons: Vec<_> = warnings
                .iter()
                .filter_map(|line| {
                    line.strip_prefix("the session closed a connection that the window opened: ")
                })
                .collect();
            assert_eq!(reasons, Vec::from_iter(logged.as_deref()), "{to:?}, {end}");
            assert!(
                refusal.starts_with("the window cannot switch to ")
                    && refusal.ends_with(&format!(": {expected}")),
                "{to:?}, {end}: {refusal}"
            );
            assert_eq!(status(&mut source, "a"), Err(refusal));
            assert_released(&mut source);
            assert_eq!(source.app.connection_id, connection);
            assert_eq!(source.app.session_label(), "old");
            assert_eq!(source.app.recovery.is_some(), to == Move::SshToLocal);
            if to == Move::SshToLocal {
                assert!(bookmarks::load(source.app.paths.data_dir())
                    .unwrap()
                    .is_empty());
            }
            source.app.teardowns.join();
            if let Some(forward) = &next.forward {
                assert!(forward.reaped() && !forward.socket().exists());
            }
            local = next.local;
        }
        // The current session's connection is still the one that a signal interrupts, and the next
        // preparation works.
        let next = Next::prepare_beside(&mut source, to, TEST, local);
        let (_old, _next) = moved(&mut source, next);
        source.finish();
    }
}

#[test]
fn a_commit_needs_a_ready_preparation_of_its_own() {
    let mut source = Source::local();
    source.app.last_measured_geometry = Some(MEASURED);
    let session = LocalSession::start(&source, "next");
    assert_eq!(commit(&mut source, "a"), gone());

    let answer = prepare(&mut source, "a", target(Destination::Local, "next"));
    assert_eq!(answer, Ok(ClientReply::Pending));
    let refusal = commit(&mut source, "a").unwrap_err();
    assert_eq!(refusal, "The session is not ready yet");
    assert_undisturbed(&mut source, "a", ClientReply::Pending);
    let (mut staged, _) = session.open(&mut source);
    negotiate_local(&mut source, &mut staged);
    draw(&mut source, &mut staged);
    assert_eq!(commit(&mut source, "b"), gone());
    assert_undisturbed(&mut source, "a", ClientReply::Ready);

    cancel(&mut source, "a");
    assert_eq!(commit(&mut source, "a"), gone());
    assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));
    assert_released(&mut source);

    let mut staged = local_ready(&mut source, &session, "a");
    source.app.pending_switch.as_mut().unwrap().deadline = Instant::now();
    let refusal = commit(&mut source, "a").unwrap_err();
    assert!(
        refusal.contains("was ready, but was not committed in time"),
        "{refusal}"
    );
    assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));
    assert_released(&mut source);

    // One that is refused does not use up the next.
    let staged = local_ready(&mut source, &session, "a");
    assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
    assert!(matches!(
        source.peer.recv(),
        ClientToServerMsg::HostTerminalParked
    ));
    source.follow(staged);
    assert_eq!(source.app.session_label(), "next");
    source.finish();
}

/// Recovery uses what the prepared connection was opened with, also after a reload during the hold.
#[test]
fn a_link_lost_after_a_commit_reconnects_to_the_new_host() {
    const TEST: &str =
        "window::tests::session_commit::a_link_lost_after_a_commit_reconnects_to_the_new_host";
    if stub_ssh() {
        return;
    }
    for to in [Move::LocalToSsh, Move::SshToOther] {
        let replacements = Replacements::default();
        let mut source = to.source(TEST, "work", &replacements);
        let settings = source.app.remote_settings();
        let next = Next::prepare(&mut source, to, TEST);
        assert_eq!(route::asked(), [("other".to_owned(), settings.clone())]);
        source.app.settings.remote_transport = Some(match settings.transport {
            RemoteTransport::Ssh => RemoteTransport::Quic,
            RemoteTransport::Quic => RemoteTransport::Ssh,
        });
        source.app.inventory_env = Arc::new(launch_settings().env);
        assert_ne!(source.app.remote_settings(), settings);
        let (old, next) = moved(&mut source, next);
        assert_machine(&source, to, &next, &settings);

        source.peer.raw.shutdown(std::net::Shutdown::Both).unwrap();
        source.pump("the loss", App::recovering);
        let _second = source.reconnect_lost(TEST, &next.forwards);
        source.assert_live();
        assert_eq!(*next.forwards.names.lock().unwrap(), ["work", "work"]);
        assert!(route::asked().is_empty(), "the hook was asked again");
        let recorded = source.app.remote_target().unwrap().unwrap();
        assert_eq!(
            (recorded.host.as_str(), recorded.env),
            ("other", settings.env)
        );
        assert!(replacements.names.lock().unwrap().is_empty());
        assert!(next.local.0.try_recv().is_err());
        drop(old);
        source.finish();
    }
}

#[test]
fn nothing_recovers_after_a_commit_to_a_local_session() {
    const TEST: &str =
        "window::tests::session_commit::nothing_recovers_after_a_commit_to_a_local_session";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut source = Move::SshToLocal.source(TEST, "work", &replacements);
    let next = Next::prepare(&mut source, Move::SshToLocal, TEST);
    let (_old, _next) = moved(&mut source, next);
    let now = Instant::now();
    source.app.recovery_tick(now, SystemTime::now());
    let slept = SystemTime::now() + Duration::from_secs(3600);
    source.app.recovery_tick(now, slept);
    assert!(source.app.suspend_wake(now).is_none());
    assert!(!source.app.recovering() && !source.app.exit_requested);

    source.peer.raw.shutdown(std::net::Shutdown::Both).unwrap();
    source.pump("the end of the window", |app| {
        app.exit_requested || app.startup_error.is_some()
    });
    assert!(!source.app.recovering() && source.app.pending_switch.is_none());
    assert!(replacements.names.lock().unwrap().is_empty());
    source.finish();
}

/// The forward still has to carry the commit's answer and the detach. The old session never closes
/// its end here, so the wait runs to its limit. The commit sets the deadline before it schedules
/// teardown, so time spent behind the gate counts toward the wait.
#[test]
fn a_commit_gives_the_session_it_left_time_to_close_before_its_forward_goes() {
    const TEST: &str = "window::tests::session_commit::a_commit_gives_the_session_it_left_time_to_close_before_its_forward_goes";
    if stub_ssh() {
        return;
    }
    for to in [Move::SshToLocal, Move::SshToOther] {
        let mut source = to.source(TEST, "old", &Replacements::default());
        let teardown = Teardown::hold(&mut source.app);
        let next = Next::prepare(&mut source, to, TEST);
        let (send, closed) = mpsc::channel();
        restart::OBSERVE_CLOSE.set(Some(send));
        let started = Instant::now();
        let (_old, _next) = moved(&mut source, next);
        assert!(source.forward().unwrap().alive());

        teardown.gate.open();
        source.app.teardowns.join();
        let waited = started.elapsed();
        assert!(!closed.try_recv().unwrap(), "{to:?}: peer closed early");
        assert!(waited >= SWITCH_RELEASE_LIMIT, "{to:?}: {waited:?}");
        let forward = source.forward().unwrap();
        assert!(forward.reaped() && !forward.socket().exists());
        source.finish();
    }
}

/// The old session never closes its end. Only the end of the run cuts a wait of a minute short.
#[test]
fn the_end_of_the_run_does_not_wait_for_the_session_that_a_switch_left() {
    const TEST: &str = "window::tests::session_commit::the_end_of_the_run_does_not_wait_for_the_session_that_a_switch_left";
    if stub_ssh() {
        return;
    }
    let mut source = Source::on_host(TEST, Mode::Relay, &Replacements::default());
    let teardown = Teardown::open(&mut source.app);
    let started = Instant::now();
    source.app.leave_source(Duration::from_secs(60));
    assert!(source.app.sender.is_none() && source.app.prepared.is_none());
    assert!(matches!(
        source.peer.recv(),
        ClientToServerMsg::ClientExited
    ));
    teardown.wait(RecoveryEvent::TearingDown);
    assert!(source.forward().unwrap().alive());
    source.app.release_run();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(45), "{elapsed:?}");
    let forward = source.forward().unwrap();
    assert!(forward.reaped() && !forward.socket().exists());
    source.finish();
}

/// The destination has its acknowledgement by then, so the window moves although the session it
/// leaves cannot be told.
#[test]
fn a_commit_that_cannot_be_answered_still_moves_the_window() {
    const TEST: &str =
        "window::tests::session_commit::a_commit_that_cannot_be_answered_still_moves_the_window";
    if stub_ssh() {
        return;
    }
    let cases = Move::ALL
        .into_iter()
        .flat_map(|to| [(to, false), (to, true)]);
    for (to, failed_before) in cases {
        let replacements = Replacements::default();
        let mut source = to.source(TEST, "work", &replacements);
        let settings = source.app.remote_settings();
        let mut next = Next::prepare(&mut source, to, TEST);
        if failed_before {
            // A write that failed in the same turn. The connection itself still takes one, which
            // would follow a message that may be half written.
            *source.app.lost.borrow_mut() = Some(anyhow!("stalled"));
        } else {
            let sender = source.app.sender.as_ref().unwrap().0.clone();
            sender.lock().unwrap().shutdown().unwrap();
        }
        source
            .app
            .handle_session_request(yinz_types::session_destination::Request {
                token: "commit".into(),
                request: ClientRequest::Switch(SwitchRequest::Commit("a".into())),
            })
            .unwrap();
        assert_eq!(source.app.connection_id, next.id);
        assert_machine(&source, to, &next, &settings);
        next.assert_confirmed(MEASURED);
        let mut old = source.follow(next.peer);
        assert!(
            old.receiver.recv_client_msg().msg().is_none(),
            "{to:?}: something followed the failed write"
        );
        source.app.take_write_loss(Instant::now());
        drain_wakes(&mut source);
        assert!(!source.app.recovering() && !source.app.exit_requested);
        source.assert_live();
        source.app.teardowns.join();
        if let Some(old_forward) = source.forward() {
            assert!(old_forward.reaped());
        }
        assert!(replacements.names.lock().unwrap().is_empty());
        source.finish();
    }
}

#[test]
fn a_button_held_across_a_commit_is_not_released_in_the_new_session() {
    let mut source = Source::local();
    source.app.last_measured_geometry = Some(MEASURED);
    let session = LocalSession::start(&source, "next");
    let mouse = |source: &mut Source, state| {
        source
            .app
            .event(
                WindowEvent::MouseInput {
                    device_id: winit::event::DeviceId::dummy(),
                    button: MouseButton::Right,
                    state,
                },
                || panic!("a button ended the window"),
            )
            .unwrap();
    };
    let staged = local_ready(&mut source, &session, "a");
    mouse(&mut source, ElementState::Pressed);
    assert!(source.app.buttons.1);
    let press = source.peer.recv();
    assert!(
        matches!(press, ClientToServerMsg::Mouse { .. }),
        "{press:?}"
    );
    assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
    assert!(!source.app.buttons.1);
    source.follow(staged);
    mouse(&mut source, ElementState::Released);
    // The next message after the commit's own is the key, not the release.
    loop {
        match source.peer.recv() {
            ClientToServerMsg::HostTerminalFocusChanged { .. }
            | ClientToServerMsg::RenderFrameAck { .. }
            | ClientToServerMsg::TerminalPixelDimensions { .. } => {},
            ClientToServerMsg::TerminalResize { .. } => break,
            message => panic!("unexpected message {message:?}"),
        }
    }
    source.assert_live();
    source.finish();
}

const ORIGINAL: ClientId = ClientId::new(7);

/// An in-place update of the window, asked for by the session on screen.
struct Update {
    _dir: tempfile::TempDir,
    executable: PathBuf,
    operation: String,
}

impl Update {
    /// Let `source` take part in updates, with an installation published for this one.
    fn publish(source: &mut Source) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let executable = installation(dir.path());
        if source.app.updates.is_none() {
            source.app.updates = Some(Updates::new(None));
        }
        let updates = source.app.updates.as_mut().unwrap();
        updates.set_test_executable(executable.clone());
        Self {
            _dir: dir,
            executable,
            operation: uuid::Uuid::new_v4().to_string(),
        }
    }

    fn send(source: &mut Source, token: &str, request: update_client::ClientRequest) {
        let request = update_client::Request {
            token: token.into(),
            request,
        };
        source
            .app
            .handle_message(ServerToClientMsg::UpdateRequest(request), || {
                panic!("the update ended the window")
            })
            .unwrap();
    }

    fn reply(source: &mut Source) -> update_client::Reply {
        loop {
            match source.peer.recv() {
                ClientToServerMsg::UpdateReply(reply) => return reply,
                ClientToServerMsg::RenderFrameAck { .. }
                | ClientToServerMsg::TerminalPixelDimensions { .. }
                | ClientToServerMsg::TerminalResize { .. }
                | ClientToServerMsg::HostTerminalFocusChanged { .. } => {},
                message => panic!("unexpected message {message:?}"),
            }
        }
    }

    /// Prepare a restart of the session `name` until the window holds it. Returns its record.
    fn prepare(&self, source: &mut Source, name: &str) -> PathBuf {
        self.start(source, name, None);
        Self::collect(source)
    }

    fn start(&self, source: &mut Source, name: &str, record: Option<PathBuf>) {
        let token = self.publish_build(source);
        self.restart(source, name, record, &token);
    }

    fn publish_build(&self, source: &mut Source) -> String {
        use update_client::{ClientReply, ClientRequest, ParticipantRequest};
        let publish = ParticipantRequest::Publish {
            operation: self.operation.clone(),
        };
        let token = uuid::Uuid::new_v4().to_string();
        Self::send(source, &token, ClientRequest::Participant(publish));
        assert_eq!(Self::reply(source).result, Ok(ClientReply::Pending));
        let end = Instant::now() + default_timeout();
        loop {
            let poll = ClientRequest::Poll {
                token: token.clone(),
            };
            Self::send(source, "poll", poll);
            match Self::reply(source).result {
                Ok(ClientReply::Pending) => {},
                published => break assert!(published.is_ok(), "{published:?}"),
            }
            assert!(Instant::now() < end, "the publication never finished");
            std::thread::park_timeout(Duration::from_millis(5));
        }
        token
    }

    fn restart(&self, source: &mut Source, name: &str, record: Option<PathBuf>, token: &str) {
        use update_client::ClientRequest;
        let restart = ClientRequest::Restart {
            native: Some(update_client::NativeRestart { record }),
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            executable: self.executable.clone(),
            target: SessionConnection {
                name: Some(name.into()),
                ..Default::default()
            },
        };
        Self::send(source, &format!("restart-{token}"), restart);
    }

    fn collect(source: &mut Source) -> PathBuf {
        use update_client::ClientReply;
        let end = Instant::now() + PREPARE_LIMIT + Duration::from_secs(5);
        while source.app.restart.as_ref().is_some_and(|it| !it.held()) {
            assert!(Instant::now() < end, "the restart never prepared");
            source.app.restart_tick(Instant::now());
            std::thread::park_timeout(Duration::from_millis(2));
        }
        match Self::reply(source).result {
            Ok(ClientReply::NativePrepared { record }) => record,
            refused => panic!("expected NativePrepared, got {refused:?}"),
        }
    }

    /// Launch the held restart, whose exec fails. The session closes the detached attachment.
    fn fail_exec(&self, source: &mut Source) {
        self.fail_generation(source, 1);
    }

    fn launch(&self, generation: u32) -> update_client::ClientRequest {
        update_client::ClientRequest::NativeLaunch {
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            grant: NativeGrant {
                revision: NATIVE_RESUME_REVISION,
                operation: self.operation.clone(),
                source_client: ORIGINAL,
                claim: NativeClaim {
                    attempt: uuid::Uuid::new_v4(),
                    generation,
                    destination: yinz_types::session_update::ServerIdentity {
                        server_pid: 1,
                        server_instance: "session-commit-destination".into(),
                    },
                },
            },
        }
    }

    fn fail_generation(&self, source: &mut Source, generation: u32) {
        source.app.exec = checked_exec;
        let (unused, _) = std::os::unix::net::UnixStream::pair().unwrap();
        let session = session_end(source.follow(RemotePeer::new(unused)), true);
        let launch = self.launch(generation);
        Self::send(source, "launch", launch);
        let (replies, _peer) = session.join().unwrap();
        assert_eq!(
            replies,
            [(
                "launch".to_owned(),
                Ok(update_client::ClientReply::Restarting)
            )]
        );
        assert!(source.app.restart.is_none() && source.app.sender.is_none());
    }
}

/// "work" runs on both machines throughout, so a wrong machine would be reached and not refused.
#[test]
fn an_update_after_a_commit_returns_to_the_machine_and_session_on_screen() {
    const TEST: &str = "window::tests::session_commit::an_update_after_a_commit_returns_to_the_machine_and_session_on_screen";
    if stub_ssh() {
        return;
    }
    for to in Move::ALL {
        let replacements = Replacements::default();
        let mut source = to.source(TEST, "work", &replacements);
        let settings = source.app.remote_settings();
        let update = Update::publish(&mut source);
        let next = Next::prepare(&mut source, to, TEST);
        let (_old, next) = moved(&mut source, next);

        let record = update.prepare(&mut source, "work");
        let state = recorded_state(&record);
        assert_eq!(state["target"]["name"], "work", "{to:?}");
        if to.to_ssh() {
            assert_eq!(state["remote"]["host"], "other", "{to:?}");
            let env: yinz_types::envs::EnvironmentVariables =
                serde_json::from_value(state["remote"]["env"].clone()).unwrap();
            assert_eq!(env, settings.env);
            let transport = state["remote"].get("transport");
            assert_eq!(
                transport.is_some_and(|transport| transport == "quic"),
                settings.transport == RemoteTransport::Quic
            );
        } else {
            assert!(state["remote"].is_null(), "{state}");
        }

        update.fail_exec(&mut source);
        let _reconnected = if to.to_ssh() {
            assert!(source.app.recovering());
            let forward = source.reconnect_lost(TEST, &next.forwards);
            assert_eq!(*next.forwards.names.lock().unwrap(), ["work", "work"]);
            assert!(next.local.0.try_recv().is_err(), "{to:?} attached locally");
            Some(forward)
        } else {
            let (mut peer, assets) = next.local.open(&mut source);
            assert!(assets.native_participant.is_some() && !assets.native_remote);
            assert!(assets.supports_session_requests);
            negotiate_local(&mut source, &mut peer);
            peer.send(destination_frame());
            source.pump("the reconnect", |app| app.pending_switch.is_none());
            source.follow(peer);
            None
        };
        assert!(replacements.names.lock().unwrap().is_empty(), "{to:?}");
        assert_eq!(source.app.session_label(), "work");
        let notice = source.app.switch_notice.clone().expect("a notice");
        let resume = "yinz update --resume-client 7 --client CURRENT --session work";
        let expected = if to.to_ssh() {
            format!("`ssh other '{resume}'`")
        } else {
            format!("`{resume}`")
        };
        assert!(notice.contains(&expected), "{to:?}: {notice}");
        assert!(!notice.contains("ssh host"), "{to:?}: {notice}");
        source.finish();
    }
}

/// The target of the update has ended. The window starts nothing in its place, although it could
/// restore a checkpoint, and does not turn to the session of that name on the other machine.
#[test]
fn a_failed_update_after_a_commit_creates_no_session() {
    const TEST: &str =
        "window::tests::session_commit::a_failed_update_after_a_commit_creates_no_session";
    if stub_ssh() {
        return;
    }
    for to in Move::ALL {
        let replacements = Replacements::default();
        let mut source = to.source(TEST, "work", &replacements);
        let update = Update::publish(&mut source);
        let next = Next::prepare(&mut source, to, TEST);
        let (_old, next) = moved(&mut source, next);
        update.prepare(&mut source, "work");
        let socket = source.app.paths.socket_dir().join("work");
        if !to.to_ssh() {
            let saved = source.app.paths.session_layout_cache_file(&"work".into());
            std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
            std::fs::write(&saved, "layout { pane; }\n").unwrap();
            std::fs::remove_file(&socket).unwrap();
        }
        update.fail_exec(&mut source);
        if to.to_ssh() {
            // Each attempt only attaches, and the window goes on trying.
            source.app.recovery_tick(Instant::now(), SystemTime::now());
            source.pump("the refused attempt", |app| app.pending_switch.is_none());
            assert!(source.app.recovering() && source.app.startup_error.is_none());
            assert_eq!(*next.forwards.names.lock().unwrap(), ["work", "work"]);
        } else {
            source.pump("the error window", |app| app.startup_error.is_some());
            let text = source.app.startup_error.as_deref().unwrap();
            for expected in [
                "could not reconnect to work.",
                "`yinz terminal -- work`",
                "`yinz update --resume-client 7 --client CURRENT --session work`",
                "could not connect to session \"work\"",
            ] {
                assert!(text.contains(expected), "{text:?} lacks {expected:?}");
            }
            assert!(!text.contains("host"), "{text}");
            assert!(!socket.exists(), "a server was started");
        }
        assert!(next.local.0.try_recv().is_err(), "{to:?} attached locally");
        assert!(replacements.names.lock().unwrap().is_empty(), "{to:?}");
        source.finish();
    }
}

#[test]
fn a_commit_abandons_a_restart_captured_for_the_session_it_leaves() {
    const TEST: &str = "window::tests::session_commit::a_commit_abandons_a_restart_captured_for_the_session_it_leaves";
    if stub_ssh() {
        return;
    }
    for to in [Move::LocalToSsh, Move::SshToLocal] {
        let mut source = to.source(TEST, "old", &Replacements::default());
        let update = Update::publish(&mut source);
        let record = update.prepare(&mut source, "old");
        assert!(source.app.restart.as_ref().unwrap().held());
        let next = Next::prepare(&mut source, to, TEST);
        let (_old, next) = moved(&mut source, next);
        // At once: a loss can come before the next tick.
        assert!(source.app.restart.is_none() && source.app.pending_switch.is_none());
        assert!(!source.app.recovering() && source.app.switch_notice.is_none());
        assert_eq!(source.app.connection_id, next.id);
        // A newer attempt of that update can still use it.
        assert!(record.exists());
        source.finish();
    }
}

/// The update of the session that the window left is still held when the commit starts, and the new
/// link is lost in the same turn of the event loop, before anything ticks.
#[test]
fn a_link_lost_right_after_a_commit_does_not_return_to_the_target_of_an_older_update() {
    const TEST: &str = "window::tests::session_commit::a_link_lost_right_after_a_commit_does_not_return_to_the_target_of_an_older_update";
    if stub_ssh() {
        return;
    }
    let cases = [Move::LocalToSsh, Move::SshToOther]
        .into_iter()
        .flat_map(|to| [(to, false), (to, true)]);
    for (to, failed_write) in cases {
        let replacements = Replacements::default();
        let mut source = to.source(TEST, "old", &replacements);
        let update = Update::publish(&mut source);
        let record = update.prepare(&mut source, "old");
        let next = Next::prepare(&mut source, to, TEST);
        assert!(source.app.restart.as_ref().unwrap().held());
        let (_old, next) = moved(&mut source, next);
        if failed_write {
            *source.app.lost.borrow_mut() = Some(anyhow!("stalled"));
            source.app.take_write_loss(Instant::now());
        } else {
            // Only wakes are delivered here, as while the event loop still has events.
            source.peer.raw.shutdown(std::net::Shutdown::Both).unwrap();
            source.pump("the loss", App::recovering);
        }
        assert!(source.app.recovering() && source.app.restart_recovery.is_none());
        assert_eq!(source.app.session_label(), "work", "{to:?}");
        let _second = source.reconnect_lost(TEST, &next.forwards);
        source.assert_live();
        assert_eq!(*next.forwards.names.lock().unwrap(), ["work", "work"]);
        assert_eq!(source.app.session_label(), "work");
        // Nothing says that an update of this session failed.
        assert!(source.app.switch_notice.is_none(), "{to:?}");
        assert!(replacements.names.lock().unwrap().is_empty(), "{to:?}");
        assert!(next.local.0.try_recv().is_err(), "{to:?} attached locally");
        assert!(record.exists());
        source.finish();
    }
}

fn bookmark_key(source: &mut Source, key: &str) {
    let mut press = keyboard::Press::new(
        Key::Character(key.into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT,
    );
    if key == "1" {
        press.unmodified = Some(press.logical.clone());
        press.logical = Key::Character("!".into());
    }
    source.app.key_pressed(&press, false).unwrap();
    source.app.key_pressed(&press, true).unwrap();
}

#[test]
fn bookmarks_keep_local_and_ssh_readers_live_for_shortcuts_and_the_palette() {
    const TEST: &str = "window::tests::session_commit::bookmarks_keep_local_and_ssh_readers_live_for_shortcuts_and_the_palette";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut source = Move::SshToLocal.source(TEST, "work", &replacements);
    source.app.settings.opacity = Some(0.8);
    source.app.settings.remote_background_images =
        Some([("host".into(), "/host.png".into())].into());
    let remote_id = source.app.connection_id;
    bookmark_key(&mut source, "b");
    let mut next = Next::prepare(&mut source, Move::SshToLocal, TEST);
    assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
    next.assert_confirmed(MEASURED);
    let mut remote = source.follow(next.peer);
    assert!(matches!(
        remote.recv(),
        ClientToServerMsg::HostTerminalParked
    ));
    assert!(source.forward().unwrap().alive());
    bookmark_key(&mut source, "b");
    remote.send(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection {
            name: Some("unwanted".into()),
            ..Default::default()
        },
    });
    remote.send(frame(10));
    source.pump("the hidden frame", |app| {
        app.parked
            .iter()
            .any(|p| p.frame.state.screen().cell(0, 0).character() == 'k')
    });
    assert!(matches!(
        remote.recv(),
        ClientToServerMsg::RenderFrameAck { seq: 10 }
    ));
    assert_eq!(first_cell(&source.app), 'D');
    source.assert_live();
    assert_eq!(source.app.background_image(), None);

    bookmark_key(&mut source, "2");
    assert_eq!(source.app.connection_id, remote_id);
    assert_eq!(source.app.background_image(), Some("/host.png"));
    // The number of the session that is left is the lower one, so the other comes from the right.
    let swipe = source
        .app
        .swipe
        .expect("a shortcut slides a connected session in");
    assert_eq!(swipe.entry, swipe::EnterFrom::Right);
    assert_eq!(swipe.duration, Duration::from_millis(200));
    assert_eq!(first_cell(&source.app), 'k');
    assert!(matches!(
        remote.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    ));
    assert!(matches!(
        remote.recv(),
        ClientToServerMsg::TerminalPixelDimensions { .. }
    ));
    assert!(matches!(
        remote.recv(),
        ClientToServerMsg::TerminalResize { .. }
    ));
    let mut local = source.follow(remote);
    assert!(matches!(
        local.recv(),
        ClientToServerMsg::HostTerminalParked
    ));
    source.key(Key::Character("n".into()));
    source.assert_received(yinz_types::data::BareKey::Char('n'));

    for id in ["cancel", "return"] {
        assert_eq!(
            prepare(&mut source, id, target(Destination::Local, "work")),
            Ok(ClientReply::Ready)
        );
        assert_eq!(status(&mut source, id), Ok(ClientReply::Ready));
        if id == "cancel" {
            cancel(&mut source, id);
        }
    }
    assert_eq!(commit(&mut source, "return"), Ok(ClientReply::Complete));
    assert_eq!(source.app.connection_id, next.id);
    assert_eq!(source.app.background_image(), None);
    assert!(source.app.swipe.is_none(), "the palette does not swipe");
    source.app.settings.bookmark_swipe = Some(false);
    bookmark_key(&mut source, "2");
    assert_eq!(source.app.connection_id, remote_id);
    assert!(
        source.app.swipe.is_none(),
        "the setting turns the swipe off"
    );
    assert!(matches!(
        local.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    ));
    assert!(next.local.0.try_recv().is_err());
    assert!(replacements.names.lock().unwrap().is_empty());
    source.finish();
}

#[test]
fn bookmark_slots_persist_reuse_holes_and_preserve_bad_data() {
    let mut source = Source::local();
    let dir = source.app.paths.data_dir().to_owned();
    assert_eq!(bookmarks::load(&dir).unwrap()[0].slot, 1);
    bookmark_key(&mut source, "3");
    let hint = source.app.switch_notice.as_deref().unwrap();
    assert!(hint.contains("already bookmark 1") && !hint.contains("Ctrl+Shift+B"));
    let Ok(ClientReply::Inventory(list)) =
        ask(&mut source, ClientRequest::Inventory("list".into()))
    else {
        panic!("expected the bookmarks in inventory");
    };
    assert_eq!(list.bookmarks.len(), 1);
    assert_eq!(list.bookmarks[0].destination, Destination::Local);
    assert_eq!(bookmarks::load(&dir).unwrap()[0].name, "source");
    bookmark_key(&mut source, "b");
    assert!(source
        .app
        .switch_notice
        .as_deref()
        .unwrap()
        .contains("reserved"));
    bookmark_key(&mut source, "b");
    assert_eq!(bookmarks::load(&dir).unwrap()[0].slot, 1);
    let file = dir.join("session-bookmarks.json");
    let mut expected = bookmarks::load(&dir).unwrap();
    for slot in 2..=9 {
        let name = format!("local-{slot}");
        source.app.args.session_name = Some(name.clone());
        bookmark_key(&mut source, "b");
        expected.push(yinz_types::session_destination::Bookmark {
            destination: Destination::Local,
            name,
            slot,
        });
        assert_eq!(bookmarks::load(&dir).unwrap(), expected);
    }
    let full = std::fs::read(&file).unwrap();
    source.app.args.session_name = Some("tenth".into());
    bookmark_key(&mut source, "b");
    assert!(source
        .app
        .switch_notice
        .as_deref()
        .unwrap()
        .contains("All eight"));
    assert_eq!(std::fs::read(&file).unwrap(), full);
    let clear = keyboard::Press::new(
        Key::Character("5".into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::ALT,
    );
    source.app.key_pressed(&clear, false).unwrap();
    let mut replacement = expected.remove(4);
    assert_eq!(bookmarks::load(&dir).unwrap(), expected);
    replacement.name = "tenth".into();
    expected.push(replacement);
    bookmark_key(&mut source, "b");
    let mut second = Source::local();
    second.app.paths = source.app.paths.clone();
    assert_eq!(second.app.load_bookmarks().unwrap(), expected);
    second.finish();
    std::fs::write(&file, "broken").unwrap();
    bookmark_key(&mut source, "b");
    assert_eq!(std::fs::read_to_string(file).unwrap(), "broken");
    assert!(source
        .app
        .switch_notice
        .as_ref()
        .unwrap()
        .contains("decode"));
    source.assert_live();
    source.finish();
}

fn with_editable_bookmark() -> Source {
    let mut source = Source::unbookmarked_local();
    bookmark_key(&mut source, "b");
    source
}

fn parked_editable() -> (Source, RemotePeer) {
    let mut source = with_editable_bookmark();
    let old = move_to_next(&mut source);
    (source, old)
}

fn parked_local() -> (Source, RemotePeer) {
    let mut source = Source::local();
    bookmark_key(&mut source, "b");
    let old = move_to_next(&mut source);
    (source, old)
}

fn move_to_next(source: &mut Source) -> RemotePeer {
    let next = LocalSession::start(source, "next");
    move_to_session(source, &next)
}

fn move_to_session(source: &mut Source, next: &LocalSession) -> RemotePeer {
    let mut peer = local_ready(source, next, "next");
    assert_eq!(commit(source, "next"), Ok(ClientReply::Complete));
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    ));
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::RenderFrameAck { seq: 9 }
    ));
    let mut old = source.follow(peer);
    assert_eq!(old.recv(), ClientToServerMsg::HostTerminalParked);
    old
}

/// A swipe draws the session that is left once more, before the window adopts the next one.
#[test]
#[cfg(target_os = "linux")]
fn a_switch_and_its_swipe_show_an_app_only_with_its_own_session() {
    use super::updates::pane_apps::{frame, pane, Listener, Request, OTHER, PANE};
    use yinz_types::{render_negotiation as caps, structured_render::PANE_FOCUSED};
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::PANE_ASSOCIATIONS | caps::PANE_HEADERS;
    let agreement = offer.select(None).unwrap();
    let mut source = Source::local();
    source.app.state.negotiate(agreement, None);
    let listener = Listener::new(&source.app);
    source
        .peer
        .send(frame((18, 2), 10, &[(Some(PANE), pane(PANE_FOCUSED))], &[]));
    source.pump("the app's pane", |app| !app.visible_app_panes().is_empty());
    assert!(matches!(
        source.peer.recv(),
        ClientToServerMsg::RenderFrameAck { seq: 10 }
    ));
    source.app.follow_pane_apps();
    let (app, asked) = listener.asked();
    let Request::Show(view) = asked else {
        panic!("the window asked for {asked:?}");
    };
    app.draw((view.width, view.height), 0xff10_78dc);
    source.pump("the app's picture", |app| !app.app_pictures().is_empty());
    let sizes = |app: &App| -> Vec<_> {
        let pictures = app.app_pictures();
        pictures
            .iter()
            .map(|picture| (picture.source, picture.size))
            .collect()
    };
    let shown = sizes(&source.app);
    source
        .app
        .frame_presented(Instant::now(), false, None)
        .unwrap();

    // The next session has a pane in the same place.
    bookmark_key(&mut source, "b");
    assert_eq!(sizes(&source.app), shown, "the side that is left");
    let next = LocalSession::start(&source, "next");
    let mut peer = local_ready(&mut source, &next, "next");
    assert_eq!(commit(&mut source, "next"), Ok(ClientReply::Complete));
    assert!(source.app.app_pictures().is_empty(), "the side that comes");
    source.app.follow_pane_apps();
    peer.send(frame(
        (18, 2),
        10,
        &[(Some(OTHER), pane(PANE_FOCUSED))],
        &[],
    ));
    source.pump("the next session's pane", |app| {
        !app.visible_app_panes().is_empty()
    });
    assert!(source.app.app_pictures().is_empty());
    source.app.follow_pane_apps();
    let old = source.follow(peer);

    // Back by its number, which slides. The app did not draw again.
    bookmark_key(&mut source, "b");
    bookmark_key(&mut source, "1");
    assert!(source.app.swipe.is_some());
    assert_eq!(sizes(&source.app), shown);
    drop(old);
}

/// The window has a client in each session, with a mode of its own. A session that stays connected as
/// a bookmark says so too while it is hidden.
#[test]
fn a_switch_brings_the_mode_of_the_session_that_it_shows() {
    use yinz_types::{render_negotiation as caps, structured_render::FrameBuilder};
    let report = |seq, locked| {
        let mut frame = FrameBuilder::new(18, 2, seq);
        frame.set_full_repaint(true);
        frame.push_locked(locked);
        ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        }
    };
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::LOCKED_MODE;
    let agreement = offer.select(None).unwrap();
    let mut source = Source::local();
    source.app.state.negotiate(agreement, None);
    source.peer.send(report(10, true));
    source.pump("Locked mode", |app| app.state.locked());
    let ack = source.peer.recv();
    assert_eq!(ack, ClientToServerMsg::RenderFrameAck { seq: 10 });
    bookmark_key(&mut source, "b");

    let mut first = move_to_next(&mut source);
    assert!(!source.app.state.locked(), "the next session said nothing");
    source.peer.send(report(10, true));
    source.pump("Locked mode", |app| app.state.locked());
    source.peer.send(report(11, false));
    source.pump("Normal mode", |app| !app.state.locked());
    bookmark_key(&mut source, "b");

    bookmark_key(&mut source, "1");
    assert!(source.app.state.locked(), "back in the first session");
    while !matches!(
        first.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    ) {}
    first.send(report(11, false));
    let mut next = source.follow(first);
    source.pump("Normal mode", |app| !app.state.locked());
    // Another client changes the mode of all clients in the session that is hidden now.
    next.send(report(12, true));
    source.pump("the hidden session's report", |app| {
        app.parked.iter().any(|parked| parked.frame.state.locked())
    });
    assert!(!source.app.state.locked());
    bookmark_key(&mut source, "2");
    assert!(source.app.state.locked(), "in the next session again");
    drop(next);
}

fn poll_picker(source: &mut Source) -> yinz_types::session_destination::Inventory {
    let Ok(ClientReply::Inventory(list)) = ask(source, ClientRequest::Inventory("picker".into()))
    else {
        panic!("expected session inventory");
    };
    list
}

#[test]
fn palette_removal_releases_a_parked_session_and_protects_a_reused_slot() {
    let (mut source, mut old) = parked_editable();
    let list = ClientRequest::Switch(SwitchRequest::ListBookmarks);
    let Ok(ClientReply::Inventory(inventory)) = ask(&mut source, list.clone()) else {
        panic!("expected bookmark inventory");
    };
    let remove = ClientRequest::Switch(SwitchRequest::RemoveBookmark(
        inventory.bookmarks[1].clone(),
    ));
    assert_eq!(ask(&mut source, remove.clone()), Ok(ClientReply::Complete));
    assert!(source.app.parked.is_empty());
    assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
    bookmark_key(&mut source, "b");
    assert!(ask(&mut source, remove).unwrap_err().contains("changed"));
    let Ok(ClientReply::Inventory(current)) = ask(&mut source, list) else {
        panic!("expected bookmark inventory");
    };
    assert_eq!(current.bookmarks[1].slot, inventory.bookmarks[1].slot);
    assert_eq!(current.bookmarks[1].name, "next");
    source.assert_live();
    source.finish();
}

#[test]
fn a_shared_bookmark_edit_refreshes_the_open_picker_and_releases_the_old_client() {
    let (mut source, mut old) = parked_editable();
    let mut writer = Source::local();
    writer.app.paths = source.app.paths.clone();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    source.app.requests.hooks.local = Some(Arc::new(move |_| {
        wait.lock()
            .unwrap()
            .recv_timeout(default_timeout())
            .unwrap();
        Ok(vec![])
    }));
    assert_eq!(poll_picker(&mut source).bookmarks[1].name, "source");
    bookmark_key(&mut writer, "b");
    assert!(poll_picker(&mut source).bookmarks.len() == 1);
    assert!(source.app.parked.is_empty());
    assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
    writer.app.args.session_name = Some("next".into());
    bookmark_key(&mut writer, "b");
    let slots = poll_picker(&mut source).bookmarks;
    assert_eq!(slots[1].slot, 2);
    assert_eq!(slots[1].name, "next");
    release.send(()).unwrap();
    while source.wakes.recv_timeout(default_timeout()).unwrap() != INVENTORY_WAKE {}
    assert_eq!(poll_picker(&mut source).bookmarks, slots);
    source.assert_live();
    writer.finish();
    source.finish();
}

#[test]
fn cancelling_a_return_does_not_keep_a_bookmark_cleared_by_another_window() {
    let (mut source, mut old) = parked_editable();
    let mut writer = Source::local();
    writer.app.paths = source.app.paths.clone();
    prepare_return(&mut source);
    bookmark_key(&mut writer, "b");
    cancel(&mut source, "back");
    assert!(source.app.parked.is_empty());
    assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
    source.assert_unswitched();
    writer.finish();
    source.finish();
}

#[test]
fn a_parked_picker_releases_its_bookmark_cleared_by_another_window() {
    use yinz_types::session_destination::Request;
    let mut source = with_editable_bookmark();
    let mut writer = Source::local();
    writer.app.paths = source.app.paths.clone();
    assert_eq!(poll_picker(&mut source).bookmarks[1].name, "source");
    let id = source.app.connection_id;
    let mut old = move_to_next(&mut source);
    let mut poll = |source: &mut Source| {
        old.send(ServerToClientMsg::SessionRequest(Request {
            token: "poll".into(),
            request: ClientRequest::Inventory("picker".into()),
        }));
        while source.wakes.recv_timeout(default_timeout()).unwrap() != id {}
        deliver_wake(&mut source.app, id);
        let ClientToServerMsg::SessionReply(reply) = old.recv() else {
            panic!("missing poll reply")
        };
        assert_eq!(reply.token, "poll");
        assert!(
            matches!(reply.result, Ok(ClientReply::Inventory(list)) if list.bookmarks.iter().all(|b| b.slot == 1))
        );
    };

    let file = source.app.paths.data_dir().join("session-bookmarks.json");
    let saved = std::fs::read(&file).unwrap();
    std::fs::write(&file, "broken").unwrap();
    poll(&mut source);
    assert_eq!(source.app.parked.len(), 1);

    std::fs::write(&file, saved).unwrap();
    bookmark_key(&mut writer, "b");
    poll(&mut source);
    assert!(source.app.parked.is_empty());
    assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
    assert_eq!(source.app.session_label(), "next");
    source.assert_unswitched();
    writer.finish();
    source.finish();
}

#[test]
fn a_parked_picker_can_refresh_without_running_discovery_or_switching() {
    use yinz_types::session_destination::Request;
    let mut source = Source::local();
    bookmark_key(&mut source, "b");
    let mut slots = poll_picker(&mut source).bookmarks;
    let mut old = move_to_next(&mut source);
    for prepared in [false, true] {
        if prepared {
            bookmark_key(&mut source, "b");
            slots = bookmarks::load(source.app.paths.data_dir()).unwrap();
            assert_eq!(slots.len(), 2);
            prepare_return(&mut source);
        }
        old.send(ServerToClientMsg::SessionRequest(Request {
            token: "poll".into(),
            request: ClientRequest::Inventory("picker".into()),
        }));
        old.send(ServerToClientMsg::SessionRequest(Request {
            token: "switch".into(),
            request: ClientRequest::Switch(SwitchRequest::Commit("back".into())),
        }));
        old.send(ServerToClientMsg::SetMouseMode { enabled: prepared });
        source.pump("the hidden replies before the mouse setting", |app| {
            let pending = app
                .pending_switch
                .as_ref()
                .unwrap_or_else(|| &app.parked[0].pending);
            pending.mouse_mode == prepared
        });
        let ClientToServerMsg::SessionReply(reply) = old.recv() else {
            panic!("missing poll reply")
        };
        assert_eq!(reply.token, "poll");
        let Ok(ClientReply::Inventory(list)) = reply.result else {
            panic!("hidden refresh failed")
        };
        assert_eq!(list.bookmarks, slots);
        let ClientToServerMsg::SessionReply(reply) = old.recv() else {
            panic!("missing refusal")
        };
        assert_eq!(reply.token, "switch");
        assert!(reply.result.is_err());
        assert_eq!(source.app.session_label(), "next");
    }
    assert_eq!(commit(&mut source, "back"), Ok(ClientReply::Complete));
    assert_eq!(source.app.session_label(), "source");
    source.finish();
}

#[test]
fn a_fresh_bookmark_rejects_an_exit_queued_after_the_first_frame() {
    let (mut source, _old) = parked_local();
    source.app.parked.clear();
    let reopened = LocalSession::start(&source, "source");
    bookmark_key(&mut source, "1");
    let (mut peer, _) = reopened.open(&mut source);
    negotiate_local(&mut source, &mut peer);
    peer.send(destination_frame());
    peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    Next::wait_ended(&source);
    source.pump("the shortcut to fail", |app| app.pending_switch.is_none());
    drain_wakes(&mut source);
    assert_eq!(peer.recv(), ClientToServerMsg::ClientExited);
    let notice = source.app.switch_notice.as_deref().unwrap();
    assert!(
        notice.ends_with(&format!("{CLOSED_BEFORE_USE} · Esc dismisses")),
        "{notice}"
    );
    assert_eq!(source.app.session_label(), "next");
    assert!(!source.app.exit_requested);
    source.assert_unswitched();
    source.finish();
}

#[cfg(target_os = "linux")]
#[test]
fn quic_contact_shows_bookmark_refusals_and_failed_retries() {
    const TEST: &str =
        "window::tests::session_commit::quic_contact_shows_bookmark_refusals_and_failed_retries";
    if stub_ssh() {
        return;
    }
    let mut source = Source::remote(TEST, Mode::Tunnel, &Replacements::default());
    bookmark_key(&mut source, "b");
    let mut local = Source::local();
    local.app.paths = source.app.paths.clone();
    bookmark_key(&mut local, "b");
    local.finish();
    let session = LocalSession::start(&source, "source");
    source.report("contact-lost");
    let assert_warning = |source: &mut Source, result: &str| {
        let scene = source.overlay();
        let warning = source.app.drawn_contact.as_ref().unwrap().text(100, 12);
        assert!(warning.contains("Typing will be sent when the link returns."));
        let expected = notice_scene(
            Notice::Text(&format!("{warning}\n{result}")),
            &mut source.app.cache,
            (768, 384),
            (0, 0),
            Margins::default(),
        );
        assert!(scene == Some(expected), "missing bookmark result: {result}");
    };

    let (read, release) = super::deferred_paste::gated(Some("draft"));
    source.app.start_paste(read);
    bookmark_key(&mut source, "1");
    assert!(source.app.pending_switch.is_none());
    assert_warning(
        &mut source,
        "Could not switch to source. Try switching again after the paste finishes or you finish composing text.",
    );
    source.escape();
    release.send(()).unwrap();
    source.pump("the deferred paste", |app| !app.paste_worker.pending());
    assert_eq!(source.peer.recv(), ClientToServerMsg::Paste("draft".into()));
    source.assert_received(yinz_types::data::BareKey::Esc);
    assert!(source.app.pending_switch.is_none());

    bookmark_key(&mut source, "1");
    let (mut peer, _) = session.open(&mut source);
    negotiate_local(&mut source, &mut peer);
    peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    source.pump("the failed retry", |app| app.pending_switch.is_none());
    assert_warning(
        &mut source,
        &format!("Could not switch to source. {CLOSED_BEFORE_USE}"),
    );
    source.assert_unswitched();
    source.finish();
}

#[cfg(target_os = "linux")]
#[test]
fn a_bookmark_cannot_overtake_a_deferred_paste_and_held_input() {
    for opening in [false, true] {
        let (mut source, _old) = parked_local();
        let mut fresh = opening.then(|| {
            source.app.parked.clear();
            let reopened = LocalSession::start(&source, "source");
            bookmark_key(&mut source, "1");
            let (mut peer, _) = reopened.open(&mut source);
            negotiate_local(&mut source, &mut peer);
            peer
        });
        let (release, wait) = mpsc::channel();
        source.app.start_paste(Box::new(move || {
            wait.recv_timeout(default_timeout()).unwrap();
            Some("draft".into())
        }));
        source.app.type_text(" suffix".into()).unwrap();
        source.key(Key::Named(NamedKey::Enter));
        if let Some(peer) = &mut fresh {
            peer.send(destination_frame());
            source.pump("the shortcut to stop", |app| app.pending_switch.is_none());
        } else {
            bookmark_key(&mut source, "1");
        }
        assert_eq!(source.app.session_label(), "next");
        assert!(source
            .app
            .switch_notice
            .as_deref()
            .unwrap()
            .contains("after the paste"));
        release.send(()).unwrap();
        source.pump("the deferred paste", |app| !app.paste_worker.pending());
        assert_eq!(source.peer.recv(), ClientToServerMsg::Paste("draft".into()));
        assert_eq!(
            source.peer.recv(),
            ClientToServerMsg::Text(" suffix".into())
        );
        source.assert_received(yinz_types::data::BareKey::Enter);
        if !opening {
            bookmark_key(&mut source, "1");
            assert_eq!(source.app.session_label(), "source");
        }
        source.finish();
    }
}

#[test]
fn a_closed_background_bookmark_reopens_without_disrupting_the_visible_session() {
    let (mut source, mut old) = parked_local();
    let original = source.app.parked[0].pending.id;
    old.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    source.pump("the closed reader to be released", |app| {
        app.parked.is_empty()
    });
    source.assert_live();

    let reopened = LocalSession::start(&source, "source");
    let mut shifted = keyboard::Press::new(
        Key::Character("1".into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT,
    );
    shifted.unmodified = Some(Key::Character("&".into()));
    source.app.key_pressed(&shifted, false).unwrap();
    let (mut new, _) = reopened.open(&mut source);
    negotiate_local(&mut source, &mut new);
    source.assert_live();
    new.send(destination_frame());
    source.pump("the shortcut to switch after repaint", |app| {
        app.session_label() == "source"
    });
    assert_ne!(source.app.connection_id, original);
    assert!(matches!(
        new.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    ));
    assert!(matches!(
        new.recv(),
        ClientToServerMsg::RenderFrameAck { seq: 9 }
    ));
    source.follow(new);
    shifted.modifiers |= ModifiersState::ALT;
    source.app.key_pressed(&shifted, false).unwrap();
    assert_eq!(
        bookmarks::load(source.app.paths.data_dir()).unwrap()[0].slot,
        1
    );
    assert!(source
        .app
        .switch_notice
        .as_deref()
        .unwrap()
        .contains("reserved"));
    source.assert_live();
    source.finish();
}

fn prepare_return(source: &mut Source) {
    assert_eq!(
        prepare(source, "back", target(Destination::Local, "source")),
        Ok(ClientReply::Ready)
    );
}

fn present_fallback(source: &mut Source) {
    assert!(!source.app.pane_ready());
    let notice = source.overlay();
    source
        .app
        .frame_presented(Instant::now(), false, notice.as_ref())
        .unwrap();
    assert!(source.app.pane_ready());
    assert!(matches!(
        source.peer.recv(),
        ClientToServerMsg::ModifiersHeld { .. }
    ));
}

#[test]
fn disconnect_keeps_a_copy_read_during_the_last_frame_in_the_background() {
    let (tx, messages) = reader_queue();
    tx.send(Ok(frame(10))).unwrap();
    let (waiting, blocked) = mpsc::channel();
    let messages = std::thread::scope(|scope| {
        let promote = || {
            messages
                .check(Duration::ZERO, true, true, || Ok(()))
                .unwrap()
        };
        assert!(!promote());
        let frame = messages.try_recv().unwrap().unwrap();
        scope.spawn(|| {
            let copy = ServerToClientMsg::ClipboardUpdate {
                content: "\x1b]52;c;aGlkZGVu\x07".into(),
            };
            tx.send_observed(Ok(copy), || waiting.send(()).unwrap())
                .unwrap();
        });
        // The frame has left the queue, but the reader has already decoded the copy.
        blocked.recv_timeout(default_timeout()).unwrap();
        assert!(matches!(frame, ServerToClientMsg::RenderFrame { .. }));
        assert!(!promote());
        assert!(matches!(
            messages.try_recv(),
            Ok(Ok(ServerToClientMsg::ClipboardUpdate { .. }))
        ));
        assert!(promote());
        messages
    });
    assert_eq!(messages.queued(), 0);
    tx.send(Ok(frame(11))).unwrap();
}

#[test]
fn disconnect_keeps_a_full_live_reader_past_the_picker_deadline() {
    let (mut source, mut old) = parked_local();
    prepare_return(&mut source);
    let live = source.app.pending_switch.as_ref().unwrap().id;
    old.send(frame(10));
    old.send(ServerToClientMsg::SetMouseMode { enabled: false });
    wait_held(&source, "the full live queue", |messages| {
        messages.queued() == READER_QUEUE_CAPACITY
    });
    // The full-queue probe alone consumes the entire picker budget.
    source.app.requests.hooks.commit_check =
        Some(crate::window::session_requests::COMMIT_REPLY_LIMIT);
    source
        .app
        .fail_with(Lost.into(), || panic!("the window exited"));
    assert_eq!(source.app.connection_id, live);
    assert_eq!(old.recv(), ClientToServerMsg::RenderFrameAck { seq: 10 });
    assert_eq!(
        old.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    assert!(!source.app.mouse_mode);
    source.follow(old);
    present_fallback(&mut source);
    source.peer.send(frame(11));
    source.pump("the next foreground frame", |app| first_cell(app) == 'l');
    assert_eq!(
        source.peer.recv(),
        ClientToServerMsg::RenderFrameAck { seq: 11 }
    );
    source.finish();
}

#[test]
fn disconnect_discards_unseen_input_and_the_previous_composition() {
    use winit::{event::Ime, keyboard::KeyCode};
    use yinz_types::data::BareKey;
    let enter = |source: &mut Source, repeat| {
        dispatch(
            source,
            KeyCode::Enter,
            Key::Named(NamedKey::Enter),
            repeat,
            ModifiersState::empty(),
        );
    };
    for empty in [false, true] {
        let (mut source, mut old) = parked_local();
        ime(&mut source, Ime::Preedit("old".into(), None));
        if empty {
            ime(&mut source, Ime::Preedit(String::new(), None));
        }
        source
            .app
            .fail_with(Lost.into(), || panic!("the window exited"));
        assert_eq!(
            old.recv(),
            ClientToServerMsg::HostTerminalFocusChanged { focused: true }
        );
        source.follow(old);
        enter(&mut source, false);
        source.app.set_clipboard("wrong host".into());
        source.app.paste().unwrap();
        present_fallback(&mut source);
        enter(&mut source, true);
        if !empty {
            ime(&mut source, Ime::Preedit(String::new(), None));
        }
        ime(&mut source, Ime::Commit("old".into()));
        ime(&mut source, Ime::Preedit("new".into(), None));
        ime(&mut source, Ime::Commit("new".into()));
        assert_eq!(source.peer.recv(), ClientToServerMsg::Text("new".into()));
        enter(&mut source, false);
        source.assert_received(BareKey::Enter);
        source.finish();
    }
}

#[test]
fn disconnect_names_a_prepared_return_that_ended_before_its_wake() {
    let (mut source, mut old) = parked_local();
    prepare_return(&mut source);
    old.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    Next::wait_ended(&source);
    let mut exited = false;
    source.app.fail_with(Lost.into(), || exited = true);
    assert!(exited);
    let error = source.app.error.as_ref().unwrap();
    assert!(
        format!("{error:#}").contains("switch to source was dropped"),
        "{error:#}"
    );
    source.finish();
}

#[test]
fn disconnect_reports_a_failed_live_return_after_recovery() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    let (mut source, mut old, _forward, replacements) = two_tunnels(test);
    while !matches!(source.peer.recv(), ClientToServerMsg::TerminalResize { .. }) {}
    assert_eq!(
        prepare(
            &mut source,
            "back",
            target(Destination::Remote("host".into()), "old")
        ),
        Ok(ClientReply::Ready)
    );
    old.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    Next::wait_ended(&source);
    let _replacement = source.reconnect(test, &replacements);
    let notice = source.app.switch_notice.as_deref().unwrap();
    assert!(
        notice.contains("host / old") && notice.contains("was lost"),
        "{notice}"
    );
    source.escape();
    source.assert_unswitched();
    source.finish();
}

#[test]
fn disconnect_preserves_local_input_and_the_queued_ssh_protocol_error() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    for suspend in [true, false] {
        let mut source = Move::LocalToSsh.source(test, "source", &Replacements::default());
        let live = source.app.connection_id;
        bookmark_key(&mut source, "b");
        let mut remote = Next::prepare(&mut source, Move::LocalToSsh, test);
        assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
        remote.assert_confirmed(MEASURED);
        let mut local = source.follow(remote.peer);
        assert_eq!(local.recv(), ClientToServerMsg::HostTerminalParked);
        lose_with_queued_malformed(&mut source.app, &mut source.peer, &source.wakes, suspend);
        deliver_wake(&mut source.app, remote.id);
        assert_eq!(source.app.connection_id, live);
        assert!(!source.app.exit_requested && !source.app.recovering());
        assert_eq!(
            local.recv(),
            ClientToServerMsg::HostTerminalFocusChanged { focused: true }
        );
        expect_geometry(&mut local, MEASURED);
        source.follow(local);
        present_fallback(&mut source);
        let notice = source.app.switch_notice.as_deref().unwrap();
        for detail in [
            "other / renamed",
            "Malformed native attachment message",
            "terminal --remote other -- renamed",
        ] {
            assert!(notice.contains(detail), "{notice}");
        }
        source.escape();
        assert!(source.overlay().is_none());
        source.assert_unswitched();
        source.finish();
        assert!(remote.forward.unwrap().reaped());
    }
}

#[test]
fn disconnect_reports_server_errors_on_the_surviving_session() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let (mut source, mut old, _forward, _) = two_tunnels(thread.name().unwrap());
    let live = source.app.parked[0].pending.id;
    source.peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error("worker stopped".into()),
    });
    source.pump("the server error", |app| {
        app.connection_id == live || app.exit_requested
    });
    assert_eq!(source.app.connection_id, live);
    assert_eq!(
        old.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    expect_geometry(&mut old, MEASURED);
    source.follow(old);
    present_fallback(&mut source);
    let notice = source.app.switch_notice.as_deref().unwrap();
    for detail in [
        "host / work",
        "worker stopped",
        "terminal --remote host -- work",
        "Esc dismisses",
    ] {
        assert!(notice.contains(detail), "{notice}");
    }
    source.escape();
    assert!(source.overlay().is_none());
    source.assert_unswitched();
    source.finish();
}

#[test]
fn disconnect_reports_a_server_error_received_after_a_failed_write() {
    let (mut source, mut old) = parked_local();
    source.peer.raw.shutdown(std::net::Shutdown::Read).unwrap();
    let error = source.app.type_text("lost".into()).unwrap_err();
    assert!(error.is::<session::SendFailed>());
    source.peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error("worker stopped".into()),
    });
    source.app.fail_with(error, || panic!("the window exited"));
    assert_eq!(
        old.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    source.follow(old);
    present_fallback(&mut source);
    let notice = source.app.switch_notice.as_deref().unwrap();
    assert!(
        notice.contains("next") && notice.contains("worker stopped"),
        "{notice}"
    );
    source.escape();
    source.assert_unswitched();
    source.finish();
}

#[test]
fn disconnect_resumes_the_live_reader_even_during_a_pending_return() {
    for end in ["exit", "eof", "failed write"] {
        let (mut source, mut old) = parked_local();
        let live = source.app.parked[0].pending.id;
        let departed = source.app.connection_id;
        bookmark_key(&mut source, "b");
        if end == "eof" {
            prepare_return(&mut source);
            source.peer.raw.shutdown(std::net::Shutdown::Both).unwrap();
        } else {
            if end == "failed write" {
                source.peer.raw.shutdown(std::net::Shutdown::Read).unwrap();
                source.peer.send(frame(10));
            }
            source.peer.send(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            });
        }
        source.pump("the active session to end", |app| {
            app.exit_requested || app.connection_id != departed
        });
        deliver_wake(&mut source.app, departed);
        assert_eq!(source.app.connection_id, live, "{end}");
        assert!(!source.app.exit_requested && source.app.parked.is_empty());
        assert_eq!(source.app.session_label(), "source");
        assert_eq!(
            old.recv(),
            ClientToServerMsg::HostTerminalFocusChanged { focused: true }
        );
        source.follow(old);
        present_fallback(&mut source);
        source.assert_unswitched();
        source.finish();
    }
}

#[test]
fn disconnect_skips_a_queued_background_exit_and_releases_a_fresh_preparation() {
    let (mut source, mut old) = parked_local();
    let live = source.app.parked[0].pending.id;
    bookmark_key(&mut source, "b");
    let third = LocalSession::start(&source, "third");
    let mut stale = take_peer(&mut source);
    plain(&mut source, "third");
    finish_opening(&mut source, &third);
    let fresh = LocalSession::start(&source, "fresh");
    assert_eq!(
        prepare(&mut source, "pending", target(Destination::Local, "fresh")),
        Ok(ClientReply::Pending)
    );
    let (mut staged, _) = fresh.open(&mut source);
    negotiate_local(&mut source, &mut staged);
    draw(&mut source, &mut staged);
    let stale_id = source.app.parked[1].pending.id;
    stale.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    // Deliver the foreground loss before the wake for the queued exit.
    while source.wakes.recv_timeout(default_timeout()).unwrap() != stale_id {}
    source.peer.raw.shutdown(std::net::Shutdown::Both).unwrap();
    source.pump("the foreground loss", |app| {
        app.exit_requested || app.connection_id == live
    });
    assert!(!source.app.exit_requested && source.app.parked.is_empty());
    assert_eq!(staged.recv(), ClientToServerMsg::ClientExited);
    assert_eq!(
        old.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    source.follow(old);
    present_fallback(&mut source);
    source.assert_unswitched();
    source.finish();
}

#[test]
fn background_eof_preserves_the_foreground_and_explicit_close_still_exits() {
    for close in [false, true] {
        let (mut source, old) = parked_local();
        let current = source.app.connection_id;
        if close {
            let mut exited = false;
            source
                .app
                .dispatch_window_event(WindowEvent::CloseRequested, || exited = true);
            assert!(exited);
        } else {
            old.raw.shutdown(std::net::Shutdown::Both).unwrap();
            source.pump("background EOF", |app| app.parked.is_empty());
            assert!(!source.app.exit_requested);
            source.assert_live();
        }
        assert_eq!(source.app.connection_id, current);
        source.finish();
    }
}

// Deliver the commit before any queued reader wakes, as can happen across two sockets.
fn commit_before_wakes(source: &mut Source) -> Answer {
    wait_held(source, "the hidden queue to fill", |messages| {
        messages.queued() == READER_QUEUE_CAPACITY
    });
    source
        .app
        .handle_session_request(yinz_types::session_destination::Request {
            token: "answer".into(),
            request: ClientRequest::Switch(SwitchRequest::Commit("back".into())),
        })
        .unwrap();
    let ClientToServerMsg::SessionReply(reply) = source.peer.recv() else {
        panic!("missing commit answer")
    };
    reply.result
}

#[test]
fn a_live_bookmark_commit_checks_for_exit_behind_a_full_queue() {
    let (mut source, mut old) = parked_local();
    prepare_return(&mut source);
    source.app.requests.hooks.commit_check = Some(default_timeout());
    old.send(frame(10));
    old.send(frame(11));
    old.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    let reason = commit_before_wakes(&mut source).unwrap_err();
    assert!(reason.ends_with(CLOSED_BEFORE_USE), "{reason}");
    assert_eq!(status(&mut source, "back"), Err(reason));
    assert_eq!(source.app.session_label(), "next");
    source.assert_unswitched();
    source.finish();
}

#[test]
fn a_live_bookmark_stays_in_the_background_until_commit() {
    let (mut source, mut old) = parked_local();
    prepare_return(&mut source);
    source.app.set_clipboard("visible".into());
    old.send(frame(10));
    old.send(ServerToClientMsg::SetMouseMode { enabled: false });
    source.pump("the hidden mouse setting", |app| {
        !app.pending_switch.as_ref().unwrap().mouse_mode
    });
    assert_eq!(old.recv(), ClientToServerMsg::RenderFrameAck { seq: 10 });
    assert_eq!(first_cell(&source.app), 'D');
    old.send(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection {
            name: Some("unwanted".into()),
            ..Default::default()
        },
    });
    old.send(ServerToClientMsg::ClipboardUpdate {
        content: "\x1b]52;c;aGlkZGVu\x07".into(),
    });
    assert_eq!(commit_before_wakes(&mut source), Ok(ClientReply::Complete));
    drain_wakes(&mut source);
    assert_eq!(source.app.session_label(), "source");
    assert!(source.app.pending_switch.is_none() && source.app.switch_notice.is_none());
    assert_eq!(source.app.get_clipboard().as_deref(), Some("visible"));
    assert!(!source.app.mouse_mode);
    assert_eq!(first_cell(&source.app), 'k');
    source.finish();
}

/// The session shows no toast for a window that hides it, so its notification must not be lost.
#[test]
fn a_notification_asks_for_attention_for_hidden_and_visible_sessions() {
    let (mut source, mut old) = parked_local();
    let notification = |content: &str| ServerToClientMsg::DesktopNotification {
        content: content.into(),
    };
    for (prepared, asked) in [(false, 1), (true, 2)] {
        if prepared {
            prepare_return(&mut source);
        }
        old.send(notification("\x1b]99;i=p1.1:p=?;\x07"));
        old.send(notification("\x1b]9;agent finished\x07"));
        old.send(ServerToClientMsg::SetMouseMode { enabled: prepared });
        source.pump("the message after the notification", |app| {
            let hidden = match &app.pending_switch {
                Some(pending) => pending,
                None => &app.parked[0].pending,
            };
            hidden.mouse_mode == prepared
        });
        assert_eq!(source.app.requests.hooks.attention, asked);
    }
    source.assert_live();
    // Read on the way back to the session, before the server hears that it is shown.
    old.send(ServerToClientMsg::SetMouseMode { enabled: true });
    old.send(notification("\x1b]9;agent finished\x07"));
    assert_eq!(commit_before_wakes(&mut source), Ok(ClientReply::Complete));
    assert_eq!(source.app.session_label(), "source");
    assert_eq!(source.app.requests.hooks.attention, 3);
    // Now it is the session that the window shows.
    old.send(notification("\x1b]9;agent finished\x07"));
    source.pump("the visible session's notification", |app| {
        app.requests.hooks.attention == 4
    });
    source.finish();
}

#[test]
fn a_hidden_bookmark_detaches_instead_of_refusing_update_inventory() {
    for prepared in [false, true] {
        let (mut source, mut old) = parked_local();
        if prepared {
            prepare_return(&mut source);
        }
        old.send(ServerToClientMsg::UpdateRequest(update_client::Request {
            token: "inventory".into(),
            request: update_client::ClientRequest::Participant(
                update_client::ParticipantRequest::Inventory,
            ),
        }));
        source.pump("the hidden client to detach", |app| {
            app.parked.is_empty() && app.pending_switch.is_none()
        });
        assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
        assert_eq!(source.app.session_label(), "next");
        source.assert_live();
        source.finish();
    }
}

#[test]
fn a_targeted_switch_retires_a_superseded_bookmark_even_with_a_button_down() {
    let (mut source, mut old) = parked_local();
    let fresh = LocalSession::start(&source, "source");
    source.peer.send(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection {
            name: Some("source".into()),
            tab_position: Some(yinz_types::internal_ids::TabNumber::new(1)),
            ..Default::default()
        },
    });
    source.pump("the targeted switch", |app| app.pending_switch.is_some());
    let (mut new, _) = fresh.open(&mut source);
    negotiate_local(&mut source, &mut new);
    source.app.buttons = (true, false, false);
    new.send(destination_frame());
    source.pump("the fresh attachment", |app| {
        app.session_label() == "source"
    });
    assert!(source.app.parked.is_empty());
    assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
    source.finish();
}

fn parked_remote(test: &str, mode: Mode) -> (Source, RemotePeer) {
    let mut source = Source::on_host(test, mode, &Replacements::default());
    yinz_runtime::remote_hosts::remember(source.app.paths.cache_dir(), "host").unwrap();
    bookmark_key(&mut source, "b");
    let mut next = Next::prepare(&mut source, Move::SshToLocal, test);
    assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
    next.assert_confirmed(MEASURED);
    let mut old = source.follow(next.peer);
    assert_eq!(old.recv(), ClientToServerMsg::HostTerminalParked);
    (source, old)
}

#[test]
fn a_parked_tunnel_tracks_contact_and_sleep_until_return() {
    use yinz_client::remote_sessions::TunnelStatus;
    const TEST: &str =
        "window::tests::session_commit::a_parked_tunnel_tracks_contact_and_sleep_until_return";
    if stub_ssh() {
        return;
    }
    for restored in [false, true] {
        let mut source = Source::on_host(TEST, Mode::Tunnel, &Replacements::default());
        source.report("contact-lost");
        let since = out_of_contact_since(&source.app).unwrap();
        bookmark_key(&mut source, "b");
        let mut next = Next::prepare(&mut source, Move::SshToLocal, TEST);
        assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
        next.assert_confirmed(MEASURED);
        let _old = source.follow(next.peer);
        let now = Instant::now();
        let wall = SystemTime::now();
        assert_eq!(
            source.app.suspend_wake(now),
            Some(now + recovery::SUSPEND_POLL)
        );
        source
            .app
            .sample_suspend(now, wall - Duration::from_secs(30));
        source.app.sample_suspend(now, wall);
        if restored {
            source.forward().unwrap().tell("contact-restored");
            tick_until(&mut source.app, "hidden contact restored", |app| {
                app.parked[0]
                    .pending
                    .remote_opening()
                    .unwrap()
                    .tunnel_contact()
                    .map(|(report, _)| report.status)
                    == Some(TunnelStatus::InContact)
            });
            source.app.recovery_tick(Instant::now(), SystemTime::now());
            yinz_runtime::remote_hosts::remember(source.app.paths.cache_dir(), "host").unwrap();
            assert_eq!(
                prepare(
                    &mut source,
                    "back",
                    target(Destination::Remote("host".into()), "old")
                ),
                Ok(ClientReply::Ready)
            );
            assert!(source.app.suspend_wake(now).is_some());
            source.forward().unwrap().tell("contact-lost");
            tick_until(&mut source.app, "lost contact before commit", |app| {
                app.pending_switch
                    .as_ref()
                    .unwrap()
                    .remote_opening()
                    .unwrap()
                    .tunnel_contact()
                    .map(|(report, _)| report.status)
                    == Some(TunnelStatus::ContactLost)
            });
            source.app.recovery_tick(Instant::now(), SystemTime::now());
            assert_eq!(commit(&mut source, "back"), Ok(ClientReply::Complete));
            let again = out_of_contact_since(&source.app).unwrap();
            assert!(again >= now);
            assert_eq!(source.app.contact_overlay(again).unwrap().seconds, Some(3));
        } else {
            bookmark_key(&mut source, "2");
            assert_eq!(out_of_contact_since(&source.app), Some(since));
            assert_eq!(
                source
                    .app
                    .contact_overlay(since + Duration::from_secs(57))
                    .unwrap()
                    .seconds,
                Some(90)
            );
        }
        source.finish();
    }
}

#[test]
fn suspend_invalidates_parked_ssh_bookmarks_but_preserves_quic() {
    const TEST: &str = "window::tests::session_commit::suspend_invalidates_parked_ssh_bookmarks_but_preserves_quic";
    if stub_ssh() {
        return;
    }
    for (mode, prepared, survives) in [
        (Mode::Relay, false, false),
        (Mode::Relay, true, false),
        (Mode::Tunnel, true, true),
    ] {
        let (mut source, _remote) = parked_remote(TEST, mode);
        let remote_id = source.app.parked[0].pending.id;
        let destination = Destination::Remote("host".into());
        if prepared {
            let start = Instant::now();
            assert_eq!(
                prepare(&mut source, "back", target(destination.clone(), "old")),
                Ok(ClientReply::Ready)
            );
            assert!(
                source.app.pending_switch.as_ref().unwrap().deadline
                    >= start + yinz_client::remote_sessions::CONNECT_BUDGET
            );
        }
        let now = Instant::now();
        let wall = SystemTime::now();
        source.app.sample_suspend(now, wall);
        source
            .app
            .sample_suspend(now, wall + Duration::from_secs(30));
        assert!(source.app.parked.is_empty());
        if survives {
            assert_eq!(commit(&mut source, "back"), Ok(ClientReply::Complete));
            assert_eq!(source.app.connection_id, remote_id);
            assert!(source.forward().unwrap().alive());
        } else {
            if prepared {
                assert!(commit(&mut source, "back")
                    .unwrap_err()
                    .contains("suspended"));
            }
            source.assert_unswitched();
            source.app.teardowns.join();
            assert!(source.forward().unwrap().reaped());
            let fresh = super::remote_switch::Held::over(TEST, |forward| {
                route::answer_with(forward);
                bookmark_key(&mut source, "2");
                source.app.pending_switch.as_ref().unwrap().id
            });
            assert_ne!(fresh.id, remote_id);
            let (mut peer, _) = fresh.open(&mut source);
            negotiate(&mut source.app, &source.wakes, &mut peer);
            peer.send(destination_frame());
            source.pump("the reopened SSH session", |app| {
                app.connection_id == fresh.id
            });
        }
        source.finish();
    }
}

#[test]
fn a_live_bookmark_restores_its_own_settings_on_the_same_host() {
    const TEST: &str =
        "window::tests::session_commit::a_live_bookmark_restores_its_own_settings_on_the_same_host";
    if stub_ssh() {
        return;
    }
    let (mut source, _remote) = parked_remote(TEST, Mode::Relay);
    let second = super::remote_switch::Held::over(TEST, |forward| {
        route::answer_with(forward);
        assert_eq!(
            prepare(
                &mut source,
                "second",
                target(Destination::Remote("host".into()), "second")
            ),
            Ok(ClientReply::Pending)
        );
        source.app.pending_switch.as_ref().unwrap().id
    });
    let (mut peer, _) = second.open(&mut source);
    negotiate(&mut source.app, &source.wakes, &mut peer);
    draw(&mut source, &mut peer);
    assert_eq!(commit(&mut source, "second"), Ok(ClientReply::Complete));
    let reattach = source.app.recovery.as_ref().unwrap().reattach.clone();
    assert_ne!(
        source.app.remote_target().unwrap().unwrap().env,
        launch_settings().env
    );
    bookmark_key(&mut source, "2");
    assert_eq!(source.app.session_label(), "old");
    let recorded = source.app.remote_target().unwrap().unwrap();
    assert_eq!(recorded.env, launch_settings().env);
    assert_eq!(recorded.transport, launch_settings().transport);
    assert!(!Arc::ptr_eq(
        &reattach,
        &source.app.recovery.as_ref().unwrap().reattach
    ));
    source.finish();
}

fn ime(source: &mut Source, event: winit::event::Ime) {
    source
        .app
        .event_at(WindowEvent::Ime(event), Instant::now(), || {
            panic!("unexpected exit")
        })
        .unwrap();
}

fn dispatch(
    source: &mut Source,
    key: winit::keyboard::KeyCode,
    logical: Key,
    repeat: bool,
    modifiers: ModifiersState,
) {
    source
        .app
        .dispatch_key(
            PhysicalKey::Code(key),
            ElementState::Pressed,
            false,
            repeat,
            &keyboard::Press::new(logical, modifiers),
            Instant::now(),
        )
        .unwrap();
}

#[test]
fn bookmark_source_keeps_composition_until_retry() {
    use winit::{event::Ime, keyboard::KeyCode};
    use yinz_types::data::BareKey;
    const TEST: &str =
        "window::tests::session_commit::bookmark_source_keeps_composition_until_retry";
    if stub_ssh() {
        return;
    }
    for (empty, button) in [(false, false), (true, false), (false, true)] {
        let mut source = Move::SshToLocal.source(TEST, "work", &Replacements::default());
        let id = source.app.connection_id;
        let mut writer = Source::local();
        writer.app.paths = source.app.paths.clone();
        if !empty {
            bookmark_key(&mut source, "b");
        }
        let mut next = Next::prepare(&mut source, Move::SshToLocal, TEST);
        assert!(!source.app.pending_switch.as_ref().unwrap().bookmark);
        if empty {
            writer.app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
            writer.app.args.session_name = Some("work".into());
            bookmark_key(&mut writer, "b");
        }
        assert_eq!(source.app.load_bookmarks().unwrap().len(), 1);
        source.app.buttons.0 = button;
        ime(&mut source, Ime::Preedit("old".into(), None));
        if empty {
            ime(&mut source, Ime::Preedit(String::new(), None));
        }
        assert!(commit(&mut source, "a").unwrap_err().contains("composing"));
        assert_eq!(next.peer.recv(), ClientToServerMsg::ClientExited);
        assert_eq!(source.app.connection_id, id);
        assert!(source.app.parked.is_empty() && source.forward().unwrap().alive());
        cancel(&mut source, "a");
        ime(&mut source, Ime::Commit("old".into()));
        assert_eq!(source.peer.recv(), ClientToServerMsg::Text("old".into()));
        drain_wakes(&mut source);
        source.assert_unswitched();
        let enter = |source: &mut Source, repeat| {
            dispatch(
                source,
                KeyCode::Enter,
                Key::Named(NamedKey::Enter),
                repeat,
                ModifiersState::empty(),
            );
        };
        enter(&mut source, false);
        source.assert_received(BareKey::Enter);
        let mut next = Next::prepare_beside(&mut source, Move::SshToLocal, TEST, next.local);
        assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
        next.assert_confirmed(MEASURED);
        let mut remote = source.follow(next.peer);
        enter(&mut source, true);
        ime(&mut source, Ime::Preedit("new".into(), None));
        ime(&mut source, Ime::Commit("new".into()));
        assert_eq!(source.peer.recv(), ClientToServerMsg::Text("new".into()));
        enter(&mut source, false);
        source.assert_received(BareKey::Enter);
        source.assert_live();
        if button {
            assert!(source.app.parked.is_empty());
            assert_eq!(remote.recv(), ClientToServerMsg::ClientExited);
        } else {
            assert_eq!(remote.recv(), ClientToServerMsg::HostTerminalParked);
            assert_eq!(source.app.parked[0].pending.id, id);
            bookmark_key(&mut source, "2");
            assert_eq!(source.app.connection_id, id);
            assert_eq!(
                remote.recv(),
                ClientToServerMsg::HostTerminalFocusChanged { focused: true }
            );
        }
        writer.finish();
        source.finish();
    }
}

#[test]
fn server_switch_checks_a_composing_bookmark_even_with_a_button_down() {
    use winit::event::Ime;
    for tab_position in [None, Some(yinz_types::internal_ids::TabNumber::new(1))] {
        let mut source = with_editable_bookmark();
        let local = LocalSession::start(&source, "next");
        for bookmarked in [true, false] {
            source.peer.send(ServerToClientMsg::SwitchSession {
                connect_to_session: SessionConnection {
                    name: Some("next".into()),
                    tab_position,
                    ..Default::default()
                },
            });
            source.pump("the switch", |app| app.pending_switch.is_some());
            let (mut peer, _) = local.open(&mut source);
            negotiate_local(&mut source, &mut peer);
            source.app.buttons.0 = true;
            ime(&mut source, Ime::Preedit("old".into(), None));
            peer.send(destination_frame());
            source.pump("the switch decision", |app| app.pending_switch.is_none());
            if bookmarked {
                assert_eq!(peer.recv(), ClientToServerMsg::ClientExited);
                assert!(source
                    .app
                    .switch_notice
                    .as_deref()
                    .unwrap()
                    .contains("composing"));
                ime(&mut source, Ime::Commit("old".into()));
                assert_eq!(source.peer.recv(), ClientToServerMsg::Text("old".into()));
                source.assert_unswitched();
                bookmark_key(&mut source, "b");
            } else {
                assert_eq!(source.app.session_label(), "next");
                assert_eq!(
                    peer.recv(),
                    ClientToServerMsg::HostTerminalFocusChanged { focused: true }
                );
                assert_eq!(peer.recv(), ClientToServerMsg::RenderFrameAck { seq: 9 });
            }
        }
        source.finish();
    }
}

#[test]
fn bookmark_shortcuts_consume_repeats_through_a_live_return() {
    use winit::keyboard::KeyCode;
    use yinz_types::data::BareKey;
    let (mut source, mut old) = parked_local();
    let id = source.app.parked[0].pending.id;
    let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
    let plain = ModifiersState::empty();
    for (code, key, modifiers, count) in [
        (KeyCode::KeyB, "b", chord, 2),
        (KeyCode::Digit2, "2", chord | ModifiersState::ALT, 1),
    ] {
        dispatch(
            &mut source,
            code,
            Key::Character(key.into()),
            false,
            modifiers,
        );
        dispatch(&mut source, code, Key::Character(key.into()), true, plain);
        assert_eq!(source.app.load_bookmarks().unwrap().len(), count);
        source.assert_live();
    }

    let digit = PhysicalKey::Code(KeyCode::Digit1);
    let one = Key::Character("1".into());
    let mut shortcut = keyboard::Press::new(Key::Character("!".into()), chord);
    shortcut.unmodified = Some(one.clone());
    source
        .app
        .event(WindowEvent::ModifiersChanged(chord.into()), || panic!())
        .unwrap();
    assert!(matches!(
        source.peer.recv(),
        ClientToServerMsg::ModifiersHeld { .. }
    ));
    source
        .app
        .dispatch_key(
            digit,
            ElementState::Pressed,
            false,
            false,
            &shortcut,
            Instant::now(),
        )
        .unwrap();
    assert_eq!(source.app.connection_id, id);
    assert_eq!(
        old.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    source.follow(old);
    source
        .app
        .event(WindowEvent::ModifiersChanged(plain.into()), || panic!())
        .unwrap();
    assert_eq!(
        source.peer.recv(),
        ClientToServerMsg::ModifiersHeld {
            modifiers: Default::default()
        }
    );
    dispatch(&mut source, KeyCode::Digit1, one.clone(), true, plain);
    source.assert_live();
    source
        .app
        .dispatch_key(
            digit,
            ElementState::Released,
            false,
            false,
            &keyboard::Press::new(one.clone(), plain),
            Instant::now(),
        )
        .unwrap();
    dispatch(&mut source, KeyCode::Digit1, one, false, plain);
    source.assert_received(BareKey::Char('1'));
    source.assert_live();
    source.finish();
}

#[test]
fn bookmark_held_keys_and_composition_stay_with_the_source() {
    use winit::{event::Ime, keyboard::KeyCode};
    use yinz_types::data::BareKey;
    let chord = ModifiersState::SHIFT | ModifiersState::CONTROL;
    let plain = ModifiersState::empty();
    let enter = Key::Named(NamedKey::Enter);
    for fresh in [false, true] {
        let (mut source, mut old) = parked_local();
        let local = if fresh {
            old.send(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            });
            source.pump("the old reader to close", |app| app.parked.is_empty());
            Some(LocalSession::start(&source, "source"))
        } else {
            None
        };
        ime(&mut source, Ime::Preedit("text".into(), None));
        dispatch(
            &mut source,
            KeyCode::Digit1,
            Key::Character("1".into()),
            false,
            chord,
        );
        assert!(source
            .app
            .switch_notice
            .as_deref()
            .unwrap()
            .contains("composing"));
        ime(&mut source, Ime::Commit("text".into()));
        assert_eq!(source.peer.recv(), ClientToServerMsg::Text("text".into()));
        dispatch(
            &mut source,
            KeyCode::Digit1,
            Key::Character("1".into()),
            true,
            plain,
        );
        dispatch(&mut source, KeyCode::Enter, enter.clone(), false, plain);
        source.assert_received(BareKey::Enter);
        for refuse in [true, false] {
            if let Some(local) = &local {
                assert_eq!(
                    prepare(
                        &mut source,
                        "back",
                        target(Destination::CurrentServer, "source")
                    ),
                    Ok(ClientReply::Pending)
                );
                (old, _) = local.open(&mut source);
                negotiate_local(&mut source, &mut old);
                draw(&mut source, &mut old);
            } else {
                prepare_return(&mut source);
            }
            if refuse {
                dispatch(
                    &mut source,
                    KeyCode::Quote,
                    Key::Dead(Some('´')),
                    false,
                    plain,
                );
                assert!(commit(&mut source, "back")
                    .unwrap_err()
                    .contains("composing"));
                if fresh {
                    assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
                }
                ime(&mut source, Ime::Disabled);
                source.app.composition.resolve();
                dispatch(&mut source, KeyCode::Enter, enter.clone(), true, plain);
                source.assert_received(BareKey::Enter);
                continue;
            }
            dispatch(
                &mut source,
                KeyCode::KeyX,
                Key::Character("x".into()),
                false,
                plain,
            );
            source.assert_received(BareKey::Char('x'));
            assert_eq!(commit(&mut source, "back"), Ok(ClientReply::Complete));
        }
        assert_eq!(
            old.recv(),
            ClientToServerMsg::HostTerminalFocusChanged { focused: true }
        );
        if fresh {
            assert_eq!(old.recv(), ClientToServerMsg::RenderFrameAck { seq: 9 });
        }
        source.follow(old);
        source
            .app
            .dispatch_key(
                PhysicalKey::Code(KeyCode::Enter),
                ElementState::Released,
                true,
                false,
                &keyboard::Press::new(enter.clone(), plain),
                Instant::now(),
            )
            .unwrap();
        dispatch(&mut source, KeyCode::Enter, enter.clone(), true, plain);
        dispatch(
            &mut source,
            KeyCode::KeyX,
            Key::Character("X".into()),
            true,
            ModifiersState::SHIFT,
        );
        source.assert_live();
        source
            .app
            .dispatch_key(
                PhysicalKey::Code(KeyCode::Enter),
                ElementState::Released,
                false,
                false,
                &keyboard::Press::new(enter.clone(), plain),
                Instant::now(),
            )
            .unwrap();
        dispatch(&mut source, KeyCode::Enter, enter.clone(), false, plain);
        source.assert_received(BareKey::Enter);
        dispatch(
            &mut source,
            KeyCode::KeyX,
            Key::Character("x".into()),
            false,
            plain,
        );
        source.assert_received(BareKey::Char('x'));
        source.assert_live();
        source.finish();
    }
}

fn host_query(token: u32, cell: bool) -> ServerToClientMsg {
    ServerToClientMsg::ForwardQueryToHost {
        token,
        query_bytes: if cell { b"\x1b[16t" } else { b"\x1b[14t" }.to_vec(),
        resolve_async: false,
    }
}

fn expect_pixels(peer: &mut RemotePeer, token: u32, expected: &str) {
    assert_eq!(
        peer.recv(),
        ClientToServerMsg::ForwardedReplyFromHost {
            token,
            reply_bytes: expected.as_bytes().to_vec()
        }
    );
}

fn expect_geometry(peer: &mut RemotePeer, geometry: Geometry) {
    for message in geometry.messages(None) {
        assert_eq!(peer.recv(), message);
    }
}

// Replace only the destination's writer and reader queue. The original peer stays open.
struct Blocked {
    writer: Sender,
    socket: std::os::unix::net::UnixStream,
    peer: RemotePeer,
    bytes: usize,
    tx: Option<ReaderSender>,
    _old: (Option<AttachedSender>, ReaderMessages),
}

impl Blocked {
    fn new(pending: &mut PendingSwitch) -> Self {
        use interprocess::os::unix::uds_local_socket::Stream;
        let (socket, read) = std::os::unix::net::UnixStream::pair().unwrap();
        let bytes = fill_send_buffer(&socket);
        let writer = Arc::new(Mutex::new(yinz_ipc::ipc::IpcSenderWithContext::new(
            Stream::from(socket.try_clone().unwrap()).into(),
        )));
        let (tx, messages) = reader_queue();
        assert_eq!(socket.write_timeout().unwrap(), None);
        Self {
            writer: writer.clone(),
            socket,
            peer: RemotePeer::new(read),
            bytes,
            tx: Some(tx),
            _old: (
                pending.sender.replace(AttachedSender::new(writer)),
                std::mem::replace(&mut pending.messages, messages),
            ),
        }
    }

    fn wait(&self) {
        let end = Instant::now() + default_timeout();
        while self.socket.write_timeout().unwrap().is_none() || self.writer.try_lock().is_ok() {
            assert!(
                Instant::now() < end,
                "destination did not block in its first write"
            );
            std::thread::yield_now();
        }
    }

    fn unblock(&mut self) {
        use std::io::Read;
        self.peer
            .raw
            .set_read_timeout(Some(default_timeout()))
            .unwrap();
        self.peer.raw.read_exact(&mut vec![0; self.bytes]).unwrap();
    }
}

fn switch_back(source: &mut Source, prepared: bool) -> Answer {
    if !prepared {
        bookmark_key(source, "1");
        return Ok(ClientReply::Complete);
    }
    source
        .app
        .handle_session_request(yinz_types::session_destination::Request {
            token: "back".into(),
            request: ClientRequest::Switch(SwitchRequest::Commit("back".into())),
        })
        .unwrap();
    let ClientToServerMsg::SessionReply(reply) = source.peer.recv() else {
        panic!("missing answer")
    };
    assert_eq!(reply.token, "back");
    reply.result
}

#[test]
fn bookmark_host_queries_follow_reported_geometry() {
    let original = Geometry {
        cell: SizeInPixels {
            width: 8,
            height: 16,
        },
        grid: Size { cols: 80, rows: 24 },
    };
    let current = Geometry {
        cell: SizeInPixels {
            width: 10,
            height: 20,
        },
        grid: Size { cols: 64, rows: 19 },
    };
    for prepared in [false, true] {
        for cell in [false, true] {
            let mut source = Source::local();
            let id = source.app.connection_id;
            source.app.publish_geometry(original).unwrap();
            expect_geometry(&mut source.peer, original);
            bookmark_key(&mut source, "b");
            let mut old = move_to_next(&mut source);
            expect_geometry(&mut source.peer, original);
            source.app.update_fonts(1.7, 1.0);
            source.app.publish_geometry(current).unwrap();
            expect_geometry(&mut source.peer, current);
            let before = if cell {
                "\x1b[6;16;8t"
            } else {
                "\x1b[4;384;640t"
            };
            let after = if cell {
                "\x1b[6;20;10t"
            } else {
                "\x1b[4;380;640t"
            };
            for token in 1..=3 {
                if token == 2 {
                    prepare_return(&mut source);
                }
                if token == 3 {
                    cancel(&mut source, "back");
                }
                old.send(host_query(token, cell));
                while source.wakes.recv_timeout(default_timeout()).unwrap() != id {}
                deliver_wake(&mut source.app, id);
                expect_pixels(&mut old, token, before);
            }
            source.peer.send(host_query(4, cell));
            let active = source.app.connection_id;
            while source.wakes.recv_timeout(default_timeout()).unwrap() != active {}
            deliver_wake(&mut source.app, active);
            expect_pixels(&mut source.peer, 4, after);
            if prepared {
                prepare_return(&mut source);
            }
            let pending = if prepared {
                source.app.pending_switch.as_mut().unwrap()
            } else {
                &mut source.app.parked[0].pending
            };
            let mut blocked = Blocked::new(pending);
            let wake = source.app.wake_reader.clone();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    blocked.wait();
                    let tx = blocked.tx.as_ref().unwrap();
                    tx.send(Ok(host_query(5, cell))).unwrap();
                    tx.send(Ok(frame(10))).unwrap();
                    wake(id);
                    wake(id);
                    blocked.unblock();
                });
                assert_eq!(
                    switch_back(&mut source, prepared),
                    Ok(ClientReply::Complete)
                );
            });
            assert_eq!(
                blocked.peer.recv(),
                ClientToServerMsg::HostTerminalFocusChanged { focused: true }
            );
            expect_geometry(&mut blocked.peer, current);
            expect_pixels(&mut blocked.peer, 5, after);
            assert_eq!(
                blocked.peer.recv(),
                ClientToServerMsg::RenderFrameAck { seq: 10 }
            );
            assert_eq!(blocked.socket.write_timeout().unwrap(), None);
            assert_eq!(source.app.connection_id, id);
            drain_wakes(&mut source);
            source
                .app
                .handle_message(host_query(6, cell), || panic!())
                .unwrap();
            expect_pixels(&mut blocked.peer, 6, after);
            assert_eq!(first_cell(&source.app), 'k');
            source.finish();
        }
    }
    let (mut source, mut old) = parked_local();
    let id = source.app.parked[0].pending.id;
    let metrics = source.app.cache.metrics();
    source.app.update_fonts(1.8, 1.0);
    assert_ne!(metrics.width, source.app.cache.metrics().width);
    old.send(host_query(7, true));
    while source.wakes.recv_timeout(default_timeout()).unwrap() != id {}
    bookmark_key(&mut source, "1");
    expect_pixels(
        &mut old,
        7,
        &format!("\x1b[6;{};{}t", metrics.height, metrics.width),
    );
    assert_eq!(
        old.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    source.finish();
}

#[test]
fn fresh_bookmark_checks_reader_at_handoff() {
    for prepared in [false, true] {
        for outcome in ["end", "read", "closed", "buffered", "full", "healthy"] {
            let (mut source, _old) = parked_local();
            source.app.retain_bookmarks(&[]);
            let current = source.app.connection_id;
            let session = LocalSession::start(&source, "source");
            if prepared {
                assert_eq!(
                    prepare(
                        &mut source,
                        "back",
                        target(Destination::CurrentServer, "source")
                    ),
                    Ok(ClientReply::Pending)
                );
            } else {
                bookmark_key(&mut source, "1");
            }
            let (mut peer, _) = session.open(&mut source);
            negotiate_local(&mut source, &mut peer);
            if prepared {
                draw(&mut source, &mut peer);
            }
            let pending = source.app.pending_switch.as_mut().unwrap();
            assert!(pending.bookmark);
            let id = pending.id;
            let mut blocked = Blocked::new(pending);
            if !prepared {
                blocked
                    .tx
                    .as_ref()
                    .unwrap()
                    .send(Ok(destination_frame()))
                    .unwrap();
            }
            let wake = source.app.wake_reader.clone();
            let success = outcome == "healthy";
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    blocked.wait();
                    let tx = blocked.tx.take().unwrap();
                    let exit = Ok(ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Normal,
                    });
                    match outcome {
                        "closed" => {
                            drop(tx);
                            blocked.unblock();
                            return;
                        },
                        "read" => tx.send(Err(anyhow!("destination read failed"))).unwrap(),
                        "buffered" => {
                            tx.send(Ok(frame(10))).unwrap();
                            tx.send(exit).unwrap();
                        },
                        "full" => {
                            tx.send(Ok(frame(10))).unwrap();
                            tx.send(Ok(frame(11))).unwrap();
                            tx.send_observed(exit, || blocked.unblock()).unwrap();
                        },
                        "healthy" => tx.send(Ok(frame(10))).unwrap(),
                        _ => tx.send(exit).unwrap(),
                    }
                    blocked.tx = Some(tx);
                    wake(id);
                    if outcome != "full" {
                        blocked.unblock();
                    }
                });
                if prepared {
                    let answer = switch_back(&mut source, true);
                    assert_eq!(answer.is_ok(), success, "{answer:?}");
                    if !success {
                        assert_eq!(status(&mut source, "back"), answer);
                        cancel(&mut source, "back");
                    }
                } else {
                    source.app.receive_switch(id, Instant::now()).unwrap();
                }
            });
            assert_eq!(
                blocked.peer.recv(),
                ClientToServerMsg::HostTerminalFocusChanged { focused: true }
            );
            assert_eq!(
                blocked.peer.recv(),
                ClientToServerMsg::RenderFrameAck { seq: 9 }
            );
            drain_wakes(&mut source);
            if success {
                assert_eq!(source.app.connection_id, id);
                assert_eq!(
                    blocked.peer.recv(),
                    ClientToServerMsg::RenderFrameAck { seq: 10 }
                );
                assert_eq!(first_cell(&source.app), 'k');
            } else {
                assert!(matches!(
                    blocked.peer.receiver.recv_client_msg().msg(),
                    Some((ClientToServerMsg::ClientExited, _))
                ));
                assert_eq!(source.app.connection_id, current);
                assert!(!source.app.exit_requested);
                source.assert_unswitched();
            }
            source.finish();
        }
    }
}

fn plain(source: &mut Source, name: &str) {
    source
        .app
        .handle_message(
            ServerToClientMsg::SwitchSession {
                connect_to_session: SessionConnection {
                    name: Some(name.into()),
                    ..Default::default()
                },
            },
            || panic!("switch exited"),
        )
        .unwrap();
}

fn checked_exec(
    record: &yinz_client::update::resume::BoundRecord,
    exe: &yinz_client::update::resume::PinnedExecutable,
    ticket: &yinz_client::update::resume::AttemptTicket,
    grant: &NativeGrant,
) -> anyhow::Error {
    let path = record.path();
    let watch = yinz_client::update::resume::AttemptWatch::open(
        &path,
        uuid::Uuid::parse_str(&grant.operation).unwrap(),
        ORIGINAL,
    )
    .unwrap();
    assert_eq!(watch.current().unwrap().as_ref(), Some(ticket));
    refuse_exec(record, exe, ticket, grant)
}

struct Pause {
    events: Receiver<(&'static str, Option<PathBuf>, bool)>,
    go: mpsc::Sender<()>,
}

impl Pause {
    fn at(source: &mut Source, point: &'static str) -> Self {
        let (send, events) = mpsc::channel();
        let (go, wait) = mpsc::channel();
        restart::OBSERVE_PREPARATION.set(Some(Box::new(move |stage, path, ok| {
            send.send((stage, path, ok)).unwrap();
            if stage == point {
                wait.recv_timeout(default_timeout()).unwrap();
            }
        })));
        let end = Instant::now() + default_timeout();
        while source.app.capture_pending.is_some() {
            assert!(Instant::now() < end);
            source.app.restart_tick(Instant::now());
            std::thread::yield_now();
        }
        let pause = Self { events, go };
        pause.expect("start", true);
        pause
    }

    fn expect(&self, expected: &str, success: bool) -> Option<PathBuf> {
        let (stage, path, ok) = self.events.recv_timeout(default_timeout()).unwrap();
        assert_eq!((stage, ok), (expected, success));
        path
    }
}

fn resume_parked(
    source: &mut Source,
    mut old: RemotePeer,
    prepared: bool,
    held: bool,
) -> RemotePeer {
    let id = source.app.parked[0].pending.id;
    let name = source.app.parked[0].pending.destination.clone();
    if prepared {
        prepare_return(source);
        assert_eq!(switch_back(source, true), Ok(ClientReply::Complete));
    } else {
        plain(source, &name);
    }
    assert_eq!(source.app.connection_id, id);
    assert!(source.app.restart.is_none() && source.app.capture_pending.is_none());
    assert_eq!(
        old.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    expect_geometry(&mut old, MEASURED);
    if held {
        assert_eq!(source.peer.recv(), ClientToServerMsg::HostTerminalParked);
        assert_eq!(source.app.parked.len(), 1);
    } else {
        assert_eq!(source.peer.recv(), ClientToServerMsg::ClientExited);
        assert!(source.peer.receiver.recv_client_msg().msg().is_none());
        assert!(source.app.parked.is_empty());
    }
    let departed = source.follow(old);
    drain_wakes(source);
    source.app.restart_tick(Instant::now());
    source.assert_live();
    assert_eq!(
        bookmarks::load(source.app.paths.data_dir()).unwrap().len(),
        2
    );
    departed
}

fn finish_opening(source: &mut Source, session: &LocalSession) {
    let (mut peer, _) = session.open(source);
    negotiate_local(source, &mut peer);
    peer.send(destination_frame());
    source.pump("new attachment", |app| app.pending_switch.is_none());
    assert_eq!(
        peer.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    assert_eq!(peer.recv(), ClientToServerMsg::RenderFrameAck { seq: 9 });
    source.follow(peer);
    source.app.switch_notice = None;
}

#[test]
fn bookmark_switch_settles_unanswered_restart() {
    for stage in ["capture", "result", "buffered", "held"] {
        let mut source = Source::local();
        bookmark_key(&mut source, "b");
        let session = LocalSession::start(&source, "next");
        let old = move_to_session(&mut source, &session);
        bookmark_key(&mut source, "b");
        source.app.last_measured_geometry = Some(MEASURED);
        let id = source.app.connection_id;
        let update = Update::publish(&mut source);
        update.start(&mut source, "next", None);
        assert!(source.app.restart.is_some() && source.app.capture_pending.is_some());
        let held = stage == "held";
        let record = held.then(|| Update::collect(&mut source));
        let paused = matches!(stage, "result" | "buffered").then(|| {
            let gate = Pause::at(&mut source, stage);
            let path = gate.expect("result", true).unwrap();
            assert!(path.exists());
            if stage == "buffered" {
                gate.expect("sent", true);
            }
            (gate, path)
        });
        let _departed = resume_parked(&mut source, old, stage == "buffered", held);
        if let Some((gate, path)) = paused {
            if stage == "result" {
                gate.go.send(()).unwrap();
                gate.expect("sent", false);
            }
            assert!(!path.parent().unwrap().exists());
            drain_wakes(&mut source);
            source.assert_live();
        }
        if let Some(record) = record {
            assert!(record.exists());
            bookmark_key(&mut source, "2");
            assert_eq!(source.app.connection_id, id);
        } else {
            bookmark_key(&mut source, "2");
            finish_opening(&mut source, &session);
            assert_ne!(source.app.connection_id, id);
        }
        source.finish();
    }
}

#[test]
fn abandoned_bookmark_restart_preserves_reused_record() {
    use yinz_client::update::resume::{
        native_input::BACKUP_FILE, record_recoverable, AttemptWatch,
    };
    for buffered in [true, false] {
        for outcome in ["fail", "reuse", "fresh"] {
            let mut source = Source::local();
            source.app.last_measured_geometry = Some(MEASURED);
            let session = LocalSession::start(&source, "source");
            let update = Update::publish(&mut source);
            let id = uuid::Uuid::parse_str(&update.operation).unwrap();
            let record = update.prepare(&mut source, "source");
            update.fail_exec(&mut source);
            finish_opening(&mut source, &session);
            let watch = AttemptWatch::open(&record, id, ORIGINAL).unwrap();
            let first = watch.current().unwrap().unwrap();
            let contents = || {
                (
                    std::fs::read(&record).unwrap(),
                    std::fs::read(record.parent().unwrap().join(BACKUP_FILE)).unwrap(),
                )
            };
            let before = contents();
            bookmark_key(&mut source, "b");
            let mut old = move_to_next(&mut source);
            expect_geometry(&mut source.peer, MEASURED);
            bookmark_key(&mut source, "b");
            plain(&mut source, "source");
            assert_eq!(
                old.recv(),
                ClientToServerMsg::HostTerminalFocusChanged { focused: true }
            );
            expect_geometry(&mut old, MEASURED);
            let mut next = source.follow(old);
            assert_eq!(next.recv(), ClientToServerMsg::HostTerminalParked);
            let refuse = update.executable.with_extension("refuse");
            if outcome == "fail" {
                std::fs::write(&refuse, []).unwrap();
            }
            update.start(
                &mut source,
                "source",
                (outcome != "fresh").then(|| record.clone()),
            );
            let gate = Pause::at(&mut source, if buffered { "buffered" } else { "result" });
            let fresh = gate.expect("result", outcome != "fail");
            assert_eq!(fresh.is_some(), outcome == "fresh");
            if buffered {
                gate.expect("sent", true);
            }
            resume_parked(&mut source, next, false, false);
            if outcome == "fail" {
                std::fs::remove_file(&refuse).unwrap();
            }
            bookmark_key(&mut source, "1");
            finish_opening(&mut source, &session);
            update.start(&mut source, "source", Some(record.clone()));
            assert_eq!(Update::collect(&mut source), record);
            if !buffered {
                gate.go.send(()).unwrap();
                gate.expect("sent", false);
            }
            if let Some(path) = fresh {
                assert!(!path.parent().unwrap().exists());
            }
            drain_wakes(&mut source);
            assert!(record_recoverable(&record, id, ORIGINAL).unwrap());
            assert_eq!(contents(), before);
            assert_eq!(watch.current().unwrap().unwrap(), first);
            update.fail_generation(&mut source, 2);
            assert_ne!(watch.current().unwrap().unwrap(), first);
            finish_opening(&mut source, &session);
            assert_eq!(source.app.native_record.as_ref().unwrap().path(), record);
            source.finish();
            assert!(!record.parent().unwrap().exists());
        }
    }
}

#[test]
fn parked_update_poll_belongs_to_the_live_attachment() {
    use update_client::{
        ClientReply as Reply, ClientRequest as Request, ParticipantRequest as Work,
    };
    let poll = |token: &str| Request::Poll {
        token: token.into(),
    };
    for route in ["digit", "palette", "hidden", "evicted", "failed"] {
        let mut source = Source::local();
        let _update = Update::publish(&mut source);
        let id = source.app.connection_id;
        bookmark_key(&mut source, "b");
        Update::send(&mut source, "held", Request::Participant(Work::Inventory));
        assert_eq!(Update::reply(&mut source).result, Ok(Reply::Pending));
        let end = Instant::now() + default_timeout();
        loop {
            assert!(Instant::now() < end);
            Update::send(
                &mut source,
                "second",
                Request::Participant(Work::Status {
                    operation: "other".into(),
                }),
            );
            match Update::reply(&mut source).result {
                Err(error) if error.contains("still running") => std::thread::yield_now(),
                result => break assert_eq!(result, Ok(Reply::Pending)),
            }
        }
        loop {
            assert!(Instant::now() < end);
            Update::send(&mut source, "settle", poll("second"));
            match Update::reply(&mut source).result {
                Ok(Reply::Pending) => std::thread::yield_now(),
                result => {
                    break assert_eq!(result, Ok(Reply::Participant(serde_json::json!("status"))))
                },
            }
        }
        let mut old = move_to_next(&mut source);
        Update::send(&mut source, "foreign", poll("held"));
        assert!(Update::reply(&mut source)
            .result
            .unwrap_err()
            .contains("unknown"));
        match route {
            "digit" => bookmark_key(&mut source, "1"),
            "palette" => {
                prepare_return(&mut source);
                cancel(&mut source, "back");
                prepare_return(&mut source);
                assert_eq!(commit(&mut source, "back"), Ok(ClientReply::Complete));
            },
            "hidden" => {
                old.send(ServerToClientMsg::UpdateRequest(update_client::Request {
                    token: "late".into(),
                    request: poll("held"),
                }));
                source.pump("hidden poll retirement", |app| app.parked.is_empty());
            },
            "evicted" => source.app.retain_bookmarks(&[]),
            _ => {
                prepare_return(&mut source);
                old.send(ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Normal,
                });
                Next::wait_ended(&source);
                assert!(switch_back(&mut source, true).is_err());
            },
        }
        if matches!(route, "digit" | "palette") {
            assert_eq!(source.app.connection_id, id);
            source.follow(old);
            Update::send(&mut source, "late", poll("held"));
            let reply = Update::reply(&mut source);
            assert_eq!(reply.token, "late");
            let Ok(Reply::Participant(value)) = reply.result else {
                panic!("lost owner")
            };
            assert_eq!(value["value"], "parked");
        } else {
            assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
            source
                .app
                .updates
                .as_mut()
                .unwrap()
                .reply_to(
                    id,
                    update_client::Request {
                        token: "probe".into(),
                        request: poll("held"),
                    },
                    |reply| {
                        assert!(reply.result.unwrap_err().contains("unknown"));
                        Ok(())
                    },
                )
                .unwrap();
            source.assert_live();
        }
        source.finish();
    }
}

use std::sync::atomic::{AtomicBool as Flag, Ordering as Order};
static RELEASED: Flag = Flag::new(false);

/// What load has cost a thread that only sleeps since [`signal`], in microseconds.
static LAG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The end of `SIGNAL_GRACE`, which has to find the cleanup complete. A stalled tunnel alone takes
/// 1.5 s of those 2 s, so load can use up the rest. The cleanup therefore also gets the time that
/// load took from [`LAG`]'s thread meanwhile, which is a few milliseconds on an idle machine.
/// That thread never waits for a disk, so what the cleanup unlinks or syncs has to be in
/// `yinz_test_support::synced_fixture_parent`.
fn terminate(status: i32) -> ! {
    let lag = Duration::from_micros(LAG.load(Order::Acquire));
    let end = Instant::now() + lag;
    while !RELEASED.load(Order::Acquire) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
    }
    let released = RELEASED.load(Order::Acquire);
    if !released {
        eprintln!("the signal fallback ran before the cleanup finished, {lag:?} late for load");
    }
    std::process::exit(if status == 143 && released { 0 } else { 1 })
}

fn signal() {
    const TICK: Duration = Duration::from_millis(10);
    let mut last = Instant::now();
    std::thread::spawn(move || loop {
        std::thread::sleep(TICK);
        let now = Instant::now();
        let late = now.duration_since(last).saturating_sub(TICK);
        LAG.fetch_add(late.as_micros() as u64, Order::AcqRel);
        last = now;
    });
    nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGTERM).unwrap();
}

fn watch_signal(app: &mut App) -> (impl Drop + use<>, Receiver<()>) {
    let mut attachment = crate::remote::Attachment::default();
    attachment.shutdown = app.requests.shutdown.clone();
    let attachment = Arc::new(attachment);
    assert!(attachment.attach());
    app.attachment = Some(attachment.clone());
    app.requests
        .shutdown
        .install(&app.sender.as_ref().unwrap().0)
        .unwrap();
    let (wake, woken) = mpsc::channel();
    let signals = crate::remote::graphical_signals(
        attachment,
        crate::remote::RemoteExit {
            publish: |_| {},
            terminate,
        },
        Box::new(move || {
            let _ = wake.send(());
        }),
    )
    .unwrap();
    (signals, woken)
}

fn signal_complete(source: &mut Source, woken: Receiver<()>, others: &[&Fixture]) -> ! {
    woken.recv_timeout(default_timeout()).unwrap();
    source.app.remote_wake(|| {});
    check_signal_cleanup(source, others)
}

fn check_signal_cleanup(source: &mut Source, others: &[&Fixture]) -> ! {
    source.app.release_run();
    assert_eq!(source.app.cancelled, Some(143));
    assert!(
        source.app.parked.is_empty()
            && source.app.pending_switch.is_none()
            && source.app.sender.is_none()
    );
    for fixture in source.forward().into_iter().chain(others.iter().copied()) {
        assert!(fixture.reaped() && !fixture.socket().exists());
    }
    RELEASED.store(true, Order::Release);
    let (_send, wait) = mpsc::channel::<()>();
    let _ = wait.recv_timeout(default_timeout());
    panic!("signal fallback did not run");
}

#[test]
fn signal_during_early_recovery_exit_with_parked_tunnel() {
    recovery_exit_with_parked_tunnel(false);
}

#[test]
fn signal_during_queued_recovery_exit_with_parked_tunnel() {
    recovery_exit_with_parked_tunnel(true);
}

fn recovery_exit_with_parked_tunnel(queued: bool) {
    if stub_ssh() || yinz_test_support::reexec_test() {
        return;
    }
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    let (mut source, _old, forward, replacements) = two_tunnels(test);
    let (_signals, woken) = watch_signal(&mut source.app);
    let parked_eof = source.forward().unwrap().stall();
    let (replacement, prepared) = Fixture::start(test, Mode::Tunnel);
    replacements.push(Ok(prepared));
    // Stage recovery directly to exercise teardown with both tunnels still owned.
    source.app.leave_source(Duration::ZERO);
    source.app.begin_reconnecting("lost", Instant::now());
    let recovery = source.app.recovery.as_ref().unwrap();
    let due = recovery.reconnecting.as_ref().unwrap().next_retry.unwrap();
    source.app.recovery_tick(due, SystemTime::now());
    let mut peer = RemotePeer::new(replacement.accept_peer());
    peer.opened(&source.app.paints);
    negotiate(&mut source.app, &source.wakes, &mut peer);
    let replacement_eof = replacement.stall();
    assert_eq!(source.app.parked.len(), 1);
    if queued {
        peer.send(destination_frame());
    }
    peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    wait_held(&source, "the replacement exit", |messages| {
        messages.queued() == if queued { 2 } else { 1 }
    });
    if queued {
        // Fail the first confirmation write with the exit already behind the frame.
        let pending = source.app.pending_switch.as_ref().unwrap();
        let sender = &pending.sender.as_ref().unwrap().0;
        sender.lock().unwrap().shutdown().unwrap();
    }
    std::thread::scope(|scope| {
        scope.spawn(move || {
            replacement_eof();
            signal();
            parked_eof();
        });
        source.pump("the recovery exit", |app| app.exit_requested);
    });
    assert!(source.app.error.is_none() && source.app.recovery.is_none());
    signal_complete(&mut source, woken, &[&forward, &replacement]);
}

#[test]
fn signal_before_queued_parked_replies_releases_the_tunnel() {
    if stub_ssh() || yinz_test_support::reexec_test() {
        return;
    }
    let thread = std::thread::current();
    let (mut source, _remote) = parked_remote(thread.name().unwrap(), Mode::Tunnel);
    assert!(source.app.recovery.is_none());
    let (_signals, woken) = watch_signal(&mut source.app);
    let _eof = source.forward().unwrap().stall();
    let mut held = Vec::new();
    let wakes = 100..105;
    for id in wakes.clone() {
        let (mut local, peer) = parked_local();
        let mut parked = local.app.parked.pop().unwrap();
        parked.pending.id = id;
        parked.pending.destination = format!("parked-{id}");
        let blocked = Blocked::new(&mut parked.pending);
        blocked
            .tx
            .as_ref()
            .unwrap()
            .send(Ok(host_query(1, false)))
            .unwrap();
        held.push((local, peer, blocked));
        source.app.parked.push(parked);
    }
    signal();
    woken.recv_timeout(default_timeout()).unwrap();
    // The signal wake is behind the five queries. winit stops dispatching on exit.
    let mut exited = false;
    for id in wakes {
        source.app.dispatch_user_event(id, || exited = true);
        if exited {
            assert_eq!(id, 100);
            check_signal_cleanup(&mut source, &[]);
        }
    }
    panic!("no parked wake observed cancellation");
}

#[derive(PartialEq)]
pub(super) enum BlockedSwitch {
    Idle,
    Return,
    Target,
    Query,
}

pub(super) fn signal_switch(case: BlockedSwitch) {
    if stub_ssh() || yinz_test_support::reexec_test() {
        return;
    }
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    let (mut source, _remote) = if matches!(case, BlockedSwitch::Idle | BlockedSwitch::Return) {
        (
            Source::on_host(test, Mode::Tunnel, &Replacements::default()),
            None,
        )
    } else {
        let (source, old) = parked_remote(test, Mode::Tunnel);
        assert!(source.app.recovery.is_none() && source.app.parked.len() == 1);
        (source, Some(old))
    };
    let (_signals, woken) = watch_signal(&mut source.app);
    let _eof = source.forward().unwrap().stall();
    let active = source.app.connection_id;
    let mut held = Vec::new();
    let mut blocked = if matches!(case, BlockedSwitch::Idle | BlockedSwitch::Return) {
        for index in 0..8 {
            let (mut local, peer) = parked_local();
            let mut parked = local.app.parked.pop().unwrap();
            parked.pending.id = 100 + index;
            parked.pending.destination = format!("parked-{index}");
            held.push((local, peer, Blocked::new(&mut parked.pending)));
            source.app.parked.push(parked);
        }
        if case == BlockedSwitch::Idle {
            signal();
            signal_complete(&mut source, woken, &[]);
        }
        held.pop().unwrap().2
    } else {
        let session = LocalSession::start(&source, "third");
        if case == BlockedSwitch::Target {
            source.peer.send(ServerToClientMsg::SwitchSession {
                connect_to_session: SessionConnection {
                    name: Some("third".into()),
                    tab_position: Some(yinz_types::internal_ids::TabNumber::new(1)),
                    ..Default::default()
                },
            });
            source.pump("targeted opening", |app| app.pending_switch.is_some());
        } else {
            let name = source.app.args.session_name.replace("third".into());
            bookmark_key(&mut source, "b");
            source.app.args.session_name = name;
            // Local "work" reserves 1 and the parked SSH session occupies 2.
            bookmark_key(&mut source, "3");
        }
        let (mut peer, assets) = session.open(&mut source);
        assert!(assets.supports_session_requests);
        negotiate_local(&mut source, &mut peer);
        let pending = source.app.pending_switch.as_mut().unwrap();
        assert_eq!(pending.destination, "third");
        assert_eq!(pending.bookmark, case == BlockedSwitch::Query);
        assert_ne!(active, pending.id);
        let blocked = Blocked::new(pending);
        blocked
            .tx
            .as_ref()
            .unwrap()
            .send(Ok(if case == BlockedSwitch::Query {
                host_query(1, false)
            } else {
                destination_frame()
            }))
            .unwrap();
        blocked
    };
    std::thread::scope(|scope| {
        let blocked = &mut blocked;
        scope.spawn(move || {
            blocked.wait();
            signal();
        });
        if case == BlockedSwitch::Return {
            assert!(source
                .app
                .resume_parked(&Destination::Local, "parked-7", None)
                .unwrap());
        } else {
            let id = source.app.pending_switch.as_ref().unwrap().id;
            source.app.receive_switch(id, Instant::now()).unwrap();
        }
    });
    assert_eq!(source.app.connection_id, active);
    assert!(source.app.requests.shutdown.sealed());
    assert!(blocked.socket.write_timeout().unwrap().is_some());
    blocked.tx.take();
    signal_complete(&mut source, woken, &[]);
}

#[derive(PartialEq, Clone, Copy)]
pub(super) enum Overlap {
    Recovery,
    Cancel,
    Staged,
    Ordering,
    Holder,
}

thread_local! {
    static CHECK_EXEC: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

fn overlap_exec(
    record: &yinz_client::update::resume::BoundRecord,
    exe: &yinz_client::update::resume::PinnedExecutable,
    ticket: &yinz_client::update::resume::AttemptTicket,
    grant: &NativeGrant,
) -> anyhow::Error {
    CHECK_EXEC.take().expect("unexpected exec")();
    refuse_exec(record, exe, ticket, grant)
}

fn two_tunnels(test: &str) -> (Source, RemotePeer, Fixture, Replacements) {
    let (mut source, old) = parked_remote(test, Mode::Tunnel);
    let id = source.app.parked[0].pending.id;
    let (forward, prepared) = Fixture::start(test, Mode::Tunnel);
    let replacements = Replacements::default();
    replacements.push(Ok(prepared));
    route::answer_with(replacements.reattach());
    assert_eq!(
        prepare(
            &mut source,
            "remote",
            target(Destination::Remote("host".into()), "work")
        ),
        Ok(ClientReply::Pending)
    );
    let mut peer = RemotePeer::new(forward.accept_peer());
    peer.opened(&source.app.paints);
    source.pump("remote opening", |app| {
        app.pending_switch.as_ref().unwrap().opening.is_none()
    });
    negotiate(&mut source.app, &source.wakes, &mut peer);
    draw(&mut source, &mut peer);
    assert_eq!(commit(&mut source, "remote"), Ok(ClientReply::Complete));
    source.follow(peer);
    assert!(source.app.updates.is_some() && source.app.recovery.is_some());
    assert!(source.forward().unwrap().alive() && forward.alive());
    assert_eq!(source.app.parked[0].pending.id, id);
    (source, old, forward, replacements)
}

#[test]
fn disconnect_resumes_a_parked_tunnel_only_when_the_active_tunnel_ends() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let (mut source, mut old, forward, replacements) = two_tunnels(thread.name().unwrap());
    let live = source.app.parked[0].pending.id;
    let active = source.app.connection_id;
    forward.tell("contact-lost");
    tick_until(&mut source.app, "temporary contact loss", |app| {
        out_of_contact_since(app).is_some()
    });
    assert_eq!(source.app.connection_id, active);
    while !matches!(source.peer.recv(), ClientToServerMsg::TerminalResize { .. }) {}
    source.app.type_text("pending line".into()).unwrap();
    assert_eq!(
        source.peer.recv(),
        ClientToServerMsg::Text("pending line".into())
    );
    forward.tell("exit");
    tick_until(&mut source.app, "the helper to exit", |app| {
        app.connection_id != active || app.exit_requested
    });
    drain_wakes(&mut source);
    assert_eq!(source.app.connection_id, live);
    assert!(!source.app.exit_requested && !source.app.recovering());
    assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
    assert_eq!(
        old.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    expect_geometry(&mut old, MEASURED);
    source.follow(old);
    present_fallback(&mut source);
    let notice = source.app.switch_notice.as_deref().unwrap();
    assert!(
        notice.contains("host / work") && notice.contains("Any unsent typing was lost."),
        "{notice}"
    );
    source.escape();
    assert!(source.overlay().is_none());
    source.assert_live();
    source.finish();
    assert!(forward.reaped());
}

fn restart_reply(peer: &mut RemotePeer) {
    let ClientToServerMsg::UpdateReply(reply) = peer.recv() else {
        panic!("no launch reply")
    };
    assert_eq!(reply.token, "launch");
    assert_eq!(reply.result, Ok(update_client::ClientReply::Restarting));
}

fn take_peer(source: &mut Source) -> RemotePeer {
    let (unused, _) = std::os::unix::net::UnixStream::pair().unwrap();
    source.follow(RemotePeer::new(unused))
}

pub(super) fn restart_overlap(case: Overlap) {
    if stub_ssh() || yinz_test_support::reexec_test() {
        return;
    }
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    let (mut source, mut old, forward, replacements) = two_tunnels(test);
    let (_signals, woken) = watch_signal(&mut source.app);
    let a_eof = source.forward().unwrap().stall();
    let id = source.app.connection_id;
    let update = Update::publish(&mut source);
    source.app.exec = overlap_exec;
    if matches!(case, Overlap::Recovery | Overlap::Cancel) {
        let b_eof = forward.stall();
        let (replacement, prepared) = Fixture::start(test, Mode::Tunnel);
        replacements.push(Ok(prepared));
        let token = update.publish_build(&mut source);
        super::remote_restart::write_installation(&update.executable, false);
        update.restart(&mut source, "work", None, &token);
        let end = Instant::now() + default_timeout();
        while source.app.restart.is_some() {
            assert!(Instant::now() < end);
            source.app.restart_tick(Instant::now());
            std::thread::yield_now();
        }
        assert!(Update::reply(&mut source)
            .result
            .unwrap_err()
            .starts_with("unsupported-remote-target"));
        assert!(source.app.reconnecting_beside_source().is_some());
        let mut peer = RemotePeer::new(replacement.accept_peer());
        assert!(peer
            .opened_assets(&source.app.paints)
            .native_participant
            .is_some());
        negotiate(&mut source.app, &source.wakes, &mut peer);
        let mut current = take_peer(&mut source);
        let attachment = source.app.attachment.clone().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                assert_eq!(current.recv(), ClientToServerMsg::ClientExited);
                if case == Overlap::Cancel {
                    attachment.cancel(143);
                    a_eof();
                } else {
                    current.raw.shutdown(std::net::Shutdown::Both).unwrap();
                    b_eof();
                    signal();
                    a_eof();
                }
            });
            peer.send(destination_frame());
            source.pump("recovery cancellation", |app| app.cancelled.is_some());
        });
        assert_eq!(source.app.connection_id, id);
        if case == Overlap::Cancel {
            assert_eq!(source.app.cancelled, Some(143));
            assert!(source.app.pending_switch.is_none() && source.app.parked.is_empty());
            assert!(source.forward().unwrap().reaped() && forward.reaped() && replacement.reaped());
            source.finish();
            return;
        }
        signal_complete(&mut source, woken, &[&forward, &replacement]);
    }
    let path = update.prepare(&mut source, "work");
    if matches!(case, Overlap::Staged | Overlap::Ordering) {
        let parked = source.app.parked[0].pending.id;
        assert_eq!(
            prepare(
                &mut source,
                "old",
                target(Destination::Remote("host".into()), "old")
            ),
            Ok(ClientReply::Ready)
        );
        assert_eq!(source.app.pending_switch.as_ref().unwrap().id, parked);
        assert!(source.app.parked.is_empty());
        Update::send(&mut source, "wrong", update.launch(0));
        assert!(Update::reply(&mut source)
            .result
            .unwrap_err()
            .contains("does not match"));
        assert!(source.app.restart.as_ref().unwrap().held());
    }
    let mut peer = take_peer(&mut source);
    let launch = update.launch(1);
    if case == Overlap::Ordering {
        let b_eof = forward.stall();
        let finish_a = source.forward().unwrap().finish_stall();
        let finish_b = forward.finish_stall();
        let check_a = source.forward().unwrap().at_exec();
        let check_b = forward.at_exec();
        let (send, closed) = mpsc::channel();
        restart::OBSERVE_CLOSE.set(Some(send));
        let (confirm, observed) = mpsc::channel();
        CHECK_EXEC.set(Some(Box::new(move || {
            observed.try_recv().unwrap();
            check_a();
            check_b();
        })));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                restart_reply(&mut peer);
                assert_eq!(peer.recv(), ClientToServerMsg::ClientExited);
                a_eof();
                assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
                peer.raw.shutdown(std::net::Shutdown::Both).unwrap();
                assert!(closed.recv_timeout(default_timeout()).unwrap());
                b_eof();
                confirm.send(()).unwrap();
                finish_a();
                finish_b();
            });
            Update::send(&mut source, "launch", launch);
        });
        assert!(CHECK_EXEC.take().is_none() && source.app.recovering());
        source.finish();
        return;
    }
    std::thread::scope(|scope| {
        match case {
            Overlap::Holder => {
                let holder = nix::fcntl::Flock::lock(
                    std::fs::File::open(&path).unwrap(),
                    nix::fcntl::FlockArg::LockExclusive,
                )
                .unwrap();
                let watch = yinz_client::update::resume::AttemptWatch::open(
                    &path,
                    uuid::Uuid::parse_str(&update.operation).unwrap(),
                    ORIGINAL,
                )
                .unwrap();
                scope.spawn(move || {
                    let until = Instant::now() + default_timeout();
                    while watch.current().unwrap().is_none() {
                        assert!(Instant::now() < until);
                        std::thread::yield_now();
                    }
                    signal();
                    a_eof();
                    assert!(path.exists());
                    drop(holder);
                    assert!(peer.receiver.recv_client_msg().msg().is_none());
                });
            },
            Overlap::Staged => {
                scope.spawn(move || {
                    restart_reply(&mut peer);
                    assert_eq!(peer.recv(), ClientToServerMsg::ClientExited);
                    signal();
                    a_eof();
                });
            },
            _ => unreachable!(),
        }
        Update::send(&mut source, "launch", launch);
    });
    assert_eq!(source.app.connection_id, id);
    assert!(source.app.restart_recovery.is_none());
    signal_complete(&mut source, woken, &[&forward]);
}

#[test]
fn stalled_live_confirmation_returns_before_the_picker_times_out() {
    for prepared in [true, false] {
        let (mut source, _old) = parked_local();
        let active = source.app.connection_id;
        let retry = (!prepared).then(|| LocalSession::start(&source, "source"));
        let pending = if prepared {
            prepare_return(&mut source);
            source.app.pending_switch.as_mut().unwrap()
        } else {
            &mut source.app.parked[0].pending
        };
        let id = pending.id;
        let mut blocked = Blocked::new(pending);
        // The peer stops reading entirely. The picker host gives up after three seconds.
        let started = Instant::now();
        let answer = switch_back(&mut source, prepared);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(blocked.socket.write_timeout().unwrap().is_some());
        blocked.unblock();
        assert_eq!(source.app.connection_id, active);
        assert!(source.app.parked.is_empty());
        assert!(blocked.tx.as_ref().unwrap().send(Ok(frame(10))).is_err());
        deliver_wake(&mut source.app, id);
        if let Some(session) = retry {
            let (_peer, _) = session.open(&mut source);
            assert_ne!(source.app.pending_switch.as_ref().unwrap().id, id);
            source.escape();
        } else {
            let reason = answer.unwrap_err();
            assert!(reason.contains("Try again"), "{reason}");
            assert_eq!(status(&mut source, "back"), Err(reason));
            cancel(&mut source, "back");
        }
        source.assert_unswitched();
        source.finish();
    }
}

#[test]
fn hidden_messages_during_focus_do_not_become_foreground_actions() {
    for (prepared, fallback) in [(false, false), (true, false), (false, true)] {
        for event in ["actions", "poll", "exit", "update"] {
            if fallback && !matches!(event, "actions" | "poll") {
                continue;
            }
            let (mut source, _old) = parked_local();
            source.app.set_clipboard("visible".into());
            source.app.last_measured_geometry = Some(MEASURED);
            if prepared {
                prepare_return(&mut source);
            }
            let pending = if prepared {
                source.app.pending_switch.as_mut().unwrap()
            } else {
                &mut source.app.parked[0].pending
            };
            let id = pending.id;
            let mut blocked = Blocked::new(pending);
            let wake = source.app.wake_reader.clone();
            let clip = || ServerToClientMsg::ClipboardUpdate {
                content: "\x1b]52;c;aGlkZGVu\x07".into(),
            };
            let plain_request = || ServerToClientMsg::SwitchSession {
                connect_to_session: SessionConnection {
                    name: Some("unwanted".into()),
                    ..Default::default()
                },
            };
            let success = matches!(event, "actions" | "poll");
            let retry = (!prepared && !success).then(|| LocalSession::start(&source, "source"));
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    blocked.wait();
                    let messages = match event {
                        "actions" => vec![clip(), plain_request()],
                        "poll" => vec![
                            frame(10),
                            ServerToClientMsg::SessionRequest(
                                yinz_types::session_destination::Request {
                                    token: "hidden".into(),
                                    request: ClientRequest::Inventory("picker".into()),
                                },
                            ),
                        ],
                        "exit" => vec![ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Normal,
                        }],
                        _ => vec![ServerToClientMsg::UpdateRequest(update_client::Request {
                            token: "hidden".into(),
                            request: update_client::ClientRequest::Participant(
                                update_client::ParticipantRequest::Inventory,
                            ),
                        })],
                    };
                    for message in messages {
                        blocked.tx.as_ref().unwrap().send(Ok(message)).unwrap();
                        wake(id);
                    }
                    blocked.unblock();
                });
                if fallback {
                    source
                        .app
                        .fail_with(Lost.into(), || panic!("the window exited"));
                } else {
                    let answer = switch_back(&mut source, prepared);
                    if prepared {
                        assert_eq!(answer.is_ok(), success);
                    }
                }
            });
            assert_eq!(
                blocked.peer.recv(),
                ClientToServerMsg::HostTerminalFocusChanged { focused: true }
            );
            expect_geometry(&mut blocked.peer, MEASURED);
            if !success {
                assert!(matches!(
                    blocked.peer.receiver.recv_client_msg().msg(),
                    Some((ClientToServerMsg::ClientExited, _))
                ));
                if prepared {
                    cancel(&mut source, "back");
                }
                if let Some(session) = retry {
                    let (_peer, _) = session.open(&mut source);
                    source.escape();
                }
                source.assert_unswitched();
                source.app.requests.shutdown.drain(true);
                assert!(source.peer.receiver.recv_client_msg().msg().is_none());
            } else {
                drain_wakes(&mut source);
                assert_eq!(source.app.connection_id, id);
                assert_eq!(blocked.socket.write_timeout().unwrap(), None);
                assert_eq!(source.app.get_clipboard().as_deref(), Some("visible"));
                assert!(source.app.pending_switch.is_none() && source.app.switch_notice.is_none());
                if event == "poll" {
                    assert_eq!(
                        blocked.peer.recv(),
                        ClientToServerMsg::RenderFrameAck { seq: 10 }
                    );
                    let ClientToServerMsg::SessionReply(reply) = blocked.peer.recv() else {
                        panic!()
                    };
                    assert_eq!(reply.token, "hidden");
                    assert!(matches!(reply.result, Ok(ClientReply::Inventory(_))));
                }
                // Admission must resume after processing the last hidden batch.
                if fallback {
                    blocked
                        .tx
                        .as_ref()
                        .unwrap()
                        .send(Ok(ServerToClientMsg::SetMouseMode { enabled: false }))
                        .unwrap();
                    deliver_wake(&mut source.app, id);
                    assert!(!source.app.mouse_mode);
                }
                // Read the adoption report directly, after all hidden replies.
                assert!(matches!(
                    blocked.peer.receiver.recv_client_msg().msg(),
                    Some((ClientToServerMsg::HostTerminalShown { focused: true }, _))
                ));
                if event == "actions" {
                    source.app.handle_message(clip(), || panic!()).unwrap();
                    assert_eq!(source.app.get_clipboard().as_deref(), Some("hidden"));
                    source.app.handle_message(frame(10), || panic!()).unwrap();
                    assert_eq!(
                        blocked.peer.recv(),
                        ClientToServerMsg::RenderFrameAck { seq: 10 }
                    );
                    let _next = LocalSession::start(&source, "unwanted");
                    source
                        .app
                        .handle_message(plain_request(), || panic!())
                        .unwrap();
                    assert_eq!(
                        source.app.pending_switch.as_ref().unwrap().destination,
                        "unwanted"
                    );
                }
                assert_eq!(first_cell(&source.app), 'k');
            }
            source.finish();
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn paste_keeps_palette_and_server_switch_input_on_the_original_session() {
    for case in ["plain", "live", "opening", "ready", "cleared"] {
        let (mut source, mut old) = parked_editable();
        let original = source.app.connection_id;
        let live = source.app.parked[0].pending.id;
        let fresh = matches!(case, "opening" | "ready" | "cleared");
        let session = fresh.then(|| {
            old.send(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            });
            source.pump("bookmark retirement", |app| app.parked.is_empty());
            LocalSession::start(&source, "source")
        });
        let mut peer = session.as_ref().map(|local| {
            assert_eq!(
                prepare(
                    &mut source,
                    "back",
                    target(Destination::CurrentServer, "source")
                ),
                Ok(ClientReply::Pending)
            );
            let (mut peer, _) = local.open(&mut source);
            negotiate_local(&mut source, &mut peer);
            if matches!(case, "ready" | "cleared") {
                draw(&mut source, &mut peer);
            }
            peer
        });
        let writer = (case == "cleared").then(|| {
            let mut writer = Source::local();
            writer.app.paths = source.app.paths.clone();
            bookmark_key(&mut writer, "b");
            assert!(source.app.load_bookmarks().unwrap().len() == 1);
            writer
        });
        if case == "live" {
            prepare_return(&mut source);
        }
        let (release, wait) = mpsc::channel();
        source.app.start_paste(Box::new(move || {
            wait.recv_timeout(default_timeout()).unwrap();
            Some("draft".into())
        }));
        source.app.type_text(" suffix".into()).unwrap();
        source.key(Key::Named(NamedKey::Enter));
        if case == "plain" {
            plain(&mut source, "source");
            assert!(source
                .app
                .switch_notice
                .as_deref()
                .unwrap()
                .contains("paste"));
        } else {
            if case == "opening" {
                draw(&mut source, peer.as_mut().unwrap());
            }
            assert_eq!(status(&mut source, "back"), Ok(ClientReply::Ready));
            assert!(commit(&mut source, "back").unwrap_err().contains("paste"));
            cancel(&mut source, "back");
            if let Some(peer) = &mut peer {
                assert_eq!(peer.recv(), ClientToServerMsg::ClientExited);
            }
        }
        assert!(source.app.pending_switch.is_none());
        assert_eq!(source.app.connection_id, original);
        release.send(()).unwrap();
        source.pump("ordered paste", |app| !app.paste_worker.pending());
        assert_eq!(source.peer.recv(), ClientToServerMsg::Paste("draft".into()));
        assert_eq!(
            source.peer.recv(),
            ClientToServerMsg::Text(" suffix".into())
        );
        source.assert_received(yinz_types::data::BareKey::Enter);
        if let Some(mut writer) = writer {
            bookmark_key(&mut writer, "b");
            writer.finish();
        }
        if let Some(session) = session {
            bookmark_key(&mut source, "2");
            finish_opening(&mut source, &session);
            assert_ne!(source.app.connection_id, live);
        } else {
            plain(&mut source, "source");
            assert_eq!(source.app.connection_id, live);
        }
        source.finish();
    }
}

#[test]
fn native_restart_joins_a_parked_ssh_forward_before_exec() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    let mut source = Move::LocalToSsh.source(test, "source", &Replacements::default());
    let update = Update::publish(&mut source);
    let mut remote = Next::prepare(&mut source, Move::LocalToSsh, test);
    assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
    remote.assert_confirmed(MEASURED);
    source.follow(remote.peer);
    bookmark_key(&mut source, "b");
    let teardown = Teardown::hold(&mut source.app);
    let mut local = Next::prepare_beside(&mut source, Move::SshToLocal, test, remote.local);
    assert_eq!(commit(&mut source, "a"), Ok(ClientReply::Complete));
    local.assert_confirmed(MEASURED);
    let mut peer = source.follow(local.peer);
    assert_eq!(peer.recv(), ClientToServerMsg::HostTerminalParked);
    let forward = remote.forward.unwrap();
    update.prepare(&mut source, "work");
    assert!(forward.alive());
    let gate = teardown.gate.clone();
    let peer = Mutex::new(peer);
    let detached = Arc::new(Flag::new(false));
    let seen = detached.clone();
    *source.app.teardowns.joining.lock().unwrap() = Some(Box::new(move || {
        struct Release<'a>(&'a TeardownGate);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.open();
            }
        }
        let _release = Release(&gate);
        assert_eq!(peer.lock().unwrap().recv(), ClientToServerMsg::ClientExited);
        seen.store(true, Order::Release);
    }));
    CHECK_EXEC.set(Some(Box::new(move || {
        assert!(detached.load(Order::Acquire));
        assert!(forward.reaped() && !forward.socket().exists());
    })));
    source.app.exec = overlap_exec;
    let session = session_end(take_peer(&mut source), true);
    Update::send(&mut source, "launch", update.launch(1));
    let (replies, _) = session.join().unwrap();
    assert_eq!(
        replies,
        [("launch".into(), Ok(update_client::ClientReply::Restarting))]
    );
    assert!(CHECK_EXEC.take().is_none() && source.app.pending_switch.is_some());
    source.finish();
}

#[test]
fn shutdown_interrupts_staged_writes_without_promotion() {
    for stage in ["offer", "poll", "digit", "commit", "answer"] {
        let (mut source, _old) = parked_local();
        let id = source.app.connection_id;
        let shutdown = source.app.requests.shutdown.clone();
        let session = LocalSession::start(&source, "source");
        source.app.retain_bookmarks(&[]);
        let commit = matches!(stage, "commit" | "answer");
        if commit {
            assert_eq!(
                prepare(&mut source, "back", target(Destination::Local, "source")),
                Ok(ClientReply::Pending)
            );
        } else {
            bookmark_key(&mut source, "1");
        }
        let (mut peer, _) = session.open(&mut source);
        if stage != "offer" {
            negotiate_local(&mut source, &mut peer);
        }
        if commit {
            draw(&mut source, &mut peer);
        }
        let pending = source.app.pending_switch.as_mut().unwrap();
        let staged = pending.id;
        let mut blocked = Blocked::new(pending);
        if stage == "answer" {
            let sender = source.app.sender.replace(pending.sender.take().unwrap());
            pending.sender = blocked._old.0.take();
            blocked._old.0 = sender;
        }
        shutdown
            .install(&source.app.sender.as_ref().unwrap().0)
            .unwrap();
        if !commit {
            let message = match stage {
                "offer" => advertisement(Some(yinz_types::render_negotiation::REVISION)),
                "poll" => ServerToClientMsg::UpdateRequest(update_client::Request {
                    token: "reply".into(),
                    request: update_client::ClientRequest::Poll {
                        token: "job".into(),
                    },
                }),
                _ => destination_frame(),
            };
            blocked.tx.as_ref().unwrap().send(Ok(message)).unwrap();
        }
        std::thread::scope(|scope| {
            let writer = &mut blocked;
            scope.spawn(move || {
                writer.wait();
                shutdown.drain(true);
            });
            if commit {
                source
                    .app
                    .handle_session_request(yinz_types::session_destination::Request {
                        token: "back".into(),
                        request: ClientRequest::Switch(SwitchRequest::Commit("back".into())),
                    })
                    .unwrap();
            } else {
                source.app.receive_switch(staged, Instant::now()).unwrap();
            }
        });
        assert_eq!(source.app.connection_id, id);
        assert!(
            source.app.exit_requested
                && source.app.sender.is_none()
                && source.app.pending_switch.is_none()
        );
        assert!(matches!(
            nix::sys::socket::send(
                std::os::fd::AsRawFd::as_raw_fd(&blocked.socket),
                &[1],
                nix::sys::socket::MsgFlags::MSG_DONTWAIT
            ),
            Err(nix::errno::Errno::EPIPE | nix::errno::Errno::ENOTCONN)
        ));
        source.finish();
    }
}

#[test]
fn blocked_parked_detach_leaves_time_for_a_healthy_peer() {
    let (mut source, _old) = parked_local();
    let (mut second, mut healthy) = parked_local();
    let mut next = second.app.parked.pop().unwrap();
    next.pending.id = 100;
    let _blocked = Blocked::new(&mut source.app.parked[0].pending);
    source.app.parked.push(next);
    source.app.release_run();
    source.app.release_run();
    assert_eq!(healthy.recv(), ClientToServerMsg::ClientExited);
    assert!(healthy.receiver.recv_client_msg().msg().is_none());
    second.finish();
}

fn occlude(source: &mut Source, occluded: bool) {
    source
        .app
        .event(WindowEvent::Occluded(occluded), || panic!())
        .unwrap();
}

#[test]
fn window_visibility_is_sent_to_the_session_a_switch_shows_or_returns_to() {
    let mut source = Source::local();
    bookmark_key(&mut source, "b");
    // This session did not select the feature, and hears nothing.
    occlude(&mut source, true);
    let first = move_to_next(&mut source);
    let hidden = ClientToServerMsg::WindowVisibility { visible: false };
    assert_eq!(source.peer.recv(), hidden);
    source.assert_live();
    bookmark_key(&mut source, "b");

    bookmark_key(&mut source, "1");
    assert_eq!(source.app.session_label(), "source");
    let mut first = first;
    assert_eq!(
        first.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    let mut next = source.follow(first);
    assert_eq!(next.recv(), ClientToServerMsg::HostTerminalParked);
    occlude(&mut source, false);

    // The parked session still took the window as hidden.
    bookmark_key(&mut source, "2");
    assert_eq!(source.app.session_label(), "next");
    assert_eq!(
        next.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    let shown = ClientToServerMsg::WindowVisibility { visible: true };
    assert_eq!(next.recv(), shown);
    source.follow(next);
    source.finish();
}

#[test]
fn window_visibility_is_sent_again_after_a_reconnect() {
    const TEST: &str =
        "window::tests::session_commit::window_visibility_is_sent_again_after_a_reconnect";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut source = Source::on_host(TEST, Mode::Relay, &replacements);
    occlude(&mut source, true);
    let _first = source.reconnect(TEST, &replacements);
    let hidden = ClientToServerMsg::WindowVisibility { visible: false };
    assert_eq!(source.peer.recv(), hidden);

    // Shown while there is no connection, so the new one has nothing to hear.
    source.app.lose_connection("lost".into(), Instant::now());
    occlude(&mut source, false);
    let _second = source.reconnect_lost(TEST, &replacements);
    source.assert_live();
    source.finish();
}
