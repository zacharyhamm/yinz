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
            let mut source = Source::local();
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
            peer.opened(&source.app.paints);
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
            let (mut peer, _) = local.open(source);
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
            let settings = source.app.remote_settings();
            let teardown = Teardown::hold(&mut source.app);
            let mut next = Next::prepare(&mut source, to, TEST);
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
                    "the session closed the connection before the window could use it".into(),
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
        ClientToServerMsg::ClientExited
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
/// its end here, so the wait runs to its limit. It starts after the gate opens, and the run does not
/// end, so a slow machine only makes it longer.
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
        let (_old, _next) = moved(&mut source, next);
        assert!(source.forward().unwrap().alive());

        let started = Instant::now();
        teardown.gate.open();
        source.app.teardowns.join();
        let waited = started.elapsed();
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
        matches!(press, ClientToServerMsg::Action { .. }),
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
        use update_client::{ClientReply, ClientRequest, ParticipantRequest};
        let publish = ParticipantRequest::Publish {
            operation: self.operation.clone(),
        };
        Self::send(source, "publish", ClientRequest::Participant(publish));
        assert_eq!(Self::reply(source).result, Ok(ClientReply::Pending));
        let end = Instant::now() + default_timeout();
        loop {
            let poll = ClientRequest::Poll {
                token: "publish".into(),
            };
            Self::send(source, "poll", poll);
            match Self::reply(source).result {
                Ok(ClientReply::Pending) => {},
                published => break assert!(published.is_ok(), "{published:?}"),
            }
            assert!(Instant::now() < end, "the publication never finished");
            std::thread::park_timeout(Duration::from_millis(5));
        }
        let restart = ClientRequest::Restart {
            native: Some(update_client::NativeRestart { record: None }),
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            executable: self.executable.clone(),
            target: SessionConnection {
                name: Some(name.into()),
                ..Default::default()
            },
        };
        Self::send(source, "restart", restart);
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
        source.app.exec = refuse_exec;
        let (unused, _) = std::os::unix::net::UnixStream::pair().unwrap();
        let session = session_end(source.follow(RemotePeer::new(unused)), true);
        let launch = update_client::ClientRequest::NativeLaunch {
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            grant: NativeGrant {
                revision: NATIVE_RESUME_REVISION,
                operation: self.operation.clone(),
                source_client: ORIGINAL,
                claim: NativeClaim {
                    attempt: uuid::Uuid::new_v4(),
                    generation: 1,
                    destination: yinz_types::session_update::ServerIdentity {
                        server_pid: 1,
                        server_instance: "session-commit-destination".into(),
                    },
                },
            },
        };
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
