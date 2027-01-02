//! A switch that the session's palette has the window prepare: opened beside the session on
//! screen, held on its first frame, and released by everything but a commit, which
//! [`super::session_commit`] tests. Requests and answers cross the source's socket.
use super::remote_switch::{
    assert_detached_silently, frame, launch_settings, negotiate, Held, Source, Teardown,
};
use super::*;
use crate::prepared_tests::{stub_ssh, Mode};
use crate::window::local_entry_test::route;
use crate::window::recovery::RecoveryEvent;
use std::sync::atomic::{AtomicBool, Ordering};
use yinz_client::remote_sessions::RemoteTarget;
use yinz_test_support::default_timeout;
use yinz_types::data::BareKey;
use yinz_types::render_negotiation as caps;
use yinz_types::session_destination::{
    ClientReply, ClientRequest, Destination, Request, SwitchRequest, SwitchTarget,
};

pub(super) type Answer = Result<ClientReply, String>;

const GONE: &str = "Session switch is no longer pending";
const PENDING: &str = "A session switch is already pending";

/// Send `request` as the source does, and return the window's answer.
pub(super) fn ask(source: &mut Source, request: ClientRequest) -> Answer {
    let answered = Arc::new(AtomicBool::new(false));
    let seen = answered.clone();
    source.app.requests.hooks.encoder =
        Some(Arc::new(move |_| seen.store(true, Ordering::Release)));
    let token = format!("{request:?}");
    source.peer.send(ServerToClientMsg::SessionRequest(Request {
        token: token.clone(),
        request,
    }));
    source.pump("the answer", |_| answered.load(Ordering::Acquire));
    match source.peer.recv() {
        ClientToServerMsg::SessionReply(reply) => {
            assert_eq!(reply.token, token);
            reply.result
        },
        message => panic!("expected the answer to {token}, got {message:?}"),
    }
}

pub(super) fn target(destination: Destination, name: &str) -> SwitchTarget {
    SwitchTarget {
        destination,
        name: name.into(),
        saved: false,
    }
}

/// The saved session "next" on `destination`.
fn saved(destination: Destination) -> SwitchTarget {
    SwitchTarget {
        saved: true,
        ..target(destination, "next")
    }
}

pub(super) fn prepare(source: &mut Source, id: &str, target: SwitchTarget) -> Answer {
    let id = id.into();
    ask(
        source,
        ClientRequest::Switch(SwitchRequest::Prepare { id, target }),
    )
}

pub(super) fn status(source: &mut Source, id: &str) -> Answer {
    ask(
        source,
        ClientRequest::Switch(SwitchRequest::Status(id.into())),
    )
}

pub(super) fn cancel(source: &mut Source, id: &str) {
    let answer = ask(
        source,
        ClientRequest::Switch(SwitchRequest::Cancel(id.into())),
    );
    assert_eq!(answer, Ok(ClientReply::Complete));
}

fn cancel_all(source: &mut Source) {
    let answer = ask(source, ClientRequest::CancelAll);
    assert_eq!(answer, Ok(ClientReply::Complete));
}

pub(super) fn gone() -> Answer {
    Err(GONE.into())
}

/// Prepare a switch to a session over SSH, whose forward is held until [`Held::release`].
fn prepare_held(source: &mut Source, test: &str, id: &str, destination: Destination) -> Held {
    Held::over(test, |reattach| {
        route::answer_with(reattach);
        let answer = prepare(source, id, target(destination, "next"));
        assert_eq!(answer, Ok(ClientReply::Pending));
        source.app.pending_switch.as_ref().unwrap().id
    })
}

pub(super) fn other() -> Destination {
    Destination::Remote("other".into())
}

pub(super) fn remember_other(source: &Source) {
    yinz_runtime::remote_hosts::remember(source.app.paths.cache_dir(), "other").unwrap();
}

/// What the server sends to have the window switch by itself.
fn request_switch(source: &mut Source, name: &str) {
    source.peer.send(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection {
            name: Some(name.into()),
            ..Default::default()
        },
    });
    // The answer follows the switch in the same stream.
    assert_eq!(status(source, "barrier"), gone());
}

/// A session running on this machine. It answers probes, so nothing takes it for a stale socket,
/// and hands over the attachments it gets. Its thread accepts until the test process ends.
pub(super) struct LocalSession(
    pub(super) Receiver<(RemotePeer, yinz_types::input::cli_assets::CliAssets)>,
);

impl LocalSession {
    pub(super) fn start(source: &Source, name: &str) -> Self {
        let socket = source.app.paths.socket_dir().join(name);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (attach, attached) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut peer = RemotePeer::new(stream.unwrap());
                match peer.receiver.recv_client_msg().msg() {
                    Some((ClientToServerMsg::ConnStatus, _)) => peer.send(advertisement(None)),
                    Some((ClientToServerMsg::AttachClient { cli_assets, .. }, _)) => {
                        let _ = attach.send((peer, cli_assets));
                    },
                    message => panic!("unexpected opening {message:?}"),
                }
            }
        });
        Self(attached)
    }

    /// Take the session's end of the attachment the window staged.
    pub(super) fn open(
        &self,
        source: &mut Source,
    ) -> (RemotePeer, yinz_types::input::cli_assets::CliAssets) {
        source.pump("the switch to open", |app| {
            app.pending_switch
                .as_ref()
                .expect("the switch failed")
                .opening
                .is_none()
        });
        self.0.recv_timeout(default_timeout()).unwrap()
    }
}

/// [`negotiate`] for a local session, to which the window also offers shared media.
pub(super) fn negotiate_local(source: &mut Source, staged: &mut RemotePeer) {
    staged.send(advertisement(Some(caps::REVISION)));
    source.pump("the switch's offer", |app| {
        matches!(
            app.pending_switch.as_ref().unwrap().handshake,
            session::Handshake::Offered(..)
        )
    });
    let message = staged.recv();
    let ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)) = message else {
        panic!("expected the native offer, got {message:?}");
    };
    staged.send(ServerToClientMsg::NativeRenderResult(
        caps::Decision::Selected(offer.select(None).unwrap()),
    ));
    source.pump("the switch's selection", |app| {
        matches!(
            app.pending_switch.as_ref().unwrap().handshake,
            session::Handshake::Selected(..)
        )
    });
}

/// Send the destination's first frame and wait until the window holds it.
pub(super) fn draw(source: &mut Source, staged: &mut RemotePeer) {
    staged.send(destination_frame());
    source.pump("the held frame", ready);
}

