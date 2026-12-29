//! A successor admitted from #361's bound record (#257): consume and activate only on the
//! destination's authorized decisions, relinquish on refusal, silence or a newer attempt,
//! and fall back to an ordinary attachment before promotion.
use super::*;
use crate::window::successor::Stage;
use yinz_client::update::resume::{BoundRecord, Direction};
use yinz_types::update_client::{
    ClientReply, NativeClaim, NativeTransition, NativeTransitionDecision, NativeTransitionRefusal,
    NativeTransitionRequest,
};

struct Bound {
    _root: tempfile::TempDir,
    record: BoundRecord,
    path: PathBuf,
    grant: NativeGrant,
    operation: uuid::Uuid,
    original: yinz_types::data::ClientId,
}

impl Bound {
    /// The original, backup, marker and attempt entries with their contents.
    fn entries(&self) -> Vec<(String, Vec<u8>)> {
        let mut entries: Vec<_> = std::fs::read_dir(self.path.parent().unwrap())
            .map(|dir| {
                dir.filter_map(|entry| entry.ok())
                    .map(|entry| {
                        (
                            entry.file_name().to_string_lossy().into_owned(),
                            std::fs::read(entry.path()).unwrap_or_default(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        entries.sort();
        entries
    }

    /// A newer attempt from a recovery launcher, which fences the successor.
    fn supersede(&mut self) {
        let claim = NativeClaim {
            generation: self.grant.claim.generation + 1,
            ..self.grant.claim.clone()
        };
        self.record.authorize(Direction::Forward, &claim).unwrap();
    }
}

/// Run `exercise` with an App reopening from a verified bound input whose state names a
/// session served by `listener`.
fn with_bound(exercise: impl FnOnce(&mut App, Server, UnixListener, &mut Bound, &Wakes)) {
    with_bound_over(
        |local, socket| super::super::Transport::Local {
            stream: UdsStream::from(local).into(),
            socket,
        },
        exercise,
    );
}

/// [`with_bound`] over the transport `transport` builds from the provisional stream and the
/// session socket.
fn with_bound_over(
    transport: impl FnOnce(UnixStream, PathBuf) -> super::super::Transport,
    exercise: impl FnOnce(&mut App, Server, UnixListener, &mut Bound, &Wakes),
) {
    with_state(route::resume_state(), transport, exercise);
}

fn with_state(
    mut state: NativeResume,
    transport: impl FnOnce(UnixStream, PathBuf) -> super::super::Transport,
    exercise: impl FnOnce(&mut App, Server, UnixListener, &mut Bound, &Wakes),
) {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    state.grant = None;
    let route::BoundRoute {
        record,
        path,
        grant,
        input,
    } = route::bound_route(root.path(), &state);
    let socket = root.path().join("session");
    let listener = UnixListener::bind(&socket).unwrap();
    let (wake, wakes) = mpsc::channel();
    let config = Config {
        terminal: state.settings.clone(),
        ..Default::default()
    };
    let mut app = App::new(
        paths,
        TerminalArgs::default(),
        CliArgs::default(),
        (config, Options::default()),
        Arc::new(move |id| wake.send(id).is_ok()),
        Clipboard::in_memory,
    )
    .unwrap();
    let (local, remote) = UnixStream::pair().unwrap();
    let mut bound = Bound {
        operation: state.operation,
        original: state.source_client,
        _root: root,
        record,
        path,
        grant: grant.clone(),
    };
    app.install_reopen(
        state,
        grant,
        super::super::Record::Bound(input),
        transport(local, socket),
    );
    app.last_measured_geometry = Some(Geometry {
        cell: SizeInPixels {
            width: 8,
            height: 18,
        },
        grid: Size { cols: 30, rows: 10 },
    });
    exercise(&mut app, Server::new(remote), listener, &mut bound, &wakes);
}

/// Present, measure, apply the baseline and promote; then select and apply the promoted
/// attachment's first frame. Returns the promoted attachment's server side.
fn promote(
    app: &mut App,
    provisional: Server,
    listener: &UnixListener,
    bound: &Bound,
    wakes: &Wakes,
) -> Server {
    let (ordinary, assets) = promote_with(
        app,
        provisional,
        || listener.accept().unwrap().0,
        bound,
        wakes,
    );
    assert!(!assets.native_remote, "a local successor is not remote");
    assert_eq!(assets.over_ssh, Some(false));
    ordinary
}

/// [`promote`] with the promoted attachment's server side from `accept`; also returns the
/// promotion opening's assets.
fn promote_with(
    app: &mut App,
    mut provisional: Server,
    accept: impl FnOnce() -> UnixStream,
    bound: &Bound,
    wakes: &Wakes,
) -> (Server, yinz_types::input::cli_assets::CliAssets) {
    app.start_reopen().unwrap();
    let ClientToServerMsg::AttachClient { cli_assets, .. } = provisional.receive() else {
        panic!("expected the provisional opening");
    };
    assert_eq!(
        cli_assets.native_resume,
        Some(bound.grant.claim.clone()),
        "the successor presents the current attempt's claim"
    );
    let over_ssh = cli_assets.over_ssh;
    assert!(
        !cli_assets.supports_session_requests
            && !cli_assets.supports_remote_session_listing
            && !cli_assets.supports_reserved_local_bookmark,
        "the provisional attachment is not interactive"
    );
    provisional.send(ServerToClientMsg::NativeUpdateGrant(bound.grant.clone()));
    let measurement = wake_until(app, wakes, "measurement", |app| {
        app.reopen
            .as_ref()
            .and_then(|reopen| reopen.driver.as_ref())
            .and_then(|driver| driver.measured())
    });
    assert_eq!(
        provisional.control(),
        NativeControlKind::Measure(measurement)
    );
    let header = NativeBaselineHeader {
        grant: bound.grant.clone(),
        measurement,
        sequence: 1,
        receipt: uuid::Uuid::new_v4(),
        tab: yinz_types::internal_ids::TabId::new(1),
        pane: yinz_types::pane_id::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(2)),
    };
    provisional.send(ServerToClientMsg::NativeUpdateBaseline {
        header,
        frame: frame(30, 10, "BASELINE"),
    });
    wake_until(app, wakes, "promotion", |app| {
        app.reopen
            .as_ref()
            .is_some_and(|reopen| reopen.promoted)
            .then_some(())
    });
    let mut ordinary = Server::new(accept());
    let ClientToServerMsg::AttachClient { cli_assets, .. } = ordinary.receive() else {
        panic!("expected the ticketed opening");
    };
    assert_eq!(
        cli_assets.native_participant,
        Some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION),
        "the promoted successor is a participant"
    );
    assert_eq!(
        cli_assets.over_ssh, over_ssh,
        "both openings describe the same connection"
    );
    assert!(cli_assets.supports_session_requests && cli_assets.supports_remote_session_listing);
    assert!(cli_assets.supports_session_requests && cli_assets.supports_reserved_local_bookmark);
    ordinary.send(connected());
    let offer = ordinary.pump_until(app, "the render offer", |message| match message {
        ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)) => Some(offer),
        _ => None,
    });
    ordinary.send(ServerToClientMsg::NativeRenderResult(
        caps::Decision::Selected(offer.select(None).unwrap()),
    ));
    ordinary.send(ServerToClientMsg::RenderFrame {
        frame: frame(30, 10, "ORDINARY"),
    });
    (ordinary, cli_assets)
}

/// Pump until the successor asks for `transition`.
fn requested(app: &mut App, ordinary: &mut Server, bound: &Bound, transition: NativeTransition) {
    let request = ordinary.pump_until(app, "a transition request", |message| match message {
        ClientToServerMsg::NativeTransition(request) => Some(request),
        _ => None,
    });
    assert_eq!(
        request,
        NativeTransitionRequest {
            grant: bound.grant.clone(),
            transition,
        }
    );
}

fn decide(
    app: &mut App,
    ordinary: &mut Server,
    transition: NativeTransition,
    result: std::result::Result<(), NativeTransitionRefusal>,
    settled: impl Fn(&App) -> bool,
) {
    ordinary.send(ServerToClientMsg::NativeTransitionDecision(
        NativeTransitionDecision { transition, result },
    ));
    let end = Instant::now() + Duration::from_secs(30);
    while !settled(app) {
        app.receive_active_message(Instant::now(), || {});
        assert!(
            Instant::now() < end,
            "the decision was never applied: error={:?} messages={} startup={:?}",
            app.error.as_ref().map(|e| format!("{e:#}")),
            app.messages.is_some(),
            app.startup_error
        );
        std::thread::park_timeout(Duration::from_millis(2));
    }
}

fn stage(app: &App) -> Option<Stage> {
    app.successor.as_ref().map(|successor| successor.stage())
}

fn settled(app: &App) -> bool {
    matches!(stage(app), Some(Stage::Settled { .. }))
}

#[test]
fn native_successor_consumes_and_retires_only_after_an_authorized_consume() {
    with_bound(|app, provisional, listener, bound, wakes| {
        let before = bound.entries();
        assert_eq!(
            app.successor_readiness(&bound.operation.to_string(), bound.original),
            Ok(ClientReply::Pending),
            "readiness is pending until the promoted first frame"
        );
        let mut ordinary = promote(app, provisional, &listener, bound, wakes);
        requested(app, &mut ordinary, bound, NativeTransition::Consume);
        assert!(app.reopen.is_none(), "the promoted first frame was applied");
        assert_eq!(
            bound.entries(),
            before,
            "nothing is consumed before the decision"
        );
        assert_eq!(
            app.successor_readiness(&bound.operation.to_string(), bound.original),
            Ok(ClientReply::Resumed {
                operation: bound.operation.to_string(),
                source_client: bound.original,
            })
        );
        assert!(app
            .successor_readiness(&uuid::Uuid::new_v4().to_string(), bound.original)
            .is_err());
        decide(
            app,
            &mut ordinary,
            NativeTransition::Consume,
            Ok(()),
            settled,
        );
        assert_eq!(stage(app), Some(Stage::Settled { retired: true }));
        assert!(
            !bound.path.parent().unwrap().exists(),
            "a lease-free successor retires its record after consuming it"
        );
        assert!(app.error.is_none() && app.sender.is_some());
    });
}

#[test]
fn native_successor_refusals_relinquish_and_keep_every_entry() {
    for reason in [
        NativeTransitionRefusal::Retired,
        NativeTransitionRefusal::Detached,
        NativeTransitionRefusal::Superseded,
        NativeTransitionRefusal::Stage,
    ] {
        with_bound(|app, provisional, listener, bound, wakes| {
            let before = bound.entries();
            let mut ordinary = promote(app, provisional, &listener, bound, wakes);
            requested(app, &mut ordinary, bound, NativeTransition::Consume);
            decide(
                app,
                &mut ordinary,
                NativeTransition::Consume,
                Err(reason),
                settled,
            );
            assert_eq!(
                stage(app),
                Some(Stage::Settled { retired: false }),
                "{reason:?}"
            );
            assert_eq!(
                bound.entries(),
                before,
                "{reason:?} leaves the record intact"
            );
            // The record is not claimed any more: a newer attempt can take it.
            yinz_client::update::resume::discard_unclaimed(&bound.path)
                .map(|_| ())
                .or_else(|error| {
                    // Only a live claim refuses the discard.
                    assert_ne!(
                        yinz_client::update::resume::input_error(&error).map(|e| e.code()),
                        Some("busy"),
                        "{reason:?} must relinquish its claims"
                    );
                    Ok::<_, anyhow::Error>(())
                })
                .unwrap();
            assert!(
                app.error.is_none() && app.sender.is_some(),
                "the window stays an ordinary participant attachment"
            );
        });
    }
}

#[test]
fn native_successor_missing_decision_relinquishes() {
    with_bound(|app, provisional, listener, bound, wakes| {
        let before = bound.entries();
        let mut ordinary = promote(app, provisional, &listener, bound, wakes);
        requested(app, &mut ordinary, bound, NativeTransition::Consume);
        app.successor_tick(Instant::now() + Duration::from_secs(60));
        assert_eq!(stage(app), Some(Stage::Settled { retired: false }));
        // A late authorization is ignored: nothing is consumed without a held input.
        decide(
            app,
            &mut ordinary,
            NativeTransition::Consume,
            Ok(()),
            settled,
        );
        assert_eq!(bound.entries(), before);
    });
}

#[test]
fn native_successor_newer_attempt_fences_it_before_consume() {
    with_bound(|app, provisional, listener, bound, wakes| {
        let mut ordinary = promote(app, provisional, &listener, bound, wakes);
        requested(app, &mut ordinary, bound, NativeTransition::Consume);
        bound.supersede();
        let after = bound.entries();
        // An authorization that crosses the fence is refused by the successor's own check.
        decide(
            app,
            &mut ordinary,
            NativeTransition::Consume,
            Ok(()),
            settled,
        );
        assert_eq!(stage(app), Some(Stage::Settled { retired: false }));
        assert_eq!(
            bound.entries(),
            after,
            "the fenced successor consumed nothing"
        );
    });
}

#[test]
fn native_successor_stale_attempt_relinquishes_on_its_authority_poll() {
    with_bound(|app, provisional, listener, bound, wakes| {
        let mut ordinary = promote(app, provisional, &listener, bound, wakes);
        requested(app, &mut ordinary, bound, NativeTransition::Consume);
        bound.supersede();
        app.successor_tick(Instant::now() + Duration::from_secs(1));
        assert_eq!(stage(app), Some(Stage::Settled { retired: false }));
    });
}

#[test]
fn native_successor_budget_expiry_falls_back_without_consuming() {
    with_bound(|app, mut provisional, _listener, bound, _wakes| {
        let before = bound.entries();
        app.start_reopen().unwrap();
        provisional.receive();
        assert!(app.reopen_overdue(Instant::now() + super::super::BOUND_ADMIT_LIMIT));
        let mut exited = false;
        app.reopen_failed(Failure::Expired.into(), || exited = true);
        assert_eq!(provisional.control(), NativeControlKind::Cancel);
        assert!(app.reopen.is_none() && app.successor.is_none());
        assert_eq!(
            bound.entries(),
            before,
            "a bound record is never removed on failure"
        );
        assert_eq!(
            app.native_record.as_ref().map(BoundRecord::path),
            Some(bound.path.clone()),
            "the fallback window keeps launcher ownership for a newer attempt"
        );
        // The recorded session is not served through this window's runtime paths, so the
        // probe refuses it and the window explains instead of creating a session.
        let error = app.error.as_ref().map(|error| format!("{error:#}"));
        let startup = app.startup_error.clone();
        let explained = error.or(startup).unwrap_or_default();
        assert!(explained.contains("yinz terminal --"), "{explained}");
    });
}

#[test]
fn native_successor_fallback_notice_says_how_to_dismiss_and_recover() {
    let notice = crate::window::successor::fallback_notice(
        "my session",
        Some(yinz_types::data::ClientId::new(7)),
        None,
    );
    for expected in [
        "Reattached to my session without restoring the update's window state. Esc dismisses.",
        "`yinz update --resume-client 7 --client CURRENT --session 'my session'`",
        "this window's ID in `yinz action list-clients`",
    ] {
        assert!(notice.contains(expected), "{notice:?} lacks {expected:?}");
    }
    // Without a bound identity the guidance keeps the placeholder.
    let notice = crate::window::successor::fallback_notice("local", None, None);
    assert!(notice.contains("--resume-client ORIGINAL"), "{notice}");
}

/// The SSH environment and transport a remote window's record carries (#260).
fn recorded_settings() -> crate::remote::RemoteSettings {
    crate::remote::RemoteSettings {
        env: yinz_types::envs::EnvironmentVariables::from_data(
            [("SSH_AUTH_SOCK".into(), "/recorded/agent.sock".into())].into(),
        ),
        transport: yinz_types::input::native_terminal::RemoteTransport::Quic,
        quic_keep_alive_ms: "2000".parse().unwrap(),
    }
}

/// A reattachment that records the names it was asked for and refuses each attempt.
fn refusing_reattach(names: Arc<Mutex<Vec<String>>>) -> crate::remote::Reattach {
    Arc::new(move |name, _, _| {
        names.lock().unwrap().push(name.to_owned());
        Err(anyhow!("connect to host port 22: Connection refused"))
    })
}

/// A remote window's successor (#260) promotes over the forward it admitted through, keeps it,
/// and stays a remote participant, so a second update restarts it remotely again.
#[test]
fn native_successor_remote_promotes_over_its_forward_and_stays_remote() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str = "window::reopen::tests::successor::native_successor_remote_promotes_over_its_forward_and_stays_remote";
    if stub_ssh() {
        return;
    }
    let (stub, prepared) = Fixture::start(TEST, Mode::Relay);
    let names = Arc::new(Mutex::new(Vec::new()));
    let reattach = refusing_reattach(names.clone());
    with_bound_over(
        |local, _socket| {
            super::super::Transport::Remote(super::super::RemoteAdmission {
                host: "host".into(),
                admitted: Ok((prepared, UdsStream::from(local).into())),
                started: Instant::now(),
                reattach,
                settings: recorded_settings(),
            })
        },
        |app, provisional, listener, bound, wakes| {
            let (mut ordinary, assets) =
                promote_with(app, provisional, || stub.accept_peer(), bound, wakes);
            assert_eq!(
                assets.native_participant,
                Some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION)
            );
            assert!(assets.supports_source_update && assets.native_remote);
            assert_eq!(
                (assets.over_ssh, assets.over_quic),
                (Some(true), Some(false))
            );
            listener.set_nonblocking(true).unwrap();
            assert!(
                listener.accept().is_err(),
                "a remote successor never connects to a same-named local session"
            );
            requested(app, &mut ordinary, bound, NativeTransition::Consume);
            decide(
                app,
                &mut ordinary,
                NativeTransition::Consume,
                Ok(()),
                settled,
            );
            assert_eq!(stage(app), Some(Stage::Settled { retired: true }));
            // The promoted window keeps its admission forward and remains a remote participant.
            assert!(app.prepared.is_some() && stub.alive());
            assert!(matches!(
                &app.endpoint,
                session::Endpoint::Forwarded(Some(host)) if host == "host"
            ));
            assert!(app.updates.is_some() && app.recovery.is_some());
            assert_eq!(
                session::Participation::of(&app.opening_handshake(&app.endpoint)),
                session::Participation::Participant
            );
            let target = app.remote_target().unwrap().unwrap();
            assert_eq!(target.host, "host");
            // The next restart's record keeps the recorded settings, not the configuration's.
            assert_eq!(app.settings.remote_transport, None);
            assert_eq!(target.env, recorded_settings().env);
            assert_eq!(target.transport, recorded_settings().transport);
            assert_eq!(
                target.quic_keep_alive_ms,
                recorded_settings().quic_keep_alive_ms
            );
            assert!(names.lock().unwrap().is_empty());
            app.release_attachment();
            assert!(stub.reaped());
        },
    );
}

