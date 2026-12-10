//! A successor admitted from #361's bound record (#257): consume and activate only on the
//! destination's authorized decisions, relinquish on refusal, silence or a newer attempt,
//! and fall back to an ordinary attachment before promotion.
use super::*;
use crate::window::successor::Stage;
use yinz_client::update::resume::{
    open_input, BoundRecord, Direction, ExecutableIdentity, Executables,
};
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
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../src/unit/fixtures/client-resume-native-v3.json"
    ))
    .unwrap();
    let mut state: NativeResume = serde_json::from_value(fixture["state"].clone()).unwrap();
    state.grant = None;
    state.clipboard.memory = true;
    state.settings.system_fonts = Some(false);
    state.fonts = effective_font_options(&state.settings, state.zoom, state.scale);
    let running = ExecutableIdentity::current().unwrap();
    let records = root.path().join("records");
    std::fs::create_dir(&records).unwrap();
    std::fs::set_permissions(
        &records,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let copy: NativeResume = serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
    let mut record = copy
        .write_bound_in(
            &records,
            Executables {
                forward: running,
                rollback: running,
            },
        )
        .unwrap();
    let claim = NativeClaim {
        attempt: uuid::Uuid::new_v4(),
        generation: 3,
        destination: yinz_types::session_update::ServerIdentity {
            server_pid: 1,
            server_instance: "successor-test-destination".into(),
        },
    };
    let ticket = record.authorize(Direction::Forward, &claim).unwrap();
    let path = record.path();
    let input = open_input(&path, &ticket).unwrap();
    let grant = NativeGrant {
        revision: yinz_types::update_client::NATIVE_RESUME_REVISION,
        operation: state.operation.to_string(),
        source_client: state.source_client,
        claim: input.grant().clone(),
    };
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
        UdsStream::from(local).into(),
        socket,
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
    mut provisional: Server,
    listener: &UnixListener,
    bound: &Bound,
    wakes: &Wakes,
) -> Server {
    app.start_reopen().unwrap();
    let ClientToServerMsg::AttachClient { cli_assets, .. } = provisional.receive() else {
        panic!("expected the provisional opening");
    };
    assert_eq!(
        cli_assets.native_resume,
        Some(bound.grant.claim.clone()),
        "the successor presents the current attempt's claim"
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
    let (promotion, _) = listener.accept().unwrap();
    let mut ordinary = Server::new(promotion);
    let ClientToServerMsg::AttachClient { cli_assets, .. } = ordinary.receive() else {
        panic!("expected the ticketed opening");
    };
    assert_eq!(
        cli_assets.native_participant,
        Some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION),
        "the promoted successor is a participant"
    );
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
    ordinary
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
    );
    for expected in [
        "Reattached to my session without restoring the update's window state. Esc dismisses.",
        "`yinz update --resume-client 7 --client CURRENT --session 'my session'`",
        "this window's ID in `yinz action list-clients`",
    ] {
        assert!(notice.contains(expected), "{notice:?} lacks {expected:?}");
    }
    // Without a bound identity the guidance keeps the placeholder.
    let notice = crate::window::successor::fallback_notice("local", None);
    assert!(notice.contains("--resume-client ORIGINAL"), "{notice}");
}