fn ready(app: &App) -> bool {
    app.pending_switch
        .as_ref()
        .and_then(|pending| pending.prepare.as_ref())
        .expect("a prepared switch")
        .ready()
}

/// Prepare "next" on this machine until it is ready.
pub(super) fn local_ready(source: &mut Source, session: &LocalSession, id: &str) -> RemotePeer {
    let answer = prepare(source, id, target(Destination::Local, "next"));
    assert_eq!(answer, Ok(ClientReply::Pending));
    let (mut staged, _) = session.open(source);
    negotiate_local(source, &mut staged);
    draw(source, &mut staged);
    assert_eq!(status(source, id), Ok(ClientReply::Ready));
    staged
}

/// Prepare a session on "other" until it is ready.
fn ssh_ready(source: &mut Source, test: &str, id: &str) -> (Held, RemotePeer) {
    let held = prepare_held(source, test, id, other());
    let (mut staged, _) = held.open(source);
    negotiate(&mut source.app, &source.wakes, &mut staged);
    draw(source, &mut staged);
    assert_eq!(status(source, id), Ok(ClientReply::Ready));
    (held, staged)
}

/// The preparation `id` has come as far as `reply` says, and the source has the window to itself:
/// its keys, Esc among them, its frames, and nothing drawn over them.
pub(super) fn assert_undisturbed(source: &mut Source, id: &str, reply: ClientReply) {
    assert_eq!(status(source, id), Ok(reply));
    assert_eq!(source.overlay(), None);
    source.escape();
    source.assert_received(BareKey::Esc);
    source.assert_live();
    assert!(source.app.pending_switch.is_some());
}

/// No notice says how the preparation ended, and the source goes on.
pub(super) fn assert_released(source: &mut Source) {
    assert_eq!(source.app.switch_notice, None);
    source.assert_unswitched();
    assert_eq!(source.overlay(), None);
}

#[test]
fn a_prepared_switch_waits_on_its_first_frame_beside_a_working_session() {
    const TEST: &str = "window::tests::session_requests::a_prepared_switch_waits_on_its_first_frame_beside_a_working_session";
    if stub_ssh() {
        return;
    }
    for (remote_window, destination) in [
        (false, Destination::Local),
        (true, Destination::Local),
        (false, other()),
        (true, Destination::CurrentServer),
    ] {
        let mut source = if remote_window {
            let mut source = Source::remote(TEST, Mode::Relay, &Replacements::default());
            source.app.opts.remote = Some("host".into());
            source.app.updates = Some(Updates::new(None));
            source
        } else {
            Source::local()
        };
        remember_other(&source);
        let teardown = Teardown::hold(&mut source.app);
        let session = LocalSession::start(&source, "next");
        let connection = source.app.connection_id;
        let name = source.app.args.session_name.clone();

        let held = if destination == Destination::Local {
            let answer = prepare(&mut source, "a", target(destination, "next"));
            assert_eq!(answer, Ok(ClientReply::Pending));
            None
        } else {
            let host = if remote_window { "host" } else { "other" };
            let held = prepare_held(&mut source, TEST, "a", destination);
            assert_eq!(route::asked()[0].0, host);
            Some(held)
        };
        assert_undisturbed(&mut source, "a", ClientReply::Pending);

        let mut staged = match &held {
            Some(held) => {
                let (mut staged, _) = held.open(&mut source);
                assert_undisturbed(&mut source, "a", ClientReply::Pending);
                negotiate(&mut source.app, &source.wakes, &mut staged);
                staged
            },
            None => {
                let (mut staged, assets) = session.open(&mut source);
                // A session on this machine is not a remote window's, whatever the window shows.
                assert_eq!(assets.native_participant.is_some(), remote_window);
                assert!(!assets.native_remote && assets.supports_session_requests);
                assert_undisturbed(&mut source, "a", ClientReply::Pending);
                negotiate_local(&mut source, &mut staged);
                staged
            },
        };
        assert_undisturbed(&mut source, "a", ClientReply::Pending);
        draw(&mut source, &mut staged);
        assert_undisturbed(&mut source, "a", ClientReply::Ready);

        // Later output waits in the reader's queue. Its wakes read none of it.
        for seq in 10..=13 {
            staged.send(frame(seq));
        }
        let id = source.app.pending_switch.as_ref().unwrap().id;
        for _ in 0..READER_QUEUE_CAPACITY {
            while source.wakes.recv_timeout(default_timeout()).unwrap() != id {}
            deliver_wake(&mut source.app, id);
        }
        if held.is_some() {
            teardown.wait(RecoveryEvent::ReaderWaitingForSpace(id));
        }
        assert_undisturbed(&mut source, "a", ClientReply::Ready);
        assert_eq!(source.app.connection_id, connection);
        assert_eq!(source.app.args.session_name, name);
        let queued = source.app.pending_switch.as_ref().unwrap();
        let queued: Vec<_> = queued.messages.retire().into_iter().flatten().collect();
        assert!(
            matches!(&queued[..], [
                ServerToClientMsg::RenderFrame { frame: first },
                ServerToClientMsg::RenderFrame { frame: second },
            ] if [first, second].map(|frame| {
                yinz_types::structured_render::decode(frame).unwrap().header().seq
            }) == [10, 11]),
            "{queued:?}"
        );

        cancel(&mut source, "a");
        assert_detached_silently(&teardown, &mut staged);
        teardown.gate.open();
        assert_released(&mut source);
        source.app.teardowns.join();
        if let Some(held) = held {
            held.assert_released();
        }
        source.finish();
    }
}