/// A remote successor whose admission forward could not be prepared still opens, keeps the
/// record and reconnects to the recorded host through recovery (#260), never locally.
#[test]
fn native_successor_remote_admission_failure_falls_back_to_the_recorded_host() {
    let names = Arc::new(Mutex::new(Vec::new()));
    let reattach = refusing_reattach(names.clone());
    with_bound_over(
        |_local, _socket| {
            super::super::Transport::Remote(super::super::RemoteAdmission {
                host: "host".into(),
                admitted: Err(anyhow!("ssh: connect to host port 22: Connection refused")),
                started: Instant::now(),
                reattach,
                settings: recorded_settings(),
            })
        },
        |app, _provisional, listener, bound, wakes| {
            let before = bound.entries();
            let error = app.start_reopen().unwrap_err();
            app.reopen_failed(error, || panic!("the fallback keeps the window open"));
            assert!(app.reopen.is_none());
            assert!(app.native_record.is_some(), "the launcher keeps the record");
            assert_eq!(bound.entries(), before);
            listener.set_nonblocking(true).unwrap();
            assert!(
                listener.accept().is_err(),
                "the fallback never attaches a same-named local session"
            );
            assert!(app.recovering(), "the fallback reconnects through recovery");
            assert!(app.updates.is_some());
            assert_eq!(
                session::Participation::of(&app.opening_handshake(&app.endpoint)),
                session::Participation::Participant,
                "the fallback's reconnect is a participant"
            );
            let notice = app.adopted_notice.clone().expect("the fallback's notice");
            assert!(
                notice.contains("Reattached to host / active")
                    && notice.contains(
                        "`ssh host 'yinz update --resume-client 8 --client CURRENT --session \
                         active'`"
                    )
                    && notice.contains("`ssh host 'yinz --session active action list-clients'`"),
                "{notice}"
            );
            app.recovery_tick(Instant::now() + Duration::from_secs(120), SystemTime::now());
            wake_until(app, wakes, "the attempt's refusal", |app| {
                app.pending_switch.is_none().then_some(())
            });
            assert_eq!(*names.lock().unwrap(), ["active"]);
        },
    );
}

/// Paths for a route test, short enough for a socket and removed with the directory.
fn route_paths() -> (tempfile::TempDir, Arc<RuntimePaths>) {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    (root, paths)
}

fn bound_state() -> NativeResume {
    let mut state = route::resume_state();
    state.grant = None;
    state
}

#[test]
fn native_hooks_reach_a_local_successor_and_end_it_before_promotion() {
    if yinz_test_support::reexec_test() {
        return;
    }
    for ending in route::Ending::ALL {
        let (root, paths) = route_paths();
        let state = bound_state();
        let _session = route::answer_probe(&paths, &state);
        let bound = route::bound_route(root.path(), &state);
        let ended = route::enter(
            || crate::admit_native_input_with(paths, bound.input, route::HOOKS),
            move |app, wakes| {
                route::assert_hooked(app);
                assert!(app.reopen.is_some());
                ending.drive(app, wakes);
            },
        );
        ending.assert_reported(ended);
        assert!(bound.path.exists(), "{ending:?} spent the record");
    }
}

#[test]
fn native_hooks_reach_a_remote_successor_and_end_it_before_promotion() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str = "window::reopen::tests::successor::native_hooks_reach_a_remote_successor_and_end_it_before_promotion";
    if stub_ssh() || yinz_test_support::reexec_test() {
        return;
    }
    for ending in route::Ending::ALL {
        let (root, paths) = route_paths();
        let settings = crate::RemoteSettings {
            env: yinz_types::envs::EnvironmentVariables::from_data(
                [("SSH_AUTH_SOCK".into(), "/agent.sock".into())].into(),
            ),
            ..Default::default()
        };
        let mut state = bound_state();
        state.remote = Some(crate::resume::RemoteResumeTarget::new(
            "box.example".into(),
            settings.clone(),
        ));
        let bound = route::bound_route(root.path(), &state);
        let (fixture, prepared) = Fixture::start(TEST, Mode::Relay);
        route::answer_with(route::forward_after(prepared, || {}));
        let ended = route::enter(
            || crate::admit_native_input_with(paths, bound.input, route::HOOKS),
            move |app, wakes| {
                assert_eq!(route::asked(), [("box.example".to_owned(), settings)]);
                route::assert_hooked(app);
                assert!(app.reopen.is_some());
                ending.drive(app, wakes);
            },
        );
        ending.assert_reported(ended);
        assert!(bound.path.exists(), "{ending:?} spent the record");
        assert!(fixture.reaped() && !fixture.socket().exists());
    }
}