#[test]
fn a_failed_preparation_gives_its_reason_to_a_status_and_shows_no_notice() {
    const TEST: &str = "window::tests::session_requests::a_failed_preparation_gives_its_reason_to_a_status_and_shows_no_notice";
    if stub_ssh() {
        return;
    }
    fn assert_failed(source: &mut Source, id: &str, reason: &str) {
        source.pump("the failure", |app| app.pending_switch.is_none());
        for _ in 0..2 {
            let failure = status(source, id).unwrap_err();
            assert!(failure.contains(reason), "{failure}");
        }
        assert_eq!(status(source, "unrelated"), gone());
        assert_released(source);
    }
    let mut source = Source::local();
    remember_other(&source);
    route::answer_with(Arc::new(|name, _, _| {
        Err(anyhow!("Session {name:?} was not found on other"))
    }));
    let answer = prepare(&mut source, "refused", target(other(), "next"));
    assert_eq!(answer, Ok(ClientReply::Pending));
    assert_failed(
        &mut source,
        "refused",
        "Session \"next\" was not found on other",
    );

    // Nobody cancelled the failed one. It does not block the next, which replaces it.
    let held = prepare_held(&mut source, TEST, "ended", other());
    assert_eq!(status(&mut source, "refused"), gone());
    let (mut staged, _) = held.open(&mut source);
    staged.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    // Not the server's farewell: the session may still run.
    let closed = "the session closed the connection before the window could use it";
    assert_failed(&mut source, "ended", closed);
    assert_eq!(status(&mut source, "ended"), Err(closed.into()));
    source.app.teardowns.join();
    held.assert_released();

    // An error says what failed.
    let held = prepare_held(&mut source, TEST, "broken", other());
    let (mut staged, _) = held.open(&mut source);
    staged.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error("no space for a session".into()),
    });
    assert_failed(&mut source, "broken", "no space for a session");
    source.app.teardowns.join();
    held.assert_released();

    // Neither a session that is gone, though saved, nor one that left its socket is started.
    let saved = source.app.paths.session_layout_cache_file(&"next".into());
    std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
    std::fs::write(&saved, "layout { pane; }\n").unwrap();
    let sockets = source.app.paths.socket_dir().to_owned();
    for stale in [false, true] {
        if stale {
            std::fs::create_dir_all(&sockets).unwrap();
            drop(std::os::unix::net::UnixListener::bind(sockets.join("next")).unwrap());
        }
        let answer = prepare(&mut source, "gone", target(Destination::Local, "next"));
        assert_eq!(answer, Ok(ClientReply::Pending));
        assert_failed(&mut source, "gone", "could not connect to session \"next\"");
        let left = std::fs::read_dir(&sockets).map_or(0, |sockets| sockets.count());
        assert_eq!(left, usize::from(stale), "a server was started");
    }
    cancel(&mut source, "unrelated");
    assert_ne!(status(&mut source, "gone"), gone());
    cancel(&mut source, "gone");
    assert_eq!(status(&mut source, "gone"), gone());
    source.finish();
}

#[test]
fn a_cancel_releases_its_own_preparation_and_the_next_one_works() {
    const TEST: &str = "window::tests::session_requests::a_cancel_releases_its_own_preparation_and_the_next_one_works";
    if stub_ssh() {
        return;
    }
    let mut source = Source::local();
    remember_other(&source);
    let session = LocalSession::start(&source, "next");
    for all in [false, true] {
        let stop = |source: &mut Source| {
            if all {
                cancel_all(source);
            } else {
                cancel(source, "a");
            }
            assert_eq!(status(source, "a"), gone());
        };
        let teardown = Teardown::open(&mut source.app);
        let opening = prepare_held(&mut source, TEST, "a", other());
        cancel(&mut source, "unrelated");
        assert_eq!(status(&mut source, "a"), Ok(ClientReply::Pending));
        stop(&mut source);
        assert_released(&mut source);
        opening.release();
        source.app.teardowns.join();
        opening.assert_released();
        assert!(teardown.saw(RecoveryEvent::WorkerJoined(opening.id)));

        let teardown = Teardown::hold(&mut source.app);
        let (held, mut staged) = ssh_ready(&mut source, TEST, "a");
        cancel(&mut source, "unrelated");
        assert_eq!(status(&mut source, "a"), Ok(ClientReply::Ready));
        stop(&mut source);
        assert_detached_silently(&teardown, &mut staged);
        teardown.gate.open();
        assert_released(&mut source);
        source.app.teardowns.join();
        held.assert_released();
        teardown.wait(RecoveryEvent::ReaderFinished(held.id));

        let mut staged = local_ready(&mut source, &session, "a");
        stop(&mut source);
        assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));
        assert_released(&mut source);
    }
    source.finish();
}

#[test]
fn one_switch_is_staged_at_a_time_whoever_asked_for_it() {
    let mut source = Source::local();
    let next = LocalSession::start(&source, "next");
    let third = LocalSession::start(&source, "third");
    let assert_refused = |source: &mut Source| {
        let staged = source.app.pending_switch.as_ref().unwrap().id;
        for saved in [false, true] {
            let target = SwitchTarget {
                saved,
                ..target(Destination::Local, "third")
            };
            assert_eq!(prepare(source, "b", target), Err(PENDING.into()));
            assert_eq!(status(source, "b"), gone());
        }
        assert_eq!(source.app.pending_switch.as_ref().unwrap().id, staged);
    };
    let answer = prepare(&mut source, "a", target(Destination::Local, "next"));
    assert_eq!(answer, Ok(ClientReply::Pending));
    assert_refused(&mut source);
    let (mut staged, _) = next.open(&mut source);
    negotiate_local(&mut source, &mut staged);
    draw(&mut source, &mut staged);
    assert_refused(&mut source);

    // The server's own switch is ignored meanwhile, and works once the preparation is gone.
    let id = source.app.next_connection_id;
    request_switch(&mut source, "third");
    assert_eq!(source.app.next_connection_id, id);
    assert_undisturbed(&mut source, "a", ClientReply::Ready);
    cancel(&mut source, "a");
    assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));
    request_switch(&mut source, "third");
    const OPENING: &str = "Esc cancels\nOpening: third\nInput: source";
    source.assert_notice(OPENING);
    assert_refused(&mut source);

    // A palette that closes cancels what it prepared, not what it had the server do.
    cancel_all(&mut source);
    let (mut staged, _) = third.open(&mut source);
    assert_eq!(source.app.pending_switch.as_ref().unwrap().id, id);
    source.assert_notice(OPENING);
    source.escape();
    assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));
    assert_released(&mut source);
    source.finish();
}