/// The driver releases nothing, so only the end of the entry can release the switch.
#[test]
fn native_hooks_let_a_signal_release_a_promoted_successor_and_its_switch() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str = "window::reopen::tests::successor::native_hooks_let_a_signal_release_a_promoted_successor_and_its_switch";
    if stub_ssh() || yinz_test_support::reexec_test() {
        return;
    }
    let (root, paths) = route_paths();
    let state = bound_state();
    let listener = route::answer_probe(&paths, &state);
    let route::BoundRoute {
        record,
        path,
        grant,
        input,
    } = route::bound_route(root.path(), &state);
    let bound = Bound {
        _root: root,
        record,
        path,
        grant,
        operation: state.operation,
        original: state.source_client,
    };
    let (fixture, prepared) = Fixture::start(TEST, Mode::Relay);
    let fixture = Arc::new(fixture);
    let staged = fixture.clone();
    let (keep, kept) = mpsc::channel();
    let ended = route::enter(
        || crate::admit_native_input_with(paths, input, route::HOOKS),
        move |app, wakes| {
            app.last_measured_geometry = Some(Geometry {
                cell: SizeInPixels {
                    width: 8,
                    height: 18,
                },
                grid: Size { cols: 30, rows: 10 },
            });
            let provisional = Server::new(listener.accept().unwrap().0);
            let mut ordinary = promote(app, provisional, &listener, &bound, wakes);
            requested(app, &mut ordinary, &bound, NativeTransition::Consume);
            assert!(app.reopen.is_none() && app.sender.is_some());
            route::stage_remote(app, route::forward_after(prepared, || {}));
            let peer = staged.accept_peer();
            // A queued opening wake can run cancellation before the signal wake reaches the loop.
            wake_until(app, wakes, "the staged switch to open", |app| {
                app.pending_switch.as_ref()?.sender.as_ref().map(|_| ())
            });
            route::signal(app, wakes);
            assert!(app.pending_switch.is_some() && staged.alive());
            keep.send((ordinary, peer, bound)).unwrap();
        },
    );
    assert_eq!(ended.unwrap(), route::SIGTERM_STATUS);
    assert_eq!(route::published(), [route::SIGTERM_STATUS]);
    assert!(fixture.reaped() && !fixture.socket().exists());
    let (mut ordinary, _peer, _bound) = kept.try_recv().unwrap();
    // A signal shuts the active socket down, which a stalled session could not refuse.
    while let IpcRecv::Msg(..) = ordinary.rx.recv_client_msg() {}
    assert!(ordinary.rx.recv_client_msg().is_eof());
}

/// A refusal opens a window that only shows its error, and a fixture admits without hooks.
#[test]
fn native_hooks_stay_out_of_refused_and_hookless_successors() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let (root, paths) = route_paths();
    let refused = route::bound_route(root.path(), &bound_state());
    let error = route::enter(
        || crate::admit_native_input_with(paths, refused.input, route::HOOKS),
        |app, _| {
            route::assert_unhooked(app);
            assert!(app.startup_error.is_some() && app.reopen.is_none());
        },
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("is not available"),
        "{error:#}"
    );

    let (root, paths) = route_paths();
    let state = bound_state();
    let _session = route::answer_probe(&paths, &state);
    let hookless = route::bound_route(root.path(), &state);
    let ended = route::enter(
        || crate::admit_native_input(paths, hookless.input),
        |app, _| {
            route::assert_unhooked(app);
            assert!(app.reopen.is_some());
        },
    );
    assert_eq!(ended.unwrap(), 0);
}

fn shortcut(app: &mut App, key: &str) {
    let press = keyboard::Press::new(
        winit::keyboard::Key::Character(key.into()),
        winit::keyboard::ModifiersState::CONTROL | winit::keyboard::ModifiersState::SHIFT,
    );
    app.key_pressed(&press, false).unwrap();
}

fn try_switch(app: &mut App, ordinary: &mut Server, bound: &Bound) -> UnixListener {
    use yinz_types::session_destination::{
        ClientRequest, Destination, Request, SwitchRequest, SwitchTarget,
    };
    let before = bound.entries();
    let id = app.connection_id;
    app.awaiting_live_presentation = false;
    shortcut(app, "b");
    let name = app.args.session_name.replace("next".into());
    shortcut(app, "b");
    app.args.session_name = name;
    std::fs::create_dir_all(app.paths.socket_dir()).unwrap();
    let listener = UnixListener::bind(app.paths.socket_dir().join("next")).unwrap();
    listener.set_nonblocking(true).unwrap();
    shortcut(app, "2");
    assert!(app
        .switch_notice
        .as_deref()
        .unwrap()
        .contains("finishing a restart"));
    for target in ["next", "unmarked"] {
        let request = SwitchRequest::Prepare {
            id: "wait".into(),
            target: SwitchTarget {
                destination: Destination::Local,
                name: target.into(),
                saved: false,
            },
        };
        for switch in [request, SwitchRequest::Cancel("wait".into())] {
            let cancel = matches!(switch, SwitchRequest::Cancel(_));
            app.handle_session_request(Request {
                token: "test".into(),
                request: ClientRequest::Switch(switch),
            })
            .unwrap();
            let reply = ordinary.pump_until(app, "correlated refusal", |message| match message {
                ClientToServerMsg::SessionReply(reply) => Some(reply),
                ClientToServerMsg::ClientExited
                | ClientToServerMsg::HostTerminalParked
                | ClientToServerMsg::HostTerminalFocusChanged { focused: false } => {
                    panic!("left the successor")
                },
                _ => None,
            });
            assert_eq!(reply.token, "test");
            if cancel {
                assert!(reply.result.is_ok());
            } else {
                assert!(reply.result.unwrap_err().contains("finishing a restart"));
            }
        }
        app.handle_message(
            ServerToClientMsg::SwitchSession {
                connect_to_session: SessionConnection {
                    name: Some(target.into()),
                    ..Default::default()
                },
            },
            || panic!(),
        )
        .unwrap();
        assert!(app.pending_switch.is_none() && app.parked.is_empty());
    }
    assert_eq!(app.connection_id, id);
    assert_eq!(before, bound.entries());
    app.type_text("still here".into()).unwrap();
    ordinary.pump_until(app, "source input", |m| {
        matches!(m,ClientToServerMsg::Text(ref text) if text=="still here").then_some(())
    });
    let mut repaint = FrameBuilder::new(30, 10, 2);
    repaint.set_full_repaint(true);
    ordinary.send(ServerToClientMsg::RenderFrame {
        frame: repaint.finish(),
    });
    ordinary.pump_until(app, "repaint while waiting", |m| {
        matches!(m, ClientToServerMsg::RenderFrameAck { seq: 2 }).then_some(())
    });
    listener
}