#[test]
fn a_preparation_ends_at_its_deadline_and_the_next_one_works() {
    const TEST: &str = "window::tests::session_requests::a_preparation_ends_at_its_deadline_and_the_next_one_works";
    if stub_ssh() {
        return;
    }
    fn expire(source: &mut Source, reason: &str) {
        let deadline = source.app.pending_switch.as_ref().unwrap().deadline;
        let before = deadline - Duration::from_millis(1);
        source.app.recovery_tick(before, SystemTime::now());
        assert!(source.app.pending_switch.is_some());
        source.app.recovery_tick(deadline, SystemTime::now());
        let failure = status(source, "a").unwrap_err();
        assert!(failure.contains(reason), "{failure}");
        assert_released(source);
    }
    const UNCOMMITTED: &str = "was ready, but was not committed in time";
    let mut source = Source::local();
    remember_other(&source);
    let session = LocalSession::start(&source, "next");
    for _ in 0..2 {
        let answer = prepare(&mut source, "a", target(Destination::Local, "next"));
        assert_eq!(answer, Ok(ClientReply::Pending));
        let deadline = source.app.pending_switch.as_ref().unwrap().deadline;
        assert!(deadline <= Instant::now() + FIRST_FRAME_TIMEOUT);
        let (mut staged, _) = session.open(&mut source);
        expire(&mut source, "did not answer its native attachment");
        assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));
        let mut staged = local_ready(&mut source, &session, "a");
        expire(&mut source, UNCOMMITTED);
        assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));
    }

    let teardown = Teardown::open(&mut source.app);
    let held = prepare_held(&mut source, TEST, "a", other());
    expire(
        &mut source,
        "opening other / next timed out after 85s while preparing its forward",
    );
    held.release();
    source.app.teardowns.join();
    held.assert_released();
    let (held, _staged) = ssh_ready(&mut source, TEST, "a");
    expire(&mut source, UNCOMMITTED);
    source.app.teardowns.join();
    held.assert_released();
    teardown.wait(RecoveryEvent::ReaderFinished(held.id));
    source.finish();
}

/// The palette of an older server shows a refusal to prepare a saved session, whatever its reason,
/// unless the session was chosen from the list of saved ones. `native_switch.rs` restores one
/// through real servers.
#[test]
fn a_saved_session_of_this_machine_is_restored_by_the_window() {
    let mut source = Source::local();
    remember_other(&source);
    for destination in [Destination::Local, other()] {
        let refusal = prepare(&mut source, "a", saved(destination)).unwrap_err();
        assert!(refusal.contains("of the current server"), "{refusal}");
        assert!(source.app.pending_switch.is_none());
        assert_eq!(status(&mut source, "a"), gone());
    }

    // The window reads the checkpoint, which an attachment to a running session does not. This one
    // is broken, so no server starts.
    let checkpoint = source.app.paths.session_layout_cache_file(&"next".into());
    std::fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
    std::fs::write(&checkpoint, "layout {").unwrap();
    let answer = prepare(&mut source, "a", saved(Destination::CurrentServer));
    assert_eq!(answer, Ok(ClientReply::Pending));
    source.pump("the failure", |app| app.pending_switch.is_none());
    let failure = status(&mut source, "a").unwrap_err();
    assert!(
        failure.contains("load native session checkpoint"),
        "{failure}"
    );
    assert_released(&mut source);

    // It is held like any other. Someone else has restored this one meanwhile.
    let session = LocalSession::start(&source, "next");
    let answer = prepare(&mut source, "a", saved(Destination::CurrentServer));
    assert_eq!(answer, Ok(ClientReply::Pending));
    let (mut staged, _) = session.open(&mut source);
    assert_undisturbed(&mut source, "a", ClientReply::Pending);
    negotiate_local(&mut source, &mut staged);
    draw(&mut source, &mut staged);
    assert_undisturbed(&mut source, "a", ClientReply::Ready);
    cancel(&mut source, "a");
    assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));
    assert_released(&mut source);
    assert!(route::asked().is_empty());
    source.finish();
}

/// The host restores it, as for a switch that the server requests, over a connection with the
/// settings that the window connected with. A commit keeps the window on that host.
#[test]
fn a_saved_session_of_the_windows_host_is_restored_there() {
    const TEST: &str =
        "window::tests::session_requests::a_saved_session_of_the_windows_host_is_restored_there";
    if stub_ssh() {
        return;
    }
    let mut source = Source::on_host(TEST, Mode::Relay, &Replacements::default());
    let held = Held::over(TEST, |forward| {
        route::prepare_with(&source.app, move |_, _, deadline, cancelled| {
            forward("next", cancelled, deadline)
        });
        let answer = prepare(&mut source, "a", saved(Destination::CurrentServer));
        assert_eq!(answer, Ok(ClientReply::Pending));
        source.app.pending_switch.as_ref().unwrap().id
    });
    assert_undisturbed(&mut source, "a", ClientReply::Pending);
    let (mut staged, _) = held.open(&mut source);
    let restored = RemoteTarget::Create("next".into());
    assert_eq!(
        route::prepare_asked(&source.app),
        [("host".to_owned(), restored, launch_settings())]
    );
    assert!(route::asked().is_empty());
    negotiate(&mut source.app, &source.wakes, &mut staged);
    draw(&mut source, &mut staged);
    assert_undisturbed(&mut source, "a", ClientReply::Ready);

    let commit = ClientRequest::Switch(SwitchRequest::Commit("a".into()));
    assert_eq!(ask(&mut source, commit), Ok(ClientReply::Complete));
    assert_eq!(source.app.connection_id, held.id);
    assert!(matches!(&source.app.endpoint,
        session::Endpoint::Forwarded(Some(host)) if host == "host"));
    assert!(source.app.pending_switch.is_none() && source.app.recovery.is_some());
    // The commit told it the window's focus and geometry, the grid last.
    while !matches!(staged.recv(), ClientToServerMsg::TerminalResize { .. }) {}
    source.follow(staged);
    source.assert_live();
    source.finish();
}

#[test]
fn a_late_result_of_a_cancelled_request_changes_nothing() {
    const TEST: &str =
        "window::tests::session_requests::a_late_result_of_a_cancelled_request_changes_nothing";
    if stub_ssh() {
        return;
    }
    /// The result is published before this wake, which the window does not read.
    fn published(source: &Source) {
        let id = source.app.pending_switch.as_ref().unwrap().id;
        while source.wakes.recv_timeout(default_timeout()).unwrap() != id {}
    }
    let mut source = Source::local();
    remember_other(&source);
    let teardown = Teardown::open(&mut source.app);

    // The opening finishes once another request has the same id.
    let first = prepare_held(&mut source, TEST, "again", other());
    cancel(&mut source, "again");
    let second = prepare_held(&mut source, TEST, "again", other());
    first.release();
    teardown.wait(RecoveryEvent::WorkerJoined(first.id));
    deliver_wake(&mut source.app, first.id);
    assert_undisturbed(&mut source, "again", ClientReply::Pending);

    // It has finished, but the window learns so only after the cancel.
    second.release();
    published(&source);
    cancel(&mut source, "again");
    let answer = prepare(
        &mut source,
        "again",
        target(Destination::Local, "never-started"),
    );
    assert_eq!(answer, Ok(ClientReply::Pending));
    deliver_wake(&mut source.app, second.id);
    let failed = source.app.pending_switch.as_ref().unwrap().id;
    assert!(failed > second.id);

    // The same for a failure.
    published(&source);
    cancel(&mut source, "again");
    let last = prepare_held(&mut source, TEST, "again", other());
    deliver_wake(&mut source.app, failed);
    assert_undisturbed(&mut source, "again", ClientReply::Pending);
    let pending = source.app.pending_switch.as_ref().unwrap();
    assert_eq!(pending.id, last.id);
    let (_staged, _) = last.open(&mut source);

    source.finish();
    for held in [first, second, last] {
        held.assert_released();
    }
}