fn retry(app: &mut App, ordinary: &mut Server, next: UnixListener, wakes: &Wakes) {
    let id = app.connection_id;
    assert!(app.pending_switch.is_none() && app.parked.is_empty());
    shortcut(app, "2");
    wake_until(app, wakes, "explicit retry opening", |app| {
        app.pending_switch
            .as_ref()
            .filter(|p| p.opening.is_none())
            .map(|_| ())
    });
    let stream = next.accept().unwrap().0;
    stream.set_nonblocking(false).unwrap();
    let mut peer = Server::new(stream);
    assert!(matches!(
        peer.receive(),
        ClientToServerMsg::AttachClient { .. }
    ));
    peer.send(connected());
    wake_until(app, wakes, "retry negotiation", |app| {
        app.pending_switch
            .as_ref()
            .filter(|p| matches!(p.handshake, session::Handshake::Offered(..)))
            .map(|_| ())
    });
    let offer = loop {
        if let ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)) = peer.receive()
        {
            break offer;
        }
    };
    peer.send(ServerToClientMsg::NativeRenderResult(
        caps::Decision::Selected(offer.select(None).unwrap()),
    ));
    peer.send(ServerToClientMsg::RenderFrame {
        frame: frame(30, 10, "NEXT"),
    });
    wake_until(app, wakes, "retry adoption", |app| {
        (app.connection_id != id).then_some(())
    });
    assert_eq!(app.session_label(), "next");
    assert_eq!(app.parked[0].pending.id, id);
    let mut repaint = FrameBuilder::new(30, 10, 3);
    repaint.set_full_repaint(true);
    ordinary.send(ServerToClientMsg::RenderFrame {
        frame: repaint.finish(),
    });
    let end = Instant::now() + yinz_test_support::default_timeout();
    loop {
        let wake = wakes
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
        app.dispatch_user_event(wake, || panic!("unexpected exit"));
        if wake == id {
            break;
        }
    }
    while !matches!(
        ordinary.receive(),
        ClientToServerMsg::RenderFrameAck { seq: 3 }
    ) {}
    shortcut(app, "1");
    assert_eq!(app.connection_id, id);
    app.type_text("returned".into()).unwrap();
    ordinary.pump_until(app, "input after return", |m| {
        matches!(m,ClientToServerMsg::Text(ref text) if text=="returned").then_some(())
    });
    app.release_run();
}