#[test]
fn a_target_the_window_cannot_prepare_is_refused_with_the_reason() {
    let mut source = Source::local();
    remember_other(&source);
    source.peer.send(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    let connection = source.app.next_connection_id;
    let mut assert_refused = |endpoint: session::Endpoint, target: SwitchTarget, reason: &str| {
        source.app.endpoint = endpoint;
        let refusal = prepare(&mut source, "a", target).unwrap_err();
        assert!(refusal.contains(reason), "{refusal}");
        assert!(source.app.pending_switch.is_none());
        assert_eq!(status(&mut source, "a"), gone());
        assert_eq!(source.app.next_connection_id, connection);
    };
    let forwarded = |host: &str| session::Endpoint::Forwarded(Some(host.into()));
    let remote = |host: &str| Destination::Remote(host.into());
    let local = session::Endpoint::Local;
    let current = Destination::CurrentServer;
    const ATTACHED: &str = "Already attached to this session";
    const UNREACHABLE: &str = "does not know the SSH host";
    for (endpoint, destination, name, reason) in [
        (local.clone(), Destination::Local, "", "cannot be empty"),
        (local.clone(), Destination::Local, "a/b", "cannot contain"),
        (local.clone(), other(), "a\nb", "control characters"),
        (local.clone(), remote("stranger"), "next", "not remembered"),
        (local.clone(), remote("-invalid"), "next", "not remembered"),
        // By the name it has now, whichever way the palette names its machine.
        (local.clone(), Destination::Local, "renamed", ATTACHED),
        (local.clone(), current.clone(), "renamed", ATTACHED),
        (forwarded("host"), current.clone(), "renamed", ATTACHED),
        (forwarded("host"), remote("host"), "renamed", ATTACHED),
        (
            session::Endpoint::Forwarded(None),
            current.clone(),
            "next",
            UNREACHABLE,
        ),
        (forwarded("-invalid"), current, "next", UNREACHABLE),
    ] {
        assert_refused(endpoint, target(destination, name), reason);
    }
    assert!(route::asked().is_empty());

    // The name it had is another session's now.
    source.app.endpoint = local;
    let answer = prepare(&mut source, "a", target(Destination::Local, "source"));
    assert_eq!(answer, Ok(ClientReply::Pending));
    cancel(&mut source, "a");
    source.app.hooks = None;
    let refusal = prepare(&mut source, "a", target(other(), "next")).unwrap_err();
    assert!(refusal.contains("without a way to reach SSH"), "{refusal}");
    assert_released(&mut source);
    source.finish();
}

#[test]
fn a_lost_source_an_error_window_and_the_end_of_the_run_release_a_preparation() {
    const TEST: &str = "window::tests::session_requests::a_lost_source_an_error_window_and_the_end_of_the_run_release_a_preparation";
    if stub_ssh() {
        return;
    }
    for end in ["lost source", "error window", "end of the run"] {
        let mut source = Source::remote(TEST, Mode::Relay, &Replacements::default());
        remember_other(&source);
        let teardown = Teardown::hold(&mut source.app);
        let (held, mut staged) = ssh_ready(&mut source, TEST, "a");
        match end {
            "lost source" => {
                source.app.lose_connection("lost".into(), Instant::now());
                assert!(source.app.recovering());
            },
            "error window" => source.app.enter_startup_error(anyhow!("broken")),
            _ => {
                // The run waits for the release, and only then may it happen.
                let gate = teardown.gate.clone();
                *source.app.teardowns.joining.lock().unwrap() = Some(Box::new(move || gate.open()));
                source.finish();
                held.assert_released();
                assert!(teardown.saw(RecoveryEvent::WorkerJoined(held.id)));
                continue;
            },
        }
        assert!(source.app.pending_switch.is_none(), "{end}");
        assert_detached_silently(&teardown, &mut staged);
        teardown.gate.open();
        source.app.teardowns.join();
        held.assert_released();
        source.finish();
    }
}

/// The palette is gone with the source, so the window says what became of the switch: once it has
/// reconnected, or in the error that it ends with.
#[test]
fn a_preparation_dropped_with_its_source_is_reported_by_the_window() {
    const TEST: &str = "window::tests::session_requests::a_preparation_dropped_with_its_source_is_reported_by_the_window";
    if stub_ssh() {
        return;
    }
    const DROPPED: &str = "Could not switch to host / next. Esc dismisses.\n\
                           The connection to the current session was lost while the switch was \
                           opening.";
    let replacements = Replacements::default();
    let mut source = Source::on_host(TEST, Mode::Relay, &replacements);
    let mut reconnected = Vec::new();
    for ready in [false, true] {
        let held = prepare_held(&mut source, TEST, "a", Destination::CurrentServer);
        if ready {
            let (mut staged, _) = held.open(&mut source);
            negotiate(&mut source.app, &source.wakes, &mut staged);
            staged.send(ServerToClientMsg::RenamedSession {
                name: "next".into(),
            });
            draw(&mut source, &mut staged);
        } else {
            held.release();
        }
        reconnected.push(source.reconnect(TEST, &replacements));
        source.assert_notice(DROPPED);
        assert_eq!(status(&mut source, "a"), gone());
        source.escape();
        assert_released(&mut source);
        source.app.teardowns.join();
        held.assert_released();
    }

    // One that was cancelled first, or that failed, was not dropped by the loss.
    let held = prepare_held(&mut source, TEST, "a", Destination::CurrentServer);
    cancel(&mut source, "a");
    held.release();
    let answer = prepare(
        &mut source,
        "b",
        target(Destination::Local, "never-started"),
    );
    assert_eq!(answer, Ok(ClientReply::Pending));
    source.pump("the failure", |app| app.pending_switch.is_none());
    reconnected.push(source.reconnect(TEST, &replacements));
    assert_released(&mut source);
    source.app.teardowns.join();
    held.assert_released();

    let held = prepare_held(&mut source, TEST, "a", Destination::CurrentServer);
    held.release();
    source.app.show_errors = true;
    let error = anyhow::Error::new(MalformedAttachment);
    let expected = format!(
        "the switch to host / next was dropped because the connection to its source was lost: \
         {error}"
    );
    source.app.fail_with(error, || panic!("the window exited"));
    assert!(source.app.pending_switch.is_none());
    let text = source.app.startup_error.as_deref().unwrap();
    assert!(text.contains(&expected), "{text}");
    source.app.teardowns.join();
    held.assert_released();
    source.finish();
}

/// The switch can replace the silent source, so its notice does not promise to send the typing. It
/// is the only notice: Esc goes to the session with it and without it.
#[test]
fn a_silent_source_says_that_typing_may_be_lost_while_a_switch_is_prepared() {
    const TEST: &str = "window::tests::session_requests::a_silent_source_says_that_typing_may_be_lost_while_a_switch_is_prepared";
    if stub_ssh() {
        return;
    }
    const SWITCHING: &str = "Typing may be lost: a switch is opening.";
    let mut source = Source::remote(TEST, Mode::Tunnel, &Replacements::default());
    let held = prepare_held(&mut source, TEST, "a", Destination::CurrentServer);
    let mut staged = None;
    for reply in [ClientReply::Pending, ClientReply::Ready] {
        if reply == ClientReply::Ready {
            let (mut peer, _) = held.open(&mut source);
            negotiate(&mut source.app, &source.wakes, &mut peer);
            draw(&mut source, &mut peer);
            staged = Some(peer);
        }
        assert_undisturbed(&mut source, "a", reply.clone());
        source.report("contact-lost");
        source.assert_contact_notice(SWITCHING);
        source.key(Key::Character("k".into()));
        source.escape();
        source.assert_received(BareKey::Char('k'));
        source.assert_received(BareKey::Esc);
        assert_eq!(source.app.pending_switch.as_ref().unwrap().id, held.id);
        source.report("contact-restored");
        assert_undisturbed(&mut source, "a", reply);
    }
    source.report("contact-lost");
    source.assert_contact_notice(SWITCHING);
    cancel(&mut source, "a");
    source.assert_contact_notice("Typing will be sent when the link returns.");
    source.report("contact-restored");
    assert_released(&mut source);
    source.app.teardowns.join();
    held.assert_released();
    drop(staged);
    source.finish();
}

/// A preparation of a running session on the window's own host connects as the window did, but only
/// attaches. The switch that the server requests creates or restores a session there.
#[test]
fn a_preparation_on_the_windows_host_only_attaches_with_the_settings_it_connected_with() {
    const TEST: &str = "window::tests::session_requests::a_preparation_on_the_windows_host_only_attaches_with_the_settings_it_connected_with";
    if stub_ssh() {
        return;
    }
    let mut source = Source::on_host(TEST, Mode::Relay, &Replacements::default());
    remember_other(&source);
    let host = Destination::Remote("host".into());
    let configured = source.app.remote_settings();
    for (destination, asked) in [
        (Destination::CurrentServer, ("host", launch_settings())),
        (host, ("host", launch_settings())),
        (other(), ("other", configured)),
    ] {
        let held = prepare_held(&mut source, TEST, "a", destination);
        assert_eq!(route::asked(), [(asked.0.to_owned(), asked.1)]);
        // The window has one switch at a time, so this one is not opened.
        request_switch(&mut source, "next");
        assert_eq!(source.app.pending_switch.as_ref().unwrap().id, held.id);
        held.release();
        cancel(&mut source, "a");
        assert_released(&mut source);
        source.app.teardowns.join();
        held.assert_released();
    }
    request_switch(&mut source, "next");
    source.pump("the refusal", |app| app.pending_switch.is_none());
    let created = RemoteTarget::Create("next".into());
    assert_eq!(
        route::prepare_asked(&source.app),
        [("host".to_owned(), created, launch_settings())]
    );
    assert!(route::asked().is_empty());
    let notice = source.app.switch_notice.take().unwrap();
    assert!(
        notice.starts_with("Could not switch to host / next."),
        "{notice}"
    );
    source.finish();
}

#[test]
fn a_new_search_ends_neither_a_preparation_nor_its_failure() {
    fn search(source: &mut Source, id: &str) {
        let answer = ask(source, ClientRequest::Inventory(id.into()));
        assert!(
            matches!(answer, Ok(ClientReply::Inventory(_))),
            "{answer:?}"
        );
    }
    fn fail(source: &mut Source) -> Answer {
        let answer = prepare(source, "b", target(Destination::Local, "never-started"));
        assert_eq!(answer, Ok(ClientReply::Pending));
        source.pump("the failure", |app| app.pending_switch.is_none());
        let failure = status(source, "b");
        assert!(failure
            .as_ref()
            .is_err_and(|error| error.contains("never-started")));
        failure
    }
    let mut source = Source::local();
    let session = LocalSession::start(&source, "next");
    search(&mut source, "first");
    let mut staged = local_ready(&mut source, &session, "a");
    search(&mut source, "second");
    cancel(&mut source, "second");
    assert_undisturbed(&mut source, "a", ClientReply::Ready);
    cancel(&mut source, "a");
    assert!(matches!(staged.recv(), ClientToServerMsg::ClientExited));

    let failure = fail(&mut source);
    search(&mut source, "third");
    cancel(&mut source, "third");
    assert_eq!(status(&mut source, "b"), failure);
    cancel_all(&mut source);
    assert_eq!(status(&mut source, "b"), gone());
    assert_eq!(fail(&mut source), failure);
    source.app.requests.detach();
    assert_eq!(status(&mut source, "b"), gone());
    source.finish();
}

/// An earlier notice covers the pane and takes the next Esc, so a preparation takes it down, as a
/// switch that the server requests does. One that is refused leaves it.
#[test]
fn a_preparation_takes_down_an_earlier_notice() {
    let mut source = Source::local();
    let _session = LocalSession::start(&source, "next");
    // This window cannot switch on its server, so the request leaves a notice.
    source.app.endpoint = session::Endpoint::Forwarded(None);
    request_switch(&mut source, "third");
    let notice = source.app.switch_notice.clone().unwrap();
    assert!(notice.contains("Could not switch to third"), "{notice}");
    let answer = prepare(&mut source, "a", target(Destination::Local, "a/b"));
    assert!(answer.is_err());
    source.assert_notice(&notice);

    let answer = prepare(&mut source, "a", target(Destination::Local, "next"));
    assert_eq!(answer, Ok(ClientReply::Pending));
    assert_undisturbed(&mut source, "a", ClientReply::Pending);
    cancel(&mut source, "a");
    assert_released(&mut source);
    source.finish();
}

fn listing(source: &mut Source, id: &str, host: &str) -> Answer {
    ask(
        source,
        ClientRequest::Switch(SwitchRequest::ListRemote {
            id: id.into(),
            host: host.into(),
        }),
    )
}

fn listing_key(source: &mut Source, approve: bool, synthetic: bool, repeat: bool) {
    use winit::keyboard::KeyCode;
    let (key, modifiers, code) = if approve {
        (
            NamedKey::Enter,
            ModifiersState::CONTROL | ModifiersState::SHIFT,
            KeyCode::Enter,
        )
    } else {
        (NamedKey::Escape, ModifiersState::empty(), KeyCode::Escape)
    };
    source
        .app
        .dispatch_key(
            PhysicalKey::Code(code),
            ElementState::Pressed,
            synthetic,
            repeat,
            &keyboard::Press::new(Key::Named(key), modifiers),
            Instant::now(),
        )
        .unwrap();
}

fn listing_fixture(source: &mut Source) -> yinz_test_support::SyncedFixture {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    yinz_test_support::write_warm_script(
        &root.path().join("ssh"),
        r#"
for arg do
    if [ "$next" = host ]; then host=$arg; break; fi
    if [ "$arg" = -- ]; then next=host; fi
done
echo "$host" >> "$PATH/starts"
exec /bin/cat "$PATH/response"
"#,
    );
    source.app.inventory_env = Arc::new(yinz_types::envs::EnvironmentVariables::from_data(
        [("PATH".into(), root.path().display().to_string())].into(),
    ));
    root
}

fn respond(root: &yinz_test_support::SyncedFixture, sessions: serde_json::Value) {
    let body = serde_json::json!({"yinz_version":"test",
            "contract_version":yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION,
            "bootstrap_version":yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION,"sessions":sessions});
    std::fs::write(root.path().join("response"), body.to_string()).unwrap();
}

fn prompt(source: &mut Source, id: &str, host: &str) {
    assert!(
        matches!(listing(source, id, host), Ok(ClientReply::RemoteSessions { id: got, host: alias, entries })
        if got == id && alias == host && entries.len() == 1 && entries[0].name.is_none()
        && entries[0].status == "loading…" && entries[0].destination == Destination::Remote(host.into()))
    );
    source.assert_notice(&format!("List sessions over SSH and allow switching to them?\n{host}\nCtrl+Shift+Enter allows  •  Esc refuses"));
    let scene = source.overlay().unwrap();
    source
        .app
        .frame_presented(Instant::now(), false, Some(&scene))
        .unwrap();
}

#[test]
fn only_a_fresh_local_approval_of_the_visible_host_can_start_ssh() {
    let mut source = Source::local();
    let root = listing_fixture(&mut source);
    for host in ["", "-option", "box\nother", " bad", "box;echo"] {
        assert!(listing(&mut source, "invalid", host).is_err());
        assert!(source.overlay().is_none());
    }
    prompt(&mut source, "cancel", "me@build");
    cancel(&mut source, "cancel");
    assert!(source.overlay().is_none());
    prompt(&mut source, "old", "other");
    assert!(listing(&mut source, "new", "me@build").is_ok());
    listing_key(&mut source, true, false, false);
    let tiny = source.app.switch_overlay((100, 50), (0, 0)).unwrap();
    source
        .app
        .frame_presented(Instant::now(), false, Some(&tiny))
        .unwrap();
    listing_key(&mut source, true, false, false);
    prompt(&mut source, "new", "me@build");
    listing_key(&mut source, true, true, false);
    listing_key(&mut source, true, false, true);
    listing_key(&mut source, false, false, false);
    assert!(listing(&mut source, "new", "me@build")
        .unwrap_err()
        .contains("refused"));
    prompt(&mut source, "again", "other");
    cancel_all(&mut source);
    assert_released(&mut source);
    source.finish();
    assert!(!root.path().join("starts").exists());
}

/// An app in Locked mode gets the window's shortcuts, but not the keys of the prompt.
#[test]
#[cfg(target_os = "linux")]
fn the_prompt_keeps_its_keys_over_an_app_in_locked_mode() {
    let mut source = Source::local();
    let root = listing_fixture(&mut source);
    let _app = super::updates::pane_apps::show_locked_app(&mut source);
    let paste = keyboard::Press::new(
        Key::Character("V".into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT,
    );
    source.app.key_pressed(&paste, false).unwrap();
    source.assert_received(BareKey::Char('V'));
    prompt(&mut source, "refused", "other");
    listing_key(&mut source, false, false, false);
    // The next message of the window is this answer, so the session got no key.
    assert!(listing(&mut source, "refused", "other")
        .unwrap_err()
        .contains("refused"));
    assert!(!root.path().join("starts").exists());
    respond(&root, serde_json::json!([]));
    let listed = approved_listing(&mut source, "allowed");
    assert!(
        matches!(&listed, Ok(ClientReply::RemoteSessions { entries, .. }) if entries.is_empty()),
        "{listed:?}"
    );
    source.finish();
}

fn approved_listing(source: &mut Source, id: &str) -> Answer {
    prompt(source, id, "other");
    listing_key(source, true, false, false);
    let end = Instant::now() + default_timeout();
    loop {
        let answer = listing(source, id, "other");
        if !matches!(&answer, Ok(ClientReply::RemoteSessions { entries, .. }) if entries.iter().any(|e| e.name.is_none()))
        {
            return answer;
        }
        assert!(Instant::now() < end);
    }
}

#[test]
fn retry_lists_only_for_this_window_and_prepares_only_returned_sessions() {
    const TEST: &str = "window::tests::session_requests::retry_lists_only_for_this_window_and_prepares_only_returned_sessions";
    if stub_ssh() {
        return;
    }
    let mut source = Source::local();
    let root = listing_fixture(&mut source);
    assert!(approved_listing(&mut source, "failure")
        .unwrap_err()
        .contains("failed"));
    assert_released(&mut source);
    respond(&root, serde_json::json!([]));
    assert_eq!(
        approved_listing(&mut source, "empty"),
        Ok(ClientReply::RemoteSessions {
            id: "empty".into(),
            host: "other".into(),
            entries: vec![]
        })
    );
    respond(
        &root,
        serde_json::json!([
            ["next", Duration::ZERO, "Running"],
            ["hidden", Duration::ZERO, "Denied"]
        ]),
    );
    assert!(
        matches!(approved_listing(&mut source, "retry"), Ok(ClientReply::RemoteSessions { id, host, entries })
        if id == "retry" && host == "other" && entries.len() == 1
            && entries[0].name.as_deref() == Some("next") && entries[0].destination == other())
    );
    assert_released(&mut source);
    let mut second = Source::local();
    second.app.paths = source.app.paths.clone();
    let second_root = listing_fixture(&mut second);
    for (window, destination, name) in [
        (&mut second, other(), "next"),
        (&mut source, Destination::Remote("elsewhere".into()), "next"),
    ] {
        assert!(prepare(window, "switch", target(destination, name))
            .unwrap_err()
            .contains("not remembered"));
    }
    assert!(prepare(&mut source, "switch", target(other(), "hidden"))
        .unwrap_err()
        .contains("not remembered"));
    assert!(ask(
        &mut source,
        ClientRequest::Switch(SwitchRequest::NewRemote {
            id: "create".into(),
            host: "other".into(),
            name: None,
        })
    )
    .unwrap_err()
    .contains("not remembered"));
    assert!(!second_root.path().join("starts").exists());
    second.finish();
    // Each completed listing waited for its own single SSH command to exit.
    assert_eq!(
        std::fs::read_to_string(root.path().join("starts")).unwrap(),
        "other\nother\nother\n"
    );
    cancel(&mut source, "retry");
    assert!(prepare(&mut source, "after", target(other(), "next"))
        .unwrap_err()
        .contains("not remembered"));
    assert_released(&mut source);

    approved_listing(&mut source, "select").unwrap();
    let (_held, _staged) = ssh_ready(&mut source, TEST, "switch");
    assert_eq!(
        ask(
            &mut source,
            ClientRequest::Switch(SwitchRequest::Commit("switch".into()))
        ),
        Ok(ClientReply::Complete)
    );
    assert_eq!(source.app.endpoint.machine(), other());
    let cache = source.app.paths.cache_dir().to_owned();
    assert!(yinz_runtime::remote_hosts::load(&cache).unwrap().is_empty());
    source
        .app
        .frame_presented(Instant::now(), false, None)
        .unwrap();
    assert_eq!(
        source
            .app
            .host_saves
            .get("other")
            .unwrap()
            .recv_timeout(default_timeout()),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert_eq!(yinz_runtime::remote_hosts::load(&cache).unwrap(), ["other"]);
    source.finish();
}

#[test]
fn embedded_fonts_show_distinct_ssh_destinations() {
    let mut source = Source::local();
    let root = listing_fixture(&mut source);
    let mut previous = None;
    for (host, displayed) in [
        ("build\u{30000}", r"build\u{30000}"),
        ("build\u{30001}", r"build\u{30001}"),
    ] {
        assert!(listing(&mut source, host, host).is_ok());
        source.assert_notice(&format!("List sessions over SSH and allow switching to them?\n{displayed}\nCtrl+Shift+Enter allows  •  Esc refuses"));
        let scene = source.overlay().unwrap();
        assert_ne!(previous.as_ref(), Some(&scene));
        previous = Some(scene);
        cancel(&mut source, host);
    }
    source.finish();
    assert!(!root.path().join("starts").exists());
}

#[test]
fn contact_warning_routes_escape_to_the_session_until_the_prompt_returns() {
    const TEST: &str = "window::tests::session_requests::contact_warning_routes_escape_to_the_session_until_the_prompt_returns";
    if stub_ssh() {
        return;
    }
    let mut source = Source::remote(TEST, Mode::Tunnel, &Replacements::default());
    let root = listing_fixture(&mut source);
    prompt(&mut source, "list", "other");
    source.report("contact-lost");
    source.assert_contact_notice("Typing will be sent when the link returns.");
    let warning = source.overlay().unwrap();
    source
        .app
        .frame_presented(Instant::now(), false, Some(&warning))
        .unwrap();
    listing_key(&mut source, false, false, false);
    source.assert_received(BareKey::Esc);
    source.report("contact-restored");
    prompt(&mut source, "list", "other");
    listing_key(&mut source, false, false, false);
    assert!(listing(&mut source, "list", "other")
        .unwrap_err()
        .contains("refused"));
    source.finish();
    assert!(!root.path().join("starts").exists());
}

#[test]
fn switching_from_a_displayed_host_remembers_the_next_only_after_presentation() {
    const TEST: &str = "window::tests::session_requests::switching_from_a_displayed_host_remembers_the_next_only_after_presentation";
    if stub_ssh() {
        return;
    }
    let mut source = Source::remote(TEST, Mode::Relay, &Replacements::default());
    // Keep the picker cache alive after the window and its fixture close.
    let (_cache, paths) = own_paths();
    source.app.paths = paths.clone();
    let hosts = || yinz_client::session_discovery::remembered_hosts(&paths, &Destination::Local);
    source
        .app
        .frame_presented(Instant::now(), false, None)
        .unwrap();
    assert_eq!(
        source.app.host_saves["host"].recv_timeout(default_timeout()),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert_eq!(hosts(), ["host"]);
    let root = listing_fixture(&mut source);
    respond(
        &root,
        serde_json::json!([["next", Duration::ZERO, "Running"]]),
    );
    approved_listing(&mut source, "select").unwrap();
    let (_held, _staged) = ssh_ready(&mut source, TEST, "switch");
    assert_eq!(
        ask(
            &mut source,
            ClientRequest::Switch(SwitchRequest::Commit("switch".into()))
        ),
        Ok(ClientReply::Complete)
    );
    assert_eq!(source.app.endpoint.machine(), other());
    assert_eq!(hosts(), ["host"]);
    assert!(!source.app.host_saves.contains_key("other"));
    source
        .app
        .frame_presented(Instant::now(), false, None)
        .unwrap();
    source.finish();
    assert_eq!(hosts(), ["host", "other"]);
}