#[test]
fn bookmark_switch_waits_for_consume() {
    for outcome in ["authorized", "expired", "refused"] {
        with_bound(|app, provisional, listener, bound, wakes| {
            let mut ordinary = promote(app, provisional, &listener, bound, wakes);
            requested(app, &mut ordinary, bound, NativeTransition::Consume);
            let next = try_switch(app, &mut ordinary, bound);
            if outcome == "expired" {
                app.successor_tick(Instant::now() + Duration::from_secs(60));
            } else {
                decide(
                    app,
                    &mut ordinary,
                    NativeTransition::Consume,
                    if outcome == "authorized" {
                        Ok(())
                    } else {
                        Err(NativeTransitionRefusal::Detached)
                    },
                    settled,
                );
            }
            let retired = outcome == "authorized";
            assert_eq!(stage(app), Some(Stage::Settled { retired }));
            assert_eq!(bound.path.parent().unwrap().exists(), !retired);
            if !retired {
                bound
                    .record
                    .wait_unclaimed(Instant::now() + Duration::from_secs(2))
                    .unwrap();
            }
            retry(app, &mut ordinary, next, wakes);
        });
    }
}

#[cfg(target_os = "linux")]
#[test]
fn bookmark_switch_waits_for_activate() {
    use crate::input::{
        clipboard::ClipboardTarget,
        clipboard_context::Binding,
        clipboard_publisher::{lease, real_publisher, test_context, PublisherHandle},
    };
    use yinz_client::update::resume::{
        native_input::{BACKUP_FILE, MARKER_FILE},
        record_recoverable, AttemptWatch,
    };
    for outcome in ["authorized", "expired", "refused"] {
        let mut state = route::resume_state();
        state.clipboard.memory = false;
        let root = tempfile::tempdir().unwrap();
        let (launch, served) = real_publisher(false);
        let handle = PublisherHandle::scripted(test_context(), launch).unwrap();
        let timeout = yinz_test_support::default_timeout();
        handle.submit(ClipboardTarget::Regular, "initial");
        assert_eq!(served.recv_timeout(timeout).unwrap().1, "initial");
        let leased = handle
            .prepare_lease(
                state.operation,
                Duration::from_secs(60),
                root.path(),
                Instant::now() + timeout,
            )
            .unwrap();
        state.clipboard_lease = Some(leased.clone());
        with_state(
            state,
            |local, socket| super::super::Transport::Local {
                stream: UdsStream::from(local).into(),
                socket,
            },
            |app, provisional, listener, bound, wakes| {
                let watch =
                    AttemptWatch::open(&bound.path, bound.operation, bound.original).unwrap();
                let ticket = watch.current().unwrap().unwrap();
                handle
                    .release_for_exec(&bound.path, bound.original, Instant::now() + timeout)
                    .unwrap();
                app.clipboard.lock().unwrap().bind(
                    Binding::Bound(test_context()),
                    Some(lease::ProcessIdentity::current().unwrap()),
                    true,
                );
                let mut ordinary = promote(app, provisional, &listener, bound, wakes);
                requested(app, &mut ordinary, bound, NativeTransition::Consume);
                decide(
                    app,
                    &mut ordinary,
                    NativeTransition::Consume,
                    Ok(()),
                    |app| {
                        matches!(
                            stage(app),
                            Some(Stage::Deciding {
                                transition: NativeTransition::Activate,
                                ..
                            })
                        )
                    },
                );
                requested(app, &mut ordinary, bound, NativeTransition::Activate);
                let dir = bound.path.parent().unwrap();
                assert!(
                    !bound.path.exists()
                        && dir.join(MARKER_FILE).exists()
                        && dir.join(BACKUP_FILE).exists()
                );
                app.clipboard.lock().unwrap().set("held");
                let next = try_switch(app, &mut ordinary, bound);
                assert!(served.try_recv().is_err());
                assert_eq!(
                    lease::status(&leased).unwrap().state,
                    lease::LeaseState::Provisional(ticket.clone())
                );
                let retired = outcome == "authorized";
                if outcome == "expired" {
                    app.successor_tick(Instant::now() + Duration::from_secs(60));
                    app.successor_decision(NativeTransitionDecision {
                        transition: NativeTransition::Activate,
                        result: Ok(()),
                    });
                } else {
                    decide(
                        app,
                        &mut ordinary,
                        NativeTransition::Activate,
                        if retired {
                            Ok(())
                        } else {
                            Err(NativeTransitionRefusal::Detached)
                        },
                        settled,
                    );
                }
                assert_eq!(stage(app), Some(Stage::Settled { retired }));
                if retired {
                    assert!(!dir.exists() && !leased.endpoint.exists());
                    assert_eq!(served.recv_timeout(timeout).unwrap().1, "held");
                    app.clipboard.lock().unwrap().set("after");
                    assert_eq!(served.recv_timeout(timeout).unwrap().1, "after");
                } else {
                    assert!(app.native_record.is_none() && !bound.path.exists());
                    assert!(
                        record_recoverable(&bound.path, bound.operation, bound.original).unwrap()
                    );
                    let adopted =
                        BoundRecord::adopt(&bound.path, bound.operation, bound.original).unwrap();
                    assert_eq!(adopted.executables(), bound.record.executables());
                    adopted.wait_unclaimed(Instant::now() + timeout).unwrap();
                    assert_eq!(watch.current().unwrap().unwrap(), ticket);
                    let until = Instant::now() + timeout;
                    while lease::status(&leased).unwrap().state != lease::LeaseState::Released {
                        assert!(Instant::now() < until);
                        std::thread::yield_now();
                    }
                    let desktop = lease::DesktopIdentity {
                        context: test_context(),
                        server: lease::ProcessIdentity::current().unwrap(),
                    };
                    let recovered = lease::claim(&leased, &ticket, &desktop)
                        .unwrap()
                        .activate(test_context())
                        .unwrap();
                    recovered.close_recovery(Instant::now() + timeout).unwrap();
                }
                retry(app, &mut ordinary, next, wakes);
            },
        );
    }
}
