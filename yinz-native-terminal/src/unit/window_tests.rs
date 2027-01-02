use super::reader_queue::READER_QUEUE_CAPACITY;
use super::*;
use crate::emulation::selection::Selection;
use yinz_ipc::ipc::ExitReason;

/// Unbalanced padding with the same physical width on every side.
fn uniform(padding: u32) -> PaddingLayout {
    PaddingLayout {
        margins: Margins {
            left: padding,
            top: padding,
            right: padding,
            bottom: padding,
        },
        balance: false,
        band: None,
    }
}

#[test]
fn a_render_frame_is_applied_after_a_recoverable_error() {
    use yinz_types::structured_render::{FrameBuilder, WireCell};

    let (sender, messages) = reader_queue();
    sender
        .send(Ok(ServerToClientMsg::LogError {
            lines: vec!["recoverable server error".into()],
        }))
        .unwrap();
    let mut frame = FrameBuilder::new(8, 2, 1);
    frame.push_row(
        0,
        0,
        &[WireCell {
            ch: 'x' as u32,
            ..WireCell::BLANK
        }],
    );
    sender
        .send(Ok(ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        }))
        .unwrap();

    assert!(receive_message(Some(&messages)).unwrap().is_none());
    let Some(ServerToClientMsg::RenderFrame { frame }) = receive_message(Some(&messages)).unwrap()
    else {
        panic!("expected the next render frame");
    };
    let mut state = TerminalState::new(2, 8);
    assert_eq!(state.apply_frame(&frame).unwrap().seq, 1);
    assert_eq!(state.screen().cell(0, 0).character(), 'x');
}

/// What a server that takes a window started from kitty for a terminal sends it, as v0.1.3 does.
#[test]
fn only_a_notification_that_was_shown_asks_for_attention() {
    for (message, tells) in [
        ("\x1b]9;build finished\x07", true),
        ("\x07", true),
        ("\x1b]99;i=p1.1:p=?;\x07", false),
        ("\x1b]99;i=p1.1:p=close;\x07", false),
        // The start and the end of a Claude idle reminder that the server suppressed.
        (
            "\x1b]99;i=p1.idle:d=0:p=title:a=focus,report;Claude Code\x07",
            false,
        ),
        ("\x1b]99;i=p1.idle:d=1:a=focus,report;\x07", false),
    ] {
        assert_eq!(tells_of_something(message), tells, "{message:?}");
    }
}

#[test]
fn recoverable_errors_allow_subsequent_messages() {
    let (sender, messages) = reader_queue();
    sender
        .send(Ok(ServerToClientMsg::LogError {
            lines: vec!["plugin failed to load".into(), "layout rejected".into()],
        }))
        .unwrap();
    sender
        .send(Ok(ServerToClientMsg::SetMouseMode { enabled: true }))
        .unwrap();
    assert!(receive_message(Some(&messages)).unwrap().is_none());
    assert!(matches!(
        receive_message(Some(&messages)).unwrap(),
        Some(ServerToClientMsg::SetMouseMode { enabled: true })
    ));
    assert!(receive_message(Some(&messages)).unwrap().is_none());
}

#[test]
fn explicit_error_exit_remains_fatal() {
    let (sender, messages) = reader_queue();
    sender
        .send(Ok(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Error("connection failed".into()),
        }))
        .unwrap();
    let message = receive_message(Some(&messages)).unwrap().unwrap();
    let mut app = switch_app(Default::default());
    let (sender, _peer) = switch_peer();
    app.sender = Some(sender);
    let error = app
        .handle_message(message, || panic!("unexpected success"))
        .unwrap_err();
    assert_eq!(error.to_string(), "connection failed");
}

#[test]
fn disconnected_connection_remains_fatal() {
    let (sender, messages) = reader_queue();
    drop(sender);
    let error = receive_message(Some(&messages)).unwrap_err();
    assert!(error.to_string().contains("closed unexpectedly"));
    assert!(connection_lost(&error));
    assert!(connection_lost(&error.context("read the next frame")));
}

#[test]
fn normal_exit_is_forwarded_to_the_window() {
    let (sender, messages) = reader_queue();
    sender
        .send(Ok(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        }))
        .unwrap();
    assert!(matches!(
        receive_message(Some(&messages)).unwrap(),
        Some(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal
        })
    ));
}

#[cfg(unix)]
pub(super) fn switch_peer() -> (
    AttachedSender,
    yinz_ipc::ipc::IpcReceiverWithContext<ClientToServerMsg>,
) {
    use interprocess::os::unix::uds_local_socket::Stream;
    let (local, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let local = yinz_ipc::ipc::IpcSenderWithContext::new(Stream::from(local).into());
    let peer = yinz_ipc::ipc::IpcReceiverWithContext::new(Stream::from(peer).into());
    peer.set_recv_timeout(Some(Duration::from_secs(3))).unwrap();
    (AttachedSender::new(Arc::new(Mutex::new(local))), peer)
}

/// Paths under a directory of the test's own, removed when it drops. A window that presents a
/// frame over a named forward saves that host, and a bare `cargo test` would otherwise save it in
/// the developer's own list. In memory where the host allows it: a closing window syncs the removal
/// of its restart record within the signal grace, which a busy disk can use up.
#[cfg(unix)]
pub(super) fn own_paths() -> (
    yinz_test_support::SyncedFixture,
    Arc<yinz_runtime::RuntimePaths>,
) {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let inputs = yinz_runtime::PathInputs::for_root(root.path());
    let paths = yinz_runtime::RuntimePaths::resolve(&inputs).unwrap();
    (root, Arc::new(paths))
}

#[cfg(unix)]
fn switch_app(opts: CliArgs) -> App {
    let mut app = startup_app(opts, None, Options::default());
    // Switch tests begin with an already-visible source pane.
    app.splash = None;
    app.frame_presented(Instant::now(), false, None).unwrap();
    app
}

#[cfg(unix)]
fn startup_app(opts: CliArgs, duration_secs: Option<u64>, options: Options) -> App {
    let args = TerminalArgs {
        duration_secs,
        session_name: Some("source".into()),
        rows: Some(2),
        cols: Some(18),
        ..Default::default()
    };
    let mut config = Config::default();
    config.terminal.system_fonts = Some(false);
    let mut app = App::new(
        crate::testing::paths(),
        args,
        opts,
        (config, options),
        Arc::new(|_| true),
        Clipboard::in_memory,
    )
    .unwrap();
    crate::testing::painter::Painter::apply(&mut app.state, |p| p.text(0, 0, "source content"));
    app.selection.start(&app.state, 0, 0);
    app.selection.extend(0, 5);
    app.connection_geometry.received_frame = true;
    app
}

#[cfg(unix)]
fn stage_test_switch(
    app: &mut App,
    id: u64,
    now: Instant,
    opened: Result<(String, AttachedSender)>,
) -> ReaderSender {
    let (opening_tx, opening) = mpsc::channel();
    opening_tx.send(opened).unwrap();
    let (tx, messages) = reader_queue();
    app.pending_switch = Some(PendingSwitch {
        handshake: session::Handshake::Selected(Default::default(), None),
        server_identity: String::new(),
        id,
        deadline: now + FIRST_FRAME_TIMEOUT,
        destination: "destination".into(),
        opening: Some(opening),
        sender: None,
        messages,
        mouse_mode: true,
        pixel_motion: Default::default(),
        reload: false,
        attention: false,
        restart: None,
        attempt: None,
        remote: None,
        prepare: None,
        bookmark: false,
    });
    tx
}

/// Stage a controlled replacement on the normal retry path after losing a forward.
#[cfg(unix)]
fn stage_test_recovery(app: &mut App, sender: AttachedSender, now: Instant) -> (u64, ReaderSender) {
    app.endpoint = session::Endpoint::Forwarded(Some("fixture".into()));
    app.recovery = Some(Recovery::new(
        "fixture".into(),
        Replacements::default().reattach(),
    ));
    app.lose_connection("lost test forward".into(), now);
    app.recovery_tick(now, SystemTime::now());
    let pending = app.pending_switch.as_mut().unwrap();
    pending.handshake = session::Handshake::Selected(Default::default(), None);
    pending.opening = None;
    pending.sender = Some(sender);
    let (tx, messages) = reader_queue();
    pending.messages = messages;
    (pending.id, tx)
}

#[cfg(unix)]
fn destination_frame() -> ServerToClientMsg {
    use crate::testing::painter::sixel_chunk;
    use yinz_types::structured_render::{FrameBuilder, WireCell};
    let mut frame = FrameBuilder::new(18, 2, 9);
    frame.set_full_repaint(true);
    frame.push_geometry(&yinz_types::structured_render::GeometryRecord {
        panes: vec![yinz_types::structured_render::PaneRect {
            cols: 18,
            rows: 2,
            ..Default::default()
        }],
    });
    frame.push_row(
        0,
        0,
        &[WireCell {
            ch: 'D' as u32,
            ..WireCell::BLANK
        }],
    );
    frame.extend_graphics(&[sixel_chunk(
        0,
        1,
        8,
        6,
        "\x1bP0;1;0q\"1;1;8;6#0;2;100;0;0!8~\x1b\\",
    )]);
    ServerToClientMsg::RenderFrame {
        frame: frame.finish(),
    }
}

#[cfg(unix)]
pub(super) fn begin_test_switch(
    app: &mut App,
    name: Option<&str>,
    now: Instant,
) -> (mpsc::Sender<Result<(String, AttachedSender)>>, ReaderSender) {
    let (opened, opening) = mpsc::channel();
    let (events, messages) = reader_queue();
    app.begin_switch(
        SessionConnection {
            name: name.map(Into::into),
            ..Default::default()
        },
        |_, id, _, destination| {
            Ok(PendingSwitch {
                handshake: session::Handshake::Selected(Default::default(), None),
                server_identity: String::new(),
                id,
                deadline: now + FIRST_FRAME_TIMEOUT,
                destination,
                opening: Some(opening),
                sender: None,
                messages,
                mouse_mode: true,
                pixel_motion: Default::default(),
                reload: false,
                attention: false,
                restart: None,
                attempt: None,
                remote: None,
                prepare: None,
                bookmark: false,
            })
        },
    );
    (opened, events)
}

#[cfg(unix)]
#[test]
fn native_switch_pending_notice_tracks_request_and_resolution() {
    let mut app = switch_app(CliArgs::default());
    let now = Instant::now();
    let next_draw = now + app.pacer.interval();
    let target = (768, 384);
    let assert_overlay = |app: &mut App, text| {
        let expected = notice_scene(
            Notice::Text(text),
            &mut app.cache,
            target,
            (0, 0),
            crate::render::scene::Margins::default(),
        );
        assert_eq!(app.switch_overlay(target, (0, 0)), Some(expected));
    };
    app.pacer.drawn(now);
    assert!(app.switch_overlay(target, (0, 0)).is_none());
    let (opened, _events) = begin_test_switch(&mut app, None, now);
    assert_eq!(app.pacer.decide(now), Decision::At(next_draw));
    assert_overlay(
        &mut app,
        "Esc cancels\nOpening: a new session\nInput: source",
    );

    app.pacer.drawn(next_draw);
    app.begin_switch(
        SessionConnection {
            name: Some("repeated request".into()),
            ..Default::default()
        },
        |_, _, _, _| panic!("a second request must not start another switch"),
    );
    assert_eq!(app.next_connection_id, 2);
    assert_eq!(app.pacer.decide(next_draw), Decision::Idle);
    assert_overlay(
        &mut app,
        "Esc cancels\nOpening: a new session\nInput: source",
    );

    let (destination, _peer) = switch_peer();
    opened.send(Ok(("resolved".into(), destination))).unwrap();
    app.receive_switch(1, next_draw).unwrap();
    let resolved_draw = next_draw + app.pacer.interval();
    assert_eq!(app.pacer.decide(next_draw), Decision::At(resolved_draw));
    assert_overlay(&mut app, "Esc cancels\nOpening: resolved\nInput: source");

    app.pacer.drawn(resolved_draw);
    let escape = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
    app.key_pressed(&escape, false).unwrap();
    assert!(app.switch_overlay(target, (0, 0)).is_none());
    assert_eq!(
        app.pacer.decide(resolved_draw),
        Decision::At(resolved_draw + app.pacer.interval())
    );
    let (_opened, _events) = begin_test_switch(&mut app, Some("named"), now);
    assert_overlay(&mut app, "Esc cancels\nOpening: named\nInput: source");
}

#[cfg(unix)]
#[test]
fn native_switch_before_source_repaint_shows_destination_and_keeps_input_gated() {
    let mut app = switch_app(CliArgs::default());
    app.connection_geometry.received_frame = false;
    let (source, mut peer) = switch_peer();
    app.sender = Some(source);
    let target = (768, 384);
    let waiting = app.switch_overlay(target, (0, 0)).unwrap();
    let (_opened, _events) = begin_test_switch(&mut app, Some("destination"), Instant::now());
    let expected = notice_scene(
        Notice::Text("Esc cancels\nOpening: destination\nInput: waiting for first repaint"),
        &mut app.cache,
        target,
        (0, 0),
        crate::render::scene::Margins::default(),
    );
    assert_eq!(app.switch_overlay(target, (0, 0)), Some(expected));

    for key in [Key::Character("x".into()), Key::Named(NamedKey::Escape)] {
        app.key_pressed(&keyboard::Press::new(key, ModifiersState::empty()), false)
            .unwrap();
    }
    assert!(app.pending_switch.is_none());
    assert_eq!(app.switch_overlay(target, (0, 0)), Some(waiting));
    drop(app);
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
}

#[cfg(unix)]
#[test]
fn native_switch_pending_escape_cancels_without_detaching_source() {
    use winit::event::Ime;
    use yinz_types::data::{BareKey, KeyModifier};

    let mut app = switch_app(CliArgs::default());
    let (source, mut source_peer) = switch_peer();
    app.sender = Some(source);
    app.focused = false;
    let reported_geometry =
        Geometry::calculate(768, 384, PaddingLayout::default(), app.cache.metrics());
    assert!(reported_geometry.is_some());
    app.connection_geometry.reported = reported_geometry;
    let geometry = app.state.geometry().clone();
    let now = Instant::now();
    let (opened, events) = begin_test_switch(&mut app, Some("destination"), now);
    let (destination, mut destination_peer) = switch_peer();
    opened
        .send(Ok(("destination".into(), destination)))
        .unwrap();
    app.receive_switch(1, now).unwrap();
    events.send(Ok(destination_frame())).unwrap();

    let modified = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::SHIFT);
    app.key_pressed(&modified, false).unwrap();
    assert!(matches!(
        source_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::Key { key, .. }, _))
            if key.bare_key == BareKey::Esc && key.key_modifiers.contains(&KeyModifier::Shift)
    ));
    assert!(app.pending_switch.is_some());
    app.selection.start(&app.state, 0, 0);
    app.selection.extend(0, 5);
    let selection = app.selection.range();
    let copied = app.selection.text(app.state.screen()).unwrap();
    app.composition
        .ime(Ime::Preedit("editing".into(), Some((0, 7))));
    let composition = app.composition.shown();

    let escape = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
    app.key_pressed(&escape, false).unwrap();
    app.key_pressed(&escape, true).unwrap();
    app.receive_switch(1, now).unwrap();
    assert!(app.pending_switch.is_none());
    assert!(app.switch_notice.is_none());
    assert!(events.send(Ok(destination_frame())).is_err());
    assert!(matches!(
        destination_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(destination_peer.recv_client_msg().is_eof());

    assert_eq!(app.connection_id, 0);
    assert_eq!(app.args.session_name.as_deref(), Some("source"));
    assert_eq!(app.connection_geometry.reported, reported_geometry);
    assert_eq!(app.state.geometry(), &geometry);
    assert_eq!(app.state.screen().cell(0, 0).character(), 's');
    assert!(app.connection_geometry.received_frame);
    assert!(!app.focused);
    assert_eq!(app.selection.range(), selection);
    assert_eq!(app.composition.shown(), composition);
    app.composition.ime(Ime::Disabled);
    let copy = keyboard::Press::new(Key::Character("c".into()), ModifiersState::SUPER);
    app.key_pressed(&copy, false).unwrap();
    assert_eq!(app.get_clipboard().as_deref(), Some(copied.as_str()));
    assert_eq!(app.selection.range(), selection);

    let key = keyboard::Press::new(Key::Character("x".into()), ModifiersState::empty());
    app.key_pressed(&key, false).unwrap();
    assert!(matches!(
        source_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::Key { key, .. }, _)) if key.bare_key == BareKey::Char('x')
    ));
    app.key_pressed(&escape, false).unwrap();
    assert!(matches!(
        source_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::Key { key, .. }, _))
            if key.bare_key == BareKey::Esc && key.key_modifiers.is_empty()
    ));
    drop(app);
    assert!(matches!(
        source_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(source_peer.recv_client_msg().is_eof());
}

#[cfg(unix)]
#[test]
fn native_switch_pending_escape_discards_late_open_and_allows_retry() {
    use yinz_types::data::BareKey;

    let mut app = switch_app(CliArgs::default());
    let (source, mut source_peer) = switch_peer();
    app.sender = Some(source);
    let now = Instant::now();
    let (old_opened, old_events) = begin_test_switch(&mut app, Some("canceled"), now);
    let escape = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
    app.key_pressed(&escape, false).unwrap();

    let (opened, events) = begin_test_switch(&mut app, Some("retry"), now);
    app.key_pressed(&escape, true).unwrap();
    assert_eq!(app.pending_switch.as_ref().unwrap().id, 2);
    let (late, mut late_peer) = switch_peer();
    let rejected = old_opened.send(Ok(("canceled".into(), late))).unwrap_err();
    drop(rejected);
    assert!(old_events.send(Ok(destination_frame())).is_err());
    assert!(matches!(
        late_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(late_peer.recv_client_msg().is_eof());

    let (retry, mut retry_peer) = switch_peer();
    opened.send(Ok(("retry".into(), retry))).unwrap();
    app.receive_switch(1, now + FIRST_FRAME_TIMEOUT).unwrap();
    app.receive_switch(2, now).unwrap();
    events.send(Ok(destination_frame())).unwrap();
    app.receive_switch(1, now).unwrap();
    assert_eq!(app.connection_id, 0);
    app.receive_switch(2, now).unwrap();
    app.receive_switch(1, now).unwrap();
    assert_eq!(app.connection_id, 2);
    assert_eq!(app.args.session_name.as_deref(), Some("retry"));
    assert!(app.pending_switch.is_none());
    assert!(app.switch_overlay((768, 384), (0, 0)).is_none());
    assert_eq!(app.state.screen().cell(0, 0).character(), 'D');
    assert!(matches!(
        source_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(source_peer.recv_client_msg().is_eof());
    assert!(matches!(
        retry_peer.recv_client_msg().msg(),
        Some((
            ClientToServerMsg::HostTerminalFocusChanged { focused: true },
            _
        ))
    ));
    assert!(matches!(
        retry_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::RenderFrameAck { seq: 9 }, _))
    ));
    assert!(matches!(
        retry_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::HostTerminalShown { focused: true }, _))
    ));
    app.key_pressed(&escape, false).unwrap();
    assert!(matches!(
        retry_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::Key { key, .. }, _))
            if key.bare_key == BareKey::Esc && key.key_modifiers.is_empty()
    ));
    drop(app);
    assert!(matches!(
        retry_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(retry_peer.recv_client_msg().is_eof());
}

#[cfg(unix)]
#[test]
fn native_switch_refusal_retains_source_and_supports_retry() {
    use std::fs;
    use yinz_types::{
        data::{LayoutInfo, SessionConnection},
        internal_ids::TabNumber,
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    fs::write(&main, "terminal { system_fonts false; }").unwrap();
    let layout = root.join("selected.kdl");
    fs::write(&layout, "layout { pane; }").unwrap();
    let swap = layout.with_extension("swap.kdl");
    fs::create_dir(&swap).unwrap();
    let opts = CliArgs {
        config: Some(main),
        config_dir: Some(root),
        ..Default::default()
    };
    let target = SessionConnection {
        name: Some("destination".into()),
        tab_position: Some(TabNumber::new(2)),
        pane_id: Some(yinz_types::pane_id::PaneId::Terminal(
            yinz_types::internal_ids::TerminalId::new(3),
        )),
        layout: Some(LayoutInfo::File(
            layout.display().to_string(),
            Default::default(),
        )),
        ..Default::default()
    };
    let mut app = switch_app(opts);
    let (source, mut source_peer) = switch_peer();
    app.sender = Some(source);
    let saved_selection = app.selection.range();
    let copied = app.selection.text(app.state.screen()).unwrap();
    let prepare = || {
        session::prepare_connection(
            &crate::testing::paths(),
            &app.args,
            &app.opts,
            Size {
                cols: app.state.size().cols,
                rows: app.state.size().rows,
            },
            Some(&target),
            &[("destination".into(), Duration::ZERO)],
        )
    };
    let error = prepare().err().expect("directory swap is refused");
    let now = Instant::now();
    let _events = stage_test_switch(&mut app, 1, now, Err(error));
    app.receive_switch(1, now).unwrap();
    assert!(app.pending_switch.is_none());
    let notice = app.switch_notice.as_deref().unwrap();
    for part in [
        "destination",
        swap.to_str().unwrap(),
        "not a regular file",
        "retry",
        "Esc",
    ] {
        assert!(notice.contains(part), "{notice}");
    }
    assert_eq!(app.args.session_name.as_deref(), Some("source"));
    assert_eq!(app.selection.range(), saved_selection);
    assert_eq!(
        app.selection.text(app.state.screen()).as_deref(),
        Some(copied.as_str())
    );
    let escape = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
    app.key_pressed(&escape, false).unwrap();
    assert!(app.switch_notice.is_none());
    assert_eq!(app.selection.range(), saved_selection);
    app.type_text("source input".into()).unwrap();
    assert!(
        matches!(source_peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(text), _)) if text == "source input")
    );

    fs::remove_dir(swap).unwrap();
    let prepared = session::prepare_connection(
        &crate::testing::paths(),
        &app.args,
        &app.opts,
        Size {
            cols: app.state.size().cols,
            rows: app.state.size().rows,
        },
        Some(&target),
        &[("destination".into(), Duration::ZERO)],
    )
    .unwrap();
    assert!(matches!(
        prepared.opening,
        ClientToServerMsg::AttachClient { tab_number_to_focus, pane_to_focus, .. }
        if tab_number_to_focus == target.tab_position && pane_to_focus == target.pane_id
    ));
    let (destination, mut destination_peer) = switch_peer();
    let events = stage_test_switch(&mut app, 2, now, Ok(("destination".into(), destination)));
    app.receive_switch(2, now).unwrap();
    events.send(Ok(destination_frame())).unwrap();
    app.receive_switch(2, now).unwrap();
    assert_eq!(app.connection_id, 2);
    assert_eq!(app.args.session_name.as_deref(), Some("destination"));
    assert!(app.selection.range().is_none());
    assert_eq!(app.state.screen().cell(0, 0).character(), 'D');
    assert!(!app.state.sixels().is_empty());
    assert!(matches!(
        source_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(source_peer.recv_client_msg().is_eof());
    assert!(matches!(
        destination_peer.recv_client_msg().msg(),
        Some((
            ClientToServerMsg::HostTerminalFocusChanged { focused: true },
            _
        ))
    ));
    assert!(matches!(
        destination_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::RenderFrameAck { seq: 9 }, _))
    ));
}

#[cfg(unix)]
#[test]
fn native_switch_interrupt_clone_failure_preserves_source_or_retries_recovery() {
    use nix::sys::resource::{getrlimit, setrlimit, Resource::RLIMIT_NOFILE};
    if yinz_test_support::reexec_test() {
        return;
    }
    for recovering in [false, true] {
        let mut app = switch_app(Default::default());
        let (source, mut source_peer) = switch_peer();
        app.requests.shutdown.install(&source.0).unwrap();
        app.sender = Some(source);
        let now = Instant::now();
        let (destination, _peer) = switch_peer();
        let (id, events) = if recovering {
            stage_test_recovery(&mut app, destination, now)
        } else {
            (
                1,
                stage_test_switch(&mut app, 1, now, Ok(("destination".into(), destination))),
            )
        };
        events.send(Ok(destination_frame())).unwrap();
        let source_id = app.connection_id;
        // Existing sockets can confirm the frame, but even dropping the previous
        // interrupt would not free a descriptor below this limit for dup.
        let (soft, hard) = getrlimit(RLIMIT_NOFILE).unwrap();
        setrlimit(RLIMIT_NOFILE, 0, hard).unwrap();
        let polled = app.receive_switch(id, now);
        setrlimit(RLIMIT_NOFILE, soft, hard).unwrap();
        polled.unwrap();
        assert!(app.pending_switch.is_none() && !app.exit_requested);
        assert_eq!(app.connection_id, source_id);
        assert_eq!(app.state.screen().cell(0, 0).character(), 's');
        if recovering {
            let retry = app
                .recovery
                .as_ref()
                .unwrap()
                .reconnecting
                .as_ref()
                .unwrap()
                .next_retry;
            assert!(retry.is_some());
            assert!(app.sender.is_none());
        } else {
            assert!(app
                .switch_notice
                .as_deref()
                .unwrap()
                .contains("clone active socket for shutdown"));
            app.type_text("still attached".into()).unwrap();
            assert!(
                matches!(source_peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(text), _)) if text == "still attached")
            );
            app.requests.shutdown.drain(true);
            assert!(source_peer.recv_client_msg().is_eof());
        }
    }
}

#[cfg(unix)]
#[test]
fn native_switch_target_failure_keeps_source_until_retry() {
    let mut app = switch_app(CliArgs::default());
    let (source, mut source_peer) = switch_peer();
    app.sender = Some(source);
    let selection = app.selection.range();
    let now = Instant::now();
    let (destination, mut destination_peer) = switch_peer();
    let events = stage_test_switch(&mut app, 1, now, Ok(("destination".into(), destination)));
    app.receive_switch(1, now).unwrap();
    events.send(Ok(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error("failed to load native session configuration and layout: /fixture/selected.kdl: not a regular file".into()),
    })).unwrap();
    app.receive_switch(1, now).unwrap();
    assert!(app
        .switch_notice
        .as_deref()
        .unwrap()
        .contains("/fixture/selected.kdl"));
    assert_eq!(app.selection.range(), selection);
    assert_eq!(app.state.screen().cell(0, 0).character(), 's');
    assert!(matches!(
        destination_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(destination_peer.recv_client_msg().is_eof());
    app.type_text("still attached".into()).unwrap();
    assert!(
        matches!(source_peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(text), _)) if text == "still attached")
    );

    let (retry, _) = switch_peer();
    let events = stage_test_switch(&mut app, 2, now, Ok(("destination".into(), retry)));
    app.receive_switch(2, now).unwrap();
    drop(events);
    app.receive_switch(2, now).unwrap();
    assert!(app
        .switch_notice
        .as_deref()
        .unwrap()
        .contains("closed unexpectedly"));
    assert_eq!(app.connection_id, 0);
}

#[cfg(unix)]
#[test]
fn native_switch_pending_cleanup_and_stale_events() {
    let mut app = switch_app(CliArgs::default());
    let now = Instant::now();
    let (source, mut source_peer) = switch_peer();
    app.sender = Some(source);
    let (pending, mut pending_peer) = switch_peer();
    let stale = stage_test_switch(&mut app, 1, now, Ok(("destination".into(), pending)));
    app.receive_switch(1, now).unwrap();
    app.receive_switch(1, now + FIRST_FRAME_TIMEOUT).unwrap();
    assert!(app.switch_notice.as_deref().unwrap().contains("timed out"));
    assert!(stale.send(Ok(destination_frame())).is_err());
    assert!(matches!(
        pending_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(pending_peer.recv_client_msg().is_eof());
    assert_eq!(app.connection_id, 0);

    let (pending, mut pending_peer) = switch_peer();
    let events = stage_test_switch(&mut app, 2, now, Ok(("destination".into(), pending)));
    app.receive_switch(2, now).unwrap();
    events.send(Ok(destination_frame())).unwrap();
    app.receive_switch(1, now).unwrap();
    assert_eq!(app.connection_id, 0);
    assert!(app.pending_switch.is_some());
    // Dropping the window while the destination is still pending retires both peers.
    drop(app);
    for peer in [&mut pending_peer, &mut source_peer] {
        assert!(matches!(
            peer.recv_client_msg().msg(),
            Some((ClientToServerMsg::ClientExited, _))
        ));
        assert!(peer.recv_client_msg().is_eof());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn option_as_alt_preserves_each_side_and_defaults_to_none() {
    use winit::platform::macos::OptionAsAlt as Native;
    use yinz_types::input::native_terminal::OptionAsAlt;
    for (setting, expected) in [
        (OptionAsAlt::None, Native::None),
        (OptionAsAlt::Left, Native::OnlyLeft),
        (OptionAsAlt::Right, Native::OnlyRight),
        (OptionAsAlt::Both, Native::Both),
    ] {
        assert_eq!(native_option_as_alt(setting), expected);
    }
    assert_eq!(
        native_option_as_alt(
            TerminalConfig::default()
                .macos_option_as_alt
                .unwrap_or_default()
        ),
        Native::None
    );
}

#[test]
fn fractional_scroll_accumulates_in_cell_units() {
    use winit::dpi::PhysicalPosition;
    let mut scroll = ScrollAccumulator::default();
    for _ in 0..19 {
        assert_eq!(
            scroll.steps(
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 1.0)),
                10.0,
                20.0
            ),
            (0, 0)
        );
    }
    assert_eq!(
        scroll.steps(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 1.0)),
            10.0,
            20.0
        ),
        (0, 1)
    );
}

#[test]
fn fractional_scroll_retains_remainders_and_cancels_direction_changes() {
    let mut scroll = ScrollAccumulator::default();
    let mut steps = |x, y| scroll.steps(MouseScrollDelta::LineDelta(x, y), 10.0, 20.0);
    assert_eq!(steps(0.75, -0.5), (0, 0));
    assert_eq!(steps(-0.5, -0.75), (0, -1));
    assert_eq!(steps(1.0, 0.5), (1, 0));
    assert_eq!(steps(0.75, 0.75), (1, 1));
}

#[test]
fn large_scrolls_are_capped_without_deferring_whole_steps() {
    let mut scroll = ScrollAccumulator::default();
    assert_eq!(
        scroll.steps(MouseScrollDelta::LineDelta(100.5, -200.75), 10.0, 20.0),
        (0, -20)
    );
    assert_eq!(
        scroll.steps(MouseScrollDelta::LineDelta(0.0, 0.0), 10.0, 20.0),
        (0, 0)
    );
    assert_eq!(
        scroll.steps(MouseScrollDelta::LineDelta(0.5, -0.25), 10.0, 20.0),
        (1, -1)
    );
}

#[test]
fn failed_link_opening_allows_subsequent_opening() {
    links::launch::forget_opened();
    open_link("vscode://example");
    links::launch::fail_next();
    open_link("https://example.com/fails");
    open_link("https://example.com/works");
    let opened = links::launch::opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].1, "https://example.com/works");
}

fn embedded_settings() -> TerminalConfig {
    TerminalConfig {
        system_fonts: Some(false),
        ..Default::default()
    }
}

#[test]
fn four_faces_weight_defaults_and_blank_resets_reach_production_options() {
    let settings = TerminalConfig {
        font_family: Some("main".into()),
        font_bold: Some("bold".into()),
        font_italic: Some("italic".into()),
        font_bold_italic: Some("both".into()),
        font_weight: Some(600),
        ..Default::default()
    };
    let options = font_options(&settings, 1.0);
    assert_eq!(options.family.as_deref(), Some("main"));
    assert_eq!(options.bold_family.as_deref(), Some("bold"));
    assert_eq!(options.italic_family.as_deref(), Some("italic"));
    assert_eq!(options.bold_italic_family.as_deref(), Some("both"));
    assert_eq!(options.weight, 600);
    let blank = TerminalConfig {
        font_family: Some(" ".into()),
        font_bold: Some("".into()),
        font_italic: Some("\t".into()),
        font_bold_italic: Some("  ".into()),
        ..Default::default()
    };
    assert_eq!(
        font_options(&blank, 1.0),
        font_options(&TerminalConfig::default(), 1.0)
    );
    let parse = |tag: &str| crate::text::font::FontFeature::parse(tag).unwrap();
    let listed = TerminalConfig {
        font_features: Some(vec![
            "ss01".into(),
            "zero".into(),
            "-calt".into(),
            "+dlig".into(),
            "-calt".into(),
        ]),
        ..Default::default()
    };
    // List order is kept and duplicates are passed through, as upstream does.
    assert_eq!(
        font_options(&listed, 1.0).features,
        vec![
            parse("ss01"),
            parse("zero"),
            parse("-calt"),
            parse("+dlig"),
            parse("-calt")
        ]
    );
    for scale in [1.0, 1.5] {
        assert_eq!(
            effective_font_options(&listed, 1.25, scale).features,
            font_options(&listed, 1.0).features
        );
    }
    for none in [None, Some(Vec::new())] {
        let settings = TerminalConfig {
            font_features: none,
            ..Default::default()
        };
        assert!(font_options(&settings, 1.0).features.is_empty());
    }
}

#[test]
fn effective_font_options_bound_only_final_physical_size() {
    for (points, zoom, scale, expected) in [(3.0, 0.25, 1.0, 4.0), (384.0, 4.0, 4.0, 512.0)] {
        let settings = TerminalConfig {
            font_size: Some(points),
            ..embedded_settings()
        };
        let options = effective_font_options(&settings, zoom, scale);
        assert_eq!(options.size, expected);
        assert!(options.stack(1.0).is_ok());
        assert_eq!(settings.font_size, Some(points));
    }
    let settings = TerminalConfig {
        font_size: Some(384.0),
        ..embedded_settings()
    };
    assert_eq!(
        effective_font_options(&settings, 4.0, 2.0),
        effective_font_options(&settings, 4.0, 3.0)
    );
}

#[test]
fn a_label_size_is_bounded_apart_from_the_terminals() {
    for (terminal, label) in [(384.0, 12.0), (3.0, 12.0), (12.0, 384.0)] {
        let settings = TerminalConfig {
            font_size: Some(terminal),
            button_font_size: Some(label),
            ..embedded_settings()
        };
        for (zoom, scale) in [(1.0, 1.0), (1.0, 2.0), (0.25, 1.0), (4.0, 2.0)] {
            let options = effective_font_options(&settings, zoom, scale);
            let expected = points_to_pixels(label) * zoom * scale as f32;
            for font in [&options.buttons, &options.titles] {
                assert_eq!(font.as_ref().unwrap().size, Some(expected));
            }
            assert!(options.stack(1.0).is_ok());
        }
    }
}

#[test]
fn font_application_preserves_warmed_cache_for_equivalent_and_paint_only_settings() {
    let settings = embedded_settings();
    let mut active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let state = crate::testing::painter::Painter::state(2, 16, |painter| {
        painter.text(0, 0, "Ag -> fi");
        painter.cluster(1, 0, "e\u{301}", 1);
    });
    let selection = Selection::at(0, 0).extended_to(0, 1);
    retained.set_selection(Some(selection));
    retained.refresh(
        SceneInputs {
            state: &state,
            phase: BlinkPhase::On,
            paints: &Paints::default(),
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        &mut cache,
    );
    assert!(cache.entries() > 0);
    assert!(cache.shaped_runs() > 0);
    assert!(cache.cluster_entries() > 0);
    let atlas = cache.atlases().mask.stamp();
    let generation = cache.generation();
    for settings in [
        settings.clone(),
        TerminalConfig {
            font_size: Some(12.0),
            font_weight: Some(400),
            padding: Some(10.0),
            opacity: Some(0.5),
            font_family: Some(" ".into()),
            ..settings
        },
    ] {
        let requested = effective_font_options(&settings, 1.0, 1.0);
        let replacement = prepare_fonts(&active, &requested).unwrap();
        assert!(matches!(replacement, FontUpdate::Unchanged));
        apply_fonts(
            &mut active,
            &mut cache,
            &mut retained,
            requested,
            replacement,
        );
        assert_eq!(cache.generation(), generation);
        assert_eq!(cache.atlases().mask.stamp(), atlas);
        assert_eq!(selection.text(state.screen()), "Ag");
    }
}

#[test]
fn font_application_changes_each_font_input_and_failure_keeps_working_cache() {
    let settings = embedded_settings();
    let base = effective_font_options(&settings, 1.0, 1.0);
    let mut variants = Vec::new();
    for field in [
        "regular", "bold", "italic", "both", "weight", "system", "size",
    ] {
        let mut changed = settings.clone();
        match field {
            "regular" => changed.font_family = Some("Iosevka Term".into()),
            "bold" => changed.font_bold = Some("Iosevka Term".into()),
            "italic" => changed.font_italic = Some("Iosevka Term".into()),
            "both" => changed.font_bold_italic = Some("Iosevka Term".into()),
            "weight" => changed.font_weight = Some(700),
            "system" => changed.system_fonts = Some(true),
            _ => changed.font_size = Some(18.0),
        }
        variants.push(effective_font_options(&changed, 1.0, 1.0));
    }
    variants.push(effective_font_options(&settings, 1.2, 1.0));
    variants.push(effective_font_options(&settings, 1.0, 2.0));
    for requested in variants {
        let mut active = base.clone();
        let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
        let generation = cache.generation();
        let mut retained = RetainedScene::new();
        let replacement = prepare_fonts(&active, &requested).unwrap();
        assert!(matches!(replacement, FontUpdate::Replacement(_)));
        apply_fonts(
            &mut active,
            &mut cache,
            &mut retained,
            requested.clone(),
            replacement,
        );
        assert_ne!(cache.generation(), generation);
        assert_eq!(active, requested);
        let invalid = FontOptions {
            size: f32::NAN,
            ..requested.clone()
        };
        let generation = cache.generation();
        assert!(prepare_fonts(&active, &invalid).is_err());
        assert_eq!(cache.generation(), generation);
        assert_eq!(active, requested);
    }
}

#[test]
fn geometry_reports_cell_changes_even_with_same_grid_and_forces_new_connections() {
    let metrics = effective_font_options(&embedded_settings(), 1.0, 1.0)
        .stack(1.0)
        .unwrap()
        .metrics();
    let first = Geometry::calculate(80, 40, PaddingLayout::default(), metrics).unwrap();
    assert_eq!(
        first.messages(None).len(),
        2,
        "initial, reconnect and explicit queries have no snapshot"
    );
    assert!(first.messages(Some(first)).is_empty());
    let changed_cell = Geometry {
        cell: SizeInPixels {
            width: first.cell.width + 1,
            ..first.cell
        },
        ..first
    };
    assert!(matches!(
        &changed_cell.messages(Some(first))[..],
        [ClientToServerMsg::TerminalPixelDimensions { .. }]
    ));
    let padded = Geometry::calculate(80, 40, uniform(10), metrics).unwrap();
    assert_eq!(padded.messages(Some(first)).len(), 2);
    assert!(Geometry::calculate(0, 40, PaddingLayout::default(), metrics).is_none());
    assert!(Geometry::calculate(80, 0, PaddingLayout::default(), metrics).is_none());
    assert_eq!(
        Geometry::calculate(1, 1, uniform(256), metrics)
            .unwrap()
            .grid,
        Size { rows: 1, cols: 1 }
    );
}

#[test]
fn paint_only_reload_refreshes_retained_ink_without_replacing_fonts() {
    let mut settings = embedded_settings();
    let mut paints = Paints::default();
    let active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let state = crate::testing::painter::Painter::state(1, 8, |painter| painter.text(0, 0, "Ag"));
    let refresh = |retained: &mut RetainedScene, cache: &mut GlyphCache, paints: &Paints| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    refresh(&mut retained, &mut cache, &paints);
    let generation = cache.generation();
    let before = retained.flatten();
    let current = settings.clone();
    let next_paints = Paints {
        foreground: [12, 34, 56],
        ..paints
    };
    apply_settings(
        &mut settings,
        &mut paints,
        &mut retained,
        current.clone(),
        next_paints,
    );
    refresh(&mut retained, &mut cache, &paints);
    assert!(retained.rebuilt_everything());
    assert_ne!(retained.flatten(), before);
    assert_eq!(cache.generation(), generation);
    assert!(matches!(
        prepare_fonts(&active, &effective_font_options(&settings, 1.0, 1.0)).unwrap(),
        FontUpdate::Unchanged
    ));
    apply_settings(
        &mut settings,
        &mut paints,
        &mut retained,
        current,
        next_paints,
    );
    refresh(&mut retained, &mut cache, &paints);
    assert!(
        !retained.rebuilt_everything(),
        "identical reload invalidated retained ink"
    );
}

#[test]
fn host_pixel_reply_uses_current_window_grid_while_rendered_content_catches_up() {
    let metrics = crate::text::font::CellMetrics {
        width: 10,
        height: 20,
        baseline: 45,
        underline_top: 48,
        strikeout_top: 32,
        stroke: 1,
    };
    let current = Geometry {
        cell: SizeInPixels {
            width: 21,
            height: 62,
        },
        grid: Size {
            rows: 43,
            cols: 119,
        },
    };
    let old_frame_grid = Size {
        rows: 57,
        cols: 132,
    };
    let geometry = host_query_geometry(Some(current), old_frame_grid, metrics);
    assert_eq!(
        crate::host_reply::answer(b"\x1b[14t", geometry, &Paints::default(), None),
        b"\x1b[4;2666;2499t"
    );
    assert_eq!(
        crate::host_reply::answer(b"\x1b[16t", geometry, &Paints::default(), None),
        b"\x1b[6;62;21t"
    );
    let initial = host_query_geometry(None, old_frame_grid, metrics);
    assert_eq!(initial.rows, 57);
    assert_eq!(initial.cols, 132);
    assert_eq!((initial.cell_width, initial.cell_height), (10, 20));
}

#[test]
fn font_reload_zoom_and_scale_geometry_share_selection_frame_and_copy_transition() {
    use crate::testing::painter::Painter;
    let original_settings = embedded_settings();
    let initial = effective_font_options(&original_settings, 1.0, 1.0);
    let initial_metrics = initial.stack(1.0).unwrap().metrics();
    let width = initial_metrics.width * 80;
    let height = initial_metrics.height * 8;
    let first =
        Geometry::calculate(width, height, PaddingLayout::default(), initial_metrics).unwrap();
    let changed = TerminalConfig {
        font_family: Some("Noto Sans Mono CJK SC".into()),
        system_fonts: Some(true),
        ..original_settings.clone()
    };
    for requested in [
        effective_font_options(&changed, 1.0, 1.0),
        effective_font_options(&original_settings, 1.5, 1.0),
        effective_font_options(&original_settings, 1.0, 1.5),
    ] {
        let replacement = if requested.family.is_some() {
            // A regular-family reload uses deterministic bundled discovery.
            let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
            let discovery = crate::text::discovery::Discovery::synthetic(&directory).unwrap();
            GlyphCache::new(
                crate::text::font::FontStack::build_with(&requested, Some(discovery)).unwrap(),
            )
        } else {
            let FontUpdate::Replacement(cache) = prepare_fonts(&initial, &requested).unwrap()
            else {
                panic!("expected font replacement");
            };
            *cache
        };
        let geometry = Geometry::calculate(
            width,
            height,
            PaddingLayout::default(),
            replacement.metrics(),
        )
        .unwrap();
        assert!(geometry.grid.cols < 70);
        let text = format!("{}ABCD end", "x".repeat(70));
        let mut state = Painter::state(first.grid.rows, first.grid.cols, |p| p.text(0, 0, &text));
        let mut selection = LocalSelection::default();
        selection.start(&state, 0, 70);
        selection.extend(0, 73);
        // This is the same geometry message/capture hook used by App after
        // successful preparation for reload, keyboard zoom and monitor scale.
        for message in geometry.messages(Some(first)) {
            if let ClientToServerMsg::TerminalResize { new_size } = message {
                selection.resizing(&state, new_size.rows, new_size.cols);
            }
        }
        let frame = Painter::frame(geometry.grid.rows, geometry.grid.cols, |p| {
            p.full_repaint();
            for (row, chunk) in text.as_bytes().chunks(geometry.grid.cols).enumerate() {
                p.text(row, 0, std::str::from_utf8(chunk).unwrap());
            }
        });
        selection.apply_frame(&mut state, &frame).unwrap();
        assert_eq!(selection.text(state.screen()).as_deref(), Some("ABCD"));
        assert_eq!(
            selection.range(),
            Some(
                Selection::at(70 / geometry.grid.cols, 70 % geometry.grid.cols)
                    .extended_to(73 / geometry.grid.cols, 73 % geometry.grid.cols)
            )
        );
        let update = Painter::frame(geometry.grid.rows, geometry.grid.cols, |p| {
            for (offset, ch) in "WXYZ".char_indices() {
                let index = 70 + offset;
                p.text(
                    index / geometry.grid.cols,
                    index % geometry.grid.cols,
                    &ch.to_string(),
                );
            }
        });
        selection.apply_frame(&mut state, &update).unwrap();
        assert_eq!(selection.range(), None);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("ABCD"));

        // Start a different selection after the same production resize hook.
        // Its row/column must change for each actual font-derived grid.
        let text = format!(
            "{}ABCD{}WXYZ{}",
            "x".repeat(70),
            "y".repeat(16),
            "z".repeat(46)
        );
        let old_frame = Painter::frame(first.grid.rows, first.grid.cols, |p| {
            p.full_repaint();
            for (row, chunk) in text.as_bytes().chunks(first.grid.cols).enumerate() {
                p.text(row, 0, std::str::from_utf8(chunk).unwrap());
            }
        });
        let mut state = TerminalState::new(first.grid.rows, first.grid.cols);
        state.apply_frame(&old_frame).unwrap();
        let mut selection = LocalSelection::default();
        selection.start(&state, 0, 70);
        selection.extend(0, 73);
        for message in geometry.messages(Some(first)) {
            if let ClientToServerMsg::TerminalResize { new_size } = message {
                selection.resizing(&state, new_size.rows, new_size.cols);
            }
        }
        let old_range = Selection::at(90 / first.grid.cols, 90 % first.grid.cols)
            .extended_to(93 / first.grid.cols, 93 % first.grid.cols);
        selection.start(&state, old_range.anchor.0, old_range.anchor.1);
        selection.extend(old_range.head.0, old_range.head.1);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("WXYZ"));
        selection.apply_frame(&mut state, &old_frame).unwrap();
        let frame = Painter::frame(geometry.grid.rows, geometry.grid.cols, |p| {
            p.full_repaint();
            for (row, chunk) in text.as_bytes().chunks(geometry.grid.cols).enumerate() {
                p.text(row, 0, std::str::from_utf8(chunk).unwrap());
            }
        });
        selection.apply_frame(&mut state, &frame).unwrap();
        let expected = Selection::at(90 / geometry.grid.cols, 90 % geometry.grid.cols)
            .extended_to(93 / geometry.grid.cols, 93 % geometry.grid.cols);
        assert_ne!(expected, old_range);
        assert_ne!(old_range.text(state.screen()), "WXYZ");
        assert_eq!(expected.text(state.screen()), "WXYZ");
        assert_eq!(selection.range(), Some(expected));
        assert_eq!(selection.text(state.screen()).as_deref(), Some("WXYZ"));
        // Mirror App's session-switch clear/state reset before the next frame.
        selection.clear();
        state = TerminalState::new(geometry.grid.rows, geometry.grid.cols);
        selection.apply_frame(&mut state, &old_frame).unwrap();
        assert_eq!(selection.range(), None);
        assert_eq!(selection.text(state.screen()), None);
    }
    // Failed font preparation never reaches the geometry/capture hook.
    let invalid = FontOptions {
        size: f32::NAN,
        ..initial.clone()
    };
    assert!(prepare_fonts(&initial, &invalid).is_err());
    let mut state = Painter::state(3, 80, |p| p.text(0, 0, "old!"));
    let mut selection = LocalSelection::default();
    selection.start(&state, 0, 0);
    selection.extend(0, 3);
    selection
        .apply_frame(&mut state, &Painter::frame(3, 80, |p| p.text(0, 0, "new!")))
        .unwrap();
    assert_eq!(selection.text(state.screen()).as_deref(), Some("new!"));
}

#[test]
fn ligature_reload_from_files_preserves_warmed_caches_cells_selection_and_geometry() {
    use crate::testing::painter::Painter;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    let drop_ins = directory.path().join("config.d");
    std::fs::create_dir(&drop_ins).unwrap();
    std::fs::write(&path, "terminal { system_fonts false; }").unwrap();
    let opts = CliArgs {
        config: Some(path.clone()),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    };
    let load = || {
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths())
            .unwrap()
            .0
            .terminal
    };
    let mut settings = load();
    let mut active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let state = Painter::state(3, 16, |p| {
        p.text(0, 0, "a->b =>");
        p.cluster(1, 0, "e\u{301}", 1);
        p.wide(1, 3, '😀');
        p.wide(2, 0, '中');
        p.cursor(0, 10, crate::emulation::screen_buffer::CursorShape::Beam);
    });
    let mut selection = LocalSelection::default();
    selection.start(&state, 0, 1);
    selection.extend(0, 2);
    retained.set_selection(selection.range());
    let range = selection.range();
    let cursor = state.cursor_position();
    let cells: Vec<_> = (0..3)
        .flat_map(|row| (0..16).map(move |col| (row, col)))
        .map(|(row, col)| state.screen().cell(row, col))
        .collect();
    let refresh = |retained: &mut RetainedScene, cache: &mut GlyphCache| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &Paints::default(),
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    refresh(&mut retained, &mut cache);
    let joined = retained.flatten();
    let original_geometry =
        Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics()).unwrap();
    let generation = cache.generation();
    let font = cache.primary_of(crate::text::font::FaceStyle::Regular);
    let joined_ids = cache.shape(font, "->");
    let mut previous = true;
    for (name, enabled) in [
        ("ligatures", true),
        ("font_ligatures", true),
        ("ligatures", false),
        ("font_ligatures", false),
        ("font_ligatures", true),
        ("ligatures", false),
        ("ligatures", true),
    ] {
        std::fs::write(
            drop_ins.join("20-ligatures.kdl"),
            format!("terminal {{ {name} {enabled}; }}"),
        )
        .unwrap();
        let next = load();
        let requested = effective_font_options(&next, 1.0, 1.0);
        let update = prepare_fonts(&active, &requested).unwrap();
        assert_eq!(
            matches!(update, FontUpdate::ShapingOnly),
            previous != enabled
        );
        let entries = cache.entries();
        let clusters = cache.cluster_entries();
        let shaped_clusters = cache.shaped_clusters();
        let atlas = (cache.atlases().mask.stamp(), cache.atlases().color.stamp());
        apply_fonts(&mut active, &mut cache, &mut retained, requested, update);
        if previous != enabled {
            assert_eq!(cache.shaped_runs(), 0);
        }
        assert_eq!(cache.shaped_clusters(), shaped_clusters);
        assert_eq!(cache.entries(), entries);
        assert_eq!(cache.cluster_entries(), clusters);
        assert_eq!(
            (cache.atlases().mask.stamp(), cache.atlases().color.stamp()),
            atlas
        );
        assert_eq!(cache.generation(), generation);
        assert_eq!(
            cache.primary_of(crate::text::font::FaceStyle::Regular),
            font
        );
        assert!(
            Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics())
                .unwrap()
                .messages(Some(original_geometry))
                .is_empty()
        );
        refresh(&mut retained, &mut cache);
        if previous != enabled {
            assert!(retained.rebuilt_everything());
        }
        if enabled {
            assert_eq!(retained.flatten(), joined);
        } else {
            assert_ne!(retained.flatten(), joined);
        }
        let glyphs = cache.shape(font, "->");
        // Disabled production scenes use nominal glyphs; direct shape() remains
        // available for explicit feature callers and is bypassed by the scene.
        if enabled {
            assert_eq!(glyphs, joined_ids);
        }
        assert_eq!(selection.range(), range);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("->"));
        assert_eq!(state.cursor_position(), cursor);
        for (index, cell) in cells.iter().enumerate() {
            assert_eq!(state.screen().cell(index / 16, index % 16), *cell);
        }
        assert_eq!(active, effective_font_options(&next, 1.0, 1.0));
        settings = next;
        previous = enabled;
    }
    // Invalid main configuration aborts loading before fonts/settings commit.
    let before = retained.flatten();
    let atlas = cache.atlases().mask.stamp();
    std::fs::write(&path, "terminal { ligatures \"false\"; }").unwrap();
    assert!(
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths()).is_err()
    );
    assert_eq!(settings.font_ligatures, Some(true));
    let invalid = FontOptions {
        size: f32::NAN,
        ligatures: false,
        ..active.clone()
    };
    assert!(prepare_fonts(&active, &invalid).is_err());
    assert_eq!(cache.atlases().mask.stamp(), atlas);
    assert_eq!(cache.generation(), generation);
    assert_eq!(retained.flatten(), before);
    assert_eq!(selection.range(), range);
    assert_eq!(selection.text(state.screen()).as_deref(), Some("->"));
    let mixed = FontOptions {
        size: active.size + 2.0,
        ligatures: false,
        ..active.clone()
    };
    assert!(matches!(
        prepare_fonts(&active, &mixed).unwrap(),
        FontUpdate::Replacement(_)
    ));
    let features = FontOptions {
        features: vec![crate::text::font::FontFeature::parse("zero").unwrap()],
        ligatures: false,
        ..active.clone()
    };
    assert!(matches!(
        prepare_fonts(&active, &features).unwrap(),
        FontUpdate::ShapingOnly
    ));
}

#[test]
fn font_feature_reload_from_files_reshapes_runs_and_preserves_caches_cells_selection_and_geometry()
{
    use crate::testing::painter::Painter;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    let drop_ins = directory.path().join("config.d");
    std::fs::create_dir(&drop_ins).unwrap();
    std::fs::write(&path, "terminal { system_fonts false; }").unwrap();
    let opts = CliArgs {
        config: Some(path.clone()),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    };
    let load = || {
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths())
            .unwrap()
            .0
            .terminal
    };
    let mut active = effective_font_options(&load(), 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let state = Painter::state(3, 16, |p| {
        p.text(0, 0, "a->b =>");
        p.cluster(1, 0, "e\u{301}", 1);
        p.wide(1, 3, '😀');
        p.wide(2, 0, '中');
        p.cursor(0, 10, crate::emulation::screen_buffer::CursorShape::Beam);
    });
    let mut selection = LocalSelection::default();
    selection.start(&state, 0, 1);
    selection.extend(0, 2);
    retained.set_selection(selection.range());
    let range = selection.range();
    let cursor = state.cursor_position();
    let cells: Vec<_> = (0..3)
        .flat_map(|row| (0..16).map(move |col| (row, col)))
        .map(|(row, col)| state.screen().cell(row, col))
        .collect();
    let refresh = |retained: &mut RetainedScene, cache: &mut GlyphCache| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &Paints::default(),
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    // Preserved atlas entries can pack differently from a fresh cache. Compare
    // concrete placed geometry; GPU tests compare actual ink.
    let normalize = |mut scene: crate::render::scene::test_helpers::Scene| {
        for glyph in scene.glyphs.iter_mut().chain(scene.color_glyphs.iter_mut()) {
            glyph.entry.x = 0;
            glyph.entry.y = 0;
        }
        scene
    };
    let fresh_scene = |options: &FontOptions| {
        let mut fresh = GlyphCache::new(options.stack(1.0).unwrap());
        let mut scene = RetainedScene::new();
        scene.set_selection(range);
        refresh(&mut scene, &mut fresh);
        normalize(scene.flatten())
    };
    let check_content = |selection: &LocalSelection| {
        assert_eq!(selection.range(), range);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("->"));
        assert_eq!(state.cursor_position(), cursor);
        for (index, cell) in cells.iter().enumerate() {
            assert_eq!(state.screen().cell(index / 16, index % 16), *cell);
        }
    };
    refresh(&mut retained, &mut cache);
    let joined = normalize(retained.flatten());
    let unjoined = fresh_scene(&FontOptions {
        ligatures: false,
        ..active.clone()
    });
    assert_ne!(joined, unjoined);
    let original_geometry =
        Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics()).unwrap();
    let generation = cache.generation();
    let font = cache.primary_of(crate::text::font::FaceStyle::Regular);
    for (text, is_joined, shapes) in [
        ("font_features \"-calt\";", false, true),
        ("font_features \"zero\";", true, true),
        ("ligatures false; font_features \"+calt\";", true, true),
        ("ligatures false; font_features \"zero\";", false, true),
        ("ligatures false; font_features;", false, false),
        ("font_features \"calt\";", true, true),
    ] {
        std::fs::write(
            drop_ins.join("20-features.kdl"),
            format!("terminal {{ {text} }}"),
        )
        .unwrap();
        let requested = effective_font_options(&load(), 1.0, 1.0);
        let update = prepare_fonts(&active, &requested).unwrap();
        assert!(matches!(update, FontUpdate::ShapingOnly), "{text}");
        cache.shape(font, "->");
        let entries = cache.entries();
        let clusters = cache.cluster_entries();
        let shaped_clusters = cache.shaped_clusters();
        let atlas = (cache.atlases().mask.stamp(), cache.atlases().color.stamp());
        apply_fonts(
            &mut active,
            &mut cache,
            &mut retained,
            requested.clone(),
            update,
        );
        assert_eq!(active, requested);
        assert_eq!(cache.shaped_runs(), 0, "{text}");
        assert_eq!(cache.shapes_runs(), shapes, "{text}");
        assert_eq!(cache.shaped_clusters(), shaped_clusters);
        assert_eq!(cache.entries(), entries);
        assert_eq!(cache.cluster_entries(), clusters);
        assert_eq!(
            (cache.atlases().mask.stamp(), cache.atlases().color.stamp()),
            atlas
        );
        assert_eq!(cache.generation(), generation);
        assert_eq!(
            cache.primary_of(crate::text::font::FaceStyle::Regular),
            font
        );
        assert!(
            Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics())
                .unwrap()
                .messages(Some(original_geometry))
                .is_empty()
        );
        refresh(&mut retained, &mut cache);
        assert!(retained.rebuilt_everything(), "{text}");
        let live = normalize(retained.flatten());
        assert_eq!(live, fresh_scene(&requested), "{text}");
        assert_eq!(live == joined, is_joined, "{text}");
        if !is_joined {
            assert_eq!(live, unjoined, "{text}");
        }
        check_content(&selection);
    }
    // A combined metric change follows the metric path and still reshapes runs.
    // line_height keeps the cell width, so runs survive update_cell itself.
    for (text, joined_after) in [
        ("line_height 1.25; font_features \"-calt\";", false),
        ("line_height 1.5; font_features \"+calt\";", true),
        ("cell_width 1.25; font_features \"-calt\";", false),
        (
            "cell_width 1.25; line_height 1.5; font_features \"zero\";",
            true,
        ),
    ] {
        std::fs::write(
            drop_ins.join("20-features.kdl"),
            format!("terminal {{ {text} }}"),
        )
        .unwrap();
        let requested = effective_font_options(&load(), 1.0, 1.0);
        let update = prepare_fonts(&active, &requested).unwrap();
        assert!(matches!(update, FontUpdate::CellOnly), "{text}");
        cache.shape(font, "->");
        assert!(cache.shaped_runs() > 0);
        apply_fonts(
            &mut active,
            &mut cache,
            &mut retained,
            requested.clone(),
            update,
        );
        assert_eq!(active, requested);
        assert_eq!(cache.shaped_runs(), 0, "{text}");
        refresh(&mut retained, &mut cache);
        assert!(retained.rebuilt_everything(), "{text}");
        let live = normalize(retained.flatten());
        let fresh = fresh_scene(&requested);
        assert_eq!(live, fresh, "{text}");
        let unjoined = fresh_scene(&FontOptions {
            features: vec![crate::text::font::FontFeature::parse("-calt").unwrap()],
            ..requested.clone()
        });
        assert_eq!(live != unjoined, joined_after, "{text}");
        check_content(&selection);
    }
    // A family or size change still replaces affected font resources.
    std::fs::write(
        drop_ins.join("20-features.kdl"),
        "terminal { font_size 14; font_features \"-calt\"; }",
    )
    .unwrap();
    let requested = effective_font_options(&load(), 1.0, 1.0);
    let update = prepare_fonts(&active, &requested).unwrap();
    assert!(matches!(update, FontUpdate::Replacement(_)));
    apply_fonts(
        &mut active,
        &mut cache,
        &mut retained,
        requested.clone(),
        update,
    );
    refresh(&mut retained, &mut cache);
    assert_eq!(normalize(retained.flatten()), fresh_scene(&requested));
    check_content(&selection);
    let working = load();
    // Invalid drop-ins are skipped whole; working settings are kept.
    std::fs::write(
        drop_ins.join("30-invalid.kdl"),
        "terminal { font_size 20; font_features \"ss1\"; }",
    )
    .unwrap();
    assert_eq!(load(), working);
    assert!(matches!(
        prepare_fonts(&active, &effective_font_options(&load(), 1.0, 1.0)).unwrap(),
        FontUpdate::Unchanged
    ));
    // Invalid main configuration aborts loading before fonts/settings commit.
    std::fs::write(&path, "terminal { font_features 4; }").unwrap();
    assert!(
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths()).is_err()
    );
    assert_eq!(active, effective_font_options(&working, 1.0, 1.0));
    check_content(&selection);
}

#[test]
fn cell_metrics_fractional_dpi_zoom_rounding_grid_edges_and_hit_testing() {
    for (points, zoom) in [(12.0, 1.0), (11.3, 1.15), (13.25, 0.85)] {
        for scale in [1.0, 1.25, 1.5, 2.0, 1.0] {
            let settings = TerminalConfig {
                font_size: Some(points),
                ..embedded_settings()
            };
            let natural = effective_font_options(&settings, zoom, scale)
                .stack(1.0)
                .unwrap()
                .metrics();
            for width in [0.5, 1.0, 1.375, 3.0] {
                for height in [0.5, 1.0, 1.275, 3.0] {
                    let settings = TerminalConfig {
                        cell_width: Some(width),
                        line_height: Some(height),
                        ..settings.clone()
                    };
                    let options = effective_font_options(&settings, zoom, scale);
                    assert_eq!(options.cell.cell_width, width);
                    assert_eq!(options.cell.line_height, height);
                    let metrics = options.stack(1.0).unwrap().metrics();
                    let w = (natural.width as f32 * width).round().max(1.0) as u32;
                    let h = (natural.height as f32 * height).round().max(1.0) as u32;
                    assert_eq!((metrics.width, metrics.height), (w, h));
                    let padding = (3.0 * scale).round() as u32;
                    let exact = Geometry::calculate(
                        17 * w + 2 * padding,
                        7 * h + 2 * padding,
                        uniform(padding),
                        metrics,
                    )
                    .unwrap();
                    assert_eq!(exact.grid, Size { cols: 17, rows: 7 });
                    let below = Geometry::calculate(
                        17 * w + 2 * padding - 1,
                        7 * h + 2 * padding - 1,
                        uniform(padding),
                        metrics,
                    )
                    .unwrap();
                    assert_eq!(below.grid, Size { cols: 16, rows: 6 });
                    assert_eq!(
                        Geometry::calculate(1, 1, uniform(padding), metrics)
                            .unwrap()
                            .grid,
                        Size { cols: 1, rows: 1 }
                    );
                    assert!(Geometry::calculate(0, 20, uniform(padding), metrics).is_none());
                    assert!(Geometry::calculate(20, 0, uniform(padding), metrics).is_none());
                    let size = crate::emulation::screen_buffer::TermSize { cols: 17, rows: 7 };
                    let edge = (
                        padding as f64 + 3.0 * w as f64,
                        padding as f64 + 2.0 * h as f64,
                    );
                    assert_eq!(
                        pointer_cell(edge, (padding as i32, padding as i32), metrics, size),
                        (2, 3)
                    );
                    assert_eq!(
                        pointer_cell(
                            (edge.0 - 0.01, edge.1 - 0.01),
                            (padding as i32, padding as i32),
                            metrics,
                            size
                        ),
                        (1, 2)
                    );
                    assert_eq!(
                        pointer_cell(
                            (-10.0, -10.0),
                            (padding as i32, padding as i32),
                            metrics,
                            size
                        ),
                        (0, 0)
                    );
                    assert_eq!(
                        pointer_cell((1e6, 1e6), (padding as i32, padding as i32), metrics, size),
                        (6, 16)
                    );
                    let tiny = Geometry::calculate(1, 1, uniform(padding), metrics).unwrap();
                    let old_tiny = Geometry::calculate(1, 1, uniform(padding), natural).unwrap();
                    if tiny.cell != old_tiny.cell {
                        assert!(matches!(
                            &tiny.messages(Some(old_tiny))[..],
                            [ClientToServerMsg::TerminalPixelDimensions { .. }]
                        ));
                    }
                    let messages = exact.messages(None);
                    let ClientToServerMsg::TerminalPixelDimensions { pixel_dimensions } =
                        messages[0]
                    else {
                        panic!("pixel report first")
                    };
                    assert_eq!(
                        pixel_dimensions.character_cell_size,
                        Some(SizeInPixels {
                            width: w as usize,
                            height: h as usize
                        })
                    );
                    assert_eq!(
                        pixel_dimensions.text_area_size,
                        Some(SizeInPixels {
                            width: 17 * w as usize,
                            height: 7 * h as usize
                        })
                    );
                    assert_eq!(pixel_dimensions.text_area_grid_size, Some(exact.grid));
                    assert!(
                        matches!(messages[1], ClientToServerMsg::TerminalResize { new_size } if new_size == exact.grid)
                    );
                    assert!(exact.messages(Some(exact)).is_empty());
                    // Render frames may still contain the old grid; replies use reported geometry.
                    let geometry =
                        host_query_geometry(Some(exact), Size { cols: 80, rows: 24 }, metrics);
                    assert_eq!(
                        crate::host_reply::answer(b"\x1b[16t", geometry, &Paints::default(), None),
                        format!("\x1b[6;{h};{w}t").as_bytes()
                    );
                    assert_eq!(
                        crate::host_reply::answer(b"\x1b[14t", geometry, &Paints::default(), None),
                        format!("\x1b[4;{};{}t", 7 * h, 17 * w).as_bytes()
                    );
                }
            }
        }
    }
}

#[test]
fn baseline_offset_and_cell_metrics_file_reload_uses_metric_path_and_preserves_content_copy_and_rounding_noops(
) {
    use crate::emulation::selection::LocalSelection;
    use crate::testing::painter::Painter;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    std::fs::write(&path, "terminal { system_fonts false; }").unwrap();
    let opts = CliArgs {
        config: Some(path.clone()),
        config_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let load = || {
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths())
            .unwrap()
            .0
            .terminal
    };
    let mut active = effective_font_options(&load(), 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let mut state = Painter::state(2, 16, |p| {
        p.text(0, 0, "Ag -> fi");
        use yinz_types::structured_render::{ATTR_BOLD, ATTR_ITALIC};
        p.styled(0, 8, "Bi", |cell| cell.attrs |= ATTR_BOLD);
        p.styled(0, 10, "It", |cell| cell.attrs |= ATTR_ITALIC);
        p.styled(0, 12, "BI", |cell| cell.attrs |= ATTR_BOLD | ATTR_ITALIC);
        p.wide(1, 0, '中');
        p.wide(1, 2, '😀');
        p.cluster(1, 4, "👩‍💻", 2);
        p.cluster(1, 6, "e\u{301}", 1);
    });
    let mut selection = LocalSelection::default();
    selection.start(&state, 1, 0);
    selection.extend(1, 6);
    let expected = selection.text(state.screen());
    let range = selection.range();
    let cells: Vec<_> = (0..32)
        .map(|i| state.screen().cell(i / 16, i % 16))
        .collect();
    let refresh = |retained: &mut RetainedScene, cache: &mut GlyphCache| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &Paints::default(),
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        )
    };
    retained.set_selection(range);
    refresh(&mut retained, &mut cache);
    for (width, height, ligatures, offset) in [
        (1.0, 1.0, true, 2),
        (1.0, 1.0, true, -2),
        (1.0, 1.0, true, 64),
        (1.0, 1.0, true, 63),
        (1.0, 1.0, true, -64),
        (1.0, 1.0, false, -63),
        (1.0, 1.0, true, 0),
        (1.5, 1.0, true, 2),
        (1.5, 1.25, true, -2),
        (0.5, 0.5, false, 2),
        (3.0, 3.0, true, -2),
        (1.0, 1.0, true, 0),
        (1.001, 1.001, true, 0),
        (1.002, 1.002, false, 0),
    ] {
        std::fs::write(&path, format!("terminal {{ system_fonts false; cell_width {width}; line_height {height}; ligatures {ligatures}; baseline_offset {offset}; }}")).unwrap();
        let requested = effective_font_options(&load(), 1.0, 1.0);
        let update = prepare_fonts(&active, &requested).unwrap();
        assert!(matches!(update, FontUpdate::CellOnly));
        let offset_only = active.cell.cell_width == requested.cell.cell_width
            && active.cell.line_height == requested.cell.line_height;
        let old_metrics = cache.metrics();
        let generation = cache.generation();
        let atlas = cache.atlases().mask.stamp();
        let clusters = cache.shaped_clusters();
        let old = Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics()).unwrap();
        apply_fonts(
            &mut active,
            &mut cache,
            &mut retained,
            requested.clone(),
            update,
        );
        assert_eq!(cache.shaped_clusters(), clusters);
        let new = Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics()).unwrap();
        if (width > 1.0 && width < 1.01) || offset == 63 || offset == -63 {
            assert_eq!(cache.generation(), generation);
            assert_eq!(cache.atlases().mask.stamp(), atlas);
            assert!(new.messages(Some(old)).is_empty());
        } else {
            assert_ne!(cache.generation(), generation);
            assert_ne!(cache.atlases().mask.stamp().identity, atlas.identity);
        }
        if offset_only {
            assert_eq!(
                (cache.metrics().width, cache.metrics().height),
                (old_metrics.width, old_metrics.height)
            );
            assert!(new.messages(Some(old)).is_empty());
        }
        refresh(&mut retained, &mut cache);
        let mut fresh = GlyphCache::new(requested.stack(1.0).unwrap());
        let mut fresh_scene = RetainedScene::new();
        fresh_scene.set_selection(range);
        refresh(&mut fresh_scene, &mut fresh);
        // Preserved atlas entries can have different packing after a ligature
        // toggle. Compare concrete placed geometry; GPU tests compare actual ink.
        let normalize = |mut scene: crate::render::scene::test_helpers::Scene| {
            for glyph in scene.glyphs.iter_mut().chain(scene.color_glyphs.iter_mut()) {
                glyph.entry.x = 0;
                glyph.entry.y = 0;
            }
            scene
        };
        assert_eq!(
            normalize(retained.flatten()),
            normalize(fresh_scene.flatten())
        );
        assert_eq!(selection.range(), range);
        assert_eq!(selection.text(state.screen()), expected);
        for (i, cell) in cells.iter().enumerate() {
            assert_eq!(state.screen().cell(i / 16, i % 16), *cell);
        }
    }
    // A font/zoom/monitor-scale change still replaces affected font resources.
    for (zoom, scale) in [(1.2, 1.0), (1.2, 1.25), (1.2, 1.5), (1.2, 2.0), (1.0, 1.0)] {
        let requested = effective_font_options(&load(), zoom, scale);
        let update = prepare_fonts(&active, &requested).unwrap();
        assert!(matches!(update, FontUpdate::Replacement(_)));
        apply_fonts(&mut active, &mut cache, &mut retained, requested, update);
        assert_eq!(selection.text(state.screen()), expected);
    }
    state.set_cell_size(cache.metrics().width, cache.metrics().height);
    let generation = cache.generation();
    std::fs::write(&path, "terminal { baseline_offset 65; }").unwrap();
    assert!(
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths()).is_err()
    );
    assert_eq!(cache.generation(), generation);
    std::fs::write(
        &path,
        "terminal { system_fonts false; baseline_offset -2; }",
    )
    .unwrap();
    let requested = effective_font_options(&load(), 1.0, 1.0);
    let update = prepare_fonts(&active, &requested).unwrap();
    apply_fonts(&mut active, &mut cache, &mut retained, requested, update);
    assert_eq!(active.cell.baseline_offset, -2.0);
    assert_eq!(selection.text(state.screen()), expected);
    let dropins = dir.path().join("config.d");
    std::fs::create_dir_all(&dropins).unwrap();
    for offset in [2, -2, 0] {
        std::fs::write(
            dropins.join("10-baseline.kdl"),
            format!("terminal {{ baseline_offset {offset}; }}"),
        )
        .unwrap();
        let requested = effective_font_options(&load(), 1.0, 1.0);
        assert_eq!(requested.cell.baseline_offset, offset as f32);
        let update = prepare_fonts(&active, &requested).unwrap();
        apply_fonts(&mut active, &mut cache, &mut retained, requested, update);
        assert_eq!(selection.text(state.screen()), expected);
    }
}

#[test]
fn cell_metrics_emulation_graphics_and_wide_hit_cells_use_the_measured_cache() {
    use crate::testing::painter::{residency, Painter, Place};
    let mut state = TerminalState::new(4, 12);
    for (width, height) in [(1.0, 1.0), (1.5, 1.25), (0.5, 0.5), (1.0, 1.0)] {
        let settings = TerminalConfig {
            cell_width: Some(width),
            line_height: Some(height),
            ..embedded_settings()
        };
        let cache = GlyphCache::new(
            effective_font_options(&settings, 1.0, 1.0)
                .stack(1.0)
                .unwrap(),
        );
        let metrics = cache.metrics();
        state.set_cell_size(metrics.width, metrics.height);
        Painter::apply(&mut state, |p| {
            p.wide(1, 2, '中');
            p.graphics(&[
                residency(7, 2, 2, [1, 2, 3, 255]),
                Place::of(7, 2, 2).at(2, 3).record(),
            ]);
        });
        let images = crate::render::scene::images_of(&state, metrics);
        assert_eq!(images.len(), 1);
        assert_eq!(
            (images[0].x, images[0].y),
            ((3 * metrics.width) as i32, (2 * metrics.height) as i32)
        );
        let pad = 5;
        let first = pointer_cell(
            (
                (pad + 2 * metrics.width) as f64,
                (pad + metrics.height) as f64,
            ),
            (pad as i32, pad as i32),
            metrics,
            state.size(),
        );
        let spacer = pointer_cell(
            (
                (pad + 4 * metrics.width) as f64 - 0.01,
                (pad + 2 * metrics.height) as f64 - 0.01,
            ),
            (pad as i32, pad as i32),
            metrics,
            state.size(),
        );
        assert_eq!(first, (1, 2));
        assert_eq!(spacer, (1, 3));
        let selection = Selection::at(first.0, first.1).extended_to(spacer.0, spacer.1);
        assert_eq!(selection.text(state.screen()), "中");
        // Sixel cell changes clear old chunks; identical metrics preserve them.
        let frame = Painter::frame(4, 12, |p| {
            p.graphics(&[crate::testing::painter::sixel_chunk(
                2,
                3,
                2,
                6,
                "\x1bPq#1;2;100;0;0!2~\x1b\\",
            )])
        });
        state.apply_frame(&frame).unwrap();
        assert!(!state.sixels().is_empty());
        state.set_cell_size(metrics.width, metrics.height);
        assert!(!state.sixels().is_empty());
        state.set_cell_size(metrics.width + 1, metrics.height);
        assert!(state.sixels().is_empty());
    }
}

#[test]
fn baseline_offset_production_options_scale_round_clamp_and_keep_geometry() {
    for (zoom, scale) in [
        (1.0, 1.0),
        (1.15, 1.25),
        (0.85, 1.5),
        (1.2, 2.0),
        (1.0, 1.0),
    ] {
        for (width, height) in [(1.0, 1.0), (1.375, 1.275), (0.5, 0.5), (3.0, 3.0)] {
            let settings = TerminalConfig {
                cell_width: Some(width),
                line_height: Some(height),
                ..embedded_settings()
            };
            let zero = effective_font_options(&settings, zoom, scale)
                .stack(1.0)
                .unwrap()
                .metrics();
            let natural = effective_font_options(&embedded_settings(), zoom, scale)
                .stack(1.0)
                .unwrap()
                .metrics();
            let geometry = Geometry::calculate(400, 200, uniform(4), zero).unwrap();
            for offset in [-64, -2, 0, 2, 64] {
                let options = effective_font_options(
                    &TerminalConfig {
                        baseline_offset: Some(offset),
                        ..settings.clone()
                    },
                    zoom,
                    scale,
                );
                let physical = offset as f32 * zoom * scale as f32;
                assert_eq!(options.cell.baseline_offset, physical);
                assert_eq!(
                    (options.cell.cell_width, options.cell.line_height),
                    (width, height)
                );
                let metrics = options.stack(1.0).unwrap().metrics();
                let expected = (natural.baseline as i32
                    + (zero.height as i32 - natural.height as i32).div_euclid(2)
                    + physical.round() as i32)
                    .clamp(1, zero.height as i32) as u32;
                assert_eq!(metrics.baseline, expected, "{offset}, {zoom}, {scale}");
                assert_eq!((metrics.width, metrics.height), (zero.width, zero.height));
                let changed = Geometry::calculate(400, 200, uniform(4), metrics).unwrap();
                assert!(changed.messages(Some(geometry)).is_empty());
                let size = crate::emulation::screen_buffer::TermSize { cols: 16, rows: 8 };
                assert_eq!(
                    pointer_cell((35.0, 42.0), (4, 4), metrics, size),
                    pointer_cell((35.0, 42.0), (4, 4), zero, size)
                );
                for query in [b"\x1b[16t".as_slice(), b"\x1b[14t"] {
                    assert_eq!(
                        crate::host_reply::answer(
                            query,
                            host_query_geometry(Some(changed), changed.grid, metrics),
                            &Paints::default(),
                            None
                        ),
                        crate::host_reply::answer(
                            query,
                            host_query_geometry(Some(geometry), geometry.grid, zero),
                            &Paints::default(),
                            None
                        )
                    );
                }
            }
        }
    }
}

fn baseline_offset_equivalent_file_reloads(initial: Option<i32>, changes: &[Option<i32>]) {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ATTR_BOLD, ATTR_ITALIC};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    let dropins = dir.path().join("config.d");
    std::fs::create_dir(&dropins).unwrap();
    std::fs::write(&path, "terminal { system_fonts false; }").unwrap();
    let save = |offset: Option<i32>| {
        let setting = offset
            .map(|value| format!("baseline_offset {value};"))
            .unwrap_or_default();
        std::fs::write(
            dropins.join("10-baseline.kdl"),
            format!("terminal {{ {setting} }}"),
        )
        .unwrap();
    };
    let opts = CliArgs {
        config: Some(path),
        config_dir: Some(dir.path().to_owned()),
        ..Default::default()
    };
    let load = || {
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths())
            .unwrap()
            .0
            .terminal
    };
    save(initial);
    let mut settings = load();
    let mut paints = Paints::default();
    let mut active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let state = Painter::state(5, 24, |p| {
        for (row, attrs) in [0, ATTR_BOLD, ATTR_ITALIC, ATTR_BOLD | ATTR_ITALIC]
            .into_iter()
            .enumerate()
        {
            p.styled(row, 0, "Ag -> fi", |cell| cell.attrs |= attrs);
        }
        p.wide(4, 0, '中');
        p.wide(4, 3, '😀');
        p.cluster(4, 6, "e\u{301}", 1);
        p.cluster(4, 8, "👩‍💻", 2);
    });
    let selection = Selection::at(0, 3).extended_to(0, 4);
    let copied = selection.text(state.screen());
    let cursor = state.cursor_position();
    let cells: Vec<_> = (0..5)
        .flat_map(|row| (0..24).map(move |col| (row, col)))
        .map(|(row, col)| state.screen().cell(row, col))
        .collect();
    retained.set_selection(Some(selection));
    let refresh = |retained: &mut RetainedScene,
                   cache: &mut GlyphCache,
                   settings: &TerminalConfig,
                   paints: &Paints| {
        retained.set_transparency(crate::render::scene::Transparency {
            opacity: settings.opacity_value(),
            mode: settings.opacity_mode_or_default(),
        });
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions {
                    shape: settings
                        .cursor_style
                        .map(|_| crate::emulation::screen_buffer::CursorShape::Underline),
                    blink: settings.cursor_blink,
                    hollow: false,
                },
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    refresh(&mut retained, &mut cache, &settings, &paints);
    let original = retained.flatten();
    let metrics = cache.metrics();
    let geometry = Geometry::calculate(400, 200, PaddingLayout::default(), metrics).unwrap();
    let resources = (
        cache.generation(),
        cache.atlases().mask.stamp(),
        cache.atlases().color.stamp(),
    );
    for &offset in changes {
        // A synchronous refresh has no scheduler/blink damage. Carry one known
        // pending row through the same save as a separate positive control.
        for damaged in [false, true] {
            if damaged {
                retained.mark_row(2);
            }
            save(offset);
            let next = load();
            assert_eq!(next.baseline_offset, offset);
            let requested = effective_font_options(&next, 1.0, 1.0);
            assert_eq!(requested.stack(1.0).unwrap().metrics(), metrics);
            let update = prepare_fonts(&active, &requested).unwrap();
            apply_fonts(
                &mut active,
                &mut cache,
                &mut retained,
                requested.clone(),
                update,
            );
            let next_paints = paints;
            apply_settings(
                &mut settings,
                &mut paints,
                &mut retained,
                next.clone(),
                next_paints,
            );
            assert_eq!(settings, next);
            assert_eq!(active, requested);
            refresh(&mut retained, &mut cache, &settings, &paints);
            assert!(!retained.rebuilt_everything(), "{initial:?} -> {offset:?}");
            assert_eq!(
                retained.rebuilt_rows(),
                if damaged { &[2][..] } else { &[] }
            );
            assert_eq!(retained.flatten(), original);
            assert_eq!(
                (
                    cache.generation(),
                    cache.atlases().mask.stamp(),
                    cache.atlases().color.stamp()
                ),
                resources,
                "metrics, placement and style fitting must all remain equivalent"
            );
            assert!(
                Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics())
                    .unwrap()
                    .messages(Some(geometry))
                    .is_empty()
            );
            assert_eq!(selection.text(state.screen()), copied);
            assert_eq!(state.cursor_position(), cursor);
            for (index, cell) in cells.iter().enumerate() {
                assert_eq!(state.screen().cell(index / 24, index % 24), *cell);
            }
        }
    }
    // Effective baseline changes still refresh text; clamped baseline plus a
    // shaping change must redraw even when the regular metrics stay identical.
    for fragment in [
        "baseline_offset 2;",
        "baseline_offset -2;",
        "baseline_offset 0;",
        "baseline_offset 64;",
        "baseline_offset 63; ligatures false; font_features \"-calt\";",
    ] {
        std::fs::write(
            dropins.join("10-baseline.kdl"),
            format!("terminal {{ {fragment} }}"),
        )
        .unwrap();
        let next = load();
        let requested = effective_font_options(&next, 1.0, 1.0);
        let update = prepare_fonts(&active, &requested).unwrap();
        apply_fonts(&mut active, &mut cache, &mut retained, requested, update);
        let next_paints = paints;
        apply_settings(&mut settings, &mut paints, &mut retained, next, next_paints);
        refresh(&mut retained, &mut cache, &settings, &paints);
        assert!(retained.rebuilt_everything(), "{fragment}");
    }
    // Keep the baseline equivalent while changing each unrelated visual input.
    // The cursor/opacity inputs use the same values passed by the window draw.
    for field in [
        "paints",
        "cursor",
        "opacity",
        "padding",
        "padding_sides",
        "padding_balance",
    ] {
        let mut next = settings.clone();
        next.baseline_offset = Some(if settings.baseline_offset == Some(63) {
            64
        } else {
            63
        });
        let mut next_paints = paints;
        match field {
            "paints" => next_paints.foreground = [12, 34, 56],
            "cursor" => {
                next.cursor_style = Some(yinz_types::input::native_terminal::CursorStyle::Underline)
            },
            "opacity" => next.opacity = Some(0.5),
            "padding" => next.padding = Some(8.0),
            "padding_sides" => {
                next.padding_left = Some(6.0);
                next.padding_top = Some(1.5);
            },
            "padding_balance" => next.padding_balance = Some(!settings.padding_balance_enabled()),
            _ => unreachable!(),
        }
        let requested = effective_font_options(&next, 1.0, 1.0);
        let update = prepare_fonts(&active, &requested).unwrap();
        let generation = cache.generation();
        apply_fonts(&mut active, &mut cache, &mut retained, requested, update);
        apply_settings(
            &mut settings,
            &mut paints,
            &mut retained,
            next.clone(),
            next_paints,
        );
        refresh(&mut retained, &mut cache, &settings, &paints);
        assert!(retained.rebuilt_everything(), "{field}");
        assert_eq!(settings, next);
        assert_eq!(paints, next_paints);
        assert_eq!(cache.generation(), generation);
    }
}

#[test]
fn baseline_offset_omitted_zero_file_reload_preserves_clean_and_damaged_rows() {
    baseline_offset_equivalent_file_reloads(None, &[None, Some(0), Some(0), None]);
}

#[test]
fn baseline_offset_clamped_file_reload_preserves_clean_and_damaged_rows() {
    for sign in [-1, 1] {
        baseline_offset_equivalent_file_reloads(
            Some(sign * 64),
            &[Some(sign * 63), Some(sign * 64)],
        );
    }
}

#[test]
fn baseline_offset_saved_file_reload_retains_inline_images_through_full_apply() {
    use crate::testing::painter::{residency, sixel_chunk, Painter, Place};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    let dropins = dir.path().join("config.d");
    std::fs::create_dir(&dropins).unwrap();
    std::fs::write(&path, "terminal { system_fonts false; }").unwrap();
    let opts = CliArgs {
        config: Some(path),
        config_dir: Some(dir.path().to_owned()),
        ..Default::default()
    };
    let load = || {
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths())
            .unwrap()
            .0
            .terminal
    };
    let mut settings = load();
    let mut paints = Paints::default();
    let mut active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let state = Painter::state(5, 24, |p| {
        use yinz_types::structured_render::{ATTR_BOLD, ATTR_ITALIC};
        for (row, attrs) in [0, ATTR_BOLD, ATTR_ITALIC, ATTR_BOLD | ATTR_ITALIC]
            .into_iter()
            .enumerate()
        {
            p.styled(row, 0, "Ag -> fi", |cell| cell.attrs |= attrs);
        }
        p.wide(4, 0, '中');
        p.wide(4, 3, '😀');
        p.cluster(4, 6, "e\u{301}", 1);
        p.cluster(4, 8, "👩‍💻", 2);
        p.graphics(&[
            residency(1, 12, 8, [0, 255, 0, 255]),
            Place::of(1, 12, 8).at(1, 20).record(),
            sixel_chunk(3, 20, 8, 6, "\x1bP0;1;0q\"1;1;8;6#0;2;100;0;0!8~\x1b\\"),
        ]);
    });
    let selection = Selection::at(0, 0).extended_to(0, 4);
    let copied = selection.text(state.screen());
    let cursor = state.cursor_position();
    let cells: Vec<_> = (0..5)
        .flat_map(|row| (0..24).map(move |col| (row, col)))
        .map(|(r, c)| state.screen().cell(r, c))
        .collect();
    let mut retained = RetainedScene::new();
    retained.set_selection(Some(selection));
    let refresh = |scene: &mut RetainedScene, cache: &mut GlyphCache| {
        scene.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &Paints::default(),
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        )
    };
    refresh(&mut retained, &mut cache);
    let original = retained.flatten();
    assert_eq!(original.images.len(), 2);
    let geometry =
        Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics()).unwrap();
    let baseline = cache.metrics().baseline;
    for offset in [2, -2, 0] {
        std::fs::write(
            dropins.join("10-baseline.kdl"),
            format!("terminal {{ baseline_offset {offset}; }}"),
        )
        .unwrap();
        let next = load();
        let requested = effective_font_options(&next, 1.0, 1.0);
        let update = prepare_fonts(&active, &requested).unwrap();
        let generation = cache.generation();
        apply_fonts(
            &mut active,
            &mut cache,
            &mut retained,
            requested.clone(),
            update,
        );
        let next_paints = paints;
        apply_settings(
            &mut settings,
            &mut paints,
            &mut retained,
            next.clone(),
            next_paints,
        );
        refresh(&mut retained, &mut cache);
        assert!(retained.rebuilt_everything());
        assert_ne!(cache.generation(), generation);
        assert!(!retained.replaced_images());
        assert_eq!(retained.images(), original.images);
        assert_eq!(retained.all_images(), original.images);
        assert_eq!(retained.resident_images(), original.resident_images);
        assert_eq!(cache.metrics().baseline as i32, baseline as i32 + offset);
        assert!(
            Geometry::calculate(400, 200, PaddingLayout::default(), cache.metrics())
                .unwrap()
                .messages(Some(geometry))
                .is_empty()
        );
        assert_eq!(settings, next);
        assert_eq!(selection.text(state.screen()), copied);
        assert_eq!(state.cursor_position(), cursor);
        for (i, cell) in cells.iter().enumerate() {
            assert_eq!(state.screen().cell(i / 24, i % 24), *cell);
        }
        let mut fresh = RetainedScene::new();
        fresh.set_selection(Some(selection));
        let mut fresh_cache = GlyphCache::new(requested.stack(1.0).unwrap());
        refresh(&mut fresh, &mut fresh_cache);
        assert_eq!(retained.flatten(), fresh.flatten());
        if offset == 0 {
            assert_eq!(retained.flatten(), original);
        } else {
            assert_ne!(retained.flatten(), original);
        }
    }
}

#[test]
fn native_startup_dimensions_seed_budget() {
    use yinz_types::structured_render::{decode, FrameBuilder, WireCell};

    for (cols, rows, expected) in [
        (None, None, Some((120, 40))),
        (Some(120), Some(40), Some((120, 40))),
        (Some(4096), Some(1), Some((4096, 1))),
        (Some(1024), Some(1024), Some((1024, 1024))),
        (Some(1024), Some(1025), None),
        (Some(2048), Some(2048), Some((1024, 1024))),
        (Some(4096), Some(4096), Some((1024, 1024))),
    ] {
        let args = TerminalArgs {
            cols,
            rows,
            ..Default::default()
        };
        let raw = args.opening_size();
        assert_eq!(raw.cols, usize::from(cols.unwrap_or(120)));
        assert_eq!(raw.rows, usize::from(rows.unwrap_or(40)));
        let seed = graphical_opening_size(&args);
        assert!((1..=raw.cols).contains(&seed.cols));
        assert!((1..=raw.rows).contains(&seed.rows));
        assert!(seed.cols * seed.rows <= STARTUP_CELL_LIMIT);
        if let Some(expected) = expected {
            assert_eq!((seed.cols, seed.rows), expected);
        }
    }

    let args = TerminalArgs {
        cols: Some(2048),
        rows: Some(2048),
        ..Default::default()
    };
    let seed = graphical_opening_size(&args);
    let state = TerminalState::new(seed.rows, seed.cols);
    for new_session in [true, false] {
        let message = yinz_client::native_first_message(
            &crate::testing::paths(),
            &CliArgs::default(),
            &Default::default(),
            &Default::default(),
            None,
            None,
            None,
            seed,
            new_session,
            true,
            false,
            None,
        );
        let assets = match message {
            ClientToServerMsg::FirstClientConnected { cli_assets } if new_session => cli_assets,
            ClientToServerMsg::AttachClient { cli_assets, .. } if !new_session => cli_assets,
            other => panic!("unexpected native handshake: {other:?}"),
        };
        assert_eq!(
            assets.terminal_window_size,
            Size {
                cols: state.size().cols,
                rows: state.size().rows
            }
        );
    }

    let mut frame = FrameBuilder::new(seed.cols as u16, seed.rows as u16, 1);
    let cells = vec![
        WireCell {
            ch: 'x' as u32,
            ..WireCell::BLANK
        };
        seed.cols
    ];
    for row in 0..seed.rows {
        frame.push_row(row as u16, 0, &cells);
    }
    let bytes = frame.finish();
    let view = decode(&bytes).unwrap();
    assert_eq!(usize::from(view.header().cols), seed.cols);
    assert_eq!(usize::from(view.header().rows), seed.rows);
    assert_eq!(
        view.rows().map(|(_, cells)| cells.len()).sum::<usize>(),
        STARTUP_CELL_LIMIT
    );
    assert!(bytes.len() < yinz_ipc::MAX_IPC_FRAME_LEN);
    assert!(bytes.capacity() < yinz_ipc::MAX_IPC_FRAME_LEN);
}

#[test]
fn native_startup_dimensions_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native-terminal-window.json");
    let mut settings = TerminalConfig {
        initial_columns: Some(100),
        initial_rows: Some(30),
        ..embedded_settings()
    };
    let args = TerminalArgs::default();
    assert_eq!(startup_mode(&args, &settings), StartupMode::Windowed);
    settings.startup_mode = Some(StartupMode::Remember);
    assert_eq!(startup_mode(&args, &settings), StartupMode::Remember);
    let extent = |args: &TerminalArgs, settings: &TerminalConfig| {
        let metrics = effective_font_options(settings, 1.0, 1.0)
            .stack(1.0)
            .unwrap()
            .metrics();
        let remembered = remembered_size(startup_mode(args, settings), &path);
        StartupSize::resolve(args, settings, remembered).extent(
            metrics,
            uniform(4),
            PhysicalSize::new(STARTUP_AXIS_LIMIT, STARTUP_AXIS_LIMIT),
        )
    };
    let cell_extent = |columns, rows| {
        let metrics = effective_font_options(&settings, 1.0, 1.0)
            .stack(1.0)
            .unwrap()
            .metrics();
        PhysicalSize::new(metrics.width * columns + 8, metrics.height * rows + 8)
    };
    assert_eq!(extent(&args, &settings), cell_extent(100, 30));
    for bad in ["{", "[800]", "[99,721]", "[800,16385]"] {
        std::fs::write(&path, bad).unwrap();
        assert_eq!(extent(&args, &settings), cell_extent(100, 30), "{bad}");
    }
    std::fs::write(&path, "[801,721]").unwrap();
    assert_eq!(extent(&args, &settings), PhysicalSize::new(801, 721));
    let windowed = TerminalArgs {
        startup_mode: Some(StartupMode::Windowed),
        ..args.clone()
    };
    assert_eq!(extent(&windowed, &settings), cell_extent(100, 30));
    let columns = TerminalArgs {
        cols: Some(120),
        ..args.clone()
    };
    assert_eq!(
        extent(&columns, &settings),
        PhysicalSize::new(cell_extent(120, 40).width, 721)
    );
    let rows = TerminalArgs {
        rows: Some(40),
        ..args.clone()
    };
    assert_eq!(
        extent(&rows, &settings),
        PhysicalSize::new(801, cell_extent(120, 40).height)
    );
    let both = TerminalArgs {
        cols: Some(120),
        ..rows
    };
    assert_eq!(extent(&both, &settings), cell_extent(120, 40));
    for (columns, rows, grid) in [
        (None, None, (120, 40)),
        (Some(100), None, (100, 40)),
        (None, Some(30), (120, 30)),
    ] {
        let config = TerminalConfig {
            initial_columns: columns,
            initial_rows: rows,
            ..settings.clone()
        };
        assert_eq!(extent(&windowed, &config), cell_extent(grid.0, grid.1));
    }
    assert_eq!(
        args.opening_size(),
        Size {
            cols: 120,
            rows: 40
        }
    );
}

#[test]
fn native_startup_dimensions_geometry() {
    let args = TerminalArgs::default();
    let settings = TerminalConfig {
        initial_columns: Some(100),
        initial_rows: Some(30),
        padding: Some(3.5),
        cell_width: Some(1.375),
        line_height: Some(1.275),
        ..embedded_settings()
    };
    let target = StartupSize::resolve(&args, &settings, None);
    let expected_grid = Size {
        cols: 100,
        rows: 30,
    };
    let monitor = PhysicalSize::new(4500, 2800);
    for scale in [1.0, 1.25, 2.0] {
        let cache = GlyphCache::new(
            effective_font_options(&settings, 1.0, scale)
                .stack(1.0)
                .unwrap(),
        );
        let metrics = cache.metrics();
        let layout = padding_layout(&settings, scale);
        assert_eq!(layout, uniform((3.5 * scale).round() as u32));
        let padding = layout.margins.left;
        let extent = target.extent(metrics, layout, monitor);
        assert_eq!(
            extent,
            PhysicalSize::new(
                100 * metrics.width + 2 * padding,
                30 * metrics.height + 2 * padding
            )
        );
        assert_eq!(
            Geometry::calculate(extent.width, extent.height, uniform(padding), metrics)
                .unwrap()
                .grid,
            expected_grid
        );
        let smaller =
            PhysicalSize::new(extent.width - metrics.width, extent.height - metrics.height);
        let ceiling = correction_bounds(smaller, extent, monitor);
        let corrected = target.extent(metrics, layout, ceiling);
        assert_eq!(corrected, smaller);
        assert_eq!(
            Geometry::calculate(corrected.width, corrected.height, uniform(padding), metrics)
                .unwrap()
                .grid,
            Size { cols: 99, rows: 29 }
        );
    }
    assert!(!client_sized(StartupMode::Fullscreen));
    assert!(!client_sized(StartupMode::Maximized));
    assert!(client_sized(StartupMode::Remember));
    assert!(client_sized(StartupMode::Windowed));
}

#[test]
fn native_startup_dimensions_remember_budget() {
    let metrics = crate::text::font::CellMetrics {
        width: 2,
        height: 3,
        baseline: 2,
        underline_top: 2,
        strikeout_top: 1,
        stroke: 1,
    };
    let boundary = PhysicalSize::new(STARTUP_AXIS_LIMIT, STARTUP_AXIS_LIMIT);
    let raw = PhysicalSize::new(7680, 4320);
    let raw_grid = Geometry::grid_size(raw.width, raw.height, PaddingLayout::default(), metrics);
    assert!(raw.width as usize * raw.height as usize <= STARTUP_PIXEL_LIMIT);
    assert!(raw_grid.cols * raw_grid.rows > STARTUP_CELL_LIMIT);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native-terminal-window.json");
    std::fs::write(&path, "[7680,4320]").unwrap();
    let remembered = remembered_size(StartupMode::Remember, &path);
    assert_eq!(remembered, Some((7680, 4320)));
    let settings = embedded_settings();
    let args = TerminalArgs::default();
    let target = StartupSize::resolve(&args, &settings, remembered);
    let large_metrics = crate::text::font::CellMetrics {
        width: 6,
        height: 6,
        ..metrics
    };
    let estimate = target.extent(large_metrics, PaddingLayout::default(), boundary);
    assert_eq!(estimate, raw);
    assert!(check_startup_extent(
        estimate,
        Geometry::grid_size(
            estimate.width,
            estimate.height,
            PaddingLayout::default(),
            large_metrics
        )
    )
    .is_ok());

    let safe = |extent: PhysicalSize<u32>, padding| {
        let geometry =
            Geometry::calculate(extent.width, extent.height, uniform(padding), metrics).unwrap();
        check_startup_extent(extent, geometry.grid).unwrap();
        geometry
    };
    let corrected = target.extent(metrics, PaddingLayout::default(), boundary);
    assert!(corrected.width < raw.width && corrected.height < raw.height);
    let geometry = safe(corrected, 0);
    assert_eq!(geometry.messages(None).len(), 2);
    let rounded = wayland_correction(
        &target,
        corrected,
        corrected,
        PaddingLayout::default(),
        metrics,
        1.5,
    )
    .unwrap()
    .to_physical(1.5);
    assert!(rounded.width <= corrected.width && rounded.height <= corrected.height);
    safe(rounded, 0);

    let mixed = TerminalArgs {
        cols: Some(4096),
        ..args.clone()
    };
    let mixed =
        StartupSize::resolve(&mixed, &settings, remembered).extent(metrics, uniform(8), boundary);
    assert!(mixed.width < 4096 * metrics.width + 16);
    safe(mixed, 8);
    let residual = StartupSize::resolve(&args, &settings, Some((801, 721))).extent(
        metrics,
        uniform(8),
        boundary,
    );
    assert_eq!(residual, PhysicalSize::new(801, 721));
    safe(residual, 8);

    let insufficient = PhysicalSize::new(raw.width - 1, raw.height);
    for extent in [raw, insufficient] {
        assert!(check_startup_extent(
            extent,
            Geometry::grid_size(
                extent.width,
                extent.height,
                PaddingLayout::default(),
                metrics
            )
        )
        .is_err());
    }
}

#[test]
fn native_startup_dimensions_resize_order() {
    let metrics = effective_font_options(&embedded_settings(), 1.0, 1.0)
        .stack(1.0)
        .unwrap()
        .metrics();
    let first = PhysicalSize::new(100 * metrics.width, 30 * metrics.height);
    let geometry =
        Geometry::calculate(first.width, first.height, PaddingLayout::default(), metrics).unwrap();
    let mut connection = ConnectionGeometry::new(
        Size {
            cols: 120,
            rows: 40,
        },
        Instant::now(),
    );
    assert!(connection.messages(geometry).is_empty());
    connection.received_frame = true;
    let messages = connection.messages(geometry);
    assert!(matches!(messages.as_slice(),
        [ClientToServerMsg::TerminalPixelDimensions { pixel_dimensions }, ClientToServerMsg::TerminalResize { new_size }]
            if pixel_dimensions.text_area_grid_size == Some(geometry.grid) && *new_size == geometry.grid
    ));
    assert!(geometry.messages(Some(geometry)).is_empty());
    assert!(Geometry::calculate(0, first.height, PaddingLayout::default(), metrics).is_none());
    let queued = PhysicalSize::new(first.width - metrics.width, first.height);
    let resize = Geometry::calculate(
        queued.width,
        queued.height,
        PaddingLayout::default(),
        metrics,
    )
    .unwrap();
    connection.reported = Some(geometry);
    assert!(matches!(connection.messages(resize).as_slice(),
        [ClientToServerMsg::TerminalPixelDimensions { .. }, ClientToServerMsg::TerminalResize { new_size }]
            if *new_size == Size { cols: 99, rows: 30 }
    ));
}

#[test]
fn native_startup_dimensions_save_without_resize() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    std::fs::write(
        &path,
        "terminal { system_fonts false; padding 4; initial_columns 80; initial_rows 24; }",
    )
    .unwrap();
    let opts = CliArgs {
        config: Some(path),
        config_dir: Some(dir.path().into()),
        ..Default::default()
    };
    let load = || {
        yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths())
            .unwrap()
            .0
            .terminal
    };
    let mut settings = load();
    assert_eq!(
        (settings.initial_columns, settings.initial_rows),
        (Some(80), Some(24))
    );
    let mut active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let mut paints = Paints::default();
    let state = crate::testing::painter::Painter::state(4, 24, |painter| {
        painter.text(0, 0, "startup marker")
    });
    let selection = Selection::at(0, 0).extended_to(0, 6);
    let before_copy = selection.text(state.screen());
    retained.set_selection(Some(selection));
    let refresh = |retained: &mut RetainedScene, cache: &mut GlyphCache, paints: &Paints| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    refresh(&mut retained, &mut cache, &paints);
    let before_scene = retained.flatten();
    let generation = cache.generation();
    let metrics = cache.metrics();
    let grant = PhysicalSize::new(800, 600);
    let current = Geometry::calculate(
        grant.width,
        grant.height,
        padding_layout(&settings, 1.0),
        metrics,
    )
    .unwrap();

    yinz_config::config::Config::write_managed_fragment(
        &dir.path().join("config.d"),
        "terminal { initial_columns 100; initial_rows 30; }",
    )
    .unwrap();
    let next = load();
    let requested = effective_font_options(&next, 1.0, 1.0);
    let update = prepare_fonts(&active, &requested).unwrap();
    assert!(matches!(update, FontUpdate::Unchanged));
    apply_fonts(&mut active, &mut cache, &mut retained, requested, update);
    let next_paints = paints;
    apply_settings(&mut settings, &mut paints, &mut retained, next, next_paints);
    refresh(&mut retained, &mut cache, &paints);
    assert!(!retained.rebuilt_everything());
    assert_eq!(retained.flatten(), before_scene);
    assert_eq!(cache.generation(), generation);
    assert_eq!(selection.text(state.screen()), before_copy);
    let padding = padding_layout(&settings, 1.0);
    let open_geometry =
        Geometry::calculate(grant.width, grant.height, padding, cache.metrics()).unwrap();
    assert!(open_geometry.messages(Some(current)).is_empty());
    let new_extent = StartupSize::resolve(&TerminalArgs::default(), &settings, None).extent(
        metrics,
        padding,
        PhysicalSize::new(4000, 3000),
    );
    assert_eq!(
        Geometry::calculate(new_extent.width, new_extent.height, padding, metrics)
            .unwrap()
            .grid,
        Size {
            cols: 100,
            rows: 30
        }
    );
}

#[test]
fn native_startup_x11_placement_settles_before_geometry() {
    let now = Instant::now();
    let settings = TerminalConfig {
        cell_width: Some(0.55),
        padding: Some(4.0),
        ..embedded_settings()
    };
    let metrics = |scale| {
        effective_font_options(&settings, 1.0, scale)
            .stack(1.0)
            .unwrap()
            .metrics()
    };
    let target = StartupSize::resolve(&TerminalArgs::default(), &settings, None);
    let monitor = PhysicalSize::new(2560, 1440);
    let hint = target.extent(metrics(1.0), uniform(4), monitor);
    assert_eq!(hint.width, 488);
    let mut opening = OpeningGeometry::new(
        WindowBackend::X11,
        StartupCorrection {
            target,
            hint: WindowSize::Physical(hint),
            wayland_ceiling: None,
        },
        now,
    );
    assert!(!opening.placement_ready(now, true));
    let placed = now + OPENING_QUIET - Duration::from_millis(1);
    opening.placement_signal(placed); // Moved, followed by the DPI event.
    assert!(!opening.placement_ready(now + OPENING_QUIET, true));
    let settled = opening.wake_at();
    assert!(opening.placement_ready(settled, true));
    let OpeningPhase::Placement { correction, .. } = &opening.phase else {
        panic!("placement consumed early")
    };
    let (_, expected) = correction
        .request(hint, monitor, 2.0, uniform(8), metrics(2.0))
        .unwrap();
    // The writer leaves the physical extent at 488 during the DPI callback.
    // The measured request uses 9px cells rather than Winit's ratio width of 976.
    assert_eq!(expected.width, 1096);
    opening.phase = OpeningPhase::Grant {
        expected,
        deadline: settled + OPENING_GRANT_LIMIT,
    };
    assert!(!opening.grant_settled(settled, hint));
    assert!(opening.grant_settled(settled, expected));
    assert!(opening.grant_settled(settled + OPENING_GRANT_LIMIT, hint));
}

#[test]
fn native_startup_validates_late_opening_grants() {
    let now = Instant::now();
    let safe = PhysicalSize::new(800, 600);
    let late = PhysicalSize::new(7680, 4320);
    let metrics = crate::text::font::CellMetrics {
        width: 2,
        height: 3,
        baseline: 2,
        underline_top: 2,
        strikeout_top: 1,
        stroke: 1,
    };
    let measure = |size: PhysicalSize<u32>| {
        Geometry::calculate(size.width, size.height, PaddingLayout::default(), metrics).unwrap()
    };
    let opening = OpeningGeometry {
        backend: WindowBackend::X11,
        phase: OpeningPhase::Grant {
            expected: late,
            deadline: now + OPENING_GRANT_LIMIT,
        },
    };
    let mut connection = ConnectionGeometry::new(
        Size {
            cols: 120,
            rows: 40,
        },
        now,
    );
    let safe_geometry = measure(safe);
    opening.validate(safe, safe_geometry).unwrap();
    connection.received_frame = true;
    assert_eq!(connection.messages(safe_geometry).len(), 2);
    connection.reported = Some(safe_geometry);
    assert!(!opening.grant_settled(now, safe));
    assert!(opening.grant_settled(now, late));
    assert!(opening.validate(late, measure(late)).is_err());
    assert!(opening.grant_settled(opening.wake_at(), safe));
    opening.validate(safe, safe_geometry).unwrap();
    assert_eq!(connection.messages(measure(late)).len(), 2);
    assert!(!client_sized(StartupMode::Fullscreen));
    assert!(!client_sized(StartupMode::Maximized));
}

#[test]
fn native_startup_wayland_configure_fit() {
    let monitor = PhysicalSize::new(3840, 2160);
    let mut settings = TerminalConfig {
        cell_width: Some(0.55),
        padding: Some(4.0),
        ..embedded_settings()
    };
    let metrics = |settings: &TerminalConfig, scale| {
        effective_font_options(settings, 1.0, scale)
            .stack(1.0)
            .unwrap()
            .metrics()
    };
    let target = StartupSize::resolve(&TerminalArgs::default(), &settings, None);
    let mut correction = StartupCorrection {
        target,
        hint: WindowSize::Logical(LogicalSize::new(488.0, 808.0)),
        wayland_ceiling: None,
    };
    correction.observe_wayland_grant(PhysicalSize::new(488, 808), 1.0);
    let actual = PhysicalSize::new(976, 1616);
    let request = correction.request(actual, monitor, 2.0, uniform(8), metrics(&settings, 2.0));
    assert!(request.is_none_or(|(_, size)| size.width <= actual.width));
    correction.observe_wayland_grant(PhysicalSize::new(960, 1616), 2.0);
    assert_eq!(correction.wayland_ceiling.unwrap().width, 480);

    settings.initial_columns = Some(100);
    settings.cell_width = Some(1.2);
    let target = StartupSize::resolve(&TerminalArgs::default(), &settings, None);
    let scale = 1.75;
    let metrics = metrics(&settings, scale);
    assert_eq!(metrics.width, 17);
    for (width, expected) in [(1715, (980, 100)), (1713, (970, 99))] {
        let bounds = PhysicalSize::new(width, 1800);
        let fitted = target.extent(metrics, uniform(7), bounds);
        let logical =
            wayland_correction(&target, fitted, bounds, uniform(7), metrics, scale).unwrap();
        let actual: PhysicalSize<u32> = logical.to_physical(scale);
        assert!(actual.width <= width);
        assert_eq!(
            Geometry::grid_size(actual.width, actual.height, uniform(7), metrics).cols,
            expected.1
        );
        assert_eq!(logical.width, expected.0);
    }
    let cached = StartupSize {
        width: StartupAxis::Pixels(1714),
        ..target
    };
    let fitted = cached.extent(metrics, uniform(7), monitor);
    let logical = wayland_correction(&cached, fitted, monitor, uniform(7), metrics, scale).unwrap();
    assert_eq!(logical.width, 979); // Equally distant physical pixels favor the smaller grant.
}

#[test]
fn native_startup_switch_uses_measured_geometry() {
    let now = Instant::now();
    let seed = Size {
        cols: 120,
        rows: 40,
    };
    let geometry = |cols| Geometry {
        cell: SizeInPixels {
            width: 8,
            height: 20,
        },
        grid: Size { cols, rows: 30 },
    };
    let mut opening = OpeningGeometry::new(
        WindowBackend::Wayland,
        StartupCorrection {
            target: StartupSize::resolve(&TerminalArgs::default(), &embedded_settings(), None),
            hint: WindowSize::Logical(LogicalSize::new(800.0, 600.0)),
            wayland_ceiling: Some(LogicalSize::new(800, 600)),
        },
        now,
    );
    assert!(!opening.placement_ready(now, false));
    let mut previous = ConnectionGeometry::new(seed, now);
    assert_eq!(previous.switch_grid(None), seed);
    previous.received_frame = true;
    previous.reported = Some(geometry(80));
    assert_eq!(previous.switch_grid(None), geometry(80).grid);
    let live = geometry(100);
    let grid = previous.switch_grid(Some(live));
    assert_eq!(grid, live.grid);
    // The same choice is handed to both the new-session handshake and local state.
    let ClientToServerMsg::FirstClientConnected { cli_assets } = yinz_client::native_first_message(
        &crate::testing::paths(),
        &CliArgs::default(),
        &Default::default(),
        &Default::default(),
        None,
        None,
        None,
        grid,
        true,
        true,
        false,
        None,
    ) else {
        panic!("expected create handshake")
    };
    let state = TerminalState::new(grid.rows, grid.cols);
    assert_eq!(
        cli_assets.terminal_window_size,
        Size {
            rows: state.size().rows,
            cols: state.size().cols
        }
    );

    let mut next = ConnectionGeometry::new(grid, now);
    let resized_during_switch = geometry(101);
    assert!(next.messages(resized_during_switch).is_empty());
    assert!(!opening.placement_ready(now, false));
    assert!(opening.placement_ready(now, true));
    assert!(opening.placement_ready(opening.deadline(), false));
    let expected = PhysicalSize::new(800, 600);
    opening.phase = OpeningPhase::Grant {
        expected,
        deadline: now + OPENING_GRANT_LIMIT,
    };
    next.received_frame = true; // Only the destination's first applied and acknowledged frame opens this gate.
    assert_eq!(next.messages(resized_during_switch).len(), 2);
    next.reported = Some(resized_during_switch);
    assert!(next.messages(resized_during_switch).is_empty());
    assert!(opening.grant_settled(now, expected));
}

#[test]
fn native_opening_layout_error_is_fatal() {
    use yinz_ipc::ipc::ExitReason;
    let (tx, rx) = reader_queue();
    tx.send(Ok(ServerToClientMsg::LogError {
        lines: vec!["recoverable layout failure".into()],
    }))
    .unwrap();
    assert!(receive_message(Some(&rx)).unwrap().is_none());
    tx.send(Ok(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    }))
    .unwrap();
    assert!(matches!(
        receive_message(Some(&rx)).unwrap(),
        Some(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal
        })
    ));
    tx.send(Ok(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error(
            "Initial layout failed at 120 columns by 40 rows: Not enough room for panes".into(),
        ),
    }))
    .unwrap();
    let mut app = switch_app(Default::default());
    let (sender, _peer) = switch_peer();
    app.sender = Some(sender);
    app.connection_geometry.received_frame = false;
    let message = receive_message(Some(&rx)).unwrap().unwrap();
    let reason = app
        .handle_message(message, || panic!("unexpected success"))
        .unwrap_err()
        .to_string();
    assert!(reason.contains("Not enough room for panes") && reason.contains("--rows or --cols"));
}

#[test]
fn native_reload_invalid_startup_axis_retains_settings() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("config.kdl");
    let opts = CliArgs {
        config: Some(base.clone()),
        config_dir: Some(dir.path().into()),
        ..Default::default()
    };
    std::fs::write(
        &base,
        "terminal { initial_columns 80; initial_rows 24; padding 4; }",
    )
    .unwrap();
    let mut live = load_native_config(&opts, &crate::testing::paths())
        .unwrap()
        .0
        .terminal;
    let original = live.clone();
    std::fs::write(
        &base,
        "// café\r\nterminal {\r\n    initial_rows 1001\r\n}\r\n",
    )
    .unwrap();
    match load_native_config(&opts, &crate::testing::paths()) {
        Ok((config, _)) => live = config.terminal,
        Err(error) => {
            let error = error.to_string();
            assert!(error.contains(&format!("{}:3:", base.display())), "{error}");
            assert!(
                error.contains("initial_rows") && error.contains("between 2 and 1000"),
                "{error}"
            );
        },
    }
    assert_eq!(live, original);
    std::fs::write(&base, "terminal { initial_columns 80; initial_rows 24; }").unwrap();
    let drop_ins = dir.path().join("config.d");
    std::fs::create_dir(&drop_ins).unwrap();
    std::fs::write(
        drop_ins.join("90-invalid.kdl"),
        "terminal { initial_columns 81; initial_rows 1001; }",
    )
    .unwrap();
    let (config, _) = load_native_config(&opts, &crate::testing::paths()).unwrap();
    assert_eq!(
        (
            config.terminal.initial_columns,
            config.terminal.initial_rows
        ),
        (Some(80), Some(24))
    );
}

#[cfg(unix)]
#[test]
fn underline_metrics_native_reload_rejects_nonregular_main_and_recovers() {
    use crate::testing::painter::Painter;
    use std::{fs, os::unix::fs::symlink};
    use yinz_types::structured_render::{UNDERLINE_SHIFT, UNDERLINE_STRAIGHT};

    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let config_dir = dir.path().join("shared");
    let drop_ins = config_dir.join("config.d");
    fs::create_dir_all(private.join("config.d")).unwrap();
    fs::create_dir_all(&drop_ins).unwrap();
    fs::create_dir(config_dir.join("layouts")).unwrap();
    let main = private.join("config.kdl");
    let regular = private.join("regular.kdl");
    fs::write(
        &regular,
        "terminal { system_fonts false; underline_offset -2; underline_thickness 1; }",
    )
    .unwrap();
    symlink(&regular, &main).unwrap();
    fs::write(
        private.join("config.d/20-private.kdl"),
        "terminal { underline_offset 50; }",
    )
    .unwrap();
    fs::write(
        config_dir.join("layouts/default.kdl"),
        "layout { pane; }\nterminal { underline_thickness 50; }",
    )
    .unwrap();
    let valid_overlay = drop_ins.join("10-shared.kdl");
    let write_overlay = |thickness| {
        fs::write(
            &valid_overlay,
            format!("terminal {{ underline_thickness {thickness}; }}"),
        )
        .unwrap();
    };
    write_overlay(2);
    fs::write(
        drop_ins.join("20-invalid.kdl"),
        "terminal { underline_offset 65; underline_thickness 51; }",
    )
    .unwrap();
    let opts = CliArgs {
        config: Some(main.clone()),
        config_dir: Some(config_dir),
        ..Default::default()
    };
    let (config, options) = load_native_config(&opts, &crate::testing::paths()).unwrap();
    let mut paints = paints_for(&config, &options);
    let mut settings = config.terminal;
    assert_eq!(settings.underline_offset, Some(-2));
    assert_eq!(settings.underline_thickness, Some(2));
    let mut active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let state = Painter::state(2, 8, |p| {
        p.styled(0, 0, "a", |cell| {
            cell.attrs |= UNDERLINE_STRAIGHT << UNDERLINE_SHIFT
        });
    });
    let mut selection = LocalSelection::default();
    selection.start(&state, 0, 0);
    selection.extend(0, 1);
    retained.set_selection(selection.range());
    let copy = selection.text(state.screen());
    assert!(copy.as_deref().is_some_and(|text| text.starts_with('a')));
    let refresh = |retained: &mut RetainedScene, cache: &mut GlyphCache, paints: &Paints| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    refresh(&mut retained, &mut cache, &paints);
    let warm = retained.flatten();
    let initial_settings = settings.clone();
    let initial_paints = paints;
    let initial_fonts = active.clone();
    let generation = cache.generation();
    retained.mark_row(1);

    let pipe = private.join("pipe");
    nix::unistd::mkfifo(
        &pipe,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    for use_symlink in [false, true] {
        fs::remove_file(&main).unwrap();
        if use_symlink {
            symlink(&pipe, &main).unwrap();
        } else {
            fs::hard_link(&pipe, &main).unwrap();
        }
        write_overlay(3);
        let Err(error) = PreparedReload::load(&crate::testing::paths(), &opts, &active, 1.0, 1.0)
        else {
            panic!("nonregular main was accepted");
        };
        let diagnostic = format!("{error:#}");
        for expected in [
            main.to_str().unwrap(),
            "not a regular file",
            "Restore a readable regular file",
        ] {
            assert!(diagnostic.contains(expected), "{diagnostic}");
        }
        assert_eq!(settings, initial_settings);
        assert_eq!(paints, initial_paints);
        assert_eq!(active, initial_fonts);
        assert_eq!(cache.generation(), generation);
        assert_eq!(retained.flatten().rects, warm.rects);
        assert_eq!(selection.text(state.screen()), copy);
    }

    fs::remove_file(&main).unwrap();
    symlink(&regular, &main).unwrap();
    PreparedReload::load(&crate::testing::paths(), &opts, &active, 1.0, 1.0)
        .unwrap()
        .apply(
            &mut active,
            &mut cache,
            &mut retained,
            &mut settings,
            &mut paints,
        );
    refresh(&mut retained, &mut cache, &paints);
    assert_eq!(settings.underline_offset, Some(-2));
    assert_eq!(settings.underline_thickness, Some(3));
    assert_ne!(retained.flatten().rects, warm.rects);
    assert!(!retained.rebuilt_everything());
    assert_eq!(retained.rebuilt_rows(), &[1]);
    assert_eq!(retained.rebuilt_solid_rows(), &[0, 1]);
    assert_eq!(cache.generation(), generation);
    assert_eq!(selection.text(state.screen()), copy);
}

#[test]
fn underline_metrics_saved_reload_scales_once_and_keeps_cells_and_copy() {
    use crate::emulation::screen_buffer::CursorShape;
    use crate::input::composition::Preedit;
    use crate::input::links::LinkRun;
    use crate::testing::painter::Painter;
    use crate::text::font::CellMetrics;
    use yinz_types::structured_render::{
        WireColor, ATTR_STRIKE, UNDERLINE_CURLY, UNDERLINE_DASHED, UNDERLINE_DOTTED,
        UNDERLINE_DOUBLE, UNDERLINE_SHIFT, UNDERLINE_STRAIGHT,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    let base = "system_fonts false; font_size 36; line_height 1.5;";
    let write = |settings: &str| {
        std::fs::write(&path, format!("terminal {{ {base} {settings} }}")).unwrap();
    };
    write("");
    let opts = CliArgs {
        config: Some(path.clone()),
        config_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let (config, options) = load_native_config(&opts, &crate::testing::paths()).unwrap();
    let mut paints = paints_for(&config, &options);
    let mut settings = config.terminal;
    let (zoom, scale) = (1.1, 1.5);
    let mut active = effective_font_options(&settings, zoom, scale);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let underline_color = [230, 15, 71];
    let state = Painter::state(2, 12, |p| {
        for (col, style) in [
            UNDERLINE_STRAIGHT,
            UNDERLINE_DOUBLE,
            UNDERLINE_DOTTED,
            UNDERLINE_DASHED,
            UNDERLINE_CURLY,
        ]
        .into_iter()
        .enumerate()
        {
            p.styled(0, col, "a", |cell| {
                cell.attrs |= style << UNDERLINE_SHIFT;
                cell.underline_color =
                    WireColor::Rgb(underline_color[0], underline_color[1], underline_color[2])
                        .pack();
            });
        }
        p.wide_styled(0, 6, '😀', |cell| {
            cell.attrs |= UNDERLINE_STRAIGHT << UNDERLINE_SHIFT
        });
        p.styled(0, 9, "S", |cell| cell.attrs |= ATTR_STRIKE);
        p.links(&[(1, "https://example.com")]);
        p.linked(1, 0, "link", 1);
        p.cursor(1, 6, CursorShape::Underline);
    });
    let mut selection = LocalSelection::default();
    selection.start(&state, 0, 5);
    selection.extend(0, 7);
    let range = selection.range();
    retained.set_selection(range);
    let expected_copy = selection.text(state.screen());
    assert!(expected_copy
        .as_deref()
        .is_some_and(|text| text.contains('😀')));
    let hover = LinkRun {
        id: 1,
        uri: "https://example.com".into(),
        spans: vec![(1, 0, 3)],
    };
    let refresh = |retained: &mut RetainedScene,
                   cache: &mut GlyphCache,
                   paints: &Paints,
                   preedit: Option<&Preedit>| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: Some(&hover),
                preedit,
            },
            cache,
        )
    };
    refresh(&mut retained, &mut cache, &paints, None);
    let zero = cache.metrics();
    let zero_stroke = cache.underline_stroke();
    assert!(
        zero_stroke > 2,
        "fixture must exercise unclamped negative thickness"
    );
    let geometry = Geometry::calculate(940, 440, uniform(4), zero).unwrap();
    let unadjusted = retained.flatten();
    let generation = cache.generation();
    let stamps = (cache.atlases().mask.stamp(), cache.atlases().color.stamp());
    let cursor_x = (zero.width * 6) as i32;
    let strike_x = (zero.width * 9) as i32;
    let rects_at = |scene: &RetainedScene, row: usize, x| {
        scene.rows()[row]
            .rects
            .iter()
            .filter(|rect| rect.x == x)
            .copied()
            .collect::<Vec<_>>()
    };
    let cursor_rects = rects_at(&retained, 1, cursor_x);
    let strike_rects = rects_at(&retained, 0, strike_x);
    assert!(cursor_rects.iter().any(|rect| rect.height == zero.stroke));
    assert!(strike_rects.iter().any(|rect| rect.height == zero.stroke));
    for (offset, thickness, delta, stroke_delta) in [
        (-4_i32, -1, -7, -2),
        (4, 1, 7, 2),
        (64, 64, 106, 106),
        (-64, -64, -106, -106),
    ] {
        write(&format!(
            "underline_offset {offset}; underline_thickness {thickness};"
        ));
        let reload =
            PreparedReload::load(&crate::testing::paths(), &opts, &active, zoom, scale).unwrap();
        reload.apply(
            &mut active,
            &mut cache,
            &mut retained,
            &mut settings,
            &mut paints,
        );
        assert_eq!(
            (settings.underline_offset, settings.underline_thickness),
            (Some(offset), Some(thickness))
        );
        let metrics = cache.metrics();
        let expected_stroke =
            (zero_stroke as i32 + stroke_delta).clamp(1, zero.height as i32) as u32;
        let expected_top = (zero.underline_top as i32 + delta)
            .clamp(0, (zero.height - expected_stroke) as i32) as u32;
        if offset.abs() == 4 {
            assert_eq!(
                expected_top as i32,
                zero.underline_top as i32 + delta,
                "fixture must leave room for movement"
            );
            assert_eq!(expected_stroke as i32, zero_stroke as i32 + stroke_delta);
        }
        assert_eq!(
            (metrics.underline_top, cache.underline_stroke()),
            (expected_top, expected_stroke)
        );
        assert_eq!(
            CellMetrics {
                underline_top: zero.underline_top,
                ..metrics
            },
            zero
        );
        let changed = Geometry::calculate(940, 440, uniform(4), metrics).unwrap();
        assert_eq!(changed, geometry);
        assert!(changed.messages(Some(geometry)).is_empty());
        assert_eq!(
            pointer_cell((52.0, 87.0), (4, 4), zero, state.size()),
            pointer_cell((52.0, 87.0), (4, 4), metrics, state.size())
        );
        for query in [b"\x1b[16t".as_slice(), b"\x1b[14t"] {
            let reply = |geometry, metrics| {
                crate::host_reply::answer(
                    query,
                    host_query_geometry(Some(geometry), changed.grid, metrics),
                    &paints,
                    None,
                )
            };
            assert_eq!(reply(geometry, zero), reply(changed, metrics));
        }

        refresh(&mut retained, &mut cache, &paints, None);
        assert!(!retained.rebuilt_everything());
        assert!(retained.rebuilt_rows().is_empty());
        assert_eq!(retained.rebuilt_solid_rows(), &[0, 1]);
        let rects = &retained.rows()[0].rects;
        for col in 0..5 {
            let left = (col * metrics.width) as i32;
            let strokes: Vec<_> = rects
                .iter()
                .filter(|rect| {
                    rect.color == underline_color
                        && rect.x >= left
                        && rect.x < left + metrics.width as i32
                })
                .collect();
            assert!(!strokes.is_empty(), "underline style at column {col}");
            for rect in &strokes {
                assert_eq!(rect.height, expected_stroke);
                assert!(rect.y >= 0 && rect.y + rect.height as i32 <= metrics.height as i32);
            }
            if col == 0 {
                assert_eq!(
                    (strokes[0].y, strokes[0].width),
                    (expected_top as i32, metrics.width)
                );
            }
        }
        assert!(rects.iter().any(|rect| rect.x == (6 * metrics.width) as i32
            && rect.height == expected_stroke
            && rect.y == expected_top as i32));
        assert!(retained.rows()[1].rects.iter().any(|rect| rect.x == 0
            && rect.y == (metrics.height + expected_top) as i32
            && rect.height == expected_stroke));
        assert_eq!(rects_at(&retained, 1, cursor_x), cursor_rects);
        assert_eq!(rects_at(&retained, 0, strike_x), strike_rects);
        let current = retained.flatten();
        assert_eq!(current.glyphs, unadjusted.glyphs);
        assert_eq!(current.color_glyphs, unadjusted.color_glyphs);
        assert_eq!(selection.text(state.screen()), expected_copy);
        assert_eq!(cache.generation(), generation);
        assert_eq!(
            (cache.atlases().mask.stamp(), cache.atlases().color.stamp()),
            stamps
        );
    }

    let clamped = retained.flatten().rects;
    retained.mark_row(1);
    write("underline_offset -64; underline_thickness -63;");
    PreparedReload::load(&crate::testing::paths(), &opts, &active, zoom, scale)
        .unwrap()
        .apply(
            &mut active,
            &mut cache,
            &mut retained,
            &mut settings,
            &mut paints,
        );
    refresh(&mut retained, &mut cache, &paints, None);
    assert_eq!(retained.rebuilt_rows(), &[1]);
    assert_eq!(retained.rebuilt_solid_rows(), &[1]);
    assert_eq!(retained.flatten().rects, clamped);

    let live_settings = settings.clone();
    let live_options = active.clone();
    let live_rects = retained.flatten().rects;
    write("underline_offset 65;");
    let Err(error) = PreparedReload::load(&crate::testing::paths(), &opts, &active, zoom, scale)
    else {
        panic!("invalid underline offset was accepted");
    };
    let diagnostic = format!("{error:#}");
    for expected in [
        path.to_str().unwrap(),
        "underline_offset",
        "between -64 and 64",
    ] {
        assert!(diagnostic.contains(expected), "{diagnostic}");
    }
    assert_eq!(settings, live_settings);
    assert_eq!(active, live_options);
    assert_eq!(retained.flatten().rects, live_rects);

    let overlays = dir.path().join("config.d");
    write("underline_offset -2; underline_thickness 2;");
    yinz_config::config::Config::write_managed_fragment(
        &overlays,
        "terminal { underline_offset 0; underline_thickness 0; }",
    )
    .unwrap();
    PreparedReload::load(&crate::testing::paths(), &opts, &active, zoom, scale)
        .unwrap()
        .apply(
            &mut active,
            &mut cache,
            &mut retained,
            &mut settings,
            &mut paints,
        );
    refresh(&mut retained, &mut cache, &paints, None);
    assert_eq!(cache.metrics(), zero);
    assert_eq!(cache.underline_stroke(), zero_stroke);
    assert_eq!(retained.flatten().rects, unadjusted.rects);
    // Explicit zero and omission are equivalent, with unrelated damage already queued.
    write("");
    std::fs::remove_dir_all(&overlays).unwrap();
    retained.mark_row(1);
    PreparedReload::load(&crate::testing::paths(), &opts, &active, zoom, scale)
        .unwrap()
        .apply(
            &mut active,
            &mut cache,
            &mut retained,
            &mut settings,
            &mut paints,
        );
    refresh(&mut retained, &mut cache, &paints, None);
    assert_eq!(retained.rebuilt_rows(), &[1]);
    assert_eq!(retained.rebuilt_solid_rows(), &[1]);
    assert_eq!(
        (settings.underline_offset, settings.underline_thickness),
        (None, None)
    );

    write("underline_offset -2; underline_thickness 1; baseline_offset 2; cell_width 1.5; ligatures false;");
    PreparedReload::load(&crate::testing::paths(), &opts, &active, zoom, scale)
        .unwrap()
        .apply(
            &mut active,
            &mut cache,
            &mut retained,
            &mut settings,
            &mut paints,
        );
    let adjusted = cache.metrics();
    assert_ne!(cache.generation(), generation);
    assert!(!cache.shapes_runs());
    assert_ne!(adjusted.baseline, zero.baseline);
    let changed = Geometry::calculate(940, 440, uniform(4), adjusted).unwrap();
    assert!(changed
        .messages(Some(geometry))
        .iter()
        .any(|message| matches!(message, ClientToServerMsg::TerminalResize { .. })));

    let composed = Preedit::new("ni", Some((2, 2)));
    refresh(&mut retained, &mut cache, &paints, Some(&composed));
    assert!(retained.rebuilt_everything());
    assert!(retained.rows()[1]
        .rects
        .iter()
        .any(|rect| rect.x == (adjusted.width * 6) as i32
            && rect.y == (adjusted.height + adjusted.underline_top) as i32
            && rect.height == cache.underline_stroke()));
    assert_eq!(selection.text(state.screen()), expected_copy);
}

#[test]
fn underline_metrics_pending_redraw_waits_for_a_drawable_before_pacing() {
    let mut pacer = Pacer::new(None);
    let now = Instant::now();
    let due = now + pacer.interval();
    let usable = Some((320, 200));
    pacer.drawn(now);
    pacer.schedule();
    assert_eq!(redraw_decision(&pacer, usable, now), Decision::At(due));
    for missing in [None, Some((0, 200)), Some((320, 0))] {
        assert_eq!(redraw_decision(&pacer, missing, now), Decision::Idle);
        assert_eq!(redraw_decision(&pacer, missing, due), Decision::Idle);
        pacer.schedule();
        assert_eq!(redraw_decision(&pacer, missing, due), Decision::Idle);
    }
    // Restoration schedules through the same pacer as geometry refresh.
    assert_eq!(redraw_decision(&pacer, usable, due), Decision::Now);
    pacer.schedule();
    pacer.drawn(due);
    assert_eq!(redraw_decision(&pacer, usable, due), Decision::Idle);
    pacer.schedule();
    assert_eq!(
        redraw_decision(&pacer, usable, due),
        Decision::At(due + pacer.interval())
    );
}

#[test]
fn cursor_trail_setting_toggle_preserves_retained_rows_and_paces_until_settled() {
    use crate::emulation::screen_buffer::{CursorShape, TermSize};
    use crate::render::cursor_trail::{CursorSnapshot, CursorTrail, TrailMesh, TRAIL_DURATION};

    let mut settings = embedded_settings();
    let mut paints = Paints::default();
    let mut retained = RetainedScene::new();
    let state = TerminalState::new(4, 20);
    let mut cache = GlyphCache::new(
        effective_font_options(&settings, 1.0, 1.0)
            .stack(1.0)
            .unwrap(),
    );
    retained.refresh(
        SceneInputs {
            state: &state,
            phase: BlinkPhase::On,
            paints: &paints,
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        &mut cache,
    );
    assert!(retained.rebuilt_everything());

    let mut next = settings.clone();
    next.cursor_trail = Some(false);
    let next_paints = paints;
    apply_settings(&mut settings, &mut paints, &mut retained, next, next_paints);
    assert_eq!(settings.cursor_trail, Some(false));
    retained.refresh(
        SceneInputs {
            state: &state,
            phase: BlinkPhase::On,
            paints: &paints,
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        &mut cache,
    );
    assert!(
        !retained.rebuilt_everything(),
        "toggling cursor_trail should not invalidate retained row buffers"
    );

    // Verify pacer keeps scheduling while trail is active and goes idle once settled.
    let mut trail = CursorTrail::default();
    let mut mesh = TrailMesh::default();
    let mut pacer = Pacer::new(Some(60_000));
    let start = Instant::now();
    let grid = TermSize { rows: 4, cols: 20 };
    let metrics = cache.metrics();
    let color = [229, 229, 229];
    trail.observe(
        CursorSnapshot {
            row: 0,
            col: 1,
            cols: 1,
            visible: true,
            shape: CursorShape::Block,
            color,
        },
        grid,
        metrics,
        true,
        start,
    );
    trail.observe(
        CursorSnapshot {
            row: 3,
            col: 18,
            cols: 1,
            visible: true,
            shape: CursorShape::Block,
            color,
        },
        grid,
        metrics,
        true,
        start,
    );
    assert!(trail.sample(start, &mut mesh));
    pacer.drawn(start);
    pacer.schedule();
    assert_eq!(
        redraw_decision(&pacer, Some((320, 200)), start),
        Decision::At(start + pacer.interval())
    );

    let settled = start + TRAIL_DURATION;
    assert!(!trail.sample(settled, &mut mesh));
    pacer.drawn(settled);
    assert_eq!(
        redraw_decision(&pacer, Some((320, 200)), settled),
        Decision::Idle
    );
}

#[test]
#[cfg(unix)]
fn cursor_trail_stays_hidden_during_blink_off_without_losing_its_anchor() {
    use crate::render::cursor_trail::HIDE_GRACE;
    use crate::testing::painter::Painter;

    let mut app = switch_app(CliArgs::default());
    app.focused = true;
    app.settings.cursor_blink = None;
    let start = Instant::now();
    Painter::apply(&mut app.state, |p| {
        p.blinking_cursor(0, 1, CursorShape::Block)
    });
    assert!(!app.sample_cursor_trail(start, None));

    app.blink = BlinkPhase::Off;
    assert!(!app.sample_cursor_trail(start, None));
    let jump = start + HIDE_GRACE + Duration::from_millis(1);
    Painter::apply(&mut app.state, |p| {
        p.blinking_cursor(0, 8, CursorShape::Block)
    });
    assert!(!app.sample_cursor_trail(jump, None));
    assert!(app.trail_mesh.is_empty());

    app.blink = BlinkPhase::On;
    assert!(app.sample_cursor_trail(jump + Duration::from_millis(1), None));
    assert!(!app.trail_mesh.is_empty());
}

#[test]
#[cfg(unix)]
fn cursor_trail_follows_ime_preedit_and_hides_without_a_cursor_range() {
    use crate::testing::painter::Painter;
    use winit::event::Ime;

    let mut app = switch_app(CliArgs::default());
    app.focused = true;
    let start = Instant::now();
    Painter::apply(&mut app.state, |p| p.cursor(0, 1, CursorShape::Block));
    assert!(!app.sample_cursor_trail(start, None));

    app.composition
        .ime(Ime::Preedit("abc".into(), Some((3, 3))));
    Painter::apply(&mut app.state, |p| p.cursor(0, 7, CursorShape::Block));
    let preedit = app.composition.shown();
    app.observe_cursor_trail(start, preedit.as_ref());
    assert!(app.sample_cursor_trail(start, preedit.as_ref()));
    let right_edge = |app: &App| {
        app.trail_mesh
            .vertices
            .iter()
            .map(|vertex| vertex.x)
            .reduce(f32::max)
            .unwrap()
    };
    let width = app.cache.metrics().width as f32;
    assert_eq!(right_edge(&app), 11.0 * width);

    // An IME-only update moves the trail endpoint with the rendered cursor.
    app.composition
        .ime(Ime::Preedit("abc".into(), Some((2, 2))));
    let preedit = app.composition.shown();
    assert!(app.sample_cursor_trail(start + Duration::from_millis(40), preedit.as_ref()));
    assert_eq!(right_edge(&app), 10.0 * width);

    app.composition.ime(Ime::Preedit("abc".into(), None));
    let preedit = app.composition.shown();
    assert!(!app.sample_cursor_trail(start + Duration::from_millis(41), preedit.as_ref()));
    assert!(app.trail_mesh.is_empty());
}

#[cfg(unix)]
fn present_beam(app: &mut App, col: usize, at: Instant) {
    let frame = crate::testing::painter::Painter::applied(&mut app.state, |p| {
        p.cursor(1, col, CursorShape::Beam)
    });
    assert!(!frame.cleared);
    app.present_frame(frame, at);
}

#[cfg(unix)]
fn assert_beam_draw(app: &mut App, at: Instant, col: usize, animating: bool) {
    refresh_cursor_scene(app);
    let metrics = app.cache.metrics();
    let beams: Vec<_> = app
        .retained
        .flatten()
        .rects
        .into_iter()
        .filter(|r| {
            r.y == metrics.height as i32 && r.height == metrics.height && r.width == metrics.stroke
        })
        .map(|r| r.x)
        .collect();
    assert_eq!(beams, [(col as u32 * metrics.width) as i32]);
    let preedit = app.composition.shown();
    assert_eq!(app.sample_cursor_trail(at, preedit.as_ref()), animating);
    assert_eq!(!app.trail_mesh.is_empty(), animating);
}

#[cfg(unix)]
fn beam_app(at: Instant) -> App {
    let mut app = switch_app(CliArgs::default());
    app.focused = true;
    present_beam(&mut app, 1, at);
    assert_beam_draw(&mut app, at, 1, false);
    app
}

#[cfg(unix)]
fn preedit_at(app: &mut App, offset: usize, now: Instant) {
    let preedit = winit::event::Ime::Preedit("abcdef".into(), Some((offset, offset)));
    app.event_at(WindowEvent::Ime(preedit), now, || panic!())
        .unwrap();
}

#[test]
#[cfg(unix)]
fn cursor_trail_starts_at_presentation_after_slow_frame_recording() {
    let entered = Instant::now();
    let presented = entered + Duration::from_millis(180);
    let mut app = beam_app(entered);
    let (sender, _peer) = switch_peer();
    app.sender = Some(sender);
    let dir = tempfile::tempdir().unwrap();
    let recording = dir.path().join("capture.frames");
    app.recorder = Recorder::new(Some(&recording));
    let size = app.state.size();
    let frame = crate::testing::painter::Painter::frame(size.rows, size.cols, |p| {
        p.cursor(1, 12, CursorShape::Beam)
    });

    // Advance the clock across the recording write by more than a full sweep.
    app.handle_frame(&frame, || {
        if recording.try_exists().unwrap() {
            presented
        } else {
            entered
        }
    })
    .unwrap();
    assert_beam_draw(&mut app, presented, 12, true);
}

#[test]
#[cfg(unix)]
fn cursor_trail_observes_partial_frames_before_a_coalesced_draw() {
    let t = Instant::now();
    let mut app = beam_app(t);
    present_beam(&mut app, 3, t);
    present_beam(&mut app, 7, t + Duration::from_millis(8));
    assert_beam_draw(&mut app, t + Duration::from_millis(40), 7, false);

    let recovered = t + Duration::from_millis(50);
    present_beam(&mut app, 12, recovered);
    assert_beam_draw(&mut app, recovered, 12, true);
    let metrics = app.cache.metrics();
    let tail_cell = app
        .trail_mesh
        .vertices
        .iter()
        .map(|v| v.x)
        .reduce(f32::min)
        .unwrap()
        / metrics.width as f32;
    assert_eq!(tail_cell.floor(), 7.0);
}

#[test]
#[cfg(unix)]
fn cursor_trail_observes_preedit_replacements_before_a_coalesced_draw() {
    let t = Instant::now();
    let mut app = beam_app(t);
    preedit_at(&mut app, 2, t);
    preedit_at(&mut app, 6, t + Duration::from_millis(8));
    assert_beam_draw(&mut app, t + Duration::from_millis(40), 7, false);
}

#[test]
#[cfg(unix)]
fn cursor_trail_observes_the_return_to_the_raw_cell_on_commit() {
    let t = Instant::now();
    let mut app = beam_app(t);
    let (sender, mut peer) = switch_peer();
    app.sender = Some(sender);
    preedit_at(&mut app, 6, t);
    assert_beam_draw(&mut app, t, 7, true);
    app.event_at(
        WindowEvent::Ime(winit::event::Ime::Commit("abcdef".into())),
        t + Duration::from_millis(8),
        || panic!(),
    )
    .unwrap();
    assert_beam_draw(&mut app, t + Duration::from_millis(40), 1, false);
    assert!(
        matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "abcdef")
    );
}

#[test]
#[cfg(unix)]
fn cursor_trail_observes_dead_key_accent_and_ordinary_resolution() {
    let t = Instant::now();
    let dead = keyboard::Press::new(Key::Dead(Some('^')), ModifiersState::empty());
    let mut app = beam_app(t);
    app.key_pressed_at(&dead, false, t).unwrap();
    preedit_at(&mut app, 6, t + Duration::from_millis(8));
    assert_beam_draw(&mut app, t + Duration::from_millis(40), 7, false);

    let mut app = beam_app(t);
    app.key_pressed_at(&dead, false, t).unwrap();
    let resolve = keyboard::Press::new(Key::Character("a".into()), ModifiersState::empty());
    app.key_pressed_at(&resolve, false, t + Duration::from_millis(40))
        .unwrap();
    preedit_at(&mut app, 6, t + Duration::from_millis(48));
    assert_beam_draw(&mut app, t + Duration::from_millis(80), 7, false);
}

#[test]
#[cfg(unix)]
fn cursor_trail_suppressed_move_still_schedules_an_ordinary_repaint() {
    let t = Instant::now();
    let mut app = beam_app(t);
    preedit_at(&mut app, 1, t);
    assert_beam_draw(&mut app, t, 2, false);
    app.pacer.drawn(t);
    let draw = t + Duration::from_millis(60);
    assert_eq!(app.pacer.decide(draw), Decision::Idle);
    preedit_at(&mut app, 6, t + Duration::from_millis(8));
    assert_eq!(app.pacer.decide(draw), Decision::Now);
    assert_beam_draw(&mut app, draw, 7, false);
}

#[test]
fn cursor_trail_cleared_frame_resets_without_cross_screen_streak() {
    use crate::emulation::screen_buffer::CursorShape;
    use crate::render::cursor_trail::{CursorSnapshot, CursorTrail, TrailMesh};
    use crate::testing::painter::Painter;

    let mut state = TerminalState::new(10, 40);
    let cache = GlyphCache::new(
        effective_font_options(&embedded_settings(), 1.0, 1.0)
            .stack(1.0)
            .unwrap(),
    );
    let metrics = cache.metrics();
    let mut trail = CursorTrail::default();
    let mut mesh = TrailMesh::default();
    let start = Instant::now();
    let color = [229, 229, 229];

    // Initial frame establishes anchor at (1, 2).
    let first = Painter::applied(&mut state, |p| {
        p.full_repaint();
        p.cursor(1, 2, CursorShape::Block);
    });
    assert!(first.cleared);
    trail.reset();
    let (row, col) = state.cursor_position();
    trail.observe(
        CursorSnapshot {
            row,
            col,
            cols: 1,
            visible: true,
            shape: CursorShape::Block,
            color,
        },
        state.size(),
        metrics,
        true,
        start,
    );
    assert!(!trail.is_active());

    // Partial frame (e.g. pane switch within tab) keeps cleared == false and starts a trail.
    let partial = Painter::applied(&mut state, |p| {
        p.cursor(1, 30, CursorShape::Block);
    });
    assert!(!partial.cleared);
    let (row, col) = state.cursor_position();
    trail.observe(
        CursorSnapshot {
            row,
            col,
            cols: 1,
            visible: true,
            shape: CursorShape::Block,
            color,
        },
        state.size(),
        metrics,
        true,
        start + Duration::from_millis(10),
    );
    assert!(trail.is_active());
    assert!(trail.sample(start + Duration::from_millis(10), &mut mesh));

    // Full repaint / clear frame (e.g. tab switch) reports cleared == true; resetting suppresses a cross-tab trail.
    let tab_switch = Painter::applied(&mut state, |p| {
        p.full_repaint();
        p.cursor(8, 3, CursorShape::Block);
    });
    assert!(tab_switch.cleared);
    if tab_switch.cleared {
        trail.reset();
    }
    let (row, col) = state.cursor_position();
    trail.observe(
        CursorSnapshot {
            row,
            col,
            cols: 1,
            visible: true,
            shape: CursorShape::Block,
            color,
        },
        state.size(),
        metrics,
        true,
        start + Duration::from_millis(20),
    );
    assert!(!trail.is_active());
    assert!(!trail.sample(start + Duration::from_millis(20), &mut mesh));
}

pub(super) fn advertisement(revision: Option<u32>) -> ServerToClientMsg {
    ServerToClientMsg::Connected {
        native_render_revision: revision,
        warp_companions: false,
        warp_held_terminals: false,
        warp_agent_tracking: false,
        warp_pane_metadata: false,
        warp_terminal_state: 0,
        signal_quit: true,
        window_visibility: false,
        update_protocol: 0,
        server_version: String::new(),
        server_host: String::new(),
    }
}

#[test]
fn graphical_capture_automatic_completion_requires_a_recorded_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture.frames");
    let mut app = switch_app(Default::default());
    let (sender, _peer) = switch_peer();
    app.sender = Some(sender);
    app.connection_geometry.received_frame = false;
    app.args.duration_secs = Some(1);
    let end = app.started + Duration::from_secs(1);
    let normal_exit = || ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    };

    assert!(app.duration_elapsed(end).unwrap());
    let mut exited = false;
    app.handle_message(normal_exit(), || exited = true).unwrap();
    assert!(exited);

    for previous in [None, Some(b"previous capture".as_slice())] {
        if let Some(bytes) = previous {
            std::fs::write(&path, bytes).unwrap();
        }
        Recorder::check_destination(&path).unwrap();
        app.recorder = Recorder::new(Some(&path));
        app.endpoint = session::Endpoint::Forwarded(Some("build host".into()));
        assert!(!app.duration_elapsed(app.started).unwrap());
        for (result, reason) in [
            (
                app.duration_elapsed(end).unwrap_err(),
                "Capture duration elapsed",
            ),
            (
                app.handle_message(normal_exit(), || panic!("premature success"))
                    .unwrap_err(),
                "Attachment ended before the first repaint",
            ),
            (
                app.handle_message(
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::KickedByHost,
                    },
                    || panic!("premature success"),
                )
                .unwrap_err(),
                "Attachment ended (Disconnected by host)",
            ),
            (
                app.handle_message(
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Disconnect,
                    },
                    || panic!("premature success"),
                )
                .unwrap_err(),
                "lost its connection to \"source\" (reattach with `yinz attach --remote='build host' -- source`)",
            ),
        ] {
            let message = result.to_string();
            assert!(message.contains(reason), "{message}");
            assert!(message.contains("before the first repaint"), "{message}");
            assert!(message.contains(&path.display().to_string()), "{message}");
        }
        match previous {
            Some(bytes) => assert_eq!(std::fs::read(&path).unwrap(), bytes),
            None => assert!(!path.try_exists().unwrap()),
        }
    }
}

#[test]
fn render_negotiation_first_repaint_enables_pane_input_and_recording() {
    use winit::event::{DeviceId, Ime};
    use yinz_types::render_negotiation as caps;
    let dir = tempfile::tempdir().unwrap();
    let capture = dir.path().join("window.frames");
    std::fs::write(&capture, b"earlier capture").unwrap();
    let mut app = switch_app(Default::default());
    app.recorder = Recorder::new(Some(&capture));
    app.connection_geometry.received_frame = false;
    app.endpoint = session::Endpoint::Forwarded(Some("remote".into()));
    let (source, mut peer) = switch_peer();
    app.sender = Some(source);
    app.set_clipboard("paste".into());
    let input = |app: &mut App| {
        for key in [
            keyboard::Press::new(Key::Character("x".into()), ModifiersState::empty()),
            keyboard::Press::new(Key::Named(NamedKey::Insert), ModifiersState::SHIFT),
        ] {
            app.key_pressed(&key, false).unwrap();
        }
        app.event(WindowEvent::Ime(Ime::Commit("text".into())), || panic!())
            .unwrap();
    };
    let mouse = |app: &mut App, button, state| {
        app.event(
            WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state,
                button,
            },
            || panic!(),
        )
        .unwrap();
    };
    let waiting = |app: &mut App| {
        assert!(app.switch_overlay((800, 400), (0, 0)).is_some());
        input(app);
        assert_eq!(std::fs::read(&capture).unwrap(), b"earlier capture");
    };
    waiting(&mut app);
    mouse(&mut app, MouseButton::Left, ElementState::Pressed);
    mouse(&mut app, MouseButton::Right, ElementState::Pressed);
    app.handle_message(advertisement(Some(1)), || panic!())
        .unwrap();
    let Some((ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)), _)) =
        peer.recv_client_msg().msg()
    else {
        panic!("expected the offer before any pane input")
    };
    waiting(&mut app);
    app.handle_message(
        ServerToClientMsg::NativeRenderResult(caps::Decision::Selected(
            offer.select(None).unwrap(),
        )),
        || panic!(),
    )
    .unwrap();
    waiting(&mut app);
    let ServerToClientMsg::RenderFrame { frame } = destination_frame() else {
        unreachable!()
    };
    app.handle_message(
        ServerToClientMsg::RenderFrame {
            frame: frame.clone(),
        },
        || panic!(),
    )
    .unwrap();
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::RenderFrameAck { seq: 9 }, _))
    ));
    let recorded = std::fs::read(&capture).unwrap();
    assert_eq!(recorded[..4], (frame.len() as u32).to_le_bytes());
    assert_eq!(recorded[4..], frame);
    app.args.duration_secs = Some(1);
    assert!(app
        .duration_elapsed(app.started + Duration::from_secs(1))
        .unwrap());
    assert!(app.switch_overlay((800, 400), (0, 0)).is_none());
    mouse(&mut app, MouseButton::Left, ElementState::Released);
    mouse(&mut app, MouseButton::Right, ElementState::Released);
    input(&mut app);
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::Key { .. }, _))
    ));
    assert!(
        matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Paste(s), _)) if s == "paste")
    );
    assert!(
        matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "text")
    );
    for (state, expected) in [
        (ElementState::Pressed, MouseEventType::Press),
        (ElementState::Released, MouseEventType::Release),
    ] {
        mouse(&mut app, MouseButton::Left, state);
        assert!(matches!(
            peer.recv_client_msg().msg(),
            Some((ClientToServerMsg::Mouse { event, .. }, _)) if event.event_type == expected && event.left && !event.right && !event.middle
        ));
    }
    let mut exited = false;
    app.handle_message(
        ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        },
        || exited = true,
    )
    .unwrap();
    assert!(exited);
}

#[test]
fn render_negotiation_forwarded_window_refuses_a_shared_file_frame() {
    use yinz_types::render_negotiation as caps;
    use yinz_types::structured_render::{
        FrameBuilder, GraphicsMedium, GraphicsRecord, GRAPHICS_FORMAT_RGBA8,
    };
    let dir = tempfile::tempdir().unwrap();
    let capture = dir.path().join("window.frames");
    // A regular file the legacy shared-media reader would accept: inside the temp
    // directory, holding exactly the declared RGBA bytes.
    let rgba = [200, 100, 50, 255].repeat(4);
    let local = tempfile::NamedTempFile::new_in(std::env::temp_dir()).unwrap();
    std::fs::write(local.path(), &rgba).unwrap();
    let mut frame = FrameBuilder::new(18, 2, 9);
    frame.set_full_repaint(true);
    frame.extend_graphics(&[GraphicsRecord::Residency {
        id: 7,
        width: 2,
        height: 2,
        format: GRAPHICS_FORMAT_RGBA8,
        medium: GraphicsMedium::SharedFile,
        byte_len: rgba.len() as u32,
        data: local.path().as_os_str().as_encoded_bytes().to_vec(),
    }]);
    let frame = frame.finish();
    let mut legacy = TerminalState::new(2, 18);
    legacy.apply_frame(&frame).unwrap();
    assert_eq!(legacy.graphics().image(7).unwrap().pixels, rgba);

    let mut app = switch_app(Default::default());
    app.recorder = Recorder::new(Some(&capture));
    app.connection_geometry.received_frame = false;
    app.endpoint = session::Endpoint::Forwarded(Some("remote".into()));
    let (sender, mut peer) = switch_peer();
    app.sender = Some(sender);
    app.handle_message(advertisement(Some(1)), || panic!())
        .unwrap();
    let Some((ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)), _)) =
        peer.recv_client_msg().msg()
    else {
        panic!("expected the forwarded offer")
    };
    assert_eq!(offer, caps::Offer::reader(None));
    app.handle_message(
        ServerToClientMsg::NativeRenderResult(caps::Decision::Selected(
            offer.select(None).unwrap(),
        )),
        || panic!(),
    )
    .unwrap();
    // Shared media stays at its default, so only the live agreement keeps the file closed.
    let error = app
        .handle_message(ServerToClientMsg::RenderFrame { frame }, || panic!())
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("shared media was not agreed"),
        "{error:#}"
    );
    assert!(app.state.graphics().image(7).is_none());
    assert_eq!(app.state.graphics().placements().count(), 0);
    assert!(!app.connection_geometry.received_frame);
    assert!(!capture.try_exists().unwrap());
    peer.set_recv_timeout(Some(Duration::from_millis(10)))
        .unwrap();
    assert!(matches!(
        peer.recv_client_msg(),
        yinz_ipc::ipc::IpcRecv::Idle
    ));
}

#[test]
fn render_negotiation_opening_guidance_and_forwarded_switch_stay_on_source() {
    use yinz_types::render_negotiation as caps;
    for (endpoint, guidance) in [
        (session::Endpoint::Local, "yinz attach -- source"),
        (
            session::Endpoint::Forwarded(Some("box".into())),
            "yinz attach --remote=box -- source",
        ),
        (
            session::Endpoint::Forwarded(None),
            "yinz attach --remote HOST -- source",
        ),
    ] {
        for rev in [None, Some(0), Some(2)] {
            let mut app = switch_app(Default::default());
            let (sender, mut peer) = switch_peer();
            app.sender = Some(sender);
            app.endpoint = endpoint.clone();
            let reason = app
                .handle_message(advertisement(rev), || panic!())
                .unwrap_err()
                .to_string();
            assert!(reason.contains(guidance), "{reason}");
            if let Some(revision) = rev {
                assert!(reason.contains(&format!("revision {revision}, supported 1")));
            }
            peer.set_recv_timeout(Some(Duration::from_millis(10)))
                .unwrap();
            assert!(matches!(
                peer.recv_client_msg(),
                yinz_ipc::ipc::IpcRecv::Idle
            ));
        }
        if matches!(endpoint, session::Endpoint::Local) {
            continue;
        }
        let mut app = switch_app(Default::default());
        app.connection_geometry.received_frame = false;
        let (sender, mut peer) = switch_peer();
        app.sender = Some(sender);
        app.endpoint = endpoint;
        app.handle_message(advertisement(Some(1)), || panic!())
            .unwrap();
        let Some((ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)), _)) =
            peer.recv_client_msg().msg()
        else {
            panic!("missing offer")
        };
        assert_eq!(offer, caps::Offer::reader(None));
        for enabled in [true, false] {
            app.handle_message(ServerToClientMsg::SetMouseMode { enabled }, || panic!())
                .unwrap();
        }
        app.handle_message(
            ServerToClientMsg::NativeRenderResult(caps::Decision::Selected(
                offer.select(None).unwrap(),
            )),
            || panic!(),
        )
        .unwrap();
        app.handle_message(destination_frame(), || panic!())
            .unwrap();
        assert!(!app.mouse_mode);
        assert!(matches!(
            peer.recv_client_msg().msg(),
            Some((ClientToServerMsg::RenderFrameAck { seq: 9 }, _))
        ));
        for name in [Some("collision"), None] {
            let target = SessionConnection {
                name: name.map(Into::into),
                ..Default::default()
            };
            app.handle_message(
                ServerToClientMsg::SwitchSession {
                    connect_to_session: target,
                },
                || panic!(),
            )
            .unwrap();
            assert!(app.pending_switch.is_none());
            let notice = app.switch_notice.as_deref().unwrap();
            assert!(notice.contains("fresh forward"), "{notice}");
            assert!(notice.contains("same remote host"), "{notice}");
            if let Some(name) = name {
                assert!(notice.contains(name), "{notice}");
                assert!(notice.contains("--remote"), "{notice}");
            } else {
                assert!(notice.contains("Create a new session"), "{notice}");
            }
            for irrelevant in ["update", "swap", "reported input"] {
                assert!(!notice.contains(irrelevant), "{notice}");
            }
        }
        let mut next = yinz_types::structured_render::FrameBuilder::new(18, 2, 10);
        next.sideband_mut().push(7);
        app.handle_message(
            ServerToClientMsg::RenderFrame {
                frame: next.finish(),
            },
            || panic!(),
        )
        .unwrap();
        assert!(matches!(
            peer.recv_client_msg().msg(),
            Some((ClientToServerMsg::RenderFrameAck { seq: 10 }, _))
        ));
        app.send(ClientToServerMsg::Text("source input".into()))
            .unwrap();
        assert!(
            matches!(peer.recv_client_msg().msg(),Some((ClientToServerMsg::Text(s),_)) if s=="source input")
        );
    }
}

#[test]
fn render_negotiation_staged_host_query_replies_on_destination_before_promotion() {
    use yinz_types::render_negotiation as caps;
    let mut app = switch_app(Default::default());
    let (source, mut source_peer) = switch_peer();
    app.sender = Some(source);
    let (target, mut target_peer) = switch_peer();
    let now = Instant::now();
    let events = stage_test_switch(&mut app, 1, now, Ok(("destination".into(), target)));
    app.pending_switch.as_mut().unwrap().handshake = Default::default();
    app.receive_switch(1, now).unwrap();
    let mut connected = advertisement(Some(1));
    if let ServerToClientMsg::Connected {
        server_version,
        server_host,
        ..
    } = &mut connected
    {
        *server_version = "1.2".into();
        *server_host = "build-host".into();
    }
    events.send(Ok(connected)).unwrap();
    app.receive_switch(1, now).unwrap();
    let Some((ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)), _)) =
        target_peer.recv_client_msg().msg()
    else {
        panic!("expected destination offer")
    };
    let cell = app.cache.metrics();
    let expected = format!("\x1b[6;{};{}t", cell.height, cell.width).into_bytes();
    for token in [17, 18] {
        events
            .send(Ok(ServerToClientMsg::ForwardQueryToHost {
                token,
                query_bytes: b"\x1b[16t".to_vec(),
                resolve_async: false,
            }))
            .unwrap();
        app.receive_switch(1, now).unwrap();
        assert!(matches!(target_peer.recv_client_msg().msg(), Some((
            ClientToServerMsg::ForwardedReplyFromHost { token: received, reply_bytes }, _
        )) if received == token && reply_bytes == expected));
        if token == 17 {
            events
                .send(Ok(ServerToClientMsg::NativeRenderResult(
                    caps::Decision::Selected(offer.select(None).unwrap()),
                )))
                .unwrap();
            app.receive_switch(1, now).unwrap();
        }
    }
    app.send(ClientToServerMsg::Text("source input".into()))
        .unwrap();
    assert!(app.server_identity.is_empty());
    assert!(
        matches!(source_peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(text), _)) if text == "source input")
    );
    events.send(Ok(destination_frame())).unwrap();
    app.receive_switch(1, now).unwrap();
    assert_eq!(app.connection_id, 1);
    assert_eq!(app.server_identity, "Server: 1.2 on build-host");
}

#[test]
fn render_negotiation_staged_refusal_preserves_source_mouse_input() {
    use yinz_types::render_negotiation as caps;
    for revision in [0, 2, 1] {
        let mut app = switch_app(Default::default());
        let (source, mut source_peer) = switch_peer();
        app.sender = Some(source);
        let (target, mut target_peer) = switch_peer();
        let now = Instant::now();
        let events = stage_test_switch(&mut app, 1, now, Ok(("destination".into(), target)));
        app.pending_switch.as_mut().unwrap().handshake = Default::default();
        app.receive_switch(1, now).unwrap();
        events.send(Ok(advertisement(Some(revision)))).unwrap();
        app.receive_switch(1, now).unwrap();
        if revision == 1 {
            assert!(matches!(
                target_peer.recv_client_msg().msg(),
                Some((
                    ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(_)),
                    _
                ))
            ));
            events
                .send(Ok(ServerToClientMsg::SetMouseMode { enabled: false }))
                .unwrap();
            app.receive_switch(1, now).unwrap();
            events
                .send(Ok(ServerToClientMsg::NativeRenderResult(
                    caps::Decision::Rejected("no common frame version".into()),
                )))
                .unwrap();
            app.receive_switch(1, now).unwrap();
        }
        assert!(app.pending_switch.is_none());
        let notice = app.switch_notice.as_deref().unwrap();
        assert!(
            !notice.contains("swap") && !notice.contains("reported input"),
            "{notice}"
        );
        assert!(app
            .switch_notice
            .as_ref()
            .unwrap()
            .contains(if revision == 1 {
                "no common frame version"
            } else {
                "supported 1"
            }));
        assert!(app.mouse_mode);
        assert_eq!(app.state.screen().cell(0, 0).character(), 's');
        app.send(ClientToServerMsg::Text("still attached".into()))
            .unwrap();
        assert!(
            matches!(source_peer.recv_client_msg().msg(),Some((ClientToServerMsg::Text(s),_)) if s=="still attached")
        );
        assert!(matches!(
            target_peer.recv_client_msg().msg(),
            Some((ClientToServerMsg::ClientExited, _))
        ));
    }
}

#[test]
fn native_refusal_prefix_window() {
    use yinz_types::render_negotiation as caps;
    let now = Instant::now();
    let mut app = switch_app(Default::default());
    let (source, _source_peer) = switch_peer();
    app.sender = Some(source);
    let (sender, mut peer) = switch_peer();
    let messages = stage_test_switch(&mut app, 7, now, Ok(("destination".into(), sender)));
    app.pending_switch.as_mut().unwrap().handshake = Default::default();
    let reason = "native frame of 67125248 bytes charged 67125248 bytes exceeds the send queue limit of 67108864 bytes";
    app.receive_switch(7, now).unwrap();
    messages.send(Ok(advertisement(Some(1)))).unwrap();
    app.receive_switch(7, now).unwrap();
    let Some((ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)), _)) =
        peer.recv_client_msg().msg()
    else {
        panic!("missing staged offer")
    };
    for enabled in [true, false] {
        messages
            .send(Ok(ServerToClientMsg::SetMouseMode { enabled }))
            .unwrap();
        app.receive_switch(7, now).unwrap();
        assert!(app.mouse_mode);
    }
    messages
        .send(Ok(ServerToClientMsg::NativeRenderResult(
            caps::Decision::Selected(offer.select(None).unwrap()),
        )))
        .unwrap();
    app.receive_switch(7, now).unwrap();
    messages.send(Ok(destination_frame())).unwrap();
    messages
        .send(Ok(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Error(reason.into()),
        }))
        .unwrap();
    app.receive_switch(7, now).unwrap();
    assert_eq!(app.connection_id, 7);
    assert!(!app.mouse_mode);
    assert!(app
        .state
        .sixels()
        .chunks()
        .any(|c| c.image.pixels.starts_with(&[255, 0, 0, 255])));
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::HostTerminalFocusChanged { .. }, _))
    ));
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::RenderFrameAck { seq: 9 }, _))
    ));
    let message = receive_message(app.messages.as_ref()).unwrap().unwrap();
    assert_eq!(
        app.handle_message(message, || panic!("unexpected success"))
            .unwrap_err()
            .to_string(),
        reason
    );
}

fn padding_test_metrics(width: u32, height: u32) -> crate::text::font::CellMetrics {
    crate::text::font::CellMetrics {
        width,
        height,
        baseline: height * 3 / 4,
        underline_top: height * 3 / 4 + 1,
        strikeout_top: height / 2,
        stroke: 1,
    }
}

/// Expected grid and origin, written out independently of `PaddingLayout`.
/// `sides` is (left, top, right, bottom) in physical pixels.
fn padding_expected_fit(
    window: (u32, u32),
    cell: (u32, u32),
    sides: (u32, u32, u32, u32),
    balance: bool,
) -> (Size, (i32, i32)) {
    let (left, top, right, bottom) = sides;
    let room_x = window.0.saturating_sub(left + right);
    let room_y = window.1.saturating_sub(top + bottom);
    let cols = (room_x / cell.0).clamp(1, 4096);
    let rows = (room_y / cell.1).clamp(1, 4096);
    let x = left + room_x.saturating_sub(cols * cell.0) / 2;
    let mut y = top;
    if balance {
        y += room_y.saturating_sub(rows * cell.1) / 2;
    }
    (
        Size {
            cols: cols as usize,
            rows: rows as usize,
        },
        (x as i32, y as i32),
    )
}

fn padding_sides_settings(
    padding: Option<f32>,
    sides: [Option<f32>; 4],
    balance: bool,
) -> TerminalConfig {
    let [top, right, bottom, left] = sides;
    TerminalConfig {
        padding,
        padding_top: top,
        padding_right: right,
        padding_bottom: bottom,
        padding_left: left,
        padding_balance: Some(balance),
        ..embedded_settings()
    }
}

#[test]
fn padding_layout_rounds_each_side_independently_at_fractional_scales() {
    let settings = padding_sides_settings(
        Some(9.0),
        [Some(1.5), Some(2.25), Some(0.5), Some(3.0)],
        true,
    );
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
        let round = |logical: f64| (logical * scale).round() as u32;
        let layout = padding_layout(&settings, scale);
        assert_eq!(
            layout.margins,
            Margins {
                top: round(1.5),
                right: round(2.25),
                bottom: round(0.5),
                left: round(3.0),
            },
            "scale {scale}"
        );
        assert!(layout.balance);
        assert_eq!(layout.horizontal(), round(2.25) + round(3.0));
        assert_eq!(layout.vertical(), round(1.5) + round(0.5));
    }
    // The shorthand fills unset sides; nothing set means no padding.
    let shorthand = padding_sides_settings(Some(2.5), [None, Some(0.0), None, None], false);
    assert_eq!(
        padding_layout(&shorthand, 1.5),
        PaddingLayout {
            margins: Margins {
                top: 4,
                right: 0,
                bottom: 4,
                left: 4
            },
            balance: false,
            band: None
        }
    );
    assert_eq!(
        padding_layout(&embedded_settings(), 2.0),
        PaddingLayout::default()
    );
}

#[test]
fn padding_fit_grid_balance() {
    let metrics = padding_test_metrics(9, 17);
    let margins = Margins {
        left: 6,
        top: 3,
        right: 2,
        bottom: 5,
    };
    for balance in [false, true] {
        let layout = PaddingLayout {
            margins,
            balance,
            band: None,
        };
        // Leftover: odd (7) horizontally, even (10) vertically.
        for window in [
            (6 + 2 + 10 * 9 + 7, 3 + 5 + 4 * 17 + 10),
            (6 + 2 + 10 * 9 + 8, 3 + 5 + 4 * 17 + 11),
            (6 + 2 + 10 * 9, 3 + 5 + 4 * 17),
        ] {
            let geometry = Geometry::calculate(window.0, window.1, layout, metrics).unwrap();
            let (grid, origin) = padding_expected_fit(window, (9, 17), (6, 3, 2, 5), balance);
            assert_eq!(geometry.grid, grid);
            assert_eq!(grid, Size { cols: 10, rows: 4 });
            assert_eq!(
                layout.origin(window.0, window.1, geometry.grid, metrics),
                origin
            );
            let leftover = (window.0 - 8 - 90, window.1 - 8 - 68);
            let expected = (
                6 + leftover.0 / 2,
                3 + if balance { leftover.1 / 2 } else { 0 },
            );
            assert_eq!(origin, (expected.0 as i32, expected.1 as i32));
            // Leftover beyond the configured padding on each side of the grid;
            // balancing splits it with the odd pixel on the right/bottom.
            let near = (origin.0 as u32 - 6, origin.1 as u32 - 3);
            let far = (
                window.0 - (origin.0 as u32 + 90) - 2,
                window.1 - (origin.1 as u32 + 68) - 5,
            );
            assert_eq!(far.0, near.0 + leftover.0 % 2);
            if balance {
                assert_eq!(far.1, near.1 + leftover.1 % 2);
            } else {
                assert_eq!((near.1, far.1), (0, leftover.1));
            }
        }
        // A window smaller than its padding keeps a 1x1 grid at a nonnegative origin.
        for window in [(1, 1), (5, 2), (8, 8)] {
            let geometry = Geometry::calculate(window.0, window.1, layout, metrics).unwrap();
            assert_eq!(geometry.grid, Size { cols: 1, rows: 1 });
            let origin = layout.origin(window.0, window.1, geometry.grid, metrics);
            assert_eq!(origin, (6, 3));
        }
    }
}

#[test]
fn padding_pointer_cell_uses_asymmetric_balanced_origin() {
    let settings = padding_sides_settings(Some(4.0), [Some(3.0), Some(1.5), None, Some(6.0)], true);
    for scale in [1.25, 1.5, 1.75] {
        let metrics = padding_test_metrics((8.0 * scale) as u32, (16.0 * scale) as u32);
        let layout = padding_layout(&settings, scale);
        assert_ne!(layout.margins.left, layout.margins.right);
        assert_ne!(layout.margins.top, layout.margins.bottom);
        let window = (
            layout.horizontal() + 7 * metrics.width + 5,
            layout.vertical() + 3 * metrics.height + 3,
        );
        let geometry = Geometry::calculate(window.0, window.1, layout, metrics).unwrap();
        assert_eq!(geometry.grid, Size { cols: 7, rows: 3 });
        let origin = layout.origin(window.0, window.1, geometry.grid, metrics);
        assert_eq!(
            origin,
            (
                layout.margins.left as i32 + 2,
                layout.margins.top as i32 + 1
            )
        );
        let size = crate::emulation::screen_buffer::TermSize { cols: 7, rows: 3 };
        for row in 0..3 {
            for col in 0..7 {
                let centre = (
                    f64::from(origin.0) + (col as f64 + 0.5) * f64::from(metrics.width),
                    f64::from(origin.1) + (row as f64 + 0.5) * f64::from(metrics.height),
                );
                assert_eq!(pointer_cell(centre, origin, metrics, size), (row, col));
                // Probes half a pixel either side of the cell's top-left corner
                // fail if the origin is off by even one pixel.
                let corner = (
                    f64::from(origin.0) + (col as u32 * metrics.width) as f64,
                    f64::from(origin.1) + (row as u32 * metrics.height) as f64,
                );
                assert_eq!(
                    pointer_cell((corner.0 + 0.5, corner.1 + 0.5), origin, metrics, size),
                    (row, col)
                );
                assert_eq!(
                    pointer_cell((corner.0 - 0.5, corner.1 - 0.5), origin, metrics, size),
                    (row.saturating_sub(1), col.saturating_sub(1))
                );
            }
        }
        // Pointers in the leading padding clamp to the first cell.
        assert_eq!(pointer_cell((0.0, 0.0), origin, metrics, size), (0, 0));
        let far = (f64::from(window.0) - 0.5, f64::from(window.1) - 0.5);
        assert_eq!(pointer_cell(far, origin, metrics, size), (2, 6));
    }
}

#[test]
fn padding_startup_extent_uses_axis_sums() {
    let metrics = padding_test_metrics(9, 17);
    let layout = PaddingLayout {
        margins: Margins {
            left: 6,
            top: 3,
            right: 2,
            bottom: 11,
        },
        balance: true,
        band: None,
    };
    let target = StartupSize {
        width: StartupAxis::Cells(40),
        height: StartupAxis::Cells(12),
    };
    let ceiling = PhysicalSize::new(STARTUP_AXIS_LIMIT, STARTUP_AXIS_LIMIT);
    let extent = target.extent(metrics, layout, ceiling);
    assert_eq!(extent, PhysicalSize::new(40 * 9 + 6 + 2, 12 * 17 + 3 + 11));
    assert_eq!(
        Geometry::calculate(extent.width, extent.height, layout, metrics)
            .unwrap()
            .grid,
        Size { cols: 40, rows: 12 }
    );
    // Remembered pixels are used as-is.
    let remembered = StartupSize {
        width: StartupAxis::Pixels(501),
        height: StartupAxis::Pixels(303),
    };
    assert_eq!(
        remembered.extent(metrics, layout, ceiling),
        PhysicalSize::new(501, 303)
    );
    // The cell-limit shrink keeps the asymmetric axis sums.
    let tiny = padding_test_metrics(2, 3);
    let huge = StartupSize {
        width: StartupAxis::Pixels(16_000),
        height: StartupAxis::Pixels(2_000),
    };
    let shrunk = huge.extent(tiny, layout, ceiling);
    let grid = Geometry::grid_size(shrunk.width, shrunk.height, layout, tiny);
    assert!(grid.cols * grid.rows <= STARTUP_CELL_LIMIT);
    let full = Geometry::grid_size(16_000, 2_000, layout, tiny);
    let fitted = fit_size(full, STARTUP_CELL_LIMIT);
    assert_ne!(fitted, full);
    assert_eq!(
        shrunk,
        PhysicalSize::new(
            (fitted.cols as u32 * 2 + 8).min(16_000),
            (fitted.rows as u32 * 3 + 14).min(2_000)
        )
    );
    // Wayland logical correction keeps cells plus the axis sums.
    for scale in [1.0, 1.5, 2.0] {
        let bounds = PhysicalSize::new(4000, 3000);
        let fitted = target.extent(metrics, layout, bounds);
        let logical = wayland_correction(&target, fitted, bounds, layout, metrics, scale).unwrap();
        let physical: PhysicalSize<u32> = logical.to_physical(scale);
        assert!(physical.width >= 40 * 9 + 8, "{scale}: {physical:?}");
        assert!(physical.height >= 12 * 17 + 14, "{scale}: {physical:?}");
        assert_eq!(
            Geometry::grid_size(physical.width, physical.height, layout, metrics),
            Size { cols: 40, rows: 12 },
            "{scale}"
        );
    }
}

#[test]
fn padding_notice_stays_inside_far_margin() {
    let mut cache = GlyphCache::new(
        effective_font_options(&embedded_settings(), 1.0, 1.0)
            .stack(1.0)
            .unwrap(),
    );
    let metrics = cache.metrics();
    let inset = metrics.stroke.max(2);
    let text = "x".repeat(400);
    let target = (40 * metrics.width + 37, 6 * metrics.height + 23);
    let background = |scene: &RowScene| {
        let rect = scene.rects[0];
        (rect.width, rect.height)
    };
    // Symmetric unbalanced padding keeps the previous `2 * (padding + inset)` room.
    for padding in [0, 4, 9] {
        let scene = notice_scene(
            Notice::Text(&text),
            &mut cache,
            target,
            (padding as i32, padding as i32),
            uniform(padding).margins,
        );
        let columns = (target.0 - 2 * (padding + inset)) / metrics.width;
        let rows = ((target.1 - 2 * (padding + inset)) / metrics.height).min(12);
        assert_eq!(
            background(&scene),
            (
                columns * metrics.width + 2 * inset,
                rows * metrics.height + 2 * inset
            )
        );
    }
    let margins = Margins {
        left: 3,
        top: 2,
        right: 2 * metrics.width + 5,
        bottom: metrics.height + 7,
    };
    for origin in [(3, 2), (3 + metrics.width as i32 - 1, 2 + 9)] {
        let scene = notice_scene(Notice::Text(&text), &mut cache, target, origin, margins);
        let (width, height) = background(&scene);
        let room_x = target.0 - origin.0 as u32 - margins.right - 2 * inset;
        let room_y = target.1 - origin.1 as u32 - margins.bottom - 2 * inset;
        assert_eq!(width, room_x / metrics.width * metrics.width + 2 * inset);
        assert_eq!(height, room_y / metrics.height * metrics.height + 2 * inset);
        assert!(origin.0 as u32 + width + margins.right <= target.0);
        assert!(origin.1 as u32 + height + margins.bottom <= target.1);
    }
}

#[cfg(unix)]
#[test]
fn padding_app_origin_tracks_reload_scale_and_balance() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    std::fs::create_dir(directory.path().join("config.d")).unwrap();
    let base = "terminal { system_fonts false; padding 4; padding_left 6; padding_top 3; }";
    std::fs::write(&path, base).unwrap();
    let opts = CliArgs {
        config: Some(path.clone()),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    };
    let mut app = switch_app(opts);
    app.reload().unwrap();
    // Logical (left, top, right, bottom) as configured.
    let logical = (6.0, 3.0, 4.0, 4.0);
    let state_size = app.state.size();
    let expected = |app: &App, window: (u32, u32), balance: bool| {
        let round = |value: f64| (value * app.scale).round() as u32;
        let metrics = app.cache.metrics();
        padding_expected_fit(
            window,
            (metrics.width, metrics.height),
            (
                round(logical.0),
                round(logical.1),
                round(logical.2),
                round(logical.3),
            ),
            balance,
        )
    };
    // A window that fits the app's grid with odd leftover on both axes.
    let window_for = |app: &App| {
        let metrics = app.cache.metrics();
        let layout = app.padding_layout();
        (
            layout.horizontal() + state_size.cols as u32 * metrics.width + 5,
            layout.vertical() + state_size.rows as u32 * metrics.height + 3,
        )
    };
    let assert_hits = |app: &mut App, window: (u32, u32), origin: (i32, i32), grid: Size| {
        let metrics = app.cache.metrics();
        for row in 0..grid.rows.min(state_size.rows) {
            for col in 0..grid.cols.min(state_size.cols) {
                app.pointer = (
                    f64::from(origin.0) + (col as f64 + 0.5) * f64::from(metrics.width),
                    f64::from(origin.1) + (row as f64 + 0.5) * f64::from(metrics.height),
                );
                assert_eq!(app.cell_at(window), (row, col), "{window:?} {origin:?}");
                let corner = (
                    f64::from(origin.0) + (col as u32 * metrics.width) as f64,
                    f64::from(origin.1) + (row as u32 * metrics.height) as f64,
                );
                app.pointer = (corner.0 + 0.5, corner.1 + 0.5);
                assert_eq!(app.cell_at(window), (row, col), "{window:?} {origin:?}");
                app.pointer = (corner.0 - 0.5, corner.1 - 0.5);
                assert_eq!(
                    app.cell_at(window),
                    (row.saturating_sub(1), col.saturating_sub(1)),
                    "{window:?} {origin:?}"
                );
            }
        }
    };

    let window = window_for(&app);
    let (grid, origin) = expected(&app, window, false);
    assert_eq!(app.content_origin(window), origin);
    assert_eq!(origin, (8, 3));
    assert_hits(&mut app, window, origin, grid);
    let generation = app.cache.generation();
    let selection = app.selection.range();
    assert!(selection.is_some());
    let geometry = Geometry::calculate(
        window.0,
        window.1,
        app.padding_layout(),
        app.cache.metrics(),
    )
    .unwrap();

    std::fs::write(
        &path,
        "terminal { system_fonts false; padding 4; padding_left 6; padding_top 3; padding_balance true; }",
    )
    .unwrap();
    app.reload().unwrap();
    assert!(app.settings.padding_balance_enabled());
    assert_eq!(app.cache.generation(), generation, "no font rebuild");
    let balanced_geometry = Geometry::calculate(
        window.0,
        window.1,
        app.padding_layout(),
        app.cache.metrics(),
    )
    .unwrap();
    assert_eq!(balanced_geometry, geometry);
    assert!(balanced_geometry.messages(Some(geometry)).is_empty());
    let (balanced_grid, balanced) = expected(&app, window, true);
    assert_eq!(balanced_grid, grid);
    assert_eq!(balanced, (origin.0, origin.1 + 3 / 2));
    assert_eq!(app.content_origin(window), balanced);
    assert_hits(&mut app, window, balanced, grid);
    assert_eq!(app.selection.range(), selection);

    app.change_scale(app.zoom, 1.25).unwrap();
    assert_eq!(app.scale, 1.25);
    assert_eq!(
        app.padding_layout().margins,
        Margins {
            left: 8,
            top: 4,
            right: 5,
            bottom: 5
        }
    );
    for window in [window, window_for(&app)] {
        let (grid, origin) = expected(&app, window, true);
        assert_eq!(app.content_origin(window), origin, "{window:?}");
        assert_hits(&mut app, window, origin, grid);
    }
    assert_eq!(app.selection.range(), selection);
}

#[test]
fn attachment_generation_foreign_connected_before_staged_decision() {
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use yinz_ipc::ipc::{IpcReceiverWithContext, IpcSenderWithContext};
    use yinz_types::render_negotiation::{AttachmentGeneration, Decision, Request};

    // Capture the actual first packet of another connection, including its absent outer tag.
    let (mut capture, announcing) = UnixStream::pair().unwrap();
    let other = IpcReceiverWithContext::<ClientToServerMsg>::new(Stream::from(announcing).into());
    other
        .bind_server_attachment(AttachmentGeneration([1; 16]))
        .unwrap();
    other
        .get_sender::<ServerToClientMsg>()
        .unwrap()
        .send_server_msg(advertisement(Some(1)))
        .unwrap();
    let mut length = [0; 4];
    capture.read_exact(&mut length).unwrap();
    let mut original = vec![0; u32::from_le_bytes(length) as usize];
    capture.read_exact(&mut original).unwrap();

    let mut app = switch_app(Default::default());
    let (source, mut source_peer) = switch_peer();
    app.sender = Some(source);
    let (viewer, socket) = UnixStream::pair().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let viewer = IpcSenderWithContext::new(Stream::from(viewer).into());
    let reader = viewer.get_receiver().unwrap();
    let destination = IpcReceiverWithContext::<ClientToServerMsg>::new(
        Stream::from(socket.try_clone().unwrap()).into(),
    );
    destination
        .bind_server_attachment(AttachmentGeneration([2; 16]))
        .unwrap();
    let server = destination.get_sender::<ServerToClientMsg>().unwrap();
    let now = Instant::now();
    let _ = stage_test_switch(
        &mut app,
        1,
        now,
        Ok((
            "destination".into(),
            AttachedSender::new(Arc::new(Mutex::new(viewer))),
        )),
    );
    let pending = app.pending_switch.as_mut().unwrap();
    pending.handshake = Default::default();
    let (tx, messages) = reader_queue();
    pending.messages = messages;
    let (wake, wakes) = mpsc::channel();
    let mut destination = std::thread::scope(|threads| {
        let mut destination = destination;
        let mut socket = socket;
        let mut server = server;
        threads.spawn(move || read_session(reader, tx, || wake.send(()).is_ok(), false));
        let poll = |app: &mut App| {
            wakes.recv_timeout(Duration::from_secs(5)).unwrap();
            app.receive_switch(1, Instant::now()).unwrap();
        };
        app.receive_switch(1, now).unwrap();
        server.send_server_msg(advertisement(Some(1))).unwrap();
        poll(&mut app);
        let Some((ClientToServerMsg::NativeRenderRequest(Request::Offer(offer)), _)) =
            destination.recv_attachment_request(None).unwrap().msg()
        else {
            panic!("missing destination offer")
        };
        socket.write_all(&length).unwrap();
        socket.write_all(&original).unwrap();
        for mut packet in [vec![0x32, 3, 0x0a, 1, 0xff], vec![0xa2, 2, 0]] {
            packet.extend_from_slice(&[0xb2, 2, 16]);
            packet.extend_from_slice(&[1; 16]);
            socket
                .write_all(&(packet.len() as u32).to_le_bytes())
                .unwrap();
            socket.write_all(&packet).unwrap();
        }

        server
            .send_server_msg(ServerToClientMsg::NativeRenderResult(Decision::Selected(
                offer.select(None).unwrap(),
            )))
            .unwrap();
        poll(&mut app);
        let mut frame = yinz_types::structured_render::FrameBuilder::new(18, 2, 1);
        frame.set_full_repaint(true);
        frame.push_row(
            0,
            0,
            &[yinz_types::structured_render::WireCell {
                ch: 'B' as u32,
                ..yinz_types::structured_render::WireCell::BLANK
            }],
        );
        server
            .send_server_msg(ServerToClientMsg::RenderFrame {
                frame: frame.finish(),
            })
            .unwrap();
        poll(&mut app);
        socket.shutdown(std::net::Shutdown::Write).unwrap();
        destination
    });
    assert_eq!(app.connection_id, 1);
    assert_eq!(app.state.screen().cell(0, 0).character(), 'B');
    assert!(matches!(
        destination.recv_attachment_request(None).unwrap().msg(),
        Some((ClientToServerMsg::HostTerminalFocusChanged { .. }, _))
    ));
    assert!(matches!(
        destination.recv_attachment_request(None).unwrap().msg(),
        Some((ClientToServerMsg::RenderFrameAck { seq: 1 }, _))
    ));
    assert!(matches!(
        source_peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
}

/// The colour drawn at grid-relative `(x, y)`, topmost rect first.
fn padding_painted(rects: &[crate::render::scene::Rect], x: i32, y: i32) -> Option<[u8; 3]> {
    rects
        .iter()
        .rev()
        .find(|rect| {
            x >= rect.x
                && x < rect.x + rect.width as i32
                && y >= rect.y
                && y < rect.y + rect.height as i32
        })
        .map(|rect| rect.color)
}

#[test]
#[cfg(unix)]
fn padding_fills_only_the_spare_pixels_inside_configured_padding() {
    use yinz_types::structured_render::WireColor;

    let mut app = switch_app(CliArgs::default());
    let size = app.state.size();
    let cell = app.cache.metrics();
    let (w, h) = (
        cell.width * size.cols as u32,
        cell.height * size.rows as u32,
    );
    let (width, height) = (w as i32, h as i32);
    let window = (w + 5, h + cell.height - 1);
    let red = [200, 0, 0];
    let blue = [0, 0, 200];
    crate::testing::painter::Painter::apply(&mut app.state, |p| {
        p.styled(1, 0, " ", |cell| cell.bg = WireColor::Rgb(200, 0, 0).pack());
        p.styled(1, size.cols - 1, " ", |cell| {
            cell.bg = WireColor::Rgb(0, 0, 200).pack()
        });
    });
    let origin = app.content_origin(window);
    assert_eq!(origin, (2, 0));
    let grid = Geometry::calculate(window.0, window.1, app.padding_layout(), cell)
        .unwrap()
        .grid;
    assert_eq!((grid.cols, grid.rows), (size.cols, size.rows));
    let bottom = window.1 as i32 - 1;
    let rects = app.padding_margins(window, origin);
    for y in [height - 1, height, bottom] {
        assert_eq!(padding_painted(&rects, -2, y), Some(red));
        assert_eq!(padding_painted(&rects, width + 2, y), Some(blue));
        assert_eq!(padding_painted(&rects, -3, y), None);
        assert_eq!(padding_painted(&rects, width + 3, y), None);
    }
    assert_eq!(padding_painted(&rects, 0, bottom), Some(red));
    assert_eq!(padding_painted(&rects, 0, bottom + 1), None);
    app.pointer = (1.5 + f64::from(cell.width), 0.0);
    assert_eq!(app.cell_at(window), (0, 0));
    app.pointer.0 += 1.0;
    assert_eq!(app.cell_at(window), (0, 1));
    app.pointer = (f64::from(window.0 - 1), f64::from(window.1 - 1));
    assert_eq!(app.cell_at(window), (1, size.cols - 1));
    assert_eq!(app.content_origin((w, h)), (0, 0));
    assert!(app.padding_margins((w, h), (0, 0)).is_empty());

    app.settings.padding = Some(4.0);
    app.settings.padding_left = Some(6.0);
    let padded = (window.0 + 10, window.1 + 8);
    let origin = app.content_origin(padded);
    assert_eq!(origin, (8, 4));
    assert_eq!(app.padding_margins(padded, origin), rects);
    app.settings.padding_color = Some(PaddingColor::Extend);
    let (margins, extra) = app.grid_margins(padded, origin);
    assert_eq!((margins.left, margins.right, margins.top), (8, 7, 4));
    assert_eq!((margins.bottom, extra), (cell.height + 3, cell.height - 1));
    app.settings.padding_balance = Some(true);
    assert_eq!(
        app.content_origin(padded),
        (8, 4 + (cell.height as i32 - 1) / 2)
    );
}

#[test]
#[cfg(unix)]
fn padding_centres_normal_status_text_but_keeps_terminal_text_on_its_row() {
    use yinz_types::input::native_terminal::ButtonDepth;
    use yinz_types::structured_render::{
        GeometryRecord, PaneRect, PANE_PLUGIN_UI, PANE_POPUP, PANE_SELECTABLE,
    };

    let mut app = switch_app(CliArgs::default());
    app.settings.button_depth = Some(ButtonDepth::Lines(false));
    let cell = app.cache.metrics();
    let window = (18 * cell.width, 2 * cell.height + 13);
    let draw = |app: &mut App, window| {
        app.refresh_rows(Some(window)).unwrap().unwrap();
        app.retained.rows()[1].glyphs[0].y
    };
    for (flags, shift) in [
        (PANE_PLUGIN_UI, 6),
        (PANE_SELECTABLE, 0),
        (PANE_PLUGIN_UI | PANE_SELECTABLE, 0),
        (PANE_PLUGIN_UI | PANE_POPUP, 0),
    ] {
        crate::testing::painter::Painter::apply_marking(&mut app.state, &mut app.retained, |p| {
            p.geometry(&GeometryRecord {
                panes: vec![PaneRect {
                    cols: 18,
                    y: 1,
                    rows: 1,
                    flags,
                    ..Default::default()
                }],
            });
            p.text(1, 3, "X");
        });
        let exact = (window.0, 2 * cell.height);
        let y = draw(&mut app, exact);
        assert_eq!(draw(&mut app, window), y + shift);
        assert_eq!(draw(&mut app, exact), y);
    }
}

#[test]
#[cfg(unix)]
fn padding_keeps_visible_status_text_centred_during_a_partial_popup() {
    use crate::testing::painter::Painter;
    use yinz_types::input::native_terminal::ButtonDepth;
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_PLUGIN_UI, PANE_POPUP};

    let mut app = switch_app(CliArgs::default());
    app.settings.button_depth = Some(ButtonDepth::Lines(false));
    let cell = app.cache.metrics();
    let bar = PaneRect {
        cols: 18,
        y: 1,
        rows: 1,
        flags: PANE_PLUGIN_UI,
        ..Default::default()
    };
    let popup = PaneRect {
        x: 12,
        cols: 6,
        y: 1,
        rows: 1,
        flags: PANE_POPUP,
        ..Default::default()
    };
    Painter::apply_marking(&mut app.state, &mut app.retained, |p| {
        p.text(1, 3, "X");
        p.text(1, 15, "X");
    });
    // Identical glyphs throughout, so only the placement changes on popup entry and exit.
    let mut draw = |panes, extra| {
        Painter::apply_marking(&mut app.state, &mut app.retained, |p| {
            p.geometry(&GeometryRecord { panes });
        });
        app.refresh_rows(Some((18 * cell.width, 2 * cell.height + extra)))
            .unwrap()
            .unwrap();
        let glyphs = &app.retained.rows()[1].glyphs;
        [glyphs[0].y, glyphs[1].y]
    };
    let [left, right] = draw(vec![bar], 0);
    assert_eq!(draw(vec![bar], 13), [left + 6, right + 6]);
    assert_eq!(draw(vec![bar, popup], 13), [left + 6, right]);
    assert_eq!(draw(vec![bar], 13), [left + 6, right + 6]);
}

#[test]
#[cfg(unix)]
fn extended_padding_margins_follow_mode_origin_remainder_and_transparency() {
    use yinz_types::input::native_terminal::PaddingColor;
    use yinz_types::structured_render::{WireColor, ATTR_REVERSE};

    let mut app = switch_app(CliArgs::default());
    app.settings.padding = Some(4.0);
    app.settings.padding_left = Some(6.0);
    app.settings.padding_top = Some(3.0);
    app.settings.padding_balance = Some(true);
    let grid = app.state.size();
    let (rows, cols) = (grid.rows, grid.cols);
    let metrics = app.cache.metrics();
    let (w, h) = (metrics.width as i32, metrics.height as i32);
    let window_for = |app: &App, extra: (u32, u32)| {
        let layout = app.padding_layout();
        (
            layout.horizontal() + cols as u32 * metrics.width + extra.0,
            layout.vertical() + rows as u32 * metrics.height + extra.1,
        )
    };
    // Odd leftovers: balancing shifts the origin and leaves a partial-cell
    // remainder on the right and bottom.
    let window = window_for(&app, (5, 3));
    let origin = app.content_origin(window);
    let layout = app.padding_layout();
    assert_eq!(
        origin,
        (
            layout.margins.left as i32 + 2,
            layout.margins.top as i32 + 1
        )
    );
    let left = origin.0;
    let top = origin.1;
    let right = window.0 as i32 - left - cols as i32 * w;
    let bottom = window.1 as i32 - top - rows as i32 * h;
    assert!(right > layout.margins.right as i32 && bottom > layout.margins.bottom as i32);

    // Empty content: default backgrounds leave an opaque window's padding clear.
    app.settings.padding_color = Some(PaddingColor::Extend);
    assert!(app.padding_margins(window, origin).is_empty());

    let rgb = |[r, g, b]: [u8; 3]| WireColor::Rgb(r, g, b).pack();
    let (red, green, blue, yellow) = ([200, 0, 0], [0, 200, 0], [0, 0, 200], [200, 200, 0]);
    let clear = app.paints.background;
    crate::testing::painter::Painter::apply(&mut app.state, |p| {
        p.styled(0, 0, "a", |cell| cell.bg = rgb(red));
        p.styled(0, 9, "r", |cell| cell.attrs |= ATTR_REVERSE);
        p.styled(0, cols - 1, "g", |cell| cell.bg = rgb(green));
        // An explicit background equal to the clear colour.
        p.styled(1, 0, "c", |cell| cell.bg = rgb(clear));
        p.styled(1, 5, "y", |cell| cell.bg = rgb(yellow));
        p.styled(1, cols - 1, "b", |cell| cell.bg = rgb(blue));
    });
    assert!(app.selection.range().is_some());

    for mode in [None, Some(PaddingColor::Background)] {
        app.settings.padding_color = mode;
        let spare = app.padding_margins(window, origin);
        assert_eq!(padding_painted(&spare, -2, -1), Some(red), "{mode:?}");
        assert_eq!(padding_painted(&spare, -3, -1), None, "{mode:?}");
        assert_eq!(padding_painted(&spare, -2, -2), None, "{mode:?}");
    }

    app.settings.padding_color = Some(PaddingColor::Extend);
    let rects = app.padding_margins(window, origin);
    let at = |x: i32, y: i32| padding_painted(&rects, x, y);
    let (grid_w, grid_h) = (cols as i32 * w, rows as i32 * h);
    // Left/right strips per row; the selection on row 0 does not extend.
    assert_eq!(at(-1, 0), Some(red));
    assert_eq!(at(-left, h - 1), Some(red));
    assert_eq!(at(grid_w, 0), Some(green));
    assert_eq!(at(grid_w + right - 1, h - 1), Some(green));
    assert_eq!(at(grid_w, h), Some(blue));
    assert_eq!(
        at(-1, h),
        None,
        "explicit clear-colour edge in an opaque window"
    );
    // Top/bottom strips per column.
    assert_eq!(at(0, -1), Some(red));
    assert_eq!(at(w, -1), None, "default-background edge");
    assert_eq!(
        at(9 * w, -top),
        Some(app.paints.foreground),
        "reverse video"
    );
    assert_eq!(at(5 * w, grid_h + bottom - 1), Some(yellow));
    assert_eq!(at(4 * w, grid_h), None);
    // Corners use corner cells and reach the surface edges.
    assert_eq!(at(-left, -top), Some(red));
    assert_eq!(at(grid_w + right - 1, -top), Some(green));
    assert_eq!(at(grid_w + right - 1, grid_h + bottom - 1), Some(blue));
    assert_eq!(
        at(-1, grid_h),
        None,
        "bottom-left corner from the clear cell"
    );
    // Nothing covers the grid or leaves the surface.
    for rect in &rects {
        let (x0, y0) = (rect.x, rect.y);
        let (x1, y1) = (x0 + rect.width as i32, y0 + rect.height as i32);
        assert!(x0 >= -left && y0 >= -top, "{rect:?}");
        assert!(x1 <= grid_w + right && y1 <= grid_h + bottom, "{rect:?}");
        assert!(
            x1 <= 0 || x0 >= grid_w || y1 <= 0 || y0 >= grid_h,
            "{rect:?}"
        );
    }

    // See-through windows paint only explicit or reverse backgrounds, using
    // the same transparency as the grid.
    app.settings.opacity = Some(0.5);
    assert_eq!(app.effective_transparency().opacity, 0.5);
    let see_through = app.padding_margins(window, origin);
    assert_eq!(padding_painted(&see_through, -1, h), Some(clear));
    assert_eq!(padding_painted(&see_through, -1, 0), Some(red));
    assert_eq!(padding_painted(&see_through, w, -1), None);
    assert_eq!(
        padding_painted(&see_through, 9 * w, -1),
        Some(app.paints.foreground)
    );
    app.settings.opacity = None;

    // Each frame recomputes from current content, palette and size.
    crate::testing::painter::Painter::apply(&mut app.state, |p| {
        p.styled(0, 0, "a", |cell| cell.bg = rgb([10, 20, 30]));
    });
    assert_eq!(
        padding_painted(&app.padding_margins(window, origin), -1, 0),
        Some([10, 20, 30])
    );
    app.paints.foreground = [1, 2, 3];
    assert_eq!(
        padding_painted(&app.padding_margins(window, origin), 9 * w, -1),
        Some([1, 2, 3])
    );
    let wider = window_for(&app, (5 + 2 * metrics.width - 1, 3));
    let wider_origin = app.content_origin(wider);
    assert_eq!(wider_origin.1, origin.1);
    let wider_right = wider.0 as i32 - wider_origin.0 - grid_w;
    assert!(wider_right > right);
    let resized = app.padding_margins(wider, wider_origin);
    assert_eq!(
        padding_painted(&resized, grid_w + wider_right - 1, 0),
        Some(green)
    );
    assert_eq!(padding_painted(&resized, grid_w + wider_right, 0), None);

    // No margins: a surface exactly the grid's size paints nothing.
    let exact = (grid_w as u32, grid_h as u32);
    assert!(app.padding_margins(exact, (0, 0)).is_empty());
}

/// Padding that continues a button's colour has the edges, and the cells beside it do not.
#[test]
#[cfg(unix)]
fn extended_padding_has_the_edges_of_the_buttons_beside_it() {
    use yinz_types::input::native_terminal::{ButtonDepth, PaddingColor};
    use yinz_types::structured_render::{ButtonCell, WireColor};

    let mut app = switch_app(CliArgs::default());
    app.settings.padding = Some(6.0);
    let grid = app.state.size();
    let metrics = app.cache.metrics();
    let (grid_w, grid_h) = (
        (grid.cols as u32 * metrics.width) as i32,
        (grid.rows as u32 * metrics.height) as i32,
    );
    let layout = app.padding_layout();
    let window = (
        layout.horizontal() + grid_w as u32,
        layout.vertical() + grid_h as u32,
    );
    let origin = app.content_origin(window);
    let (left, top) = origin;
    assert!(left > metrics.stroke as i32 && top > metrics.stroke as i32);
    crate::testing::painter::Painter::apply(&mut app.state, |p| {
        p.styled(0, 0, "ab", |cell| {
            cell.bg = WireColor::Rgb(100, 120, 140).pack();
            cell.attrs |= ButtonCell::default().attrs();
        });
    });
    let (light, dark) = (Some([177, 187, 197]), Some([60, 72, 84]));

    for mode in [None, Some(PaddingColor::Background)] {
        app.settings.padding_color = mode;
        assert!(app.button_margins(None, window, origin).is_empty());
        assert!(app.button_places(None, window, origin).is_empty());
    }
    app.settings.padding_color = Some(PaddingColor::Extend);
    let rects = app.button_margins(None, window, origin);
    let (width, height) = (metrics.width as i32, metrics.height as i32);
    assert_eq!(padding_painted(&rects, width, -top), light);
    assert_eq!(padding_painted(&rects, -left, height / 2), light);
    assert_eq!(padding_painted(&rects, 2 * width - 1, -1), dark);
    assert_eq!(padding_painted(&rects, -1, height - 1), dark);
    assert_eq!(padding_painted(&rects, width, -1), None);
    assert_eq!(padding_painted(&rects, -1, height), None);
    for rect in &rects {
        let (right, bottom) = (rect.x + rect.width as i32, rect.y + rect.height as i32);
        assert!(rect.x >= -left && rect.y >= -top, "{rect:?}");
        assert!(
            right <= 0 || rect.x >= grid_w || bottom <= 0 || rect.y >= grid_h,
            "{rect:?} is over the cells"
        );
    }

    // Beside a notch, the cells are where the band has them.
    app.settings.padding_color = None;
    let band = Band {
        origin: (left, 3),
        height: metrics.height + 6,
        rows: 1,
        cell: metrics.height,
        pitch: metrics.height,
        crop: 0,
    };
    let rects = app.button_margins(Some(band), window, origin);
    let cells = 3 - top;
    assert_eq!(padding_painted(&rects, width, -top), light);
    assert_eq!(padding_painted(&rects, width, cells + height + 2), dark);
    for y in cells..cells + height {
        for x in 0..grid_w {
            assert_eq!(padding_painted(&rects, x, y), None, "{x} {y}");
        }
    }

    app.settings.button_depth = Some(ButtonDepth::Lines(false));
    assert!(app.button_margins(None, window, origin).is_empty());
    assert!(app.button_margins(Some(band), window, origin).is_empty());
}

#[test]
fn padding_color_reload_keeps_rows_fonts_and_geometry() {
    use yinz_types::input::native_terminal::PaddingColor;

    let mut settings = embedded_settings();
    let mut paints = Paints::default();
    let active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let state = crate::testing::painter::Painter::state(2, 8, |painter| painter.text(0, 0, "Ag"));
    let refresh = |retained: &mut RetainedScene, cache: &mut GlyphCache, paints: &Paints| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    refresh(&mut retained, &mut cache, &paints);
    assert!(retained.rebuilt_everything());
    let generation = cache.generation();
    let before = retained.flatten();
    let geometry =
        Geometry::calculate(400, 200, padding_layout(&settings, 1.0), cache.metrics()).unwrap();
    for mode in [
        Some(PaddingColor::Extend),
        Some(PaddingColor::Background),
        None,
    ] {
        let next = TerminalConfig {
            padding_color: mode,
            ..settings.clone()
        };
        let requested = effective_font_options(&next, 1.0, 1.0);
        assert!(matches!(
            prepare_fonts(&active, &requested).unwrap(),
            FontUpdate::Unchanged
        ));
        let next_paints = paints;
        apply_settings(
            &mut settings,
            &mut paints,
            &mut retained,
            next.clone(),
            next_paints,
        );
        refresh(&mut retained, &mut cache, &paints);
        assert!(!retained.rebuilt_everything(), "{mode:?}");
        assert_eq!(retained.flatten(), before, "{mode:?}");
        assert_eq!(cache.generation(), generation);
        assert_eq!(settings, next);
        assert!(
            Geometry::calculate(400, 200, padding_layout(&settings, 1.0), cache.metrics())
                .unwrap()
                .messages(Some(geometry))
                .is_empty()
        );
    }
    // Positive control: the comparison still runs for other inputs.
    let next = TerminalConfig {
        padding_color: Some(PaddingColor::Extend),
        ..settings.clone()
    };
    let next_paints = Paints {
        foreground: [12, 34, 56],
        ..paints
    };
    apply_settings(&mut settings, &mut paints, &mut retained, next, next_paints);
    refresh(&mut retained, &mut cache, &paints);
    assert!(retained.rebuilt_everything());
}

fn minimum_contrast_fixture() -> (TerminalState, GlyphCache) {
    use yinz_types::structured_render::WireColor;
    let settings = embedded_settings();
    let active = effective_font_options(&settings, 1.0, 1.0);
    let cache = GlyphCache::new(active.stack(1.0).unwrap());
    let state = crate::testing::painter::Painter::state(2, 8, |painter| {
        painter.styled(0, 0, "Ag", |cell| {
            cell.fg = WireColor::Rgb(40, 40, 40).pack();
            cell.bg = WireColor::Rgb(20, 20, 20).pack();
        });
        // Default colours, resolved through Paints.
        painter.text(1, 0, "Ag");
    });
    (state, cache)
}

fn refresh_minimum_contrast_scene(
    retained: &mut RetainedScene,
    cache: &mut GlyphCache,
    state: &TerminalState,
    paints: &Paints,
) {
    retained.refresh(
        SceneInputs {
            state,
            phase: BlinkPhase::On,
            paints,
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        cache,
    );
}

#[test]
fn minimum_contrast_reload_redraws_without_fonts_or_geometry() {
    use crate::emulation::color::contrast_ratio;

    let (state, mut cache) = minimum_contrast_fixture();
    let mut settings = embedded_settings();
    let active = effective_font_options(&settings, 1.0, 1.0);
    let mut paints = Paints::default();
    let mut retained = RetainedScene::new();
    refresh_minimum_contrast_scene(&mut retained, &mut cache, &state, &paints);
    assert!(retained.rebuilt_everything());
    let generation = cache.generation();
    let original = retained.flatten();
    assert!(original
        .glyphs
        .iter()
        .any(|glyph| glyph.color == [40, 40, 40]));
    let geometry =
        Geometry::calculate(400, 200, padding_layout(&settings, 1.0), cache.metrics()).unwrap();
    let reload = |settings: &mut TerminalConfig,
                  paints: &mut Paints,
                  retained: &mut RetainedScene,
                  cache: &mut GlyphCache,
                  minimum: Option<f32>| {
        let next = TerminalConfig {
            minimum_contrast: minimum,
            ..settings.clone()
        };
        let requested = effective_font_options(&next, 1.0, 1.0);
        assert!(matches!(
            prepare_fonts(&active, &requested).unwrap(),
            FontUpdate::Unchanged
        ));
        let next_paints = *paints;
        apply_settings(settings, paints, retained, next.clone(), next_paints);
        refresh_minimum_contrast_scene(retained, cache, &state, paints);
        assert_eq!(*settings, next);
        assert_eq!(*paints, next_paints, "stored colours never change");
        assert_eq!(cache.generation(), generation, "{minimum:?}");
        assert!(
            Geometry::calculate(400, 200, padding_layout(settings, 1.0), cache.metrics())
                .unwrap()
                .messages(Some(geometry))
                .is_empty(),
            "{minimum:?}"
        );
    };

    reload(
        &mut settings,
        &mut paints,
        &mut retained,
        &mut cache,
        Some(4.5),
    );
    assert!(
        retained.rebuilt_everything(),
        "a changed minimum recolours rows"
    );
    assert_eq!(retained.contrast().minimum(), 4.5);
    let lifted = retained.flatten();
    let background = lifted
        .rects
        .iter()
        .find(|rect| rect.color == [20, 20, 20])
        .expect("the explicit background stays put");
    let dark: Vec<_> = lifted
        .glyphs
        .iter()
        .filter(|glyph| glyph.y < background.y + background.height as i32)
        .collect();
    assert!(!dark.is_empty());
    for glyph in dark {
        assert!(
            contrast_ratio(glyph.color, [20, 20, 20]) >= 4.5,
            "{:?}",
            glyph.color
        );
    }
    assert_eq!(lifted.rects, original.rects, "backgrounds never move");

    // An equal value is not a change.
    reload(
        &mut settings,
        &mut paints,
        &mut retained,
        &mut cache,
        Some(4.5),
    );
    assert!(!retained.rebuilt_everything());
    assert_eq!(retained.flatten(), lifted);

    // Returning to unset (or explicit 1) restores the original colours exactly.
    for minimum in [None, Some(1.0)] {
        reload(
            &mut settings,
            &mut paints,
            &mut retained,
            &mut cache,
            Some(7.0),
        );
        reload(
            &mut settings,
            &mut paints,
            &mut retained,
            &mut cache,
            minimum,
        );
        assert!(retained.rebuilt_everything(), "{minimum:?}");
        assert_eq!(retained.contrast().minimum(), 1.0);
        assert_eq!(retained.flatten(), original, "{minimum:?}");
    }
}

#[test]
fn minimum_contrast_readjusts_after_a_palette_reload() {
    use crate::emulation::color::contrast_ratio;

    let (state, mut cache) = minimum_contrast_fixture();
    let mut settings = TerminalConfig {
        minimum_contrast: Some(4.5),
        ..embedded_settings()
    };
    let mut paints = Paints::default();
    let mut retained = RetainedScene::new();
    retained.set_contrast(settings.minimum_contrast_ratio());
    refresh_minimum_contrast_scene(&mut retained, &mut cache, &state, &paints);
    let default_row_top = cache.metrics().height as i32;
    let default_glyphs = |retained: &RetainedScene| -> Vec<[u8; 3]> {
        retained
            .flatten()
            .glyphs
            .iter()
            .filter(|glyph| glyph.y >= default_row_top)
            .map(|glyph| glyph.color)
            .collect()
    };
    // The default palette is already readable, so default text is unchanged.
    assert!(default_glyphs(&retained)
        .iter()
        .all(|color| *color == paints.foreground));

    let next_paints = Paints {
        foreground: [60, 60, 60],
        background: [50, 50, 50],
        ..paints
    };
    let next = settings.clone();
    apply_settings(&mut settings, &mut paints, &mut retained, next, next_paints);
    refresh_minimum_contrast_scene(&mut retained, &mut cache, &state, &paints);
    assert!(retained.rebuilt_everything());
    assert_eq!(paints, next_paints, "the palette is stored unchanged");
    let glyphs = default_glyphs(&retained);
    assert!(!glyphs.is_empty());
    for color in glyphs {
        assert_ne!(color, [60, 60, 60]);
        assert!(
            contrast_ratio(color, [50, 50, 50]) >= 4.5,
            "{color:?} against the new background"
        );
    }
}

#[test]
#[cfg(unix)]
fn minimum_contrast_reaches_the_production_draw_path() {
    let mut app = switch_app(CliArgs::default());
    // Without a configured value the scene stays off.
    app.draw().unwrap();
    assert_eq!(app.retained.contrast().minimum(), 1.0);

    app.settings.minimum_contrast = Some(4.5);
    app.draw().unwrap();
    assert_eq!(app.retained.contrast().minimum(), 4.5);

    // A session switch replaces the scene; the next frame restores the value.
    app.retained = RetainedScene::new();
    app.draw().unwrap();
    assert_eq!(app.retained.contrast().minimum(), 4.5);
}

#[test]
fn minimum_contrast_is_applied_from_startup_configuration() {
    let mut config = Config::default();
    config.terminal.system_fonts = Some(false);
    config.terminal.minimum_contrast = Some(7.0);
    let app = App::new(
        crate::testing::paths(),
        TerminalArgs {
            rows: Some(2),
            cols: Some(18),
            ..Default::default()
        },
        CliArgs::default(),
        (config, Options::default()),
        Arc::new(|_| true),
        Clipboard::in_memory,
    )
    .unwrap();
    assert_eq!(app.retained.contrast().minimum(), 7.0);
}

#[test]
fn opacity_mode_reload_rebuilds_rows_once_without_fonts_or_geometry() {
    use crate::render::scene::Transparency;
    use yinz_types::input::native_terminal::OpacityMode;
    use yinz_types::structured_render::WireColor;

    let mut settings = embedded_settings();
    let mut paints = Paints::default();
    let active = effective_font_options(&settings, 1.0, 1.0);
    let mut cache = GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let state = crate::testing::painter::Painter::state(2, 8, |painter| {
        painter.text(0, 0, "Ag");
        painter.styled(1, 0, "xy", |cell| {
            cell.bg = WireColor::Rgb(200, 0, 0).pack();
        });
        // An explicit background equal to the clear colour.
        let [r, g, b] = Paints::default().background;
        painter.styled(1, 4, "c", |cell| cell.bg = WireColor::Rgb(r, g, b).pack());
    });
    let cells: Vec<_> = (0..2)
        .flat_map(|row| (0..8).map(move |col| (row, col)))
        .map(|(row, col)| state.screen().cell(row, col))
        .collect();
    retained.set_selection(Some(Selection::at(0, 0).extended_to(0, 1)));
    // Mirrors App::draw: the configured transparency is synced every frame.
    let refresh = |retained: &mut RetainedScene,
                   cache: &mut GlyphCache,
                   settings: &TerminalConfig,
                   paints: &Paints| {
        retained.set_transparency(Transparency {
            opacity: settings.opacity_value(),
            mode: settings.opacity_mode_or_default(),
        });
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    refresh(&mut retained, &mut cache, &settings, &paints);
    assert!(retained.rebuilt_everything());
    let generation = cache.generation();
    let opaque = retained.flatten();
    assert!(opaque.rects.iter().any(|rect| rect.color == [200, 0, 0]));
    assert!(!opaque
        .rects
        .iter()
        .any(|rect| rect.color == paints.background));
    let geometry =
        Geometry::calculate(400, 200, padding_layout(&settings, 1.0), cache.metrics()).unwrap();
    let everything = Some(OpacityMode::Everything);
    let background = Some(OpacityMode::Background);
    for (opacity, mode, blur, rebuilds) in [
        (Some(0.6), None, None, true),
        (Some(0.6), everything, None, true),
        (Some(0.6), everything, None, false),
        (Some(0.6), everything, Some(true), false),
        (Some(0.4), everything, Some(true), true),
        (Some(0.4), background, Some(true), true),
        (None, background, Some(false), true),
        (None, None, None, false),
    ] {
        let label = format!("{opacity:?} {mode:?} {blur:?}");
        let next = TerminalConfig {
            opacity,
            opacity_mode: mode,
            blur,
            ..settings.clone()
        };
        let requested = effective_font_options(&next, 1.0, 1.0);
        assert!(matches!(
            prepare_fonts(&active, &requested).unwrap(),
            FontUpdate::Unchanged
        ));
        let next_paints = paints;
        apply_settings(
            &mut settings,
            &mut paints,
            &mut retained,
            next.clone(),
            next_paints,
        );
        refresh(&mut retained, &mut cache, &settings, &paints);
        assert_eq!(retained.rebuilt_everything(), rebuilds, "{label}");
        assert_eq!(settings, next);
        assert_eq!(cache.generation(), generation, "{label}");
        assert!(
            Geometry::calculate(400, 200, padding_layout(&settings, 1.0), cache.metrics())
                .unwrap()
                .messages(Some(geometry))
                .is_empty(),
            "{label}"
        );
        let flat = retained.flatten();
        assert_eq!(
            flat.glyphs, opaque.glyphs,
            "{label}: text and selection stay"
        );
        if retained.transparency().see_through_background() {
            // The default background is left to the see-through clear, so an
            // explicit background equal to it is filled; every opaque fill
            // (explicit colour and selection) stays.
            assert!(opaque.rects.iter().all(|rect| flat.rects.contains(rect)));
            assert!(
                flat.rects
                    .iter()
                    .any(|rect| rect.color == paints.background),
                "{label}"
            );
        } else {
            // Everything mode fades at draw time, so the rows match opaque.
            assert_eq!(flat, opaque, "{label}");
        }
    }
    let after: Vec<_> = (0..2)
        .flat_map(|row| (0..8).map(move |col| (row, col)))
        .map(|(row, col)| state.screen().cell(row, col))
        .collect();
    assert_eq!(after, cells);
    // Positive control: the comparison still runs for other inputs.
    let next = settings.clone();
    let next_paints = Paints {
        foreground: [12, 34, 56],
        ..paints
    };
    apply_settings(&mut settings, &mut paints, &mut retained, next, next_paints);
    refresh(&mut retained, &mut cache, &settings, &paints);
    assert!(retained.rebuilt_everything());
}

#[test]
#[cfg(unix)]
fn opacity_mode_reaches_the_production_draw_path() {
    use crate::render::scene::Transparency;
    use yinz_types::input::native_terminal::OpacityMode;

    let mut app = switch_app(CliArgs::default());
    app.draw().unwrap();
    assert_eq!(app.retained.transparency(), Transparency::OPAQUE);

    app.settings.opacity = Some(0.6);
    app.settings.opacity_mode = Some(OpacityMode::Everything);
    let configured = Transparency {
        opacity: 0.6,
        mode: OpacityMode::Everything,
    };
    app.draw().unwrap();
    assert_eq!(app.retained.transparency(), configured);

    // A session switch replaces the scene; the next frame restores the value.
    app.retained = RetainedScene::new();
    app.draw().unwrap();
    assert_eq!(app.retained.transparency(), configured);

    app.settings.opacity_mode = None;
    app.draw().unwrap();
    assert_eq!(
        app.retained.transparency(),
        Transparency {
            opacity: 0.6,
            mode: OpacityMode::Background,
        }
    );
}

#[test]
fn opacity_mode_is_applied_from_startup_configuration() {
    use crate::render::scene::Transparency;
    use yinz_types::input::native_terminal::OpacityMode;

    let mut config = Config::default();
    config.terminal.system_fonts = Some(false);
    config.terminal.opacity = Some(0.6);
    config.terminal.opacity_mode = Some(OpacityMode::Everything);
    let mut app = App::new(
        crate::testing::paths(),
        TerminalArgs {
            rows: Some(2),
            cols: Some(18),
            ..Default::default()
        },
        CliArgs::default(),
        (config, Options::default()),
        Arc::new(|_| true),
        Clipboard::in_memory,
    )
    .unwrap();
    let expected = Transparency {
        opacity: 0.6,
        mode: OpacityMode::Everything,
    };
    assert_eq!(app.effective_transparency(), expected);
    app.draw().unwrap();
    assert_eq!(app.retained.transparency(), expected);
}

#[test]
fn a_display_without_transparency_draws_opaque_and_warns_once() {
    use crate::render::scene::Transparency;
    use yinz_types::input::native_terminal::{OpacityMode, PaddingColor};
    use yinz_types::structured_render::WireColor;

    let app_with = |opacity: Option<f32>| {
        let mut config = Config::default();
        config.terminal.system_fonts = Some(false);
        config.terminal.opacity = opacity;
        config.terminal.opacity_mode = Some(OpacityMode::Everything);
        config.terminal.padding = Some(8.0);
        config.terminal.padding_color = Some(PaddingColor::Extend);
        App::new(
            crate::testing::paths(),
            TerminalArgs {
                rows: Some(2),
                cols: Some(18),
                ..Default::default()
            },
            CliArgs::default(),
            (config, Options::default()),
            Arc::new(|_| true),
            Clipboard::in_memory,
        )
        .unwrap()
    };
    let mut app = app_with(Some(0.5));
    // Available (the default before a window exists): no warning.
    assert!(app.see_through());
    assert!(app.warn_if_opaque().is_none());
    assert!(!app.warned_opaque);

    app.transparency_available = false;
    assert_eq!(app.effective_transparency(), Transparency::OPAQUE);
    assert_eq!(
        app.configured_transparency(),
        Transparency {
            opacity: 0.5,
            mode: OpacityMode::Everything,
        }
    );
    assert!(!app.see_through());
    assert!(app.warn_if_opaque().is_some(), "the first report");
    assert!(app.warned_opaque);
    assert!(
        app.warn_if_opaque().is_none(),
        "reported once while unavailable"
    );
    app.settings.opacity = Some(0.3);
    assert!(
        app.warn_if_opaque().is_none(),
        "a reload does not repeat it"
    );
    app.draw().unwrap();
    assert_eq!(app.retained.transparency(), Transparency::OPAQUE);

    // Padding agrees with the grid. An explicit background equal to the clear
    // colour is painted only in a see-through background window; the opaque
    // fallback leaves it to the clear, as an opaque window does.
    let clear = app.paints.background;
    crate::testing::painter::Painter::apply(&mut app.state, |p| {
        p.styled(0, 0, "a", |cell| cell.bg = WireColor::Rgb(200, 0, 0).pack());
        p.styled(1, 0, "c", |cell| {
            cell.bg = WireColor::Rgb(clear[0], clear[1], clear[2]).pack()
        });
    });
    let metrics = app.cache.metrics();
    let layout = app.padding_layout();
    let window = (
        layout.horizontal() + 18 * metrics.width,
        layout.vertical() + 2 * metrics.height,
    );
    let origin = app.content_origin(window);
    let second_row = metrics.height as i32;
    let margins = |app: &App| app.padding_margins(window, origin);
    assert_eq!(padding_painted(&margins(&app), -1, 0), Some([200, 0, 0]));
    assert_eq!(padding_painted(&margins(&app), -1, second_row), None);
    app.transparency_available = true;
    app.settings.opacity_mode = Some(OpacityMode::Background);
    assert_eq!(
        padding_painted(&margins(&app), -1, second_row),
        Some(clear),
        "a see-through background window paints it"
    );
    app.settings.opacity_mode = Some(OpacityMode::Everything);
    assert_eq!(
        padding_painted(&margins(&app), -1, second_row),
        None,
        "everything mode paints padding like opaque and fades it at draw time"
    );

    // Opacity 1 never needs the fallback, so there is nothing to report.
    for opacity in [None, Some(1.0)] {
        let mut app = app_with(opacity);
        app.transparency_available = false;
        assert!(app.warn_if_opaque().is_none(), "{opacity:?}");
        assert!(!app.warned_opaque);
        assert_eq!(app.effective_transparency(), Transparency::OPAQUE);
    }
}

#[test]
fn gl_config_selection_prefers_transparency_then_more_samples() {
    assert_eq!(
        best_config([(Some(false), 0), (Some(true), 4), (None, 0)].into_iter()),
        Some(1)
    );
    assert_eq!(
        best_config([(Some(false), 0), (None, 4), (Some(false), 0)].into_iter()),
        Some(1),
        "a config that does not say beats one that cannot"
    );
    assert_eq!(
        best_config([(Some(false), 8), (None, 0)].into_iter()),
        Some(1),
        "transparency ranks before samples"
    );
    assert_eq!(
        best_config([(Some(true), 0), (Some(true), 4), (Some(true), 4)].into_iter()),
        Some(2),
        "among equals more samples win and ties keep the last offered"
    );
    assert_eq!(
        best_config([(Some(false), 2), (Some(false), 0)].into_iter()),
        Some(0)
    );
    assert_eq!(best_config(std::iter::empty()), None);
}

#[test]
fn only_macos_requires_a_transparent_config_and_only_an_explicit_no_is_unavailable() {
    assert!(!requires_transparent_configs(Platform::Linux));
    assert!(requires_transparent_configs(Platform::MacOs));
    for compositing in [Some(true), None] {
        assert!(transparency_available(Some(true), compositing));
        assert!(transparency_available(None, compositing));
        assert!(!transparency_available(Some(false), compositing));
    }
    for config in [Some(true), None, Some(false)] {
        assert!(
            !transparency_available(config, Some(false)),
            "no compositing manager rules it out whatever the config says: {config:?}"
        );
    }
    assert_eq!(compositing_manager_selection(0), "_NET_WM_CM_S0");
    assert_eq!(compositing_manager_selection(2), "_NET_WM_CM_S2");
}

/// Compositor-less X11 offers an ARGB visual, so the config reports
/// transparency; the compositing manager check is what makes the window fall
/// back to opaque and say why. It runs only on X11 while opacity is below 1.
#[test]
fn x11_without_a_compositing_manager_draws_opaque_and_warns_until_one_runs() {
    use crate::render::scene::Transparency;
    use yinz_types::input::native_terminal::OpacityMode;

    let app_with = |opacity: Option<f32>| {
        let mut config = Config::default();
        config.terminal.system_fonts = Some(false);
        config.terminal.opacity = opacity;
        config.terminal.opacity_mode = Some(OpacityMode::Everything);
        App::new(
            crate::testing::paths(),
            TerminalArgs {
                rows: Some(2),
                cols: Some(18),
                ..Default::default()
            },
            CliArgs::default(),
            (config, Options::default()),
            Arc::new(|_| true),
            Clipboard::in_memory,
        )
        .unwrap()
    };
    let everything = |opacity| Transparency {
        opacity,
        mode: OpacityMode::Everything,
    };
    let mut app = app_with(Some(0.5));
    app.config_transparency = Some(true);
    app.x11 = true;
    app.refresh_transparency_available(|| Some(false));
    assert!(!app.transparency_available);
    assert_eq!(app.effective_transparency(), Transparency::OPAQUE);
    assert!(!app.see_through());
    let message = app.warn_if_opaque().expect("the first report");
    assert!(
        message.contains("no X11 compositing manager is running"),
        "{message}"
    );
    assert!(message.contains("opacity 0.5"), "{message}");
    app.draw().unwrap();
    assert_eq!(app.retained.transparency(), Transparency::OPAQUE);

    // A reload that still finds none does not repeat the report.
    app.settings.opacity = Some(0.4);
    app.refresh_transparency_available(|| Some(false));
    assert!(app.warn_if_opaque().is_none());

    // A compositor started later applies on the next reload.
    app.refresh_transparency_available(|| Some(true));
    assert!(app.transparency_available);
    assert_eq!(app.effective_transparency(), everything(0.4));
    assert!(app.warn_if_opaque().is_none());
    app.draw().unwrap();
    assert_eq!(app.retained.transparency(), everything(0.4));

    // Losing it again is reported again.
    app.refresh_transparency_available(|| Some(false));
    assert!(app.warn_if_opaque().is_some());

    // A failed check is unknown and keeps the configured transparency.
    app.refresh_transparency_available(|| None);
    assert!(app.transparency_available);
    assert_eq!(app.effective_transparency(), everything(0.4));

    // A config that cannot show transparency still falls back with the
    // generic message even when a compositing manager runs.
    let mut app = app_with(Some(0.5));
    app.config_transparency = Some(false);
    app.x11 = true;
    app.refresh_transparency_available(|| Some(true));
    assert!(!app.transparency_available);
    let message = app.warn_if_opaque().expect("reported");
    assert!(
        message.contains("offers no transparent surface"),
        "{message}"
    );

    // The X server is asked only on X11 and only while opacity is below 1.
    for (x11, opacity) in [(false, Some(0.5)), (true, None), (true, Some(1.0))] {
        let mut app = app_with(opacity);
        app.config_transparency = Some(true);
        app.x11 = x11;
        app.refresh_transparency_available(|| panic!("checked for {x11} {opacity:?}"));
        assert!(app.transparency_available, "{x11} {opacity:?}");
        assert_eq!(app.compositing, None);
        assert!(app.warn_if_opaque().is_none());
    }
}

/// Rebuilds `app.retained` from the App's own state and cursor options, as
/// draw() does, since draw() returns early without surfaces.
#[cfg(unix)]
fn refresh_cursor_scene(app: &mut App) {
    let cursor = app.cursor_options();
    let preedit = app.composition.shown();
    app.retained.set_selection(app.selection.range());
    app.retained.refresh(
        SceneInputs {
            state: &app.state,
            phase: app.blink,
            paints: &app.paints,
            cursor,
            hovered_link: None,
            preedit: preedit.as_ref(),
        },
        &mut app.cache,
    );
}

/// A fresh full rebuild of the App's scene with its current cursor options,
/// so incremental refreshes can be compared against it.
#[cfg(unix)]
fn fresh_unfocused_hollow_scene(app: &mut App) -> crate::render::scene::test_helpers::Scene {
    let cursor = app.cursor_options();
    let mut retained = RetainedScene::new();
    retained.set_selection(app.selection.range());
    retained.refresh(
        SceneInputs {
            state: &app.state,
            phase: app.blink,
            paints: &app.paints,
            cursor,
            hovered_link: None,
            preedit: None,
        },
        &mut app.cache,
    );
    retained.flatten()
}

/// The four stroke rectangles of a hollow cursor at `row`, `col`.
#[cfg(unix)]
fn unfocused_hollow_outline(
    metrics: crate::text::font::CellMetrics,
    row: usize,
    col: usize,
) -> Vec<(i32, i32, u32, u32)> {
    let stroke = metrics.stroke.max(1).min(metrics.width).min(metrics.height);
    let (x, y) = (
        (col as u32 * metrics.width) as i32,
        (row as u32 * metrics.height) as i32,
    );
    let (width, height) = (metrics.width, metrics.height);
    vec![
        (x, y, width, stroke),
        (x, y + (height - stroke) as i32, width, stroke),
        (x, y, stroke, height),
        (x + (width - stroke) as i32, y, stroke, height),
    ]
}

#[cfg(unix)]
fn has_unfocused_hollow_outline(
    scene: &crate::render::scene::test_helpers::Scene,
    metrics: crate::text::font::CellMetrics,
    row: usize,
    col: usize,
) -> bool {
    unfocused_hollow_outline(metrics, row, col)
        .into_iter()
        .all(|outline| {
            scene
                .rects
                .iter()
                .any(|rect| (rect.x, rect.y, rect.width, rect.height) == outline)
        })
}

#[test]
#[cfg(unix)]
fn cursor_unfocused_hollow_options_matrix() {
    use crate::render::scene::test_helpers::build_at;
    use crate::testing::painter::Painter;
    use yinz_types::input::native_terminal::CursorStyle;

    let mut app = switch_app(CliArgs::default());
    let metrics = app.cache.metrics();
    let styles = [
        (None, None),
        (Some(CursorStyle::Block), Some(CursorShape::Block)),
        (Some(CursorStyle::Bar), Some(CursorShape::Beam)),
        (Some(CursorStyle::Underline), Some(CursorShape::Underline)),
    ];
    // What the program asked for: shape and whether it blinks.
    let programs: [(CursorShape, bool); 4] = [
        (CursorShape::Default, false),
        (CursorShape::Beam, true),
        (CursorShape::Underline, false),
        (CursorShape::Block, true),
    ];
    for setting in [None, Some(true), Some(false)] {
        for (style, shape) in styles {
            for blink in [None, Some(true), Some(false)] {
                app.settings.cursor_unfocused_hollow = setting;
                app.settings.cursor_style = style;
                app.settings.cursor_blink = blink;
                app.focused = true;
                let focused = app.cursor_options();
                assert_eq!(
                    focused,
                    CursorOptions {
                        shape,
                        blink,
                        hollow: false
                    },
                    "{setting:?} {style:?} {blink:?}"
                );
                app.focused = false;
                let unfocused = app.cursor_options();
                let hollow = setting.unwrap_or(true);
                assert_eq!(
                    unfocused,
                    CursorOptions {
                        shape,
                        blink,
                        hollow
                    },
                    "{setting:?} {style:?} {blink:?}"
                );

                let scene = |state: &TerminalState,
                             cache: &mut GlyphCache,
                             cursor: CursorOptions,
                             phase: BlinkPhase| {
                    build_at(state, cache, phase, &app.paints, cursor, None, None)
                };
                for (program, blinking) in programs {
                    let state = Painter::state(2, 18, |p| {
                        p.text(1, 0, "abcdef");
                        if blinking {
                            p.blinking_cursor(1, 3, program);
                        } else {
                            p.cursor(1, 3, program);
                        }
                    });
                    let cursorless = Painter::state(2, 18, |p| {
                        p.text(1, 0, "abcdef");
                        p.hidden_cursor(1, 3);
                    });
                    let context = format!("{setting:?} {style:?} {blink:?} {program:?} {blinking}");
                    let bare = scene(&cursorless, &mut app.cache, focused, BlinkPhase::On);
                    for phase in [BlinkPhase::On, BlinkPhase::Off] {
                        let focused_scene = scene(&state, &mut app.cache, focused, phase);
                        let unfocused_scene = scene(&state, &mut app.cache, unfocused, phase);
                        if hollow {
                            assert!(
                                has_unfocused_hollow_outline(&unfocused_scene, metrics, 1, 3),
                                "{context}: {:?}",
                                unfocused_scene.rects
                            );
                            // The cursor splits shaping runs, so compare
                            // glyphs in position order.
                            let by_position =
                                |scene: &crate::render::scene::test_helpers::Scene| {
                                    let mut glyphs = scene.glyphs.clone();
                                    glyphs.sort_by_key(|glyph| (glyph.y, glyph.x));
                                    glyphs
                                };
                            assert_eq!(
                                by_position(&unfocused_scene),
                                by_position(&bare),
                                "{context}: the hollow cursor recoloured the cell"
                            );
                            assert_eq!(
                                unfocused_scene,
                                scene(&state, &mut app.cache, unfocused, BlinkPhase::On),
                                "{context}: a hollow cursor does not blink"
                            );
                        } else {
                            assert_eq!(
                                unfocused_scene, focused_scene,
                                "{context} {phase:?}: setting off keeps the focused cursor"
                            );
                        }
                    }
                    // A hidden cursor draws nothing in any combination.
                    for cursor in [focused, unfocused] {
                        for phase in [BlinkPhase::On, BlinkPhase::Off] {
                            assert_eq!(
                                scene(&cursorless, &mut app.cache, cursor, phase),
                                bare,
                                "{context}: hidden cursor"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[cfg(unix)]
fn focus_change_with_unfocused_hollow_marks_only_the_cursor_row() {
    use crate::testing::painter::Painter;

    for setting in [None, Some(true), Some(false)] {
        for hidden in [false, true] {
            let context = format!("{setting:?} hidden={hidden}");
            let mut app = switch_app(CliArgs::default());
            let (sender, mut peer) = switch_peer();
            app.sender = Some(sender);
            app.settings.cursor_unfocused_hollow = setting;
            app.settings.cursor_style = None;
            app.settings.cursor_blink = None;
            Painter::apply(&mut app.state, |p| {
                p.text(1, 0, "second row");
                if hidden {
                    p.hidden_cursor(1, 3);
                } else {
                    p.blinking_cursor(1, 3, CursorShape::Beam);
                }
            });
            // An active selection that covers the cursor cell.
            app.selection.start(&app.state, 0, 2);
            app.selection.extend(1, 6);
            let selection = app.selection.range();
            let copied = app.selection.text(app.state.screen());
            assert!(selection.is_some() && copied.is_some());
            refresh_cursor_scene(&mut app);
            refresh_cursor_scene(&mut app);
            assert!(app.retained.rebuilt_rows().is_empty(), "{context}: clean");
            let focused_scene = app.retained.flatten();
            let generation = app.cache.generation();
            let metrics = app.cache.metrics();
            let hollow = setting.unwrap_or(true) && !hidden;

            app.event(WindowEvent::Focused(false), || panic!()).unwrap();
            assert!(!app.focused);
            assert!(
                matches!(
                    peer.recv_client_msg().msg(),
                    Some((
                        ClientToServerMsg::HostTerminalFocusChanged { focused: false },
                        _
                    ))
                ),
                "{context}"
            );
            refresh_cursor_scene(&mut app);
            assert!(!app.retained.rebuilt_everything(), "{context}");
            let expected_rows: &[usize] = if hollow { &[1] } else { &[] };
            assert_eq!(app.retained.rebuilt_rows(), expected_rows, "{context}");
            let unfocused_scene = app.retained.flatten();
            assert_eq!(
                unfocused_scene,
                fresh_unfocused_hollow_scene(&mut app),
                "{context}: the row-limited rebuild matches a full rebuild"
            );
            assert_eq!(
                has_unfocused_hollow_outline(&unfocused_scene, metrics, 1, 3),
                hollow,
                "{context}"
            );
            if !hollow {
                assert_eq!(unfocused_scene, focused_scene, "{context}");
            }
            assert_eq!(app.selection.range(), selection, "{context}");
            assert_eq!(app.selection.text(app.state.screen()), copied, "{context}");
            assert_eq!(app.cache.generation(), generation, "{context}");
            assert_eq!(app.cache.metrics(), metrics, "{context}");

            // A repeated focus value does no work and sends nothing: the next
            // message is the following real focus change.
            app.event(WindowEvent::Focused(false), || panic!()).unwrap();
            refresh_cursor_scene(&mut app);
            assert!(app.retained.rebuilt_rows().is_empty(), "{context}");
            assert!(!app.retained.rebuilt_everything(), "{context}");

            app.event(WindowEvent::Focused(true), || panic!()).unwrap();
            assert!(
                matches!(
                    peer.recv_client_msg().msg(),
                    Some((
                        ClientToServerMsg::HostTerminalFocusChanged { focused: true },
                        _
                    ))
                ),
                "{context}"
            );
            refresh_cursor_scene(&mut app);
            assert!(!app.retained.rebuilt_everything(), "{context}");
            assert_eq!(app.retained.rebuilt_rows(), expected_rows, "{context}");
            assert_eq!(
                app.retained.flatten(),
                focused_scene,
                "{context}: focus regain restores the program's shape and blink"
            );
            assert_eq!(app.selection.range(), selection, "{context}");
            assert_eq!(app.cache.generation(), generation, "{context}");
        }
    }
}

#[test]
#[cfg(unix)]
fn unfocused_hollow_reload_marks_only_the_cursor_row() {
    use crate::testing::painter::Painter;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    std::fs::create_dir(directory.path().join("config.d")).unwrap();
    let write = |setting: Option<bool>| {
        let line = setting
            .map(|value| format!("cursor_unfocused_hollow {value}; "))
            .unwrap_or_default();
        std::fs::write(
            &path,
            format!("terminal {{ system_fonts false; cursor_style \"underline\"; {line}}}"),
        )
        .unwrap();
    };
    write(None);
    let opts = CliArgs {
        config: Some(path.clone()),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    };
    let mut app = switch_app(opts);
    app.reload().unwrap();
    Painter::apply(&mut app.state, |p| {
        p.text(1, 0, "second row");
        p.cursor(1, 4, CursorShape::Block);
    });
    app.selection.start(&app.state, 0, 2);
    app.selection.extend(1, 6);
    let selection = app.selection.range();
    let copied = app.selection.text(app.state.screen());
    refresh_cursor_scene(&mut app);
    refresh_cursor_scene(&mut app);
    let generation = app.cache.generation();
    let metrics = app.cache.metrics();
    let cells = |app: &App| {
        (0..2)
            .flat_map(|row| (0..18).map(move |col| (row, col)))
            .map(|(row, col)| app.state.screen().cell(row, col).character())
            .collect::<String>()
    };
    let content = cells(&app);

    for focused in [false, true] {
        app.set_focused(focused).unwrap();
        refresh_cursor_scene(&mut app);
        for setting in [Some(false), Some(true), None, Some(false), None] {
            let previous = app.settings.cursor_unfocused_hollow_enabled();
            write(setting);
            app.reload().unwrap();
            let context = format!("focused={focused} {setting:?}");
            assert_eq!(app.settings.cursor_unfocused_hollow, setting, "{context}");
            refresh_cursor_scene(&mut app);
            assert!(!app.retained.rebuilt_everything(), "{context}");
            let toggled = previous != setting.unwrap_or(true);
            let expected_rows: &[usize] = if !focused && toggled { &[1] } else { &[] };
            assert_eq!(app.retained.rebuilt_rows(), expected_rows, "{context}");
            let scene = app.retained.flatten();
            assert_eq!(scene, fresh_unfocused_hollow_scene(&mut app), "{context}");
            assert_eq!(
                has_unfocused_hollow_outline(&scene, metrics, 1, 4),
                !focused && setting.unwrap_or(true),
                "{context}"
            );
            assert_eq!(app.cache.generation(), generation, "{context}");
            assert_eq!(app.cache.metrics(), metrics, "{context}");
            assert_eq!(cells(&app), content, "{context}");
            assert_eq!(app.selection.range(), selection, "{context}");
            assert_eq!(app.selection.text(app.state.screen()), copied, "{context}");
        }
    }
}

#[test]
fn unfocused_hollow_settings_toggle_does_not_rebuild_every_row() {
    let mut settings = embedded_settings();
    let mut paints = Paints::default();
    let mut retained = RetainedScene::new();
    let state = TerminalState::new(4, 20);
    let mut cache = GlyphCache::new(
        effective_font_options(&settings, 1.0, 1.0)
            .stack(1.0)
            .unwrap(),
    );
    let refresh = |retained: &mut RetainedScene, paints: &Paints, cache: &mut GlyphCache| {
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            cache,
        );
    };
    refresh(&mut retained, &paints, &mut cache);
    assert!(retained.rebuilt_everything());
    for setting in [Some(false), Some(true), None] {
        let mut next = settings.clone();
        next.cursor_unfocused_hollow = setting;
        let next_paints = paints;
        apply_settings(&mut settings, &mut paints, &mut retained, next, next_paints);
        assert_eq!(settings.cursor_unfocused_hollow, setting);
        refresh(&mut retained, &paints, &mut cache);
        assert!(!retained.rebuilt_everything(), "{setting:?}");
        assert!(retained.rebuilt_rows().is_empty(), "{setting:?}");
    }
    // Any other change in the same reload still rebuilds every row.
    let mut next = settings.clone();
    next.cursor_unfocused_hollow = Some(false);
    next.cursor_blink = Some(false);
    let next_paints = paints;
    apply_settings(&mut settings, &mut paints, &mut retained, next, next_paints);
    refresh(&mut retained, &paints, &mut cache);
    assert!(retained.rebuilt_everything());
}

/// An App without a window whose terminal settings come from `terminal`.
fn blur_app(terminal: &str) -> App {
    let mut config = Config::from_kdl(
        &format!("terminal {{ system_fonts false; {terminal} }}"),
        None,
    )
    .unwrap();
    config.terminal.system_fonts = Some(false);
    App::new(
        crate::testing::paths(),
        TerminalArgs {
            rows: Some(2),
            cols: Some(18),
            ..Default::default()
        },
        CliArgs::default(),
        (config, Options::default()),
        Arc::new(|_| true),
        Clipboard::in_memory,
    )
    .unwrap()
}

/// Syncs `app`'s blur as a window would, recording what reaches the window.
fn sync_blur_recorded(app: &mut App) -> (Vec<bool>, Option<(log::Level, String)>) {
    let mut applied = Vec::new();
    let message = app.blur.sync(
        &app.settings,
        app.transparency_available,
        Some(|enabled| applied.push(enabled)),
    );
    (applied, message)
}

#[test]
fn wayland_blur_support_detects_kde_blur_and_reports_background_effect() {
    use blur::{wayland_blur_support, BlurSupport, BlurUnsupported};
    let unsupported = |background_effect_offered| {
        BlurSupport::Unsupported(BlurUnsupported::Wayland {
            background_effect_offered,
        })
    };
    for (interfaces, expected) in [
        (vec![], unsupported(false)),
        (vec!["wl_compositor", "xdg_wm_base"], unsupported(false)),
        (
            vec!["wl_compositor", "ext_background_effect_manager_v1"],
            unsupported(true),
        ),
        (
            vec!["wl_compositor", "org_kde_kwin_blur_manager"],
            BlurSupport::Available("org_kde_kwin_blur_manager"),
        ),
        (
            vec![
                "ext_background_effect_manager_v1",
                "org_kde_kwin_blur_manager",
            ],
            BlurSupport::Available("org_kde_kwin_blur_manager"),
        ),
    ] {
        assert_eq!(
            wayland_blur_support(interfaces.iter().copied()),
            expected,
            "{interfaces:?}"
        );
    }
}

#[test]
fn blur_support_maps_backends_and_probe_results() {
    use blur::{blur_support, BlurSupport, BlurUnsupported};
    let names = |names: &[&str]| Some(Ok(names.iter().map(|name| name.to_string()).collect()));
    assert_eq!(
        blur_support(WindowBackend::X11, None),
        BlurSupport::Unsupported(BlurUnsupported::X11)
    );
    // X11 does not depend on a probe result.
    assert_eq!(
        blur_support(WindowBackend::X11, names(&["org_kde_kwin_blur_manager"])),
        BlurSupport::Unsupported(BlurUnsupported::X11)
    );
    assert_eq!(
        blur_support(WindowBackend::Mac, None),
        BlurSupport::Available("macOS window background blur")
    );
    assert_eq!(
        blur_support(
            WindowBackend::Wayland,
            names(&["wl_compositor", "org_kde_kwin_blur_manager"])
        ),
        BlurSupport::Available("org_kde_kwin_blur_manager")
    );
    assert_eq!(
        blur_support(
            WindowBackend::Wayland,
            names(&["wl_compositor", "ext_background_effect_manager_v1"])
        ),
        BlurSupport::Unsupported(BlurUnsupported::Wayland {
            background_effect_offered: true
        })
    );
    assert_eq!(
        blur_support(WindowBackend::Wayland, Some(Err(anyhow!("probe failed")))),
        BlurSupport::Unknown
    );
    assert_eq!(
        blur_support(WindowBackend::Wayland, None),
        BlurSupport::Unknown
    );
}

#[test]
fn blur_outcome_matrix() {
    use blur::{blur_outcome, BlurOutcome, BlurSupport, BlurUnsupported};
    use yinz_types::input::native_terminal::OpacityMode;
    let kde = BlurSupport::Available("org_kde_kwin_blur_manager");
    let x11 = BlurUnsupported::X11;
    let wayland = BlurUnsupported::Wayland {
        background_effect_offered: false,
    };
    let supports = [
        kde.clone(),
        BlurSupport::Available("macOS window background blur"),
        BlurSupport::Unknown,
        BlurSupport::Unsupported(x11),
        BlurSupport::Unsupported(wayland),
    ];
    for support in &supports {
        for (opacity, available) in [(1.0, true), (0.5, true), (0.5, false), (1.0, false)] {
            assert_eq!(
                blur_outcome(false, support, opacity, available),
                BlurOutcome::Off,
                "{support:?} {opacity} {available}"
            );
        }
    }
    for reason in [x11, wayland] {
        for (opacity, available) in [(1.0, true), (0.5, true), (0.5, false)] {
            assert_eq!(
                blur_outcome(true, &BlurSupport::Unsupported(reason), opacity, available),
                BlurOutcome::Unsupported(reason)
            );
        }
    }
    for (support, protocol) in [
        (kde.clone(), Some("org_kde_kwin_blur_manager")),
        (BlurSupport::Unknown, None),
    ] {
        assert_eq!(
            blur_outcome(true, &support, 1.0, true),
            BlurOutcome::NoVisibleEffect { protocol }
        );
        assert_eq!(
            blur_outcome(true, &support, 1.0, false),
            BlurOutcome::NoVisibleEffect { protocol }
        );
        assert_eq!(
            blur_outcome(true, &support, 0.5, false),
            BlurOutcome::HiddenByOpaqueFallback
        );
        assert_eq!(
            blur_outcome(true, &support, 0.5, true),
            BlurOutcome::Requested { protocol }
        );
    }
    // Through the App: unset opacity is opaque in both modes, and blur never
    // makes the window see-through.
    for mode in ["background", "everything"] {
        for (opacity, see_through) in [("", false), ("opacity 1;", false), ("opacity 0.5;", true)] {
            let mut app = blur_app(&format!("blur true; opacity_mode \"{mode}\"; {opacity}"));
            app.blur.support = kde.clone();
            assert_eq!(app.see_through(), see_through, "{mode} {opacity}");
            if !see_through {
                assert_eq!(app.effective_transparency().opacity, 1.0);
            }
            assert_eq!(
                app.settings.opacity_mode_or_default(),
                if mode == "background" {
                    OpacityMode::Background
                } else {
                    OpacityMode::Everything
                }
            );
            let (_, message) = sync_blur_recorded(&mut app);
            let (level, text) = message.unwrap();
            assert_eq!(level, log::Level::Info);
            assert!(text.contains("org_kde_kwin_blur_manager"), "{text}");
            assert_eq!(text.contains("no visible effect"), !see_through, "{text}");
        }
    }
    // Every outcome but Off has a message; warnings name the cause and the fix.
    assert_eq!(BlurOutcome::Off.message(), None);
    for (outcome, level, words) in [
        (
            BlurOutcome::Unsupported(x11),
            log::Level::Warn,
            vec![
                "X11",
                "Xwayland",
                "org_kde_kwin_blur_manager",
                "`blur false`",
            ],
        ),
        (
            BlurOutcome::Unsupported(wayland),
            log::Level::Warn,
            vec!["Wayland", "org_kde_kwin_blur_manager", "`blur false`"],
        ),
        (
            BlurOutcome::Unsupported(BlurUnsupported::Wayland {
                background_effect_offered: true,
            }),
            log::Level::Warn,
            vec![
                "org_kde_kwin_blur_manager",
                "ext_background_effect_manager_v1",
                "`blur false`",
            ],
        ),
        (
            BlurOutcome::HiddenByOpaqueFallback,
            log::Level::Warn,
            vec!["opaque", "opacity warning", "`blur false`"],
        ),
        (
            BlurOutcome::NoVisibleEffect {
                protocol: Some("org_kde_kwin_blur_manager"),
            },
            log::Level::Info,
            vec!["org_kde_kwin_blur_manager", "opacity is 1"],
        ),
        (
            BlurOutcome::NoVisibleEffect { protocol: None },
            log::Level::Info,
            vec!["unknown", "opacity is 1"],
        ),
        (
            BlurOutcome::Requested {
                protocol: Some("macOS window background blur"),
            },
            log::Level::Info,
            vec!["macOS window background blur"],
        ),
        (
            BlurOutcome::Requested { protocol: None },
            log::Level::Info,
            vec!["unknown"],
        ),
    ] {
        let (actual, text) = outcome.message().unwrap();
        assert_eq!(actual, level, "{outcome:?}");
        assert!(text.starts_with("terminal blur"), "{text}");
        for word in words {
            assert!(text.contains(word), "{outcome:?} lacks {word}: {text}");
        }
    }
    assert!(!BlurOutcome::Unsupported(wayland)
        .message()
        .unwrap()
        .1
        .contains("ext_background_effect"));
}

#[test]
fn blur_sync_applies_only_changes_and_disables_through_reload_toggles() {
    use blur::{BlurSupport, BlurUnsupported};
    let mut app = blur_app("blur true; opacity 0.5;");
    app.blur.support = BlurSupport::Available("org_kde_kwin_blur_manager");
    let (applied, message) = sync_blur_recorded(&mut app);
    assert_eq!(applied, [true]);
    assert_eq!(message.unwrap().0, log::Level::Info);
    // An unchanged reload neither calls the window nor logs.
    assert_eq!(sync_blur_recorded(&mut app), (vec![], None));
    app.settings.blur = Some(false);
    assert_eq!(sync_blur_recorded(&mut app), (vec![false], None));
    assert_eq!(app.blur.applied, Some(false));
    // Omission equals false.
    app.settings.blur = None;
    assert_eq!(sync_blur_recorded(&mut app), (vec![], None));
    app.settings.blur = Some(true);
    let (applied, message) = sync_blur_recorded(&mut app);
    assert_eq!(applied, [true]);
    assert!(message.is_some(), "re-enabling reports again");

    // An unsupported backend is never asked.
    for reason in [
        BlurUnsupported::X11,
        BlurUnsupported::Wayland {
            background_effect_offered: false,
        },
    ] {
        let mut app = blur_app("blur true; opacity 0.5;");
        app.blur.support = BlurSupport::Unsupported(reason);
        for blur in [Some(true), Some(false), Some(true)] {
            app.settings.blur = blur;
            assert!(sync_blur_recorded(&mut app).0.is_empty(), "{reason:?}");
        }
        assert_eq!(app.blur.applied, None);
    }
}

#[test]
fn blur_unsupported_warns_once_and_rearms_after_disable_or_change() {
    use blur::{BlurOutcome, BlurSupport, BlurUnsupported};
    let mut app = blur_app("blur true; opacity 0.5;");
    let reason = BlurUnsupported::Wayland {
        background_effect_offered: true,
    };
    app.blur.support = BlurSupport::Unsupported(reason);
    let (level, text) = sync_blur_recorded(&mut app).1.expect("first warning");
    assert_eq!(level, log::Level::Warn);
    assert!(text.contains("ext_background_effect_manager_v1"), "{text}");
    for opacity in [Some(0.5), Some(1.0), None, Some(0.3)] {
        app.settings.opacity = opacity;
        assert_eq!(sync_blur_recorded(&mut app).1, None, "{opacity:?}");
    }
    // Disabling is silent and re-arms the warning.
    app.settings.blur = Some(false);
    assert_eq!(sync_blur_recorded(&mut app).1, None);
    assert_eq!(app.blur.reported, Some(BlurOutcome::Off));
    app.settings.blur = Some(true);
    assert_eq!(
        sync_blur_recorded(&mut app).1.map(|(level, _)| level),
        Some(log::Level::Warn)
    );

    // On a capable backend an opacity change moves the outcome once each way.
    let mut app = blur_app("blur true;");
    app.blur.support = BlurSupport::Available("org_kde_kwin_blur_manager");
    let (_, text) = sync_blur_recorded(&mut app).1.unwrap();
    assert!(text.contains("no visible effect"), "{text}");
    app.settings.opacity = Some(0.5);
    let (level, text) = sync_blur_recorded(&mut app).1.unwrap();
    assert_eq!(level, log::Level::Info);
    assert!(!text.contains("no visible effect"), "{text}");
    assert_eq!(sync_blur_recorded(&mut app).1, None);
    app.settings.opacity = Some(1.0);
    let (_, text) = sync_blur_recorded(&mut app).1.unwrap();
    assert!(text.contains("no visible effect"), "{text}");
}

#[test]
fn blur_opaque_fallback_is_hidden_on_capable_backends_and_unsupported_wins_on_x11() {
    use blur::{BlurOutcome, BlurSupport, BlurUnsupported};
    let hidden = BlurOutcome::HiddenByOpaqueFallback.message().unwrap();
    for support in [
        BlurSupport::Available("org_kde_kwin_blur_manager"),
        BlurSupport::Unknown,
    ] {
        let mut app = blur_app("blur true; opacity 0.5;");
        app.blur.support = support.clone();
        app.x11 = false;
        app.config_transparency = Some(false);
        app.refresh_transparency_available(|| panic!("no X11 check off X11"));
        assert!(!app.transparency_available);
        assert!(app.warn_if_opaque().is_some());
        let (applied, message) = sync_blur_recorded(&mut app);
        assert_eq!(applied, [true], "{support:?}");
        assert_eq!(message.as_ref(), Some(&hidden), "{support:?}");
        assert!(!hidden.1.contains("is requested"), "{}", hidden.1);
        assert_eq!(sync_blur_recorded(&mut app), (vec![], None));

        app.config_transparency = Some(true);
        app.refresh_transparency_available(|| panic!("no X11 check off X11"));
        assert!(app.transparency_available);
        let (applied, message) = sync_blur_recorded(&mut app);
        assert!(applied.is_empty());
        let (level, text) = message.unwrap();
        assert_eq!(level, log::Level::Info);
        assert!(text.contains("is requested"), "{text}");
        assert!(matches!(
            app.blur.reported,
            Some(BlurOutcome::Requested { .. })
        ));
    }

    // X11 without a compositing manager: the X11 warning wins.
    let mut app = blur_app("blur true; opacity 0.5;");
    app.blur.support = BlurSupport::Unsupported(BlurUnsupported::X11);
    app.x11 = true;
    app.config_transparency = Some(true);
    app.refresh_transparency_available(|| Some(false));
    assert!(!app.transparency_available);
    let (applied, message) = sync_blur_recorded(&mut app);
    assert!(applied.is_empty());
    assert_eq!(
        message,
        BlurOutcome::Unsupported(BlurUnsupported::X11).message()
    );
}

#[test]
fn blur_sync_without_window_defers_application_to_open() {
    use blur::BlurSupport;
    let mut app = blur_app("blur true; opacity 0.5;");
    app.blur.support = BlurSupport::Available("org_kde_kwin_blur_manager");
    assert_eq!(
        app.blur
            .sync(&app.settings, app.transparency_available, None::<fn(bool)>),
        None
    );
    assert_eq!((app.blur.applied, app.blur.reported.clone()), (None, None));
    assert_eq!(app.sync_blur(), None, "no window exists");
    assert_eq!((app.blur.applied, app.blur.reported.clone()), (None, None));
    let (applied, message) = sync_blur_recorded(&mut app);
    assert_eq!(applied, [true]);
    assert!(message.is_some());
    assert_eq!(sync_blur_recorded(&mut app), (vec![], None));
}

#[cfg(unix)]
#[test]
fn blur_reload_without_window_records_nothing_and_invalid_edit_keeps_working_blur() {
    use blur::{BlurOutcome, BlurState, BlurSupport};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    std::fs::create_dir(directory.path().join("config.d")).unwrap();
    std::fs::write(
        &path,
        "terminal { system_fonts false; opacity 0.5; blur true; }",
    )
    .unwrap();
    let opts = CliArgs {
        config: Some(path.clone()),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    };
    let mut app = switch_app(opts);
    app.reload().unwrap();
    assert!(app.settings.blur_enabled());
    assert_eq!((app.blur.applied, app.blur.reported.clone()), (None, None));
    assert_eq!(app.sync_blur(), None);

    // As a window would have left it.
    app.blur = BlurState {
        support: BlurSupport::Available("org_kde_kwin_blur_manager"),
        applied: Some(true),
        reported: Some(BlurOutcome::Requested {
            protocol: Some("org_kde_kwin_blur_manager"),
        }),
    };
    let snapshot = app.blur.clone();
    std::fs::write(
        &path,
        "terminal { system_fonts false; opacity 0.5; blur 1; }",
    )
    .unwrap();
    app.reload().unwrap();
    assert_eq!(app.settings.blur, Some(true));
    assert_eq!(app.settings.opacity, Some(0.5));
    assert_eq!(app.blur, snapshot);

    std::fs::write(
        &path,
        "terminal { system_fonts false; opacity 0.5; blur false; }",
    )
    .unwrap();
    app.reload().unwrap();
    assert_eq!(app.settings.blur, Some(false));
    assert_eq!(app.blur, snapshot);
}

#[cfg(unix)]
mod native_scroll_animation {
    use super::*;
    use yinz_types::render_negotiation::Offer;
    use yinz_types::structured_render::{
        FrameBuilder, GeometryRecord, PaneRect, ScrollRecord, WireCell,
    };

    const COLS: u16 = 12;
    const ROWS: u16 = 6;

    /// A headless window negotiated with a production agreement, before its first frame.
    fn app(
        smooth: Option<bool>,
    ) -> (
        App,
        yinz_ipc::ipc::IpcReceiverWithContext<ClientToServerMsg>,
    ) {
        let args = TerminalArgs {
            session_name: Some("scrolling".into()),
            rows: Some(ROWS),
            cols: Some(COLS),
            ..Default::default()
        };
        let mut config = Config::default();
        config.terminal.system_fonts = Some(false);
        config.terminal.smooth_scrolling = smooth;
        let mut app = App::new(
            crate::testing::paths(),
            args,
            CliArgs::default(),
            (config, Options::default()),
            Arc::new(|_| true),
            Clipboard::in_memory,
        )
        .unwrap();
        let (sender, peer) = switch_peer();
        app.sender = Some(sender);
        app.handshake =
            session::Handshake::Selected(Offer::reader(None).select(None).unwrap(), None);
        (app, peer)
    }

    fn frame(seq: u64, full: bool, scroll: Option<i32>) -> ServerToClientMsg {
        let mut frame = FrameBuilder::new(COLS, ROWS, seq);
        frame.set_full_repaint(full);
        if full {
            for row in 0..ROWS {
                let cells: Vec<WireCell> = format!("row {row}")
                    .chars()
                    .map(|ch| WireCell {
                        ch: ch as u32,
                        ..WireCell::BLANK
                    })
                    .collect();
                frame.push_row(row, 0, &cells);
            }
        }
        frame.push_geometry(&GeometryRecord {
            panes: vec![PaneRect {
                cols: COLS,
                rows: ROWS,
                ..Default::default()
            }],
        });
        if let Some(lines) = scroll {
            let mut record = ScrollRecord::default();
            record.add(0, lines);
            frame.push_scroll(&record);
        }
        ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        }
    }

    fn deliver(app: &mut App, message: ServerToClientMsg) {
        app.handle_message(message, || panic!("unexpected exit"))
            .unwrap();
    }

    #[test]
    fn native_scroll_animation_starts_holds_rows_and_retires() {
        let (mut app, _peer) = app(None);
        deliver(&mut app, frame(1, true, None));
        assert!(!app.scroll_animations.is_active());
        let start = Instant::now();
        deliver(&mut app, frame(2, false, Some(2)));
        assert!(app.scroll_animations.is_active());
        let held = app.scroll_animations.held_out(&app.state);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].content.rows, ROWS as usize);
        // The headless draw path still hands the held rows to the retained scene.
        app.draw().unwrap();
        // A running animation keeps the window redrawing until it has finished.
        app.advance_scroll_animations(start);
        assert!(app.scroll_animations.is_active());
        let duration =
            Duration::from_millis(u64::from(app.settings.scroll_animation_duration_ms()));
        app.advance_scroll_animations(Instant::now() + duration * 2);
        assert!(!app.scroll_animations.is_active());
        assert!(app.scroll_animations.held_out(&app.state).is_empty());
    }

    #[test]
    fn native_scroll_animation_is_off_without_smooth_scrolling() {
        let (mut app, _peer) = app(Some(false));
        deliver(&mut app, frame(1, true, None));
        deliver(&mut app, frame(2, false, Some(2)));
        assert!(!app.scroll_animations.is_active());
    }

    #[test]
    fn native_scroll_animation_is_cancelled_by_a_full_repaint_and_a_settings_change() {
        let (mut app, _peer) = app(None);
        deliver(&mut app, frame(1, true, None));
        deliver(&mut app, frame(2, false, Some(-1)));
        assert!(app.scroll_animations.is_active());
        deliver(&mut app, frame(3, true, None));
        assert!(!app.scroll_animations.is_active());
        assert!(app.scroll_animations.held_out(&app.state).is_empty());
        deliver(&mut app, frame(4, false, Some(1)));
        assert!(app.scroll_animations.is_active());
        app.cancel_scroll_animations();
        assert!(!app.scroll_animations.is_active());
    }
}

/// An App that shows startup errors, named after a fresh session with no socket or checkpoint.
#[cfg(unix)]
fn startup_error_app(show_errors: bool) -> (tempfile::TempDir, App) {
    let info = crate::testing::paths().session_info_dir().to_path_buf();
    std::fs::create_dir_all(&info).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("native-startup-error-")
        .tempdir_in(&info)
        .unwrap();
    let mut app = switch_app(CliArgs::default());
    app.connection_geometry.received_frame = false;
    app.args.session_name = Some(
        directory
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .into(),
    );
    app.show_errors = show_errors;
    (directory, app)
}

#[cfg(unix)]
fn startup_error_overlay(app: &mut App, error: &str) -> RowScene {
    let text = startup_error_text(&anyhow!("{error}"), app.paths.log_file());
    assert!(text.starts_with("Yinz could not start. Press Esc or close this window to exit.\n"));
    notice_scene(
        Notice::Startup(&text),
        &mut app.cache,
        (768, 384),
        (0, 0),
        crate::render::scene::Margins::default(),
    )
}

#[test]
fn startup_error_window_policy_needs_an_interactive_graphical_run_without_a_terminal() {
    let args = TerminalArgs::default();
    assert!(shows_startup_errors(&args, false));
    assert!(!shows_startup_errors(&args, true));
    let headless = TerminalArgs {
        headless: true,
        ..Default::default()
    };
    assert!(!shows_startup_errors(&headless, false));
    let bounded = TerminalArgs {
        duration_secs: Some(30),
        ..Default::default()
    };
    assert!(!shows_startup_errors(&bounded, false));
}

#[cfg(unix)]
#[test]
fn startup_error_session_failure_enters_error_state() {
    let (_directory, mut app) = startup_error_app(true);
    let name = app.args.session_name.clone().unwrap();
    app.start_session(None, Host::Embedding).unwrap();
    let error = format!(
        "{:#}",
        app.error.as_ref().expect("the session failure is kept")
    );
    assert_eq!(
        error,
        session::missing_session_message(&name, &[], &app.args)
    );
    assert!(
        error.contains(&format!("yinz terminal --create {name}")),
        "{error}"
    );
    assert!(app.sender.is_none() && app.messages.is_none());
    let expected = startup_error_overlay(&mut app, &error);
    assert_eq!(app.switch_overlay((768, 384), (0, 0)), Some(expected));
}

#[cfg(unix)]
#[test]
fn startup_error_session_failure_without_window_returns_error() {
    let (_directory, mut app) = startup_error_app(false);
    let name = app.args.session_name.clone().unwrap();
    let error = app.start_session(None, Host::Embedding).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        session::missing_session_message(&name, &[], &app.args)
    );
    assert!(app.startup_error.is_none() && app.error.is_none());
}

#[cfg(unix)]
#[test]
fn startup_error_skips_connecting_after_an_earlier_failure() {
    let (_directory, mut app) = startup_error_app(true);
    let name = app.args.session_name.clone().unwrap();
    // A recording preflight failure leaves valid settings, so a connect would create the session.
    app.args.create = true;
    app.enter_startup_error(anyhow!(
        "cannot record native frames to /missing/capture.frames"
    ));
    app.start_session(None, Host::Embedding).unwrap();
    assert!(app.sender.is_none() && app.messages.is_none());
    assert!(!app.paths.socket_dir().join(&name).try_exists().unwrap());
    assert_eq!(
        format!("{:#}", app.error.unwrap()),
        "cannot record native frames to /missing/capture.frames"
    );
}

#[cfg(unix)]
#[test]
fn startup_error_failure_before_first_frame_keeps_the_first_error_and_detaches() {
    let (_directory, mut app) = startup_error_app(true);
    let (source, mut peer) = switch_peer();
    app.sender = Some(source);
    app.fail_with(anyhow!("first failure"), || {
        panic!("the error window stays open")
    });
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    assert!(app.sender.is_none() && app.messages.is_none());
    app.fail_with(anyhow!("second failure"), || {
        panic!("the error window stays open")
    });
    assert_eq!(app.error.as_ref().unwrap().to_string(), "first failure");
    let expected = startup_error_overlay(&mut app, "first failure");
    assert_eq!(app.switch_overlay((768, 384), (0, 0)), Some(expected));
}

#[cfg(unix)]
#[test]
fn startup_error_exit_before_first_frame_is_reported_only_with_the_window() {
    for show_errors in [true, false] {
        let (_directory, mut app) = startup_error_app(show_errors);
        let (source, _peer) = switch_peer();
        app.sender = Some(source);
        let mut exited = false;
        let result = app.handle_message(
            ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            },
            || exited = true,
        );
        if show_errors {
            let error = result.unwrap_err();
            assert_eq!(
                error.to_string(),
                "Attachment ended before the first repaint"
            );
            assert!(!exited);
            app.fail_with(error, || panic!("the error window stays open"));
            assert!(app.startup_error.is_some());
        } else {
            result.unwrap();
            assert!(exited);
        }
    }
}

fn start_indexed_graphical_app(
    desktop: bool,
    response: Option<ServerToClientMsg>,
) -> (tempfile::TempDir, App, mpsc::Receiver<u64>) {
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::os::unix::net::UnixListener;
    use yinz_ipc::ipc::{IpcReceiverWithContext, IpcRecv};

    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    std::fs::create_dir_all(paths.socket_dir()).unwrap();
    let listener = UnixListener::bind(paths.socket_dir().join("selected")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (wake, ready) = mpsc::channel();
    let mut config = Config::default();
    config.terminal.system_fonts = Some(false);
    let args = TerminalArgs {
        index: Some(0),
        duration_secs: (!desktop).then_some(15),
        ..Default::default()
    };
    let show_errors = shows_startup_errors(&args, false);
    let mut app = App::new(
        Arc::new(paths),
        args,
        CliArgs::default(),
        (config, Options::default()),
        Arc::new(move |id| wake.send(id).is_ok()),
        Clipboard::in_memory,
    )
    .unwrap();
    app.show_errors = show_errors;
    assert!(matches!(app.recorder, Recorder::Disabled));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let accept = || {
                let deadline = Instant::now() + Duration::from_secs(5);
                let stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "client did not connect");
                            std::thread::park_timeout(Duration::from_millis(5));
                        },
                        Err(error) => panic!("accept indexed client: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                let peer =
                    IpcReceiverWithContext::<ClientToServerMsg>::new(Stream::from(stream).into());
                peer.set_recv_timeout(Some(Duration::from_secs(5))).unwrap();
                peer
            };
            let mut probe = accept();
            assert!(matches!(
                probe.recv_client_msg(),
                IpcRecv::Msg(ClientToServerMsg::ConnStatus, _)
            ));
            probe
                .get_sender::<ServerToClientMsg>()
                .unwrap()
                .send_server_msg(advertisement(None))
                .unwrap();
            drop(probe);
            let mut peer = accept();
            assert!(matches!(
                peer.recv_client_msg(),
                IpcRecv::Msg(ClientToServerMsg::AttachClient { .. }, _)
            ));
            if let Some(response) = response {
                peer.get_sender::<ServerToClientMsg>()
                    .unwrap()
                    .send_server_msg(response)
                    .unwrap();
            }
        });
        app.start_session(None, Host::Embedding).unwrap();
    });
    (root, app, ready)
}

#[test]
fn indexed_graphical_startup_installs_context_for_normal_exit() {
    for desktop in [false, true] {
        let (_root, mut app, ready) = start_indexed_graphical_app(
            desktop,
            Some(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            }),
        );
        assert_eq!(
            ready.recv_timeout(Duration::from_secs(5)),
            Ok(app.connection_id)
        );
        let exited = std::cell::Cell::new(false);
        app.dispatch_user_event(app.connection_id, || exited.set(true));
        assert_eq!(exited.get(), !desktop);
        assert_eq!(app.startup_error.is_some(), desktop);
        let error = format!("{:#}", app.error.as_ref().unwrap());
        for expected in ["selected", "yinz list-sessions", "before the first repaint"] {
            assert!(error.contains(expected), "{error}");
        }
    }
}

#[test]
fn indexed_graphical_startup_shows_the_compatibility_remedy_in_a_compact_window() {
    let (_root, mut app, ready) = start_indexed_graphical_app(true, Some(advertisement(None)));
    assert_eq!(
        ready.recv_timeout(Duration::from_secs(5)),
        Ok(app.connection_id)
    );
    app.dispatch_user_event(app.connection_id, || {
        panic!("desktop error closed the window")
    });
    let text = app.startup_error.as_deref().unwrap();
    assert!(text.contains("yinz list-sessions"), "{text}");

    let metrics = app.cache.metrics();
    let inset = 2 * metrics.stroke.max(2);
    let margins = app.padding_layout().margins;
    let target = (
        40 * metrics.width + inset + margins.right,
        6 * metrics.height + inset + margins.bottom,
    );
    let expected = notice_scene(
        Notice::Startup(
            "Yinz could not start. Press Esc or close this window to exit.\n\
             session \"selected\" did not advertise native negotiation for safe image transport; \
             update the server or use `yinz attach -- selected`",
        ),
        &mut app.cache,
        target,
        (0, 0),
        margins,
    );
    assert_eq!(app.switch_overlay(target, (0, 0)), Some(expected));
}

#[test]
fn indexed_graphical_startup_routes_initial_palette_write_failure() {
    for desktop in [false, true] {
        let (_root, mut app, _ready) = start_indexed_graphical_app(desktop, None);
        // The peer has closed after reading AttachClient. Run the same publication as
        // resumed, before dispatching the reader's close. Without a display the palette
        // supplies the first write.
        let mut exited = false;
        app.publish_initial_attachment_state(|| exited = true);
        assert_eq!(exited, !desktop);
        assert!(!app.connection_geometry.received_frame);
        assert_eq!(app.startup_error.is_some(), desktop);
        let error = app.error.as_ref().unwrap();
        assert!(error.is::<session::SendFailed>(), "{error:#}");
        assert!(
            error.downcast_ref::<std::io::Error>().is_some(),
            "{error:#}"
        );
        let diagnostic = format!("{error:#}");
        for expected in [
            "selected",
            "yinz list-sessions",
            "send native client message",
        ] {
            assert!(diagnostic.contains(expected), "{diagnostic}");
            if let Some(text) = &app.startup_error {
                assert!(text.contains(expected), "{text}");
            }
        }
        if desktop {
            assert_eq!(app.error_title, STARTUP_FAILED_TITLE);
            assert!(app.sender.is_none());
        }
    }
}

#[test]
fn indexed_graphical_startup_reports_close_refusal_and_capture_expiry() {
    use std::cell::Cell;

    for cause in ["closed", "refused", "Capture duration elapsed"] {
        let (_directory, mut app) = startup_error_app(false);
        let (sender, _peer) = switch_peer();
        app.sender = Some(sender);
        app.args.session_name = Some("selected".into());
        app.indexed_startup = app.args.session_name.clone();
        let exited = Cell::new(false);
        let (send, messages) = reader_queue();
        app.messages = Some(messages);
        if cause == "Capture duration elapsed" {
            app.args.duration_secs = Some(1);
            let end = app.started + Duration::from_secs(1);
            assert_eq!(app.capture_deadline(), Some(end));
            assert!(
                !app.finish_capture_if_due(end - Duration::from_nanos(1), || panic!("too soon"))
            );
            assert!(app.finish_capture_if_due(end, || exited.set(true)));
        } else {
            if cause == "refused" {
                send.send(Ok(ServerToClientMsg::RenamedSession {
                    name: "renamed".into(),
                }))
                .unwrap();
                app.receive_active_message(Instant::now(), || panic!("rename ended startup"));
                assert_eq!(app.args.session_name.as_deref(), Some("renamed"));
                send.send(Ok(ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Error(cause.into()),
                }))
                .unwrap();
            }
            drop(send);
            app.receive_active_message(Instant::now(), || exited.set(true));
        }
        assert!(exited.get());
        let error = format!("{:#}", app.error.as_ref().unwrap());
        for expected in ["selected", "yinz list-sessions", cause] {
            assert!(error.contains(expected), "{error}");
        }
    }
}

/// The error window of an indexed startup shows the cause before its index guidance. The switch
/// that the loss dropped is part of that cause.
#[test]
fn indexed_graphical_startup_names_the_switch_a_loss_drops() {
    let (_directory, mut app) = startup_error_app(true);
    app.connection_geometry.received_frame = false;
    app.args.session_name = Some("selected".into());
    app.indexed_startup = app.args.session_name.clone();
    let (sender, _peer) = switch_peer();
    app.sender = Some(sender);
    let (tx, messages) = reader_queue();
    app.messages = Some(messages);
    let (destination, _destination_peer) = switch_peer();
    let opened = Ok(("destination".into(), destination));
    let _events = stage_test_switch(&mut app, 1, Instant::now(), opened);
    let error = closed_reader(&app, tx);
    app.fail_with(error, || panic!("the startup error stays on screen"));
    let text = app.startup_error.as_deref().unwrap();
    let guidance = "Indexed attachment to session \"selected\" failed.";
    assert!(
        text.starts_with(&format!(
            "Yinz could not start. Press Esc or close this window to exit.\n\
             the switch to destination was dropped because the connection to its source was \
             lost: the native session connection closed unexpectedly\n{guidance}"
        )),
        "{text}"
    );
    assert_eq!(text.matches(guidance).count(), 1, "{text}");
    assert!(connection_lost(app.error.as_ref().unwrap()));
}

#[test]
fn indexed_graphical_startup_cannot_promote_a_switch_after_capture_deadline() {
    for expired in [false, true] {
        let (_directory, mut app) = startup_error_app(false);
        app.args.session_name = Some("selected".into());
        app.indexed_startup = app.args.session_name.clone();
        app.args.duration_secs = Some(1);
        let deadline = app.capture_deadline().unwrap();
        let before = deadline - Duration::from_nanos(1);
        let (sender, _peer) = switch_peer();
        let events = stage_test_switch(&mut app, 1, before, Ok(("destination".into(), sender)));
        app.receive_switch(1, before).unwrap();
        events.send(Ok(destination_frame())).unwrap();

        let result = app.receive_switch(1, if expired { deadline } else { before });
        if expired {
            let mut exited = false;
            app.fail_with(result.unwrap_err(), || exited = true);
            assert!(exited);
            assert!(!app.connection_geometry.received_frame);
            assert_eq!(app.args.session_name.as_deref(), Some("selected"));
            let error = format!("{:#}", app.error.unwrap());
            for expected in ["selected", "yinz list-sessions", "Capture duration elapsed"] {
                assert!(error.contains(expected), "{error}");
            }
        } else {
            result.unwrap();
            assert!(app.connection_geometry.received_frame);
            assert_eq!(app.args.session_name.as_deref(), Some("destination"));
            assert!(app.indexed_startup.is_none());
        }
    }
}

#[test]
fn indexed_graphical_startup_dispatches_first_frame_only_before_capture_deadline() {
    use std::cell::Cell;

    for expired in [false, true] {
        let (_directory, mut app) = startup_error_app(false);
        let (sender, _peer) = switch_peer();
        app.sender = Some(sender);
        app.args.session_name = Some("selected".into());
        app.args.duration_secs = Some(1);
        app.indexed_startup = app.args.session_name.clone();
        assert!(matches!(app.recorder, Recorder::Disabled));
        app.handshake = session::Handshake::Selected(
            yinz_types::render_negotiation::Offer::reader(None)
                .select(None)
                .unwrap(),
            None,
        );
        let mut frame = yinz_types::structured_render::FrameBuilder::new(18, 2, 1);
        frame.set_full_repaint(true);
        let (send, messages) = reader_queue();
        app.messages = Some(messages);
        send.send(Ok(ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        }))
        .unwrap();

        // Dispatch the wake directly, before the event loop has checked its timers.
        let deadline = app.capture_deadline().unwrap();
        let now = if expired {
            deadline
        } else {
            deadline - Duration::from_nanos(1)
        };
        let exited = Cell::new(false);
        app.receive_active_message(now, || exited.set(true));
        assert_eq!(exited.get(), expired);
        assert_eq!(app.connection_geometry.received_frame, !expired);
        assert!(app.indexed_startup.is_none());

        if expired {
            let error = format!("{:#}", app.error.as_ref().unwrap());
            for expected in ["selected", "yinz list-sessions", "Capture duration elapsed"] {
                assert!(error.contains(expected), "{error}");
            }
        } else {
            send.send(Ok(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            }))
            .unwrap();
            app.receive_active_message(deadline, || exited.set(true));
            assert!(exited.get());
            assert!(app.error.is_none());
        }
    }
}

#[cfg(unix)]
#[test]
fn startup_error_failures_after_first_frame_or_without_window_exit() {
    for (show_errors, received_frame, remote) in [
        (false, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let (_directory, mut app) = startup_error_app(show_errors);
        app.connection_geometry.received_frame = received_frame;
        if remote {
            // Only a lost connection is explained after the first repaint.
            app.endpoint = session::Endpoint::Forwarded(Some("build host".into()));
            app.attachment = Some(Arc::default());
        }
        let mut exited = false;
        app.fail_with(anyhow!("late failure"), || exited = true);
        assert!(exited && app.startup_error.is_none());
        assert_eq!(app.error.unwrap().to_string(), "late failure");
    }
}

#[cfg(unix)]
#[test]
fn startup_error_open_failure_exits_and_keeps_the_root_cause() {
    let (_directory, mut app) = startup_error_app(true);
    let mut exited = false;
    app.open_failed(anyhow!("create GPU context"), || exited = true);
    assert!(exited);
    assert_eq!(app.error.take().unwrap().to_string(), "create GPU context");

    app.enter_startup_error(anyhow!("session \"x\" does not exist"));
    let mut exited = false;
    app.open_failed(anyhow!("create GPU context"), || exited = true);
    assert!(exited);
    assert_eq!(
        app.error.unwrap().to_string(),
        "session \"x\" does not exist"
    );
}

#[cfg(unix)]
#[test]
fn startup_error_window_has_no_first_frame_deadline_and_exits_on_escape_or_close() {
    let (_directory, mut app) = startup_error_app(true);
    let late = app.connection_geometry.first_frame_deadline + Duration::from_secs(1);
    assert!(app.first_frame_overdue(late));
    app.enter_startup_error(anyhow!("failed"));
    assert!(!app.first_frame_overdue(late));

    app.startup_error_key(&Key::Character("x".into()), false, late, || {
        panic!("only Esc exits")
    });
    // A startup error has no typing to interrupt, so a repeating Esc still exits.
    let mut exited = false;
    app.startup_error_key(&Key::Named(NamedKey::Escape), true, late, || exited = true);
    assert!(exited);
    let mut exited = false;
    app.event(WindowEvent::CloseRequested, || exited = true)
        .unwrap();
    assert!(exited);
    assert!(!window_state_path(&app.paths).try_exists().unwrap());
}

#[cfg(unix)]
#[test]
fn startup_error_config_failure_is_shown_with_default_settings() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.kdl");
    std::fs::write(&config, "terminal {\n initial_rows 1001\n}\n").unwrap();
    let opts = CliArgs {
        config: Some(config.clone()),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    };
    let args = TerminalArgs::default();
    let paths = crate::testing::paths();
    let without_window = Startup::prepare(&paths, &args, &opts, None, false, Ok(()))
        .err()
        .unwrap();
    assert!(
        format!("{without_window:#}").contains(&format!("{}:2:", config.display())),
        "{without_window:#}"
    );
    let startup = Startup::prepare(&paths, &args, &opts, None, true, Ok(())).unwrap();
    let error = startup.error.expect("the config failure is shown");
    assert_eq!(format!("{error:#}"), format!("{without_window:#}"));
    let (mut defaults, options) = startup.config;
    defaults.terminal.system_fonts = Some(false);
    let mut app = App::new(
        paths,
        args,
        opts,
        (defaults, options),
        Arc::new(|_| true),
        Clipboard::in_memory,
    )
    .unwrap();
    app.show_errors = true;
    app.enter_startup_error(error);
    app.start_session(None, Host::Embedding).unwrap();
    assert!(app.sender.is_none());
    assert!(app
        .startup_error
        .as_deref()
        .unwrap()
        .contains("initial_rows"));
}

/// A window App connecting through `prepare`, with the wakes its worker posts.
#[cfg(unix)]
fn connecting_app(
    show_errors: bool,
    prepare: crate::remote::Prepare,
) -> (
    App,
    Arc<crate::remote::Attachment>,
    std::thread::JoinHandle<()>,
    Receiver<u64>,
) {
    let (wake, wakes) = mpsc::channel();
    let mut app = switch_app(CliArgs::default());
    app.connection_geometry.received_frame = false;
    app.show_errors = show_errors;
    app.wake_reader = Arc::new(move |id| wake.send(id).is_ok());
    let attachment = Arc::new(crate::remote::Attachment::default());
    let worker = app
        .start_remote("box".into(), prepare, attachment.clone(), None, None)
        .unwrap();
    (app, attachment, worker, wakes)
}

/// A preparation that runs until its flag is raised, then reports the cancellation.
#[cfg(unix)]
fn until_cancelled() -> crate::remote::Prepare {
    Box::new(|cancelled, _| {
        while !cancelled.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
        }
        anyhow::bail!("startup cancelled")
    })
}

#[cfg(unix)]
#[test]
fn remote_connecting_shows_its_host_and_cancels_on_escape_or_close() {
    for close in [false, true] {
        let (mut app, attachment, worker, _wakes) = connecting_app(true, until_cancelled());
        let connecting = app.connecting.as_ref().unwrap();
        assert_eq!(connecting.title(), "Yinz: connecting to box");
        let text = "Connecting to box\u{2026} Press Esc or close this window to cancel.";
        assert_eq!(connecting.notice, text);
        let expected = notice_scene(
            Notice::Text(text),
            &mut app.cache,
            (768, 384),
            (0, 0),
            crate::render::scene::Margins::default(),
        );
        assert_eq!(app.switch_overlay((768, 384), (0, 0)), Some(expected));
        // Input while connecting reaches no session and does not end the run.
        app.connecting_key(&Key::Character("a".into()), || panic!("only Esc cancels"));
        app.paste().unwrap();
        assert!(app.sender.is_none() && app.cancelled.is_none());
        let mut exited = false;
        if close {
            app.event(WindowEvent::CloseRequested, || exited = true)
                .unwrap();
        } else {
            app.connecting_key(&Key::Named(NamedKey::Escape), || exited = true);
        }
        assert!(exited);
        assert_eq!(app.cancelled, Some(yinz_client::INTERRUPTED_EXIT_STATUS));
        assert!(attachment
            .cancelled
            .load(std::sync::atomic::Ordering::Acquire));
        assert!(!attachment.attach(), "a cancelled run never attaches");
        app.finish_remote(&attachment, Some(worker));
        assert!(!window_state_path(&app.paths).try_exists().unwrap());
    }
}

#[cfg(unix)]
#[test]
fn remote_connecting_has_no_first_frame_deadline() {
    let (mut app, attachment, worker, _wakes) = connecting_app(true, until_cancelled());
    let late = app.connection_geometry.first_frame_deadline + Duration::from_secs(60);
    assert!(!app.first_frame_overdue(late));
    app.finish_remote(&attachment, Some(worker));
}

#[cfg(unix)]
#[test]
fn remote_preparation_errors_keep_their_text() {
    for message in [
        "SSH bootstrap on box failed (exit status: 255). Check key/agent authentication and that compatible Yinz is on the remote PATH: Permission denied (publickey).",
        "run remote session bootstrap on box: Host key verification failed.\nVerify box's host key by connecting once with `ssh box` in a terminal, then retry.",
    ] {
        for show_errors in [true, false] {
            let (mut app, attachment, worker, wakes) = connecting_app(
                show_errors,
                Box::new(move |_, _| Err(anyhow!("{message}"))),
            );
            assert_eq!(wakes.recv_timeout(Duration::from_secs(10)), Ok(REMOTE_WAKE));
            let mut exited = false;
            app.remote_wake(|| exited = true);
            assert!(app.connecting.is_none());
            assert_eq!(format!("{:#}", app.error.as_ref().unwrap()), message);
            if show_errors {
                assert!(!exited, "the error window stays open");
                assert_eq!(
                    app.startup_error.as_deref(),
                    Some(startup_error_text(&anyhow!("{message}"), app.paths.log_file()).as_str())
                );
            } else {
                assert!(exited && app.startup_error.is_none());
            }
            // A signal still ends a run whose error is shown.
            assert!(attachment.cancel(143));
            let mut exited = false;
            app.remote_wake(|| exited = true);
            assert!(exited);
            assert_eq!(app.cancelled, Some(143));
            app.finish_remote(&attachment, Some(worker));
        }
    }
}

/// Error log lines emitted on the calling thread while `run` runs.
#[cfg(unix)]
fn errors_logged_during(run: impl FnOnce()) -> Vec<String> {
    logged_during(log::Level::Error, run)
}

/// Info, warning or error lines of exactly this level emitted on the calling thread.
#[cfg(unix)]
pub(super) fn logged_during(level: log::Level, run: impl FnOnce()) -> Vec<String> {
    use std::cell::RefCell;
    thread_local! {
        static CAPTURED: RefCell<Option<Vec<(log::Level, String)>>> =
            const { RefCell::new(None) };
    }
    struct Capture;
    impl log::Log for Capture {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Info
        }
        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                CAPTURED.with_borrow_mut(|captured| {
                    if let Some(captured) = captured {
                        captured.push((record.level(), record.args().to_string()));
                    }
                });
            }
        }
        fn flush(&self) {}
    }
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| log::set_logger(&Capture).expect("no other logger in this test binary"));
    // Without a level the macros drop every line.
    log::set_max_level(log::LevelFilter::Info);
    CAPTURED.set(Some(Vec::new()));
    run();
    let lines = CAPTURED.take().unwrap().into_iter();
    lines
        .filter_map(|(at, line)| (at == level).then_some(line))
        .collect()
}

#[cfg(unix)]
#[test]
fn remote_success_installs_the_forwarded_attachment_at_the_measured_grid() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    if stub_ssh() {
        return;
    }
    let (fixture, prepared) = Fixture::start(
        "window::tests::remote_success_installs_the_forwarded_attachment_at_the_measured_grid",
        Mode::Serve,
    );
    let (go, ready) = mpsc::channel::<()>();
    let (mut app, attachment, worker, wakes) = connecting_app(
        true,
        Box::new(move |_, _| {
            ready.recv().unwrap();
            Ok(prepared)
        }),
    );
    // The connecting notice names "box". This fixture then supplies a prepared
    // attachment on "host", which owns the window once it is installed.
    app.settings.opacity = Some(0.8);
    app.settings.remote_background_images = Some(
        [
            ("box".into(), "/connecting.png".into()),
            ("host".into(), "/attached.png".into()),
        ]
        .into(),
    );
    assert_eq!(app.background_image(), Some("/connecting.png"));
    // The window measured a grid other than its seed before the preparation finished.
    let measured = Size { rows: 7, cols: 33 };
    *app.connecting.as_ref().unwrap().grid.lock().unwrap() = measured;
    // Let the original deadline expire while preparation is pending.
    app.connection_geometry.first_frame_deadline = Instant::now();
    go.send(()).unwrap();
    assert_eq!(wakes.recv_timeout(Duration::from_secs(30)), Ok(REMOTE_WAKE));
    fixture.wait_for("opened 33x7");
    fixture.wait_for("attached");
    let attached_at = Instant::now();
    app.remote_wake(|| panic!("a successful attachment keeps the window open"));
    assert!(app.connecting.is_none() && app.error.is_none());
    assert!(app.sender.is_some() && app.prepared.is_some());
    assert!(matches!(
        &app.endpoint,
        session::Endpoint::Forwarded(Some(host)) if host == "host"
    ));
    assert_eq!(app.args.session_name.as_deref(), Some("work"));
    assert_eq!(app.background_image(), Some("/attached.png"));
    assert!(app.connection_geometry.first_frame_deadline >= attached_at + FIRST_FRAME_TIMEOUT);
    assert!(!attachment.attach(), "the window already attached");
    // Releasing the attachment detaches before the forward goes away, leaving nothing behind.
    // The stub forward alone holds the far end of the attachment, so writing ClientExited
    // succeeds only while it runs: written after the forward is killed, the detach fails with
    // a broken pipe and logs an error on this thread.
    let errors = errors_logged_during(|| app.finish_remote(&attachment, Some(worker)));
    assert_eq!(
        errors,
        Vec::<String>::new(),
        "the detach missed the forward"
    );
    assert!(app.sender.is_none() && app.prepared.is_none());
    assert!(fixture.reaped(), "the forward outlived its attachment");
    assert!(!fixture.socket().exists());
}

/// PR6 in the window: a signal after the preparation finished, but before the window installs
/// it, wins; the late attachment is released and the run ends with the signal's status.
#[cfg(unix)]
#[test]
fn remote_signal_before_install_releases_the_late_attachment() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    if stub_ssh() {
        return;
    }
    let (fixture, prepared) = Fixture::start(
        "window::tests::remote_signal_before_install_releases_the_late_attachment",
        Mode::Serve,
    );
    let (mut app, attachment, worker, wakes) =
        connecting_app(true, Box::new(move |_, _| Ok(prepared)));
    assert_eq!(wakes.recv_timeout(Duration::from_secs(30)), Ok(REMOTE_WAKE));
    fixture.wait_for("attached");
    assert!(attachment.cancel(143), "the run had not attached");
    let mut exited = false;
    app.remote_wake(|| exited = true);
    assert!(exited);
    assert_eq!(app.cancelled, Some(143));
    assert!(app.sender.is_none());
    // The undelivered result is dropped with the channel, releasing its forward.
    app.finish_remote(&attachment, Some(worker));
    assert!(fixture.reaped(), "a cancelled attachment kept its forward");
}

/// A result that arrives after the window ended is released by the join.
#[cfg(unix)]
#[test]
fn remote_late_result_is_released_after_the_window_ends() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    if stub_ssh() {
        return;
    }
    let (fixture, prepared) = Fixture::start(
        "window::tests::remote_late_result_is_released_after_the_window_ends",
        Mode::Serve,
    );
    let (mut app, attachment, worker, _wakes) = connecting_app(
        true,
        Box::new(move |cancelled, _| {
            while !cancelled.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(prepared)
        }),
    );
    app.finish_remote(&attachment, Some(worker));
    assert!(fixture.reaped(), "the late attachment kept its forward");
}

/// A `yinz terminal --remote` window on "build host" after its first repaint, attached over a
/// socket pair whose peer is returned, with the reader's queue.
#[cfg(unix)]
fn connection_lost_app(
    show_errors: bool,
) -> (
    App,
    yinz_ipc::ipc::IpcReceiverWithContext<ClientToServerMsg>,
    ReaderSender,
) {
    let mut app = switch_app(CliArgs::default());
    app.show_errors = show_errors;
    app.endpoint = session::Endpoint::Forwarded(Some("build host".into()));
    app.args.session_name = Some("work".into());
    app.attachment = Some(Arc::default());
    let (sender, peer) = switch_peer();
    app.sender = Some(sender);
    let (tx, messages) = reader_queue();
    app.messages = Some(messages);
    (app, peer, tx)
}

/// The reader's error once its queue closed.
#[cfg(unix)]
fn closed_reader(app: &App, tx: ReaderSender) -> anyhow::Error {
    drop(tx);
    receive_message(app.messages.as_ref()).unwrap_err()
}

#[cfg(unix)]
fn assert_connection_lost_window(app: &App, cause: &str) {
    let expected = connection_lost_text(
        "build host",
        "work",
        "yinz terminal --remote 'build host' -- work",
        &anyhow!("{cause}"),
        app.paths.log_file(),
    );
    assert_eq!(app.startup_error.as_deref(), Some(expected.as_str()));
    assert!(expected.starts_with(
        "Lost the connection to build host. Press Esc or close this window to exit.\n\
         The session work on build host may still be running. Reopen it with: \
         yinz terminal --remote 'build host' -- work\n"
    ));
    assert_eq!(app.error_title, "Yinz: lost connection to build host");
    assert!(app.sender.is_none() && app.messages.is_none() && app.prepared.is_none());
    assert_eq!(format!("{:#}", app.error.as_ref().unwrap()), cause);
    assert!(app.cancelled.is_none());
}

#[cfg(unix)]
#[test]
fn connection_lost_after_first_frame_stays_open_until_escape_or_close() {
    let (mut app, mut peer, tx) = connection_lost_app(true);
    let error = closed_reader(&app, tx);
    app.fail_with(error, || panic!("the lost connection stays on screen"));
    assert_connection_lost_window(&app, "the native session connection closed unexpectedly");
    // Releasing the attachment still tries to detach.
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    // Later failures keep the first cause.
    app.fail_with(anyhow!("late failure"), || panic!("the window stays open"));
    assert_eq!(
        app.error.as_ref().unwrap().to_string(),
        "the native session connection closed unexpectedly"
    );
    let late = app.connection_geometry.first_frame_deadline + Duration::from_secs(60);
    assert!(!app.first_frame_overdue(late));
    // Typing reaches no session; an Esc held into the window only repeats and leaves it open.
    app.startup_error_key(&Key::Character("x".into()), false, late, || {
        panic!("only Esc exits")
    });
    app.startup_error_key(&Key::Named(NamedKey::Escape), true, late, || {
        panic!("a held Esc does not close the explanation")
    });
    let mut exited = false;
    app.startup_error_key(&Key::Named(NamedKey::Escape), false, late, || exited = true);
    assert!(exited);
    let mut exited = false;
    app.event(WindowEvent::CloseRequested, || exited = true)
        .unwrap();
    assert!(exited);
    assert!(
        app.cancelled.is_none(),
        "closing the explanation fails the run"
    );
}

#[cfg(unix)]
#[test]
fn connection_lost_on_a_failed_write_shows_the_window() {
    let (mut app, peer, _tx) = connection_lost_app(true);
    drop(peer);
    let error = app
        .send(ClientToServerMsg::Action {
            action: Action::NoOp,
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        })
        .unwrap_err();
    assert!(error.chain().any(|cause| cause.is::<std::io::Error>()));
    assert!(connection_lost(&error));
    assert_eq!(error.to_string(), "send native client message");
    // The sender closed on the failed write; the next send is refused and marked too.
    let next = app.send(ClientToServerMsg::ClientExited).unwrap_err();
    assert_eq!(
        format!("{next:#}"),
        "send native client message: IPC sender is closed"
    );
    let next = next.context("ack frame");
    assert!(connection_lost(&next));
    app.fail_with(next, || panic!("the lost connection stays on screen"));
    assert_connection_lost_window(
        &app,
        "ack frame: send native client message: IPC sender is closed",
    );
}

#[cfg(unix)]
#[test]
fn connection_lost_refused_oversized_paste_still_exits_on_a_live_connection() {
    let (mut app, mut peer, _tx) = connection_lost_app(true);
    app.recovery = Some(Recovery::new(
        "build host".into(),
        Replacements::default().reattach(),
    ));
    assert!(app.recoverable());
    let error = app
        .send(ClientToServerMsg::Paste(
            "x".repeat(yinz_ipc::MAX_IPC_FRAME_LEN + 1),
        ))
        .unwrap_err();
    assert!(!connection_lost(&error), "{error:#}");
    assert_eq!(error.to_string(), "send native client message");
    assert!(
        format!("{error:#}").contains("refusing to send"),
        "{error:#}"
    );
    // The refusal wrote nothing, so the connection still works.
    app.send(ClientToServerMsg::ClientExited).unwrap();
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
    let mut exited = false;
    app.fail_with(error, || exited = true);
    assert!(exited && app.startup_error.is_none() && !app.recovering());
}

#[cfg(unix)]
#[test]
fn connection_lost_normal_exit_after_first_frame_still_closes() {
    let (mut app, _peer, _tx) = connection_lost_app(true);
    let mut exited = false;
    app.handle_message(
        ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        },
        || exited = true,
    )
    .unwrap();
    assert!(exited);
    assert!(app.startup_error.is_none() && app.error.is_none() && app.cancelled.is_none());
}

#[cfg(unix)]
#[test]
fn connection_lost_exits_in_windows_that_do_not_explain_it() {
    for case in [
        "terminal stderr",
        "local",
        "unknown host",
        "library forward",
    ] {
        let (mut app, _peer, tx) = connection_lost_app(case != "terminal stderr");
        match case {
            "local" => app.endpoint = session::Endpoint::Local,
            "unknown host" => app.endpoint = session::Endpoint::Forwarded(None),
            // `run_forwarded` and `run_prepared` own their forward outside the window.
            "library forward" => app.attachment = None,
            _ => {},
        }
        let error = closed_reader(&app, tx);
        let mut exited = false;
        app.fail_with(error, || exited = true);
        assert!(exited && app.startup_error.is_none(), "{case}");
        assert_eq!(
            app.error.as_ref().unwrap().to_string(),
            "the native session connection closed unexpectedly",
            "{case}"
        );
    }
}

#[cfg(unix)]
#[test]
fn connection_lost_during_a_signal_keeps_the_signal_status() {
    // A signal closing the forward before its wake arrives takes precedence over recovery
    // and the fallback explanation, whether the window would show errors or exit.
    for show_errors in [true, false] {
        for reattach in [None, Some(Replacements::default().reattach())] {
            let (mut app, _peer, tx) = connection_lost_app(show_errors);
            app.recovery = reattach.map(|reattach| Recovery::new("build host".into(), reattach));
            let attachment = app.attachment.clone().unwrap();
            assert!(attachment.attach());
            assert!(!attachment.cancel(143), "the run had attached");
            let error = closed_reader(&app, tx);
            let mut exited = false;
            app.fail_with(error, || exited = true);
            assert!(exited && app.startup_error.is_none() && !app.recovering());
            assert_eq!(app.cancelled, Some(143));
        }
    }

    // The connection was lost first; the signal still ends the explanation with its status.
    let (mut app, _peer, tx) = connection_lost_app(true);
    let attachment = app.attachment.clone().unwrap();
    assert!(attachment.attach());
    let error = closed_reader(&app, tx);
    app.fail_with(error, || panic!("the lost connection stays on screen"));
    assert!(app.startup_error.is_some());
    assert!(!attachment.cancel(143));
    let mut exited = false;
    app.remote_wake(|| exited = true);
    assert!(exited);
    assert_eq!(app.cancelled, Some(143));
}

/// The same windows as without a switch, each with one staged: the error and the window that
/// explains it name the switch that goes with them.
#[cfg(unix)]
#[test]
fn connection_lost_names_the_switch_it_drops() {
    const DROPPED: &str = "the switch to destination was dropped because the connection to its \
                           source was lost: the native session connection closed unexpectedly";
    for case in [
        "explained",
        "terminal stderr",
        "local",
        "unknown host",
        "library forward",
    ] {
        let (mut app, _peer, tx) = connection_lost_app(case != "terminal stderr");
        match case {
            "local" => app.endpoint = session::Endpoint::Local,
            "unknown host" => app.endpoint = session::Endpoint::Forwarded(None),
            "library forward" => app.attachment = None,
            _ => {},
        }
        let (destination, _destination_peer) = switch_peer();
        let opened = Ok(("destination".into(), destination));
        let _events = stage_test_switch(&mut app, 9, Instant::now(), opened);
        let error = closed_reader(&app, tx);
        let mut exited = false;
        app.fail_with(error, || exited = true);
        assert_eq!(exited, case != "explained", "{case}");
        if case == "explained" {
            assert_connection_lost_window(&app, DROPPED);
            assert!(app.pending_switch.is_none());
        } else {
            assert!(app.startup_error.is_none(), "{case}");
        }
        let error = app.error.as_ref().unwrap();
        assert_eq!(format!("{error:#}"), DROPPED, "{case}");
        assert!(connection_lost(error), "{case}");
    }
}

/// A reconnect the window staged itself is not a switch the user waits for.
#[cfg(unix)]
#[test]
fn connection_lost_does_not_name_a_failed_restarts_reconnect() {
    let (mut app, _peer, tx) = connection_lost_app(true);
    let (destination, _destination_peer) = switch_peer();
    let opened = Ok(("destination".into(), destination));
    let _events = stage_test_switch(&mut app, 9, Instant::now(), opened);
    let target = SessionConnection {
        name: Some("destination".into()),
        ..Default::default()
    };
    app.pending_switch.as_mut().unwrap().restart = Some(restart::FailedRestart::new(
        yinz_types::data::ClientId::new(7),
        &target,
        "refused".into(),
        &session::Endpoint::Local,
        &app.opts,
    ));
    let error = closed_reader(&app, tx);
    app.fail_with(error, || panic!("the lost connection stays on screen"));
    assert_connection_lost_window(&app, "the native session connection closed unexpectedly");
}

/// A signal ends the run, so its status and its error stay as they are without a switch.
#[cfg(unix)]
#[test]
fn connection_lost_during_a_signal_leaves_out_the_switch() {
    let (mut app, _peer, tx) = connection_lost_app(true);
    let (destination, _destination_peer) = switch_peer();
    let opened = Ok(("destination".into(), destination));
    let _events = stage_test_switch(&mut app, 9, Instant::now(), opened);
    let attachment = app.attachment.clone().unwrap();
    assert!(attachment.attach());
    assert!(!attachment.cancel(143), "the run had attached");
    let error = closed_reader(&app, tx);
    let mut exited = false;
    app.fail_with(error, || exited = true);
    assert!(exited && app.startup_error.is_none());
    assert_eq!(app.cancelled, Some(143));
    assert_eq!(
        app.error.as_ref().unwrap().to_string(),
        "the native session connection closed unexpectedly"
    );
}

#[cfg(unix)]
#[test]
fn connection_lost_window_draws_its_explanation_first() {
    let (mut app, _peer, tx) = connection_lost_app(true);
    let error = closed_reader(&app, tx);
    app.fail_with(error, || panic!("the lost connection stays on screen"));
    let text = app.startup_error.clone().unwrap();
    for size in [(768, 384), (240, 40)] {
        let expected = notice_scene(
            Notice::Startup(&text),
            &mut app.cache,
            size,
            (0, 0),
            crate::render::scene::Margins::default(),
        );
        assert_eq!(app.switch_overlay(size, (0, 0)), Some(expected));
    }
    assert!(text
        .lines()
        .next()
        .unwrap()
        .ends_with("Press Esc or close this window to exit."));
}

/// The explanation releases the forward: its ssh is killed and waited for, and its socket
/// removed, while the window stays open.
#[cfg(unix)]
#[test]
fn connection_lost_releases_the_forward_when_shown() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    if stub_ssh() {
        return;
    }
    let (fixture, prepared) = Fixture::start(
        "window::tests::connection_lost_releases_the_forward_when_shown",
        Mode::Serve,
    );
    let (mut app, attachment, worker, wakes) =
        connecting_app(true, Box::new(move |_, _| Ok(prepared)));
    assert_eq!(
        wakes.recv_timeout(yinz_test_support::default_timeout()),
        Ok(REMOTE_WAKE)
    );
    fixture.wait_for("attached");
    app.remote_wake(|| panic!("a successful attachment keeps the window open"));
    assert!(app.sender.is_some() && app.prepared.is_some());
    app.connection_geometry.received_frame = true;
    // The stub drops the attachment while its ssh keeps running.
    fixture.tell("close");
    let error = loop {
        let id = wakes
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert_eq!(id, app.connection_id);
        match receive_message(app.messages.as_ref()) {
            Err(error) => break error,
            Ok(_) => continue,
        }
    };
    assert!(connection_lost(&error), "{error:#}");
    assert!(
        fixture.alive(),
        "the forward outlived the attachment until shown"
    );
    app.fail_with(error, || panic!("the lost connection stays on screen"));
    assert_eq!(app.error_title, "Yinz: lost connection to host");
    assert!(app
        .startup_error
        .as_deref()
        .unwrap()
        .contains("Reopen it with: yinz terminal --remote host -- work\n"));
    assert!(app.sender.is_none() && app.messages.is_none() && app.prepared.is_none());
    assert!(fixture.reaped(), "the explanation kept the forward");
    assert!(!fixture.socket().exists());
    app.finish_remote(&attachment, Some(worker));
}

/// The session end of a relayed stub forward: reads what the window writes and writes what a
/// session would.
#[cfg(unix)]
struct RemotePeer {
    raw: std::os::unix::net::UnixStream,
    sender: yinz_ipc::ipc::IpcSenderWithContext<ServerToClientMsg>,
    receiver: yinz_ipc::ipc::IpcReceiverWithContext<ClientToServerMsg>,
}

#[cfg(unix)]
impl RemotePeer {
    fn new(stream: std::os::unix::net::UnixStream) -> Self {
        use interprocess::os::unix::uds_local_socket::Stream;
        let raw = stream.try_clone().unwrap();
        let sender = yinz_ipc::ipc::IpcSenderWithContext::new(Stream::from(stream).into());
        let receiver: yinz_ipc::ipc::IpcReceiverWithContext<ClientToServerMsg> =
            sender.get_receiver().unwrap();
        receiver
            .set_recv_timeout(Some(yinz_test_support::default_timeout()))
            .unwrap();
        Self {
            raw,
            sender,
            receiver,
        }
    }

    /// Skip the window's adoption and empty cutout reports after the first frame.
    fn recv(&mut self) -> ClientToServerMsg {
        loop {
            match self.receiver.recv_client_msg().msg() {
                Some((
                    ClientToServerMsg::TopRowCutout { columns: None }
                    | ClientToServerMsg::HostTerminalShown { .. },
                    _,
                )) => {},
                Some((message, _)) => return message,
                None => panic!("the window's attachment closed"),
            }
        }
    }

    fn send(&mut self, message: ServerToClientMsg) {
        self.sender.send_server_msg(message).unwrap();
    }

    /// The opening and palette seeds; returns the grid the attachment opened at.
    fn opened(&mut self, paints: &Paints) -> Size {
        self.opened_assets(paints).terminal_window_size
    }

    /// The opening and palette seeds; returns the opening's assets.
    fn opened_assets(&mut self, paints: &Paints) -> yinz_types::input::cli_assets::CliAssets {
        self.opened_at(paints).0
    }

    /// The opening and palette seeds; returns the opening's assets, and the tab and pane it asks
    /// for as a switch's target names them.
    fn opened_at(
        &mut self,
        paints: &Paints,
    ) -> (yinz_types::input::cli_assets::CliAssets, SessionConnection) {
        let ClientToServerMsg::AttachClient {
            cli_assets,
            tab_number_to_focus,
            pane_to_focus,
        } = self.recv()
        else {
            panic!("the attachment did not open with AttachClient");
        };
        for seed in crate::emulation::palette::seed_messages(paints) {
            assert_eq!(
                std::mem::discriminant(&self.recv()),
                std::mem::discriminant(&seed)
            );
        }
        let focus = SessionConnection {
            tab_position: tab_number_to_focus,
            pane_id: pane_to_focus,
            ..Default::default()
        };
        (cli_assets, focus)
    }

    /// Answer the window's native offer, as a session selecting portable media does.
    fn select(&mut self) {
        use yinz_types::render_negotiation as caps;
        let ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)) = self.recv()
        else {
            panic!("expected the native offer");
        };
        assert!(
            offer.media & caps::SHARED == 0,
            "a forward offers portable media"
        );
        self.send(ServerToClientMsg::NativeRenderResult(
            caps::Decision::Selected(offer.select(None).unwrap()),
        ));
    }
}

/// Deliver one wake as the loop's `user_event` does.
#[cfg(unix)]
fn deliver_wake(app: &mut App, id: u64) {
    let mut exited = false;
    app.dispatch_user_event(id, || exited = true);
    app.exit_requested |= exited;
}

#[cfg(unix)]
fn pump_wakes(app: &mut App, wakes: &Receiver<u64>, what: &str, done: impl Fn(&App) -> bool) {
    let limit = Instant::now() + yinz_test_support::default_timeout();
    while !done(app) {
        let id = wakes
            .recv_timeout(limit.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        deliver_wake(app, id);
    }
}

/// Forwards a [`Reattach`] hands out in turn, recording the session names it was asked for.
#[cfg(unix)]
#[derive(Clone, Default)]
struct Replacements {
    forwards: Arc<
        Mutex<std::collections::VecDeque<Result<yinz_client::remote_sessions::PreparedRemote>>>,
    >,
    names: Arc<Mutex<Vec<String>>>,
}

#[cfg(unix)]
impl Replacements {
    fn push(&self, forward: Result<yinz_client::remote_sessions::PreparedRemote>) {
        self.forwards.lock().unwrap().push_back(forward);
    }

    fn reattach(&self) -> crate::remote::Reattach {
        let replacements = self.clone();
        Arc::new(move |name, _, _| {
            replacements.names.lock().unwrap().push(name.to_owned());
            replacements
                .forwards
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(anyhow!("connect to host port 22: Connection refused")))
        })
    }
}

/// A remote window attached through a relayed stub forward and showing its first frame.
#[cfg(unix)]
struct RemoteWindow {
    app: App,
    attachment: Arc<crate::remote::Attachment>,
    worker: Option<std::thread::JoinHandle<()>>,
    wakes: Receiver<u64>,
    fixture: crate::prepared_tests::Fixture,
    peer: Option<RemotePeer>,
}

#[cfg(unix)]
impl RemoteWindow {
    fn attach(test: &str, show_errors: bool, replacements: &Replacements) -> Self {
        Self::attach_with_duration(test, show_errors, replacements, None)
    }

    fn attach_with_duration(
        test: &str,
        show_errors: bool,
        replacements: &Replacements,
        duration_secs: Option<u64>,
    ) -> Self {
        Self::attach_configured(test, show_errors, replacements, |app| {
            app.args.duration_secs = duration_secs;
        })
        .0
    }

    /// The `yinz terminal --remote` window, which takes part in updates (#260), launched with
    /// the remote settings `settings`. Returns its opening's assets too.
    fn attach_participant(
        test: &str,
        replacements: &Replacements,
        settings: crate::remote::RemoteSettings,
    ) -> (Self, yinz_types::input::cli_assets::CliAssets) {
        Self::attach_configured(test, true, replacements, |app| {
            app.remote_updates = Some(Arc::new(std::sync::OnceLock::from(settings)));
        })
    }

    fn attach_configured(
        test: &str,
        show_errors: bool,
        replacements: &Replacements,
        configure: impl FnOnce(&mut App),
    ) -> (Self, yinz_types::input::cli_assets::CliAssets) {
        let mode = crate::prepared_tests::Mode::Relay;
        Self::attach_over(mode, test, show_errors, replacements, configure)
    }

    fn attach_over(
        mode: crate::prepared_tests::Mode,
        test: &str,
        show_errors: bool,
        replacements: &Replacements,
        configure: impl FnOnce(&mut App),
    ) -> (Self, yinz_types::input::cli_assets::CliAssets) {
        let (fixture, prepared) = crate::prepared_tests::Fixture::start(test, mode);
        let (wake, wakes) = mpsc::channel();
        let mut app = switch_app(CliArgs::default());
        configure(&mut app);
        app.connection_geometry.received_frame = false;
        app.show_errors = show_errors;
        app.wake_reader = Arc::new(move |id| wake.send(id).is_ok());
        let attachment = Arc::new(crate::remote::Attachment::default());
        let worker = app
            .start_remote(
                "host".into(),
                Box::new(move |_, _| Ok(prepared)),
                attachment.clone(),
                None,
                Some(replacements.reattach()),
            )
            .unwrap();
        assert_eq!(
            wakes.recv_timeout(yinz_test_support::default_timeout()),
            Ok(REMOTE_WAKE)
        );
        app.remote_wake(|| panic!("the attachment keeps the window open"));
        let mut peer = RemotePeer::new(fixture.accept_peer());
        let assets = peer.opened_assets(&app.paints);
        peer.send(advertisement(Some(
            yinz_types::render_negotiation::REVISION,
        )));
        pump_wakes(&mut app, &wakes, "the offer", |app| {
            matches!(app.handshake, session::Handshake::Offered(..))
        });
        peer.select();
        peer.send(destination_frame());
        pump_wakes(&mut app, &wakes, "the first frame", |app| {
            app.connection_geometry.received_frame
        });
        assert!(matches!(
            peer.recv(),
            ClientToServerMsg::RenderFrameAck { seq: 9 }
        ));
        // The surface the harness measures, reported as the window reports it.
        app.publish_geometry(Geometry {
            cell: SizeInPixels {
                width: 8,
                height: 16,
            },
            grid: Size { rows: 2, cols: 18 },
        })
        .unwrap();
        assert!(matches!(
            peer.recv(),
            ClientToServerMsg::TerminalPixelDimensions { .. }
        ));
        assert!(matches!(
            peer.recv(),
            ClientToServerMsg::TerminalResize { .. }
        ));
        // The tick that counts the attachment healthy from its first frame.
        app.recovery_tick(Instant::now(), SystemTime::now());
        (
            Self {
                app,
                attachment,
                worker: Some(worker),
                wakes,
                fixture,
                peer: Some(peer),
            },
            assets,
        )
    }

    /// Drop the session end, as a lost link does, and wait for the window to notice.
    fn lose(&mut self) {
        drop(self.peer.take());
        let Self { app, wakes, .. } = self;
        pump_wakes(app, wakes, "the loss", App::recovering);
    }

    /// Run the loop's recovery work at `now`, which starts a due attempt.
    fn tick(&mut self, now: Instant) {
        self.app.recovery_tick(now, SystemTime::now());
    }

    fn pump(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let Self { app, wakes, .. } = self;
        pump_wakes(app, wakes, what, done);
    }

    fn overlay(&mut self) -> Option<RowScene> {
        self.app.switch_overlay((768, 384), (0, 0))
    }

    fn notice(&mut self, text: &str) -> RowScene {
        notice_scene(
            Notice::Text(text),
            &mut self.app.cache,
            (768, 384),
            (0, 0),
            crate::render::scene::Margins::default(),
        )
    }

    fn press(&mut self, key: Key, modifiers: ModifiersState, repeat: bool) {
        self.app
            .key_pressed(&keyboard::Press::new(key, modifiers), repeat)
            .unwrap();
    }

    fn finish(mut self) {
        let worker = self.worker.take();
        self.app.finish_remote(&self.attachment, worker);
    }
}

#[cfg(unix)]
fn reconnecting_text(progress: &str) -> String {
    format!(
        "Stale · reconnecting to host / work\n{progress}\nClose this window to stop \
         reconnecting. Input is discarded, not sent later."
    )
}

#[cfg(unix)]
#[test]
fn remote_recovery_retry_advances_backoff_without_replaying_held_keys() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use winit::keyboard::KeyCode;
    use yinz_types::data::{BareKey, KeyModifier};
    const TEST: &str =
        "window::tests::remote_recovery_retry_advances_backoff_without_replaying_held_keys";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window
        .peer
        .as_mut()
        .unwrap()
        .send(ServerToClientMsg::RenamedSession {
            name: "renamed".into(),
        });
    window.pump("the live rename", |app| app.session_label() == "renamed");
    window.lose();
    let shown = Instant::now();
    window.app.recovery_frame_presented(shown);
    let armed = shown + recovery::RECOVERY_CANCEL_ARMING;
    let deadline = |app: &App| {
        app.recovery
            .as_ref()
            .unwrap()
            .reconnecting
            .as_ref()
            .unwrap()
            .next_retry
    };
    let retry = keyboard::Press::new(
        Key::Character("R".into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT,
    );
    let plain_r = keyboard::Press::new(Key::Character("r".into()), ModifiersState::empty());
    let physical = PhysicalKey::Code(KeyCode::KeyR);
    let press = |app: &mut App, synthetic, repeat, key, at| {
        app.dispatch_key(physical, ElementState::Pressed, synthetic, repeat, key, at)
            .unwrap();
    };
    window.tick(shown);
    window.pump("first transient failure", |app| {
        app.pending_switch.is_none()
    });
    let first_delay = deadline(&window.app).unwrap();
    let early = shown.min(first_delay - Duration::from_millis(1));
    press(&mut window.app, false, false, &retry, early);
    assert_eq!(deadline(&window.app), Some(first_delay));
    assert!(window.app.overlay_consumed_keys.contains(&physical));
    assert!(!window
        .app
        .recovery_overlay(early)
        .unwrap()
        .text(100, 12)
        .contains("Ctrl+Shift+R"));

    // Let this automatic delay run. Its second failure gives us a future backoff after arming.
    window.tick(first_delay);
    window.pump("second transient failure", |app| {
        app.pending_switch.is_none()
    });
    let second_delay = deadline(&window.app).unwrap();
    let at = armed.max(Instant::now());
    assert!(at < second_delay);
    let backoff = window.app.recovery_overlay(at).unwrap().text(100, 12);
    assert!(backoff.contains("Stale") && backoff.contains("Ctrl+Shift+R"));
    assert_eq!(window.app.state.screen().cell(0, 0).character(), 'D');
    window
        .app
        .dispatch_key(physical, ElementState::Released, false, false, &plain_r, at)
        .unwrap();
    assert!(!window.app.overlay_consumed_keys.contains(&physical));
    press(&mut window.app, true, false, &retry, at);
    press(&mut window.app, false, true, &retry, at);
    assert_eq!(deadline(&window.app), Some(second_delay));

    press(&mut window.app, false, false, &retry, at);
    assert_eq!(deadline(&window.app), Some(at));
    assert!(
        window.app.pending_switch.is_none(),
        "Retry should only change the schedule"
    );
    press(
        &mut window.app,
        false,
        false,
        &retry,
        at + Duration::from_millis(1),
    );
    assert_eq!(deadline(&window.app), Some(at));
    window.tick(at);
    let id = window.app.pending_switch.as_ref().unwrap().id;
    assert!(!window
        .app
        .recovery_overlay(at)
        .unwrap()
        .text(100, 12)
        .contains("Ctrl+Shift+R"));
    window.tick(at);
    assert_eq!(window.app.pending_switch.as_ref().unwrap().id, id);
    let failure_started = Instant::now();
    window.pump("failed manual attempt", |app| app.pending_switch.is_none());
    let next = deadline(&window.app).unwrap();
    assert!(next >= failure_started + Duration::from_millis(3200));
    assert!(next <= Instant::now() + Duration::from_millis(4800));

    let (replacement, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    let before_deadline = (next - Duration::from_millis(1)).min(Instant::now().max(at));
    press(&mut window.app, false, false, &retry, before_deadline);
    assert_eq!(deadline(&window.app), Some(before_deadline));
    window.tick(before_deadline);
    let mut peer = RemotePeer::new(replacement.accept_peer());
    peer.opened(&window.app.paints);
    peer.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    window.pump("the replacement's offer", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
    });
    peer.select();
    peer.send(destination_frame());
    window.pump("replacement adoption", |app| !app.recovering());
    for message in [
        ClientToServerMsg::HostTerminalFocusChanged { focused: true },
        ClientToServerMsg::RenderFrameAck { seq: 9 },
    ] {
        assert_eq!(
            std::mem::discriminant(&peer.recv()),
            std::mem::discriminant(&message)
        );
    }
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::TerminalPixelDimensions { .. }
    ));
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::TerminalResize { .. }
    ));
    let now = Instant::now();
    press(&mut window.app, false, true, &plain_r, now);
    window.press(Key::Character("p".into()), ModifiersState::empty(), false);
    window.app.recovery_frame_presented(now);
    press(&mut window.app, true, false, &plain_r, now);
    press(&mut window.app, false, true, &plain_r, now);
    // The matching real release was missed. A new, real press clears the guard.
    press(&mut window.app, false, false, &retry, now);
    press(&mut window.app, false, true, &retry, now);
    window.press(Key::Character("x".into()), ModifiersState::empty(), false);
    for expected in ['r', 'r', 'x'] {
        assert!(matches!(peer.recv(), ClientToServerMsg::Key { key, .. }
            if matches!(key.bare_key, BareKey::Char(c) if c.to_ascii_lowercase() == expected)
                && key.key_modifiers.contains(&KeyModifier::Ctrl) == (expected == 'r')));
    }
    assert_eq!(*replacements.names.lock().unwrap(), ["renamed"; 4]);
    window.finish();
    assert!(replacement.reaped());
}

/// A forwarded window with a frame turns a lost forward into recovery, releasing the forward;
/// local, Reattach-less and pre-first-frame losses stay fatal.
#[cfg(unix)]
#[test]
fn remote_recovery_starts_on_a_lost_forward_after_the_first_frame() {
    use crate::prepared_tests::stub_ssh;
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(
        "window::tests::remote_recovery_starts_on_a_lost_forward_after_the_first_frame",
        true,
        &replacements,
    );
    assert!(window.app.recoverable());
    window.lose();
    assert!(!window.app.exit_requested && window.app.error.is_none());
    assert!(window.app.sender.is_none() && window.app.messages.is_none());
    assert!(window.app.prepared.is_none());
    window.app.teardowns.join();
    assert!(window.fixture.reaped(), "the lost forward was not released");
    assert!(!window.fixture.socket().exists());
    // The last frame stays on screen under the overlay.
    assert_eq!(window.app.state.screen().cell(0, 0).character(), 'D');
    let expected = window.notice(&reconnecting_text("Attempt 1 \u{b7} next retry 0s"));
    assert_eq!(window.overlay(), Some(expected));
    let metrics = window.app.cache.metrics();
    let inset = 2 * metrics.stroke.max(2);
    let margins = window.app.padding_layout().margins;
    let target = (
        20 * metrics.width + inset + margins.right,
        3 * metrics.height + inset + margins.bottom,
    );
    let expected = notice_scene(
        Notice::Text("Stale host / work\nClose to stop\nInput discarded"),
        &mut window.app.cache,
        target,
        (0, 0),
        margins,
    );
    assert_eq!(window.app.switch_overlay(target, (0, 0)), Some(expected));
    window.finish();

    // Without a way to replace the forward, or before the first frame, a loss stays fatal.
    let mut app = switch_app(CliArgs::default());
    assert!(!app.recoverable(), "a local attachment");
    app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    assert!(!app.recoverable(), "a forward without Reattach");
    app.recovery = Some(Recovery::new("host".into(), replacements.reattach()));
    assert!(app.recoverable());
    app.connection_geometry.received_frame = false;
    assert!(!app.recoverable(), "a loss before the first frame");
    app.lose_connection("lost".into(), Instant::now());
    assert!(!app.recovering());
}

#[cfg(unix)]
#[test]
fn remote_recovery_duration_limited_capture_ends_on_loss() {
    if crate::prepared_tests::stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach_with_duration(
        "window::tests::remote_recovery_duration_limited_capture_ends_on_loss",
        false,
        &replacements,
        Some(60),
    );
    assert_eq!(window.app.write_timeout, None);
    drop(window.peer.take());
    window.pump("the capture to exit on loss", |app| app.exit_requested);
    assert!(window.app.error.as_ref().is_some_and(connection_lost));
    assert!(replacements.names.lock().unwrap().is_empty());
    window.finish();
}

/// Recovery reattaches to the renamed session at the grid measured offline, renegotiates and
/// adopts only after a full first repaint. Input while recovering, including Esc while the
/// attempt is staged, reaches neither connection, and Esc does not abort the attempt.
#[cfg(unix)]
#[test]
fn remote_recovery_adopts_a_replacement_after_its_full_first_repaint() {
    use crate::prepared_tests::stub_ssh;
    if stub_ssh() {
        return;
    }
    check_recovery_presentation(None);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a graphical desktop"]
fn remote_recovery_gates_input_until_buffer_swap() {
    use winit::platform::wayland::EventLoopBuilderExtWayland;

    struct GraphicalCheck;
    impl ApplicationHandler for GraphicalCheck {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            check_recovery_presentation(Some(event_loop));
            event_loop.exit();
        }

        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }
    EventLoop::builder()
        .with_any_thread(true)
        .build()
        .unwrap()
        .run_app(&mut GraphicalCheck)
        .unwrap();
}

#[cfg(unix)]
fn check_recovery_presentation(event_loop: Option<&ActiveEventLoop>) {
    use crate::prepared_tests::{Fixture, Mode};
    use winit::keyboard::KeyCode;
    use yinz_types::data::BareKey;
    const TEST: &str =
        "window::tests::remote_recovery_adopts_a_replacement_after_its_full_first_repaint";
    let replacements = Replacements::default();
    let (_root, paths) = own_paths();
    let (mut window, _) =
        RemoteWindow::attach_configured(TEST, true, &replacements, |app| app.paths = paths);
    let key = |app: &mut App, physical, logical, state, repeat| {
        app.dispatch_key(
            PhysicalKey::Code(physical),
            state,
            false,
            repeat,
            &keyboard::Press::new(Key::Named(logical), ModifiersState::empty()),
            Instant::now(),
        )
        .unwrap();
    };
    let enter = |app: &mut App, repeat| {
        key(
            app,
            KeyCode::Enter,
            NamedKey::Enter,
            ElementState::Pressed,
            repeat,
        );
    };
    let backspace = |app: &mut App, state, repeat| {
        key(app, KeyCode::Backspace, NamedKey::Backspace, state, repeat);
    };
    enter(&mut window.app, false);
    assert!(matches!(
        window.peer.as_mut().unwrap().recv(),
        ClientToServerMsg::Key { key, .. } if key.bare_key == BareKey::Enter
    ));
    window
        .app
        .handle_message(
            ServerToClientMsg::RenamedSession {
                name: "renamed".into(),
            },
            || panic!(),
        )
        .unwrap();
    window.app.buttons.0 = true; // A drag was in progress on the original connection.
    window.lose();
    // Recovery first sees Enter as a repeat, and Backspace as a fresh press.
    enter(&mut window.app, true);
    backspace(&mut window.app, ElementState::Pressed, false);
    if let Some(event_loop) = event_loop {
        window.app.open(event_loop).unwrap();
        window.app.draw().unwrap(); // Present the recovery overlay on this surface.
    }
    let offline = window.app.live_geometry().unwrap().unwrap_or(Geometry {
        cell: SizeInPixels {
            width: 8,
            height: 16,
        },
        grid: Size { rows: 3, cols: 20 },
    });
    window.app.publish_geometry(offline).unwrap();
    let typed = |window: &mut RemoteWindow| {
        window.press(Key::Character("o".into()), ModifiersState::empty(), false);
        window.press(Key::Named(NamedKey::Escape), ModifiersState::empty(), false);
        window.press(Key::Named(NamedKey::Escape), ModifiersState::empty(), true);
        window.press(Key::Character("c".into()), ModifiersState::CONTROL, false);
        let zoom = window.app.zoom;
        window.press(
            Key::Character("+".into()),
            ModifiersState::CONTROL | ModifiersState::SHIFT,
            false,
        );
        assert_eq!(window.app.zoom, zoom);
        window.app.set_clipboard("offline paste".into());
        window.app.paste().unwrap();
    };
    typed(&mut window);
    let (replacement, prepared) = Fixture::start(TEST, Mode::Relay);
    let replacement_socket = prepared.socket().to_owned();
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let pending = window
        .app
        .pending_switch
        .as_ref()
        .expect("a staged attempt");
    assert!(pending.attempt.is_some());
    let deadline = pending.deadline;
    let mut peer = RemotePeer::new(replacement.accept_peer());
    let opening = peer.opened_assets(&window.app.paints);
    assert_eq!(opening.terminal_window_size, offline.grid);
    assert_eq!(opening.over_ssh, Some(true));
    assert!(opening.supports_session_requests);
    assert_eq!(*replacements.names.lock().unwrap(), ["renamed"]);
    window.pump("the attempt to open", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| pending.opening.is_none())
    });
    // A staged attempt reads as recovery, never as a switch, and Esc leaves it staged.
    assert_eq!(
        window
            .app
            .recovery_overlay(deadline - Duration::from_millis(29_500))
            .map(|notice| notice.text(100, 12))
            .as_deref(),
        Some(
            reconnecting_text("Attempt 1 \u{b7} connecting (30s left)")
                .replace("host / work", "host / renamed")
                .as_str()
        )
    );
    let switching = notice_scene(
        Notice::Pending {
            destination: NamedSession {
                host: None,
                session: "renamed",
            },
            input_source: Some(NamedSession {
                host: Some("host"),
                session: "renamed",
            }),
        },
        &mut window.app.cache,
        (768, 384),
        (0, 0),
        crate::render::scene::Margins::default(),
    );
    assert!(window.overlay().is_some_and(|overlay| overlay != switching));
    typed(&mut window);
    assert!(
        window.app.pending_switch.is_some(),
        "Esc aborted the attempt"
    );
    peer.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    window.pump("the replacement's offer", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
    });
    peer.select();
    window.pump("the selection", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Selected(..)))
    });
    typed(&mut window);
    let mouse = |window: &mut RemoteWindow, button, state| {
        window
            .app
            .event(
                WindowEvent::MouseInput {
                    device_id: winit::event::DeviceId::dummy(),
                    button,
                    state,
                },
                || panic!("mouse input ended recovery"),
            )
            .unwrap();
    };
    mouse(&mut window, MouseButton::Right, ElementState::Pressed);
    assert_eq!(window.app.buttons, (false, false, false));
    peer.send(ServerToClientMsg::RenamedSession {
        name: "during-repaint".into(),
    });
    peer.send(destination_frame());
    window.pump("the adoption", |app| !app.recovering());
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    ));
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::RenderFrameAck { seq: 9 }
    ));
    let ClientToServerMsg::TerminalPixelDimensions { pixel_dimensions } = peer.recv() else {
        panic!("the replacement did not learn the cell size");
    };
    assert_eq!(pixel_dimensions.character_cell_size, Some(offline.cell));
    assert_eq!(pixel_dimensions.text_area_grid_size, Some(offline.grid));
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::TerminalResize { new_size } if new_size == offline.grid
    ));
    assert_eq!(window.app.session_label(), "during-repaint");
    assert!(window.app.pending_switch.is_none());
    assert!(window.overlay().is_none());
    assert!(window.app.state.sixels().chunks().next().is_some());
    assert!(matches!(
        &window.app.endpoint,
        session::Endpoint::Forwarded(Some(host)) if host == "host"
    ));
    assert_eq!(
        window
            .app
            .prepared
            .as_ref()
            .map(|prepared| prepared.socket()),
        Some(replacement_socket.as_path())
    );
    assert_eq!(window.app.connection_geometry.reported, Some(offline));
    // Adoption scheduled a redraw. Input still belongs to the screen last presented.
    if event_loop.is_none() {
        window.app.draw().unwrap(); // No drawable, so the gate must stay closed.
    }
    typed(&mut window);
    backspace(&mut window.app, ElementState::Pressed, true);
    mouse(&mut window, MouseButton::Middle, ElementState::Pressed);
    if event_loop.is_some() {
        window.app.draw().unwrap(); // Swap in the replacement on the same surface.
    } else {
        window.app.recovery_frame_presented(Instant::now());
    }
    enter(&mut window.app, true);
    backspace(&mut window.app, ElementState::Pressed, true);
    backspace(&mut window.app, ElementState::Released, false);
    assert!(!window
        .app
        .overlay_consumed_keys
        .contains(&PhysicalKey::Code(KeyCode::Backspace)));
    // Even releases of buttons pressed while the overlay was visible are discarded.
    mouse(&mut window, MouseButton::Middle, ElementState::Released);
    mouse(&mut window, MouseButton::Left, ElementState::Released);
    mouse(&mut window, MouseButton::Right, ElementState::Released);
    window.press(Key::Character("x".into()), ModifiersState::empty(), false);
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::Key { key, .. } if key.bare_key == BareKey::Char('x')
    ));
    // A genuine new press resumes normal input even if focus changes hid the release.
    enter(&mut window.app, false);
    enter(&mut window.app, true);
    backspace(&mut window.app, ElementState::Pressed, false);
    for expected in [BareKey::Enter, BareKey::Enter, BareKey::Backspace] {
        assert!(matches!(
            peer.recv(),
            ClientToServerMsg::Key { key, .. } if key.bare_key == expected
        ));
    }
    window.finish();
    assert!(
        replacement.reaped(),
        "the adopted forward outlived the window"
    );
}

#[cfg(unix)]
#[test]
fn remote_recovery_publishes_the_palette_from_a_staged_reload() {
    check_recovery_palette(true);
}

#[cfg(unix)]
#[test]
fn remote_recovery_publishes_the_palette_after_adoption_before_presentation() {
    check_recovery_palette(false);
}

#[cfg(unix)]
fn lose_initial_frame_ack(app: &mut App) {
    app.connection_geometry.received_frame = false;
    app.handshake = session::Handshake::Selected(Default::default(), None);
    let (sender, peer) = switch_peer();
    app.sender = Some(sender);
    let (queued, messages) = reader_queue();
    app.messages = Some(messages);
    drop(peer);
    queued.send(Ok(destination_frame())).unwrap();
    let id = app.connection_id;
    deliver_wake(app, id);
    assert_eq!(app.state.screen().cell(0, 0).character(), 'D');
    assert!(app.recovering());
    assert!(app.error.is_none() && app.startup_error.is_none() && !app.exit_requested);
}

#[cfg(unix)]
fn check_recovery_palette(reload_before_frame: bool) {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.kdl");
    let mut colors = String::from("foreground 1 2 3; background 4 5 6; ");
    for name in yinz_types::style::TerminalTheme::ANSI_NAMES {
        colors.push_str(&format!("{name} 10 20 30; "));
    }
    std::fs::write(&config, format!(
        "theme \"reloaded\"\nterminal {{ system_fonts false; }}\nthemes {{ reloaded {{ terminal {{ {colors} }}; }}; }}"
    )).unwrap();
    let mut app = switch_app(CliArgs {
        config: Some(config),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    });
    app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    app.recovery = Some(Recovery::new(
        "host".into(),
        Replacements::default().reattach(),
    ));
    lose_initial_frame_ack(&mut app);
    let now = Instant::now();
    app.recovery_tick(now, SystemTime::now());

    let (sender, mut peer) = switch_peer();
    let pending = app.pending_switch.as_mut().unwrap();
    assert_eq!(pending.destination, "source");
    let id = pending.id;
    let (queued, messages) = reader_queue();
    pending.messages = messages;
    pending.opening = None;
    pending.sender = Some(sender);
    pending.handshake = session::Handshake::Selected(Default::default(), None);
    let initial = app.paints;
    let reload = ServerToClientMsg::ConfigFileUpdated;
    let messages = if reload_before_frame {
        [reload, destination_frame()]
    } else {
        [destination_frame(), reload]
    };
    for message in messages {
        queued.send(Ok(message)).unwrap();
    }
    let expected = Paints {
        foreground: [1, 2, 3],
        background: [4, 5, 6],
        ansi: [[10, 20, 30]; 16],
        cursor: None,
    };
    // Drain concurrently so the full register table can cross a small socket buffer.
    let received = std::thread::spawn(move || {
        peer.set_recv_timeout(Some(yinz_test_support::default_timeout()))
            .unwrap();
        for message in [
            ClientToServerMsg::HostTerminalFocusChanged { focused: true },
            ClientToServerMsg::RenderFrameAck { seq: 9 },
            ClientToServerMsg::HostTerminalShown { focused: true },
        ]
        .into_iter()
        .chain(crate::emulation::palette::seed_messages(&expected))
        {
            assert_eq!(peer.recv_client_msg().msg().unwrap().0, message);
        }
        assert!(matches!(
            peer.recv_client_msg().msg().unwrap().0,
            ClientToServerMsg::Key { key, .. } if key.bare_key == yinz_types::data::BareKey::Char('x')
        ));
    });
    deliver_wake(&mut app, id);
    assert_eq!(app.paints, initial);
    deliver_wake(&mut app, id);
    assert_eq!(app.connection_id, id);
    assert_eq!(app.paints, expected);
    // An identical reload and offline input add nothing to the peer's message stream.
    app.handle_message(ServerToClientMsg::ConfigFileUpdated, || panic!())
        .unwrap();
    let press = |app: &mut App, ch: &str| {
        app.key_pressed(
            &keyboard::Press::new(Key::Character(ch.into()), ModifiersState::empty()),
            false,
        )
        .unwrap();
    };
    assert!(app.recovery_blocks_input());
    press(&mut app, "o");
    app.set_clipboard("offline paste".into());
    app.paste().unwrap();
    app.recovery_frame_presented(Instant::now());
    press(&mut app, "x");
    received.join().unwrap();
}

#[cfg(unix)]
#[test]
fn remote_recovery_retries_an_incomplete_envelope_on_close() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use std::io::Write;
    const TEST: &str = "window::tests::remote_recovery_retries_an_incomplete_envelope_on_close";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    let (replacement, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let mut peer = replacement.accept_peer();
    peer.write_all(&[4, 0, 0, 0, 1]).unwrap();
    peer.shutdown(std::net::Shutdown::Write).unwrap();
    window.pump("the truncated envelope to end in EOF", |app| {
        app.pending_switch.is_none()
    });
    assert!(!window.app.exit_requested && window.app.error.is_none());
    window.app.teardowns.join();
    assert!(replacement.reaped() && !replacement.socket().exists());
    let recovery = window.app.recovery.as_ref().unwrap();
    let retry = recovery.reconnecting.as_ref().unwrap().next_retry.unwrap();
    window.tick(retry);
    assert!(window.app.pending_switch.is_some());
    assert_eq!(window.app.recovery.as_ref().unwrap().attempt_number, 2);
    window.finish();
}

#[cfg(unix)]
#[test]
fn remote_recovery_keeps_a_published_malformed_result_during_retirement() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use std::io::Write;
    const TEST: &str =
        "window::tests::remote_recovery_keeps_a_published_malformed_result_during_retirement";
    if stub_ssh() {
        return;
    }
    for (transition, show_errors) in [
        ("timer", true),
        ("pending wake", false),
        ("staged write", true),
        ("earlier exit", true),
        ("claimed cancel", true),
    ] {
        let replacements = Replacements::default();
        let mut window = RemoteWindow::attach(TEST, show_errors, &replacements);
        window.lose();
        let (replacement, prepared) = Fixture::start(TEST, Mode::Relay);
        replacements.push(Ok(prepared));
        window.tick(Instant::now());
        let stream = replacement.accept_peer();
        let mut raw = stream.try_clone().unwrap();
        let mut peer = RemotePeer::new(stream);
        peer.opened(&window.app.paints);
        let id = window.app.pending_switch.as_ref().unwrap().id;
        window.pump("opening publication", |app| {
            app.pending_switch.as_ref().unwrap().opening.is_none()
        });
        let earlier = match transition {
            "earlier exit" => ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            },
            "staged write" => advertisement(Some(yinz_types::render_negotiation::REVISION)),
            _ => ServerToClientMsg::RenamedSession {
                name: "renamed".into(),
            },
        };
        peer.send(earlier);
        assert_eq!(
            window
                .wakes
                .recv_timeout(yinz_test_support::default_timeout()),
            Ok(id)
        );
        raw.write_all(&0u32.to_le_bytes()).unwrap();
        // The reader sent this wake only after enqueuing the malformed result.
        assert_eq!(
            window
                .wakes
                .recv_timeout(yinz_test_support::default_timeout()),
            Ok(id)
        );
        let now = Instant::now();
        if transition == "staged write" {
            let pending = window.app.pending_switch.as_ref().unwrap();
            pending
                .sender
                .as_ref()
                .unwrap()
                .0
                .lock()
                .unwrap()
                .shutdown()
                .unwrap();
            deliver_wake(&mut window.app, id);
        } else {
            window.app.pending_switch.as_mut().unwrap().deadline = now;
            if transition == "claimed cancel" {
                window.attachment.cancel(143);
            }
            if transition == "pending wake" {
                deliver_wake(&mut window.app, id);
            } else {
                window.tick(now);
            }
        }
        match transition {
            "earlier exit" => assert!(window.app.exit_requested && window.app.error.is_none()),
            "claimed cancel" => {
                assert_eq!(window.app.cancelled, Some(143));
                assert!(window.app.exit_requested && window.app.error.is_none());
            },
            _ => {
                assert_stopped(
                    &window.app,
                    show_errors,
                    "Malformed native attachment message",
                );
                assert!(window
                    .app
                    .error
                    .as_ref()
                    .unwrap()
                    .is::<MalformedAttachment>());
                if transition != "staged write" {
                    assert_eq!(window.app.session_label(), "renamed");
                }
            },
        }
        window.app.teardowns.join();
        assert!(replacement.reaped() && !replacement.socket().exists());
        deliver_wake(&mut window.app, id);
        window.tick(now + FIRST_FRAME_TIMEOUT);
        assert!(window.app.pending_switch.is_none());
        assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
        window.finish();
    }
}

#[cfg(unix)]
fn lose_with_queued_malformed(
    app: &mut App,
    peer: &mut RemotePeer,
    wakes: &Receiver<u64>,
    suspend: bool,
) {
    use std::io::Write;
    peer.send(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    peer.raw.write_all(&0u32.to_le_bytes()).unwrap();
    let id = app.connection_id;
    for _ in 0..2 {
        assert_eq!(
            wakes.recv_timeout(yinz_test_support::default_timeout()),
            Ok(id)
        );
    }
    let now = Instant::now();
    if suspend {
        let wall = SystemTime::now();
        app.sample_suspend(now, wall);
        app.sample_suspend(now, wall + Duration::from_secs(6));
    } else {
        app.sender
            .as_ref()
            .unwrap()
            .0
            .lock()
            .unwrap()
            .shutdown()
            .unwrap();
        app.send(ClientToServerMsg::Paste("write loss".into()))
            .unwrap();
        assert!(app.lost.borrow().is_some());
        app.take_write_loss(now);
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_keeps_an_active_malformed_result_across_suspend_or_write_loss() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str =
        "window::tests::remote_recovery_keeps_an_active_malformed_result_across_suspend_or_write_loss";
    if stub_ssh() {
        return;
    }
    for suspend in [true, false] {
        let replacements = Replacements::default();
        let mut window = RemoteWindow::attach(TEST, suspend, &replacements);
        let id = window.app.connection_id;
        lose_with_queued_malformed(
            &mut window.app,
            window.peer.as_mut().unwrap(),
            &window.wakes,
            suspend,
        );
        assert_stopped(&window.app, suspend, "Malformed native attachment message");
        assert_eq!(window.app.session_label(), "renamed");
        window.app.teardowns.join();
        assert!(window.fixture.reaped() && !window.fixture.socket().exists());
        deliver_wake(&mut window.app, id);
        window.tick(Instant::now() + FIRST_FRAME_TIMEOUT);
        assert!(replacements.names.lock().unwrap().is_empty());
        window.finish();
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_shows_an_oversized_length_in_an_active_or_staged_attachment() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use std::io::Write;
    const TEST: &str =
        "window::tests::remote_recovery_shows_an_oversized_length_in_an_active_or_staged_attachment";
    if stub_ssh() {
        return;
    }
    let length = ((yinz_ipc::MAX_IPC_FRAME_LEN + 1) as u32).to_le_bytes();
    for staged in [false, true] {
        let replacements = Replacements::default();
        let mut window = RemoteWindow::attach(TEST, true, &replacements);
        let replacement = if staged {
            window.lose();
            let (fixture, prepared) = Fixture::start(TEST, Mode::Relay);
            replacements.push(Ok(prepared));
            window.tick(Instant::now());
            let mut peer = RemotePeer::new(fixture.accept_peer());
            peer.opened(&window.app.paints);
            peer.raw.write_all(&length).unwrap();
            Some((fixture, peer))
        } else {
            window
                .peer
                .as_mut()
                .unwrap()
                .raw
                .write_all(&length)
                .unwrap();
            None
        };
        window.pump("the oversized length diagnostic", |app| {
            app.startup_error.is_some()
        });
        let cause = format!("over the {} byte limit", yinz_ipc::MAX_IPC_FRAME_LEN);
        assert_stopped(&window.app, true, &cause);
        let error = window.app.error.as_ref().unwrap();
        assert!(error.is::<MalformedAttachment>());
        assert!(error.root_cause().is::<yinz_ipc::ipc::OversizedIpcFrame>());
        let fixture = replacement
            .as_ref()
            .map_or(&window.fixture, |(fixture, _)| fixture);
        window.app.teardowns.join();
        assert!(fixture.reaped() && !fixture.socket().exists());
        window.tick(Instant::now() + FIRST_FRAME_TIMEOUT);
        assert_eq!(
            replacements.names.lock().unwrap().len(),
            usize::from(staged)
        );
        window.finish();
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_retirement_excludes_a_reader_waiting_for_space() {
    use super::recovery::RecoveryEvent;
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use std::io::Write;
    const TEST: &str =
        "window::tests::remote_recovery_retirement_excludes_a_reader_waiting_for_space";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    let (observe, observations) = mpsc::channel();
    window.app.recovery_observer = Some(Arc::new(move |event| {
        let _ = observe.send(event);
    }));
    let (forward, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let mut peer = RemotePeer::new(forward.accept_peer());
    peer.opened(&window.app.paints);
    window.pump("the staged connection", |app| {
        app.pending_switch.as_ref().unwrap().opening.is_none()
    });
    let pending = window.app.pending_switch.as_ref().unwrap();
    let id = pending.id;
    let deadline = pending.deadline;
    peer.send(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    peer.send(ServerToClientMsg::SetMouseMode { enabled: true });
    peer.raw.write_all(&0u32.to_le_bytes()).unwrap();
    // Leave the queued outcomes in place with the malformed frame waiting for a slot.
    let timeout = yinz_test_support::default_timeout();
    assert_eq!(
        observations.recv_timeout(timeout),
        Ok(RecoveryEvent::ReaderWaitingForSpace(id))
    );
    for _ in 0..READER_QUEUE_CAPACITY {
        assert_eq!(window.wakes.recv_timeout(timeout), Ok(id));
    }
    window.tick(deadline);
    assert!(window.app.pending_switch.is_none());
    assert!(window.app.recovering() && window.app.error.is_none());
    assert_eq!(window.app.session_label(), "renamed");
    window.app.teardowns.join();
    assert!(forward.reaped() && !forward.socket().exists());
    let completed = [
        observations.recv_timeout(timeout).unwrap(),
        observations.recv_timeout(timeout).unwrap(),
        observations.recv_timeout(timeout).unwrap(),
    ];
    assert!(completed.contains(&RecoveryEvent::ReaderFinished(id)));
    assert!(completed.contains(&RecoveryEvent::TearingDown));
    assert!(completed.contains(&RecoveryEvent::WorkerJoined(id)));
    assert_eq!(window.wakes.try_recv(), Err(mpsc::TryRecvError::Empty));
    deliver_wake(&mut window.app, id);
    assert!(window.app.recovering() && window.app.error.is_none());
    window.finish();
}

#[test]
fn remote_recovery_retirement_closes_admission_even_with_a_free_slot() {
    let (reader, messages) = reader_queue();
    reader
        .send(Ok(ServerToClientMsg::RenamedSession {
            name: "already queued".into(),
        }))
        .unwrap();
    let admitted = messages.retire();
    assert!(reader.send(Err(MalformedAttachment.into())).is_err());
    assert_eq!(admitted.len(), 1);
    assert!(matches!(
        &admitted[0],
        Ok(ServerToClientMsg::RenamedSession { name }) if name.as_str() == "already queued"
    ));
}

#[cfg(unix)]
#[test]
fn remote_recovery_keeps_a_published_opening_error_at_expiry() {
    use crate::prepared_tests::stub_ssh;
    use yinz_client::remote_failure::{BootstrapCategory, BootstrapError};
    const TEST: &str = "window::tests::remote_recovery_keeps_a_published_opening_error_at_expiry";
    if stub_ssh() {
        return;
    }
    for show_errors in [true, false] {
        for timer_first in [true, false] {
            let replacements = Replacements::default();
            let mut window = RemoteWindow::attach(TEST, show_errors, &replacements);
            window.lose();
            replacements.push(Err(BootstrapError {
                category: BootstrapCategory::Permission,
                diagnostic: anyhow!("the host rejected our credentials"),
            }
            .into()));
            window.tick(Instant::now());
            let pending = window.app.pending_switch.as_mut().unwrap();
            let id = pending.id;
            assert_eq!(
                window
                    .wakes
                    .recv_timeout(yinz_test_support::default_timeout()),
                Ok(id)
            );
            // The worker published its result before this wake. Leave the result in its slot.
            let now = Instant::now();
            pending.deadline = now;
            if timer_first {
                window.tick(now);
            } else {
                deliver_wake(&mut window.app, id);
            }
            assert_stopped(
                &window.app,
                show_errors,
                "the host rejected our credentials",
            );
            assert!(window.app.error.as_ref().unwrap().is::<BootstrapError>());
            deliver_wake(&mut window.app, id);
            window.tick(now + FIRST_FRAME_TIMEOUT);
            assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
            window.finish();
        }
    }
}

/// The session can detach this client before or after the replacement's first frame.
#[cfg(unix)]
#[test]
fn remote_recovery_honors_server_exit_on_either_side_of_adoption() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str =
        "window::tests::remote_recovery_honors_server_exit_on_either_side_of_adoption";
    if stub_ssh() {
        return;
    }
    for adopted in [false, true] {
        for (reason, show_errors) in [
            (ExitReason::KickedByHost, true),
            (ExitReason::Normal, true),
            (ExitReason::Disconnect, true),
            (
                ExitReason::Error("operator ended the attachment".into()),
                true,
            ),
            (
                ExitReason::Error("operator ended the attachment".into()),
                false,
            ),
        ] {
            let replacements = Replacements::default();
            let mut window = RemoteWindow::attach(TEST, show_errors, &replacements);
            window.lose();
            let (replacement, prepared) = Fixture::start(TEST, Mode::Relay);
            replacements.push(Ok(prepared));
            window.tick(Instant::now());
            let mut peer = RemotePeer::new(replacement.accept_peer());
            peer.opened(&window.app.paints);
            if adopted {
                peer.send(advertisement(Some(
                    yinz_types::render_negotiation::REVISION,
                )));
                window.pump("the replacement's offer", |app| {
                    app.pending_switch.as_ref().is_some_and(|pending| {
                        matches!(pending.handshake, session::Handshake::Offered(..))
                    })
                });
                peer.select();
                peer.send(destination_frame());
                window.pump("the replacement's first frame", |app| !app.recovering());
            }
            peer.send(ServerToClientMsg::Exit {
                exit_reason: reason.clone(),
            });
            window.pump("the server exit", |app| app.recovery.is_none());
            assert!(!window.app.recovering() && window.app.pending_switch.is_none());
            match reason {
                ExitReason::Error(message) => {
                    assert_stopped(&window.app, show_errors, &message);
                },
                _ => {
                    assert!(window.app.exit_requested);
                    assert!(window.app.error.is_none() && window.app.cancelled.is_none());
                },
            }
            assert!(replacement.reaped() && !replacement.socket().exists());
            assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
            window.finish();
        }
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_honors_a_queued_exit_when_the_final_frame_ack_fails() {
    for had_frame in [false, true] {
        for reason in [
            ExitReason::KickedByHost,
            ExitReason::Normal,
            ExitReason::Disconnect,
            ExitReason::Error("operator ended the attachment".into()),
        ] {
            let (mut app, peer, queued) = connection_lost_app(true);
            app.connection_geometry.received_frame = had_frame;
            app.handshake = session::Handshake::Selected(Default::default(), None);
            app.recovery = Some(Recovery::new(
                "build host".into(),
                Replacements::default().reattach(),
            ));
            queued.send(Ok(destination_frame())).unwrap();
            queued
                .send(Ok(ServerToClientMsg::Exit {
                    exit_reason: reason.clone(),
                }))
                .unwrap();
            drop(peer);
            let frame = receive_message(app.messages.as_ref()).unwrap().unwrap();
            app.handle_message(frame, || panic!("unexpected exit on frame"))
                .unwrap();
            assert!(app.lost.borrow().is_some(), "the final ACK must fail");
            app.recovery_tick(Instant::now(), SystemTime::now());
            assert_eq!(app.exit_requested, !matches!(reason, ExitReason::Error(_)));
            assert!(!app.recovering() && app.pending_switch.is_none());
            match reason {
                ExitReason::Error(message) => assert_eq!(app.error.unwrap().to_string(), message),
                _ => assert!(app.error.is_none()),
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_honors_a_queued_exit_when_staged_confirmation_fails() {
    for (message, reason) in [
        (destination_frame(), ExitReason::KickedByHost),
        (destination_frame(), ExitReason::Normal),
        (
            advertisement(Some(yinz_types::render_negotiation::REVISION)),
            ExitReason::KickedByHost,
        ),
    ] {
        let (mut app, _active_peer, _active_queue) = connection_lost_app(true);
        let replacements = Replacements::default();
        app.recovery = Some(Recovery::new("build host".into(), replacements.reattach()));
        let now = Instant::now();
        app.lose_connection("lost".into(), now);
        app.recovery_tick(now, SystemTime::now());

        let pending = app.pending_switch.as_mut().unwrap();
        let id = pending.id;
        let (sender, peer) = switch_peer();
        pending.opening = None;
        pending.sender = Some(sender);
        if matches!(&message, ServerToClientMsg::RenderFrame { .. }) {
            pending.handshake = session::Handshake::Selected(Default::default(), None);
        }
        let (queued, messages) = reader_queue();
        pending.messages = messages;
        queued.send(Ok(message)).unwrap();
        queued
            .send(Ok(ServerToClientMsg::Exit {
                exit_reason: reason,
            }))
            .unwrap();
        drop(peer);

        deliver_wake(&mut app, id);
        assert!(app.exit_requested && app.error.is_none());
        assert!(app.pending_switch.is_none() && app.sender.is_none());
        app.recovery_tick(now + FIRST_FRAME_TIMEOUT, SystemTime::now());
        assert!(app.pending_switch.is_none());
        assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_honors_queued_rename_and_exit_at_the_attempt_deadline() {
    use yinz_types::session_destination::{Bookmark, Destination, SwitchRequest};
    let (mut app, _peer, _queue) = connection_lost_app(true);
    let (_root, paths) = own_paths();
    app.paths = paths;
    app.endpoint = session::Endpoint::Forwarded(Some("box".into()));
    let replacements = Replacements::default();
    app.recovery = Some(Recovery::new("box".into(), replacements.reattach()));
    let bookmark = |name: &str| Bookmark {
        destination: Destination::Remote("box".into()),
        slot: 5,
        name: name.into(),
    };
    app.edit_bookmark(SwitchRequest::AssignBookmark {
        bookmark: bookmark("work"),
        expected: None,
    })
    .unwrap();
    let now = Instant::now();
    app.lose_connection("lost".into(), now);
    app.recovery_tick(now, SystemTime::now());

    let pending = app.pending_switch.as_mut().unwrap();
    let deadline = pending.deadline;
    let (queued, messages) = reader_queue();
    pending.messages = messages;
    queued
        .send(Ok(ServerToClientMsg::RenamedSession {
            name: "renamed".into(),
        }))
        .unwrap();
    queued
        .send(Ok(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Error("ended".into()),
        }))
        .unwrap();

    app.recovery_tick(deadline, SystemTime::now());
    assert_eq!(app.session_label(), "renamed");
    assert_eq!(
        bookmarks::load(app.paths.data_dir()).unwrap(),
        [bookmark("renamed")]
    );
    assert!(!app.exit_requested && app.recovery.is_none() && app.pending_switch.is_none());
    assert!(app.startup_error.as_ref().unwrap().contains("ended"));
    assert_eq!(app.error.unwrap().to_string(), "ended");
    assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
}

#[cfg(unix)]
#[test]
fn remote_recovery_preserves_queued_control_messages_across_suspend() {
    for exit in [false, true] {
        let (mut app, _peer, queued) = connection_lost_app(true);
        let replacements = Replacements::default();
        app.recovery = Some(Recovery::new("build host".into(), replacements.reattach()));
        let now = Instant::now();
        let wall = SystemTime::now();
        app.sample_suspend(now, wall);
        queued
            .send(Ok(ServerToClientMsg::RenamedSession {
                name: "renamed".into(),
            }))
            .unwrap();
        if exit {
            queued
                .send(Ok(ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Normal,
                }))
                .unwrap();
        }
        app.sample_suspend(now, wall + Duration::from_secs(6));
        assert_eq!(app.session_label(), "renamed");
        assert_eq!(app.exit_requested, exit);
        assert_eq!(app.recovering(), !exit);
        assert!(app.messages.is_none() && app.error.is_none());
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_reattaches_to_the_last_queued_name_after_a_failed_write() {
    let (mut app, peer, queued) = connection_lost_app(true);
    let replacements = Replacements::default();
    app.recovery = Some(Recovery::new("build host".into(), replacements.reattach()));
    let (wake, wakes) = mpsc::channel();
    app.wake_reader = Arc::new(move |id| wake.send(id).is_ok());
    for name in ["renamed-once", "renamed-twice"] {
        queued
            .send(Ok(ServerToClientMsg::RenamedSession { name: name.into() }))
            .unwrap();
    }
    drop(peer);
    app.send(ClientToServerMsg::Paste("uncertain".into()))
        .unwrap();
    assert!(app.lost.borrow().is_some());
    app.recovery_tick(Instant::now(), SystemTime::now());
    pump_wakes(&mut app, &wakes, "the reattach request", |app| {
        app.pending_switch.is_none()
    });
    assert_eq!(*replacements.names.lock().unwrap(), ["renamed-twice"]);
}

/// An attempt's opened result is announced before its reader's first message, and the wake
/// that takes the opened result also reads what already waits, so a prompt advertisement is
/// answered at once instead of stalling until the attempt deadline.
#[cfg(unix)]
#[test]
fn remote_recovery_reads_a_prompt_advertisement_with_the_opened_result() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str =
        "window::tests::remote_recovery_reads_a_prompt_advertisement_with_the_opened_result";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    let (replacement, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let id = window
        .app
        .pending_switch
        .as_ref()
        .expect("a staged attempt")
        .id;
    let mut peer = RemotePeer::new(replacement.accept_peer());
    peer.opened(&window.app.paints);
    peer.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    // Hold both wakes, the opened result's and the advertisement's, until both were posted.
    let limit = Instant::now() + yinz_test_support::default_timeout();
    let mut held = 0;
    while held < 2 {
        let wake = window
            .wakes
            .recv_timeout(limit.saturating_duration_since(Instant::now()))
            .expect("the attempt's wakes");
        held += usize::from(wake == id);
    }
    deliver_wake(&mut window.app, id);
    assert!(
        window
            .app
            .pending_switch
            .as_ref()
            .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..))),
        "the first wake left the advertisement unread"
    );
    // The second wake finds nothing more and changes nothing.
    deliver_wake(&mut window.app, id);
    assert!(window.app.recovering() && window.app.pending_switch.is_some());
    window.finish();
}

/// After a loss, late wakes, frames and exits of the lost connection, and a superseded attempt,
/// change nothing; the superseded attempt's forward is released and the next one scheduled.
/// Holds every teardown thread before it releases anything, until the gate opens.
#[cfg(unix)]
#[derive(Clone)]
struct TeardownGate(yinz_test_support::Watched<(usize, bool)>);

#[cfg(unix)]
impl TeardownGate {
    fn install(app: &mut App) -> Self {
        let gate = Self(yinz_test_support::Watched::new((0, false)));
        let held = gate.clone();
        app.recovery_observer = Some(Arc::new(move |event| {
            if event == recovery::RecoveryEvent::TearingDown {
                held.0.lock().0 += 1;
                held.wait("the gate to open", |(_, open)| *open);
            }
        }));
        gate
    }

    fn wait(&self, what: &str, done: impl Fn(&(usize, bool)) -> bool) {
        self.0
            .wait_until(what, yinz_test_support::default_timeout(), |state| {
                done(state).then_some(())
            });
    }

    fn open(&self) {
        self.0.lock().1 = true;
    }
}

/// A dead tunnel takes over a second to close. The window shows its overlay and schedules its
/// retry meanwhile, after a loss and after an attempt that expired or failed, and only the end of
/// the run waits.
#[cfg(unix)]
#[test]
fn remote_recovery_releases_forwards_off_the_window_thread() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str = "window::tests::remote_recovery_releases_forwards_off_the_window_thread";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    let gate = TeardownGate::install(&mut window.app);
    let assert_reconnecting = |window: &mut RemoteWindow, teardowns: usize| -> Instant {
        gate.wait("the teardown to start", |(started, _)| {
            *started == teardowns
        });
        assert!(window.app.recovering() && window.app.pending_switch.is_none());
        assert!(window.overlay().is_some());
        window
            .app
            .recovery
            .as_ref()
            .and_then(|recovery| recovery.reconnecting.as_ref()?.next_retry)
            .expect("the next attempt is scheduled")
    };
    window.lose();
    let mut retry = assert_reconnecting(&mut window, 1);
    assert!(window.fixture.alive() && window.fixture.socket().exists());

    let mut attempts = Vec::new();
    for expires in [true, false] {
        let (forward, prepared) = Fixture::start(TEST, Mode::Relay);
        replacements.push(Ok(prepared));
        window.tick(retry);
        let mut peer = RemotePeer::new(forward.accept_peer());
        peer.opened(&window.app.paints);
        window.pump("the attempt to open", |app| {
            app.pending_switch.as_ref().unwrap().opening.is_none()
        });
        if expires {
            let deadline = window.app.pending_switch.as_ref().unwrap().deadline;
            window.tick(deadline);
        } else {
            window
                .app
                .pending_failed(anyhow!("Broken pipe (os error 32)"), Instant::now());
        }
        retry = assert_reconnecting(&mut window, attempts.len() + 2);
        assert!(forward.alive() && forward.socket().exists());
        // The session heard the detach although the forward is still up.
        while !matches!(peer.recv(), ClientToServerMsg::ClientExited) {}
        attempts.push(forward);
    }

    let RemoteWindow {
        mut app,
        attachment,
        worker,
        fixture,
        ..
    } = window;
    let opener = {
        let (attachment, gate) = (attachment.clone(), gate.clone());
        std::thread::spawn(move || {
            // `finish_remote` begins with this.
            while !attachment
                .cancelled
                .load(std::sync::atomic::Ordering::Acquire)
            {
                std::thread::park_timeout(Duration::from_millis(1));
            }
            gate.open();
        })
    };
    app.finish_remote(&attachment, worker);
    for forward in attempts.iter().chain([&fixture]) {
        assert!(forward.reaped() && !forward.socket().exists());
    }
    opener.join().unwrap();
}

#[cfg(unix)]
#[test]
fn remote_recovery_ignores_stale_traffic_and_superseded_attempts() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str =
        "window::tests::remote_recovery_ignores_stale_traffic_and_superseded_attempts";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    // Traffic still queued from the old connection when a write fails.
    let (queued, messages) = reader_queue();
    queued.send(Ok(destination_frame())).unwrap();
    let old = window.app.connection_id;
    window.app.messages = Some(messages);
    let error = std::io::Error::from(std::io::ErrorKind::WouldBlock);
    window
        .app
        .write_failed(session::mark_send_failure(error.into()))
        .unwrap();
    // Nothing more is written once a loss is pending.
    window.app.send(ClientToServerMsg::ClientExited).unwrap();
    window.app.take_write_loss(Instant::now());
    assert!(window.app.recovering());
    window.app.teardowns.join();
    assert!(window.fixture.reaped());
    let before = window.app.state.screen().cell(0, 0).character();
    for _ in 0..3 {
        deliver_wake(&mut window.app, old);
    }
    assert!(
        queued
            .send(Ok(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            }))
            .is_err(),
        "an exit from the retired reader cannot reach the window"
    );
    assert!(!window.app.exit_requested && window.app.recovering());
    assert_eq!(window.app.state.screen().cell(0, 0).character(), before);

    let (superseded, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    let now = Instant::now();
    window.tick(now);
    let mut peer = RemotePeer::new(superseded.accept_peer());
    peer.opened(&window.app.paints);
    peer.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    window.pump("the replacement's offer", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
    });
    peer.select();
    // The name in a timeout message can look exactly like an SSH denial.
    let name = "administratively prohibited";
    peer.send(ServerToClientMsg::RenamedSession { name: name.into() });
    window.pump("the replacement's rename", |app| {
        app.args.session_name.as_deref() == Some(name)
    });
    let (id, deadline) = {
        let pending = window.app.pending_switch.as_ref().unwrap();
        assert_eq!(
            App::attempt_timeout(pending, pending.attempt.as_ref().unwrap()),
            "reconnect attempt 1 to host / administratively prohibited timed out after 30s while waiting for the first repaint"
        );
        (pending.id, pending.deadline)
    };
    window.tick(deadline);
    assert!(window.app.pending_switch.is_none());
    assert!(window.app.switch_notice.is_none());
    window.app.teardowns.join();
    assert!(
        superseded.reaped(),
        "the superseded attempt kept its forward"
    );
    assert!(!superseded.socket().exists());
    deliver_wake(&mut window.app, id);
    assert!(window.app.recovering() && window.app.sender.is_none());
    let reconnecting = window
        .app
        .recovery
        .as_ref()
        .and_then(|recovery| recovery.reconnecting.as_ref())
        .unwrap();
    let retry = reconnecting.next_retry.unwrap();
    assert!(retry >= deadline + Duration::from_millis(800));
    assert!(retry <= deadline + Duration::from_millis(1200));
    window.tick(retry);
    window.pump("the second attempt to finish", |app| {
        app.pending_switch.is_none()
    });
    assert_eq!(
        replacements.names.lock().unwrap().as_slice(),
        ["work", name]
    );
    window.finish();
}

/// Retryable failures follow the shared backoff with numbered attempts and no switch notice.
/// A minute of health resets the schedule.
#[cfg(unix)]
#[test]
fn remote_recovery_retries_with_the_shared_backoff() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str = "window::tests::remote_recovery_retries_with_the_shared_backoff";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    let next_retry = |window: &RemoteWindow| {
        window
            .app
            .recovery
            .as_ref()
            .and_then(|recovery| recovery.reconnecting.as_ref())
            .and_then(|reconnecting| reconnecting.next_retry)
    };
    let mut now = Instant::now();
    for (attempt, nominal) in [(1, 1u64), (2, 2), (3, 4)] {
        window.tick(now);
        assert!(window.app.pending_switch.is_some(), "attempt {attempt}");
        // The failure is scheduled from when it arrives.
        let failing = Instant::now();
        window.pump("the attempt to fail", |app| app.pending_switch.is_none());
        let failed = Instant::now();
        let retry = next_retry(&window).unwrap();
        assert!(
            retry >= failing + Duration::from_millis(nominal * 800),
            "attempt {attempt}"
        );
        assert!(
            retry <= failed + Duration::from_millis(nominal * 1200),
            "attempt {attempt}"
        );
        assert_eq!(
            window.app.recovery.as_ref().unwrap().attempt_number,
            attempt
        );
        assert!(window.app.switch_notice.is_none());
        assert_eq!(
            window
                .app
                .recovery_overlay(retry - Duration::from_millis(1500))
                .map(|notice| notice.text(100, 12))
                .as_deref(),
            Some(
                reconnecting_text(&format!("Attempt {} \u{b7} next retry 2s", attempt + 1))
                    .as_str()
            )
        );
        // Not yet due: nothing starts.
        window.tick(retry - Duration::from_millis(1));
        assert!(window.app.pending_switch.is_none());
        now = retry;
    }
    // A failed confirmation of the first frame takes the same route as every other failure.
    let (unconfirmed, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(now);
    let _peer = unconfirmed.accept_peer();
    window.pump("the attempt to open", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| pending.opening.is_none())
    });
    window.app.pending_failed(
        anyhow!("confirm destination connection: Broken pipe (os error 32)"),
        Instant::now(),
    );
    window.app.teardowns.join();
    assert!(unconfirmed.reaped());
    assert!(window.app.switch_notice.is_none());
    assert!(next_retry(&window).is_some());
    assert_eq!(window.app.recovery.as_ref().unwrap().attempt_number, 4);
    window.finish();

    // A minute of health starts the schedule over at attempt 1, immediately.
    let mut app = switch_app(CliArgs::default());
    app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    let mut recovery = Recovery::new("host".into(), replacements.reattach());
    recovery.attempt_number = 6;
    for _ in 0..6 {
        recovery.backoff.next_delay();
    }
    let now = Instant::now();
    recovery.healthy_since = Some(now - Duration::from_secs(60));
    app.recovery = Some(recovery);
    app.lose_connection("lost".into(), now);
    let recovery = app.recovery.as_ref().unwrap();
    assert_eq!(recovery.attempt_number, 0);
    assert_eq!(
        recovery.reconnecting.as_ref().unwrap().next_retry,
        Some(now)
    );
}

#[cfg(unix)]
fn assert_stopped(app: &App, show_errors: bool, cause: &str) {
    assert!(app.recovery.is_none() && app.pending_switch.is_none());
    assert!(app.sender.is_none() && app.prepared.is_none());
    assert_eq!(app.exit_requested, !show_errors);
    assert!(format!("{:#}", app.error.as_ref().unwrap()).contains(cause));
    if show_errors {
        let notice = app.startup_error.as_deref().unwrap();
        assert!(notice.contains(cause), "{notice}");
        assert!(notice.contains(app.session_label()), "{notice}");
        assert!(notice.contains("terminal --remote host"), "{notice}");
        assert!(
            notice.contains(&app.paths.log_file().display().to_string()),
            "{notice}"
        );
    } else {
        assert!(app.startup_error.is_none());
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_stops_on_a_partial_first_frame() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use yinz_types::structured_render::FrameBuilder;
    const TEST: &str = "window::tests::remote_recovery_stops_on_a_partial_first_frame";
    if stub_ssh() {
        return;
    }
    for show_errors in [true, false] {
        let replacements = Replacements::default();
        let mut window = RemoteWindow::attach(TEST, show_errors, &replacements);
        window.lose();
        let (partial, prepared) = Fixture::start(TEST, Mode::Relay);
        replacements.push(Ok(prepared));
        window.tick(Instant::now());
        let mut peer = RemotePeer::new(partial.accept_peer());
        peer.opened(&window.app.paints);
        peer.send(advertisement(Some(
            yinz_types::render_negotiation::REVISION,
        )));
        window.pump("the replacement's offer", |app| {
            app.pending_switch
                .as_ref()
                .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
        });
        peer.select();
        peer.send(ServerToClientMsg::RenamedSession {
            name: "renamed-before-failure".into(),
        });
        let mut frame = FrameBuilder::new(18, 2, 3);
        frame.set_full_repaint(false);
        peer.send(ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        });
        window.pump("the partial frame to fail", |app| {
            app.pending_switch.is_none()
        });
        window.app.teardowns.join();
        assert!(partial.reaped());
        assert!(window.app.switch_notice.is_none());
        assert_stopped(&window.app, show_errors, "full first frame");
        assert!(window.app.error.as_ref().unwrap().is::<FrameError>());
        assert_eq!(window.app.session_label(), "renamed-before-failure");
        window.finish();
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_stop_screen_waits_for_first_presentation_before_arming_escape() {
    let mut app = switch_app(Default::default());
    app.show_errors = true;
    app.recovery = Some(Recovery::new(
        "host".into(),
        Replacements::default().reattach(),
    ));
    app.stop_recovery(anyhow!("Permission denied"));
    let escape = Key::Named(NamedKey::Escape);
    let shown = Instant::now() + Duration::from_secs(10);
    let armed = shown + recovery::RECOVERY_CANCEL_ARMING;

    // A queued Esc arriving well after the failure still cannot dismiss an unseen screen.
    app.draw().unwrap(); // No surface to present to.
    app.startup_error_key(&escape, false, shown, || panic!("Esc before presentation"));
    app.recovery_frame_presented(shown);
    app.startup_error_key(&escape, false, armed - Duration::from_nanos(1), || {
        panic!("Esc before the diagnostic was visible for the arming period")
    });
    app.recovery_frame_presented(armed); // A redraw keeps the first presentation time.
    app.startup_error_key(&escape, true, armed, || panic!("held Esc"));
    let mut exited = false;
    app.startup_error_key(&escape, false, armed, || exited = true);
    assert!(exited);
}

#[cfg(unix)]
const SSH_DENIED: &str =
    "SSH bootstrap on host failed (exit status: 255): Permission denied (publickey).";

#[cfg(unix)]
#[test]
fn remote_recovery_stop_guidance_scrolls_through_wrapped_visible_rows() {
    let mut app = switch_app(CliArgs {
        config: Some("/team's config.kdl".into()),
        config_dir: Some("/team settings".into()),
        ..Default::default()
    });
    // Fix the displayed log path so the expected 40-column wrap is host-independent.
    let paths = yinz_runtime::PathInputs::for_root(std::path::Path::new("/test"));
    app.paths = Arc::new(yinz_runtime::RuntimePaths::resolve(&paths).unwrap());
    app.show_errors = true;
    app.recovery = Some(Recovery::new(
        "host".into(),
        Replacements::default().reattach(),
    ));
    app.stop_recovery(anyhow!(
        "{}{SSH_DENIED}",
        "debug1: trying public key\n".repeat(25)
    ));
    let notice = app.startup_error.clone().unwrap();
    assert!(notice.starts_with("Up/Down to scroll."));
    assert!(notice.contains(SSH_DENIED));
    assert!(notice.contains(r"yinz --config='/team'\''s config.kdl' --config-dir='/team settings' terminal --remote host -- source"));
    assert!(notice.ends_with(&format!("Details: {}", app.paths.log_file().display())));

    let columns = 40;
    let rows = 6;
    let lines: Vec<&str> = notice
        .lines()
        .flat_map(|line| {
            // These ASCII fixture lines each occupy one cell per character.
            line.as_bytes()
                .chunks(columns)
                .map(|chunk| std::str::from_utf8(chunk).unwrap())
        })
        .collect();
    let metrics = app.cache.metrics();
    let inset = 2 * metrics.stroke.max(2);
    let margins = app.padding_layout().margins;
    let target = (
        columns as u32 * metrics.width + inset + margins.right,
        rows as u32 * metrics.height + inset + margins.bottom,
    );
    let check_page = |app: &mut App, first: usize| {
        let expected = notice_scene(
            Notice::Text(&lines[first..first + rows].join("\n")),
            &mut app.cache,
            target,
            (0, 0),
            margins,
        );
        assert_eq!(
            app.switch_overlay(target, (0, 0)),
            Some(expected),
            "first row {first}"
        );
    };
    let key = |app: &mut App, key| {
        app.startup_error_key(&Key::Named(key), false, Instant::now(), || {
            panic!("scroll closed the window")
        })
    };
    let last = lines.len() - rows;
    check_page(&mut app, 0);
    key(&mut app, NamedKey::End);
    check_page(&mut app, last);
    key(&mut app, NamedKey::Home);
    for first in 0..last {
        check_page(&mut app, first);
        key(&mut app, NamedKey::ArrowDown);
    }
    key(&mut app, NamedKey::ArrowDown);
    check_page(&mut app, last);
    key(&mut app, NamedKey::ArrowUp);
    check_page(&mut app, last - 1);
}

/// Permanent failures, from the attempt or from the replacement's negotiation, stop recovery
/// with the diagnostic and release every forward.
#[cfg(unix)]
#[test]
fn remote_recovery_stops_on_permanent_failures() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use yinz_types::render_negotiation as caps;
    const TEST: &str = "window::tests::remote_recovery_stops_on_permanent_failures";
    if stub_ssh() {
        return;
    }
    let denied = SSH_DENIED;
    for show_errors in [true, false] {
        let replacements = Replacements::default();
        let mut window = RemoteWindow::attach(TEST, show_errors, &replacements);
        window
            .app
            .handle_message(
                ServerToClientMsg::RenamedSession {
                    name: "night's work".into(),
                },
                || panic!("a rename closed the window"),
            )
            .unwrap();
        window.lose();
        replacements.push(Err(anyhow!("{denied}")));
        window.tick(Instant::now());
        window.pump("the attempt to fail", |app| app.pending_switch.is_none());
        assert!(!window.app.recovering() && window.app.recovery.is_none());
        assert_eq!(format!("{:#}", window.app.error.as_ref().unwrap()), denied);
        if show_errors {
            assert!(!window.app.exit_requested);
            assert_eq!(window.app.error_title, "Yinz: stopped reconnecting");
            let notice = window.app.startup_error.as_deref().unwrap();
            assert!(notice.contains("Yinz stopped reconnecting to host / night's work."));
            assert!(
                notice.contains(r"yinz terminal --remote host -- 'night'\''s work'"),
                "{notice}"
            );
            assert!(notice.contains(denied), "{notice}");
            assert!(notice.contains(&window.app.paths.log_file().display().to_string()));
        } else {
            assert!(window.app.exit_requested && window.app.startup_error.is_none());
        }
        window.finish();
    }

    // A replacement refusing native rendering is a compatibility failure.
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, false, &replacements);
    window.lose();
    let (refusing, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let mut peer = RemotePeer::new(refusing.accept_peer());
    peer.opened(&window.app.paints);
    peer.send(advertisement(Some(caps::REVISION)));
    window.pump("the replacement's offer", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
    });
    let ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(_)) = peer.recv() else {
        panic!("expected the native offer");
    };
    peer.send(ServerToClientMsg::NativeRenderResult(
        caps::Decision::Rejected("unsupported".into()),
    ));
    window.pump("the refusal", |app| app.recovery.is_none());
    assert!(window.app.exit_requested);
    assert!(format!("{:#}", window.app.error.as_ref().unwrap())
        .contains("rejected native rendering: unsupported"));
    window.app.teardowns.join();
    assert!(
        refusing.reaped(),
        "the refused replacement kept its forward"
    );
    window.finish();
}

/// Every refused or incompatible native negotiation is permanent for recovery.
#[cfg(unix)]
#[test]
fn remote_recovery_classifies_refused_negotiation_as_permanent() {
    use yinz_client::remote_failure::{ConnectionFailure, FailureKind};
    use yinz_types::render_negotiation as caps;
    let endpoint = session::Endpoint::Forwarded(Some("host".into()));
    let deadline = Instant::now() + Duration::from_secs(5);
    let classify = |error: anyhow::Error| {
        ConnectionFailure::classify(error, &std::sync::atomic::AtomicBool::new(false)).kind
    };
    let offered = |sender: &Sender| {
        let mut handshake = session::Handshake::default();
        handshake
            .control(
                &advertisement(Some(caps::REVISION)),
                &endpoint,
                "work",
                sender,
                deadline,
                None,
            )
            .unwrap();
        handshake
    };
    let (sender, mut peer) = switch_peer();
    let sender = sender.0.clone();
    for advertised in [None, Some(caps::REVISION + 1)] {
        let error = session::Handshake::default()
            .control(
                &advertisement(advertised),
                &endpoint,
                "work",
                &sender,
                deadline,
                None,
            )
            .unwrap_err();
        assert_eq!(classify(error), FailureKind::Permanent, "{advertised:?}");
    }
    for decision in [
        caps::Decision::Rejected("unsupported".into()),
        caps::Decision::Withdrawn(0),
    ] {
        let error = offered(&sender)
            .control(
                &ServerToClientMsg::NativeRenderResult(decision),
                &endpoint,
                "work",
                &sender,
                deadline,
                None,
            )
            .unwrap_err();
        assert_eq!(classify(error), FailureKind::Permanent);
    }
    let mut handshake = offered(&sender);
    let Some((ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)), _)) =
        peer.recv_client_msg().msg()
    else {
        panic!("expected the native offer");
    };
    let agreement = offer.select(None).unwrap();
    handshake
        .control(
            &ServerToClientMsg::NativeRenderResult(caps::Decision::Selected(agreement)),
            &endpoint,
            "work",
            &sender,
            deadline,
            None,
        )
        .unwrap();
    let error = handshake
        .control(
            &ServerToClientMsg::NativeRenderResult(caps::Decision::Withdrawn(4)),
            &endpoint,
            "work",
            &sender,
            deadline,
            None,
        )
        .unwrap_err();
    assert_eq!(classify(error), FailureKind::Permanent);
    let mut unoffered = offered(&sender);
    let mut agreement = caps::Offer::reader(None).select(None).unwrap();
    agreement.media = caps::SHARED;
    let error = unoffered
        .control(
            &ServerToClientMsg::NativeRenderResult(caps::Decision::Selected(agreement)),
            &endpoint,
            "work",
            &sender,
            deadline,
            None,
        )
        .unwrap_err();
    assert_eq!(classify(error), FailureKind::Permanent);
}

/// Sleep loses a recoverable attachment; a throttled window, whose clocks advance alike, does
/// not.
#[cfg(unix)]
#[test]
fn remote_recovery_detects_suspend_but_not_throttling() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::remote_recovery_detects_suspend_but_not_throttling";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    let now = Instant::now();
    let wall = SystemTime::now();
    window.app.recovery_tick(now, wall);
    let throttled = Duration::from_secs(60);
    window.app.recovery_tick(now + throttled, wall + throttled);
    assert!(!window.app.recovering());
    assert!(window.app.sender.is_some() && window.app.prepared.is_some());
    assert!(window.fixture.alive());
    let later = now + throttled + Duration::from_millis(500);
    window
        .app
        .recovery_tick(later, wall + throttled + Duration::from_secs(30));
    assert!(window.app.recovering());
    assert!(window.app.sender.is_none());
    window.app.teardowns.join();
    assert!(window.fixture.reaped());
    window.finish();
}

/// A remote window over a stub tunnel, with its replacements.
#[cfg(unix)]
fn quic_window(test: &str, replacements: &Replacements) -> RemoteWindow {
    let mode = crate::prepared_tests::Mode::Tunnel;
    RemoteWindow::attach_over(mode, test, true, replacements, |_| {}).0
}

/// Run the loop's recovery work until `done`, without delivering any wake. Nothing announces a
/// tunnel's report, so the window polls for it as well.
#[cfg(unix)]
fn tick_until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let limit = Instant::now() + yinz_test_support::default_timeout();
    while !done(app) {
        assert!(Instant::now() < limit, "timed out waiting for {what}");
        app.recovery_tick(Instant::now(), SystemTime::now());
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

#[cfg(unix)]
fn out_of_contact_since(app: &App) -> Option<Instant> {
    app.recovery.as_ref().unwrap().silence.since()
}

#[cfg(unix)]
#[test]
fn quic_attachment_survives_a_suspend_that_loses_an_ssh_one() {
    use crate::prepared_tests::{stub_ssh, Mode};
    const TEST: &str = "window::tests::quic_attachment_survives_a_suspend_that_loses_an_ssh_one";
    if stub_ssh() {
        return;
    }
    for (mode, survives) in [(Mode::Tunnel, true), (Mode::Relay, false)] {
        let replacements = Replacements::default();
        let (mut window, _) = RemoteWindow::attach_over(mode, TEST, true, &replacements, |_| {});
        let socket = window.fixture.socket().to_owned();
        let (now, wall) = (Instant::now(), SystemTime::now());
        window.app.recovery_tick(now, wall);
        window.app.recovery_tick(
            now + Duration::from_millis(500),
            wall + Duration::from_secs(30),
        );
        assert_eq!(window.app.recovering(), !survives);
        assert_eq!(window.app.sender.is_some(), survives);
        if survives {
            assert!(window.fixture.alive());
            let prepared = window.app.prepared.as_ref().unwrap();
            assert_eq!(prepared.socket(), socket);
            window
                .app
                .send(ClientToServerMsg::Paste("after the sleep".into()))
                .unwrap();
            assert!(matches!(window.peer.as_mut().unwrap().recv(),
                ClientToServerMsg::Paste(text) if text == "after the sleep"));
        }
        window.finish();
    }
}

/// A window configured for QUIC can end up on `ssh -L`. The rule follows the forward it owns.
#[cfg(unix)]
#[test]
fn quic_suspend_is_not_blamed_on_a_later_ssh_forward() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str = "window::tests::quic_suspend_is_not_blamed_on_a_later_ssh_forward";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    let (now, wall) = (Instant::now(), SystemTime::now());
    let tick = |app: &mut App, awake_ms, wall_secs| {
        app.recovery_tick(
            now + Duration::from_millis(awake_ms),
            wall + Duration::from_secs(wall_secs),
        );
    };
    tick(&mut window.app, 0, 0);
    tick(&mut window.app, 500, 30);
    assert!(!window.app.recovering());
    // What adoption does with a replacement's forward.
    let (ssh, prepared) = Fixture::start(TEST, Mode::Relay);
    window.app.prepared = Some(prepared);
    tick(&mut window.app, 1000, 31);
    assert!(
        !window.app.recovering(),
        "the sleep was before this forward"
    );
    tick(&mut window.app, 1500, 61);
    assert!(window.app.recovering());
    window.app.teardowns.join();
    assert!(ssh.reaped() && window.fixture.reaped());
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_reports_reach_the_window_and_lose_nothing() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_contact_reports_reach_the_window_and_lose_nothing";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    let connection = window.app.connection_id;
    assert_eq!(out_of_contact_since(&window.app), None);
    window.fixture.tell("contact-lost");
    tick_until(&mut window.app, "lost contact", |app| {
        out_of_contact_since(app).is_some()
    });
    let since = out_of_contact_since(&window.app);
    window.tick(Instant::now() + Duration::from_secs(60));
    assert_eq!(out_of_contact_since(&window.app), since);
    window.fixture.tell("contact-restored");
    tick_until(&mut window.app, "restored contact", |app| {
        out_of_contact_since(app).is_none()
    });
    assert!(!window.app.recovering() && window.app.sender.is_some());
    assert_eq!(window.app.connection_id, connection);
    window.finish();
}

/// Wait until the tunnel has the status `reported`, without the window reading it.
#[cfg(unix)]
fn await_report(app: &App, reported: yinz_client::remote_sessions::TunnelStatus) {
    let limit = Instant::now() + yinz_test_support::default_timeout();
    while app.prepared.as_ref().unwrap().tunnel_status() != Some(reported) {
        assert!(Instant::now() < limit, "timed out waiting for {reported:?}");
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

/// Both of a window's clocks, moved by hand.
#[cfg(unix)]
#[derive(Clone, Copy)]
struct Clocks {
    now: Instant,
    wall: SystemTime,
}

#[cfg(unix)]
impl Clocks {
    fn start() -> Self {
        Self {
            now: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    /// End the simulated sleep on the real clock used by the tunnel helper.
    fn before_sleep(seconds: u64) -> Self {
        let mut clocks = Self::start();
        clocks.wall -= Duration::from_secs(seconds);
        clocks
    }

    fn awake(self, time: Duration) -> Self {
        Self {
            now: self.now + time,
            wall: self.wall + time,
        }
    }

    fn asleep(self, time: Duration) -> Self {
        Self {
            now: self.now,
            wall: self.wall + time,
        }
    }

    fn tick(self, window: &mut RemoteWindow) {
        window.app.recovery_tick(self.now, self.wall);
    }

    /// Run the tick that reads the loss of contact, without one in between.
    fn lose_contact(self, window: &mut RemoteWindow) {
        window.fixture.tell("contact-lost");
        await_report(
            &window.app,
            yinz_client::remote_sessions::TunnelStatus::ContactLost,
        );
        self.tick(window);
    }

    fn restore_contact(self, window: &mut RemoteWindow) {
        window.fixture.tell("contact-restored");
        await_report(
            &window.app,
            yinz_client::remote_sessions::TunnelStatus::InContact,
        );
        self.tick(window);
    }

    /// The seconds the contact notice shows now, if it shows.
    fn shown(self, window: &RemoteWindow) -> Option<u64> {
        let notice = window.app.contact_overlay(self.now)?;
        assert_eq!(notice.host, "host");
        Some(notice.seconds.expect("lost contact"))
    }
}

/// What a draw shows while contact is lost. It reads the real clock, so the number comes from
/// what the draw recorded.
#[cfg(unix)]
fn assert_contact_notice_drawn(window: &mut RemoteWindow) {
    let scene = window.overlay();
    let drawn = window.app.drawn_contact.clone().expect("recorded notice");
    let text = drawn.text(100, 12);
    assert_eq!(
        text,
        format!(
            "No contact with host for {} s\nTyping will be sent when the link returns.",
            drawn.seconds.unwrap()
        )
    );
    assert_eq!(scene, Some(window.notice(&text)));
    assert_eq!(window.app.drawn_recovery, None);
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_appears_and_counts() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_contact_notice_appears_and_counts";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    // Unfocused, the default hollow cursor does not blink, so no blink tick repaints.
    window.app.focused = false;
    window.app.settings.cursor_unfocused_hollow = None;
    let lost = Clocks::start();
    lost.tick(&mut window);
    assert_eq!(lost.shown(&window), None);
    assert_eq!(window.overlay(), None);
    assert_eq!(window.app.drawn_contact, None);

    lost.lose_contact(&mut window);
    assert_eq!(lost.shown(&window), Some(3));
    let second = Duration::from_secs(1);
    let nanosecond = Duration::from_nanos(1);
    assert_eq!(lost.awake(second - nanosecond).shown(&window), Some(3));
    assert_eq!(lost.awake(second).shown(&window), Some(4));
    window.app.blink_tick(lost.now);
    window.app.schedule_due_redraws(lost.now);
    assert_ne!(window.app.pacer.decide(lost.now), Decision::Idle);
    assert_contact_notice_drawn(&mut window);

    // The loop wakes for each poll, and exactly when the number changes. It draws only then.
    let mut at = lost.now + Duration::from_millis(300);
    window.app.drawn_contact = window.app.contact_overlay(at);
    window.app.pacer.drawn(at);
    for (wake_ms, seconds) in [(800, 3), (1000, 4), (1500, 4), (2000, 5), (2500, 5)] {
        let wake = lost.now + Duration::from_millis(wake_ms);
        assert_eq!(window.app.next_wake(at, Decision::Idle), Some(wake));
        window.app.schedule_due_redraws(wake - nanosecond);
        assert_eq!(window.app.pacer.decide(wake - nanosecond), Decision::Idle);
        let before = window.app.drawn_contact.clone().unwrap().seconds.unwrap();
        window.app.blink_tick(wake);
        assert_eq!(window.app.next_blink, None, "nothing blinks");
        window.app.schedule_due_redraws(wake);
        let redraw = window.app.pacer.decide(wake) != Decision::Idle;
        assert_eq!(redraw, before != seconds, "at {wake_ms} ms");
        window.app.drawn_contact = window.app.contact_overlay(wake);
        assert_eq!(
            window.app.drawn_contact.as_ref().unwrap().seconds,
            Some(seconds)
        );
        window.app.pacer.drawn(wake);
        at = wake;
    }
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_counts_sleep_during_the_outage() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_contact_notice_counts_sleep_during_the_outage";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    let lost = Clocks::before_sleep(540);
    lost.tick(&mut window);
    lost.lose_contact(&mut window);
    window.app.drawn_contact = window.app.contact_overlay(lost.now);
    window.app.pacer.drawn(lost.now);

    let woken = lost
        .asleep(Duration::from_secs(540))
        .awake(Duration::from_millis(500));
    woken.tick(&mut window);
    assert!(!window.app.recovering() && window.app.sender.is_some());
    assert_eq!(woken.shown(&window), Some(543));
    window.app.schedule_due_redraws(woken.now);
    assert_ne!(window.app.pacer.decide(woken.now), Decision::Idle);
    // A throttled window wakes late, but its clocks advance alike.
    let throttled = woken.awake(Duration::from_secs(30));
    throttled.tick(&mut window);
    assert_eq!(throttled.shown(&window), Some(573));

    throttled.restore_contact(&mut window);
    assert_eq!(throttled.shown(&window), None);
    throttled.lose_contact(&mut window);
    assert_eq!(throttled.shown(&window), Some(3));
    window.finish();
}

/// The usual closed lid: the machine sleeps while in contact, and the helper needs 3 s awake to
/// notice that nothing arrives any more.
#[cfg(unix)]
#[test]
fn quic_contact_notice_counts_a_sleep_just_before_the_report() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_contact_notice_counts_a_sleep_just_before_the_report";
    if stub_ssh() {
        return;
    }
    let poll = Duration::from_millis(500);
    // Sleeps in seconds, how many polls after the last one still read contact, how late the tick
    // that reads the loss is, and the notice's number then.
    for (sleeps, polls_in_contact, late, seconds) in [
        (&[540][..], 7, Duration::ZERO, 543),
        (&[300, 200], 7, Duration::ZERO, 503),
        // Contact outlasted the sleep.
        (&[540], 8, Duration::ZERO, 3),
        (&[540], 120, Duration::ZERO, 3),
        // A throttled loop, whose next tick after the one that sampled the sleep reads the loss.
        (&[540], 0, Duration::from_secs(10), 553),
        (&[], 0, Duration::from_secs(10), 13),
    ] {
        let mut window = quic_window(TEST, &Replacements::default());
        let mut clocks = Clocks::start();
        clocks.tick(&mut window);
        for slept in sleeps {
            clocks = clocks.asleep(Duration::from_secs(*slept)).awake(poll);
            clocks.tick(&mut window);
        }
        for _ in 0..polls_in_contact {
            clocks = clocks.awake(poll);
            clocks.tick(&mut window);
        }
        assert_eq!(clocks.shown(&window), None);
        clocks = clocks.awake(late);
        clocks.lose_contact(&mut window);
        assert_eq!(
            clocks.shown(&window),
            Some(seconds),
            "{sleeps:?}, {polls_in_contact} polls, {late:?} late"
        );
        window.finish();
    }
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_lets_input_through() {
    use crate::prepared_tests::stub_ssh;
    use yinz_types::data::BareKey;
    const TEST: &str = "window::tests::quic_contact_notice_lets_input_through";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    let clocks = Clocks::start();
    clocks.tick(&mut window);
    clocks.lose_contact(&mut window);
    assert_contact_notice_drawn(&mut window);
    window.press(Key::Character("a".into()), ModifiersState::empty(), false);
    window.press(Key::Named(NamedKey::Escape), ModifiersState::empty(), false);
    window.app.set_clipboard("pasted".into());
    window.app.paste().unwrap();
    let peer = window.peer.as_mut().unwrap();
    for expected in [BareKey::Char('a'), BareKey::Esc] {
        let message = peer.recv();
        assert!(
            matches!(&message, ClientToServerMsg::Key { key, .. } if key.bare_key == expected),
            "{message:?}"
        );
    }
    let message = peer.recv();
    assert!(
        matches!(&message, ClientToServerMsg::Paste(text) if text == "pasted"),
        "{message:?}"
    );
    assert_contact_notice_drawn(&mut window);
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_clears_when_contact_returns() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_contact_notice_clears_when_contact_returns";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    let connection = window.app.connection_id;
    let lost = Clocks::start();
    lost.tick(&mut window);
    lost.lose_contact(&mut window);
    assert_contact_notice_drawn(&mut window);
    window.app.pacer.drawn(lost.now);

    let restored = lost.awake(Duration::from_secs(20));
    restored.restore_contact(&mut window);
    assert_eq!(restored.shown(&window), None);
    window.app.schedule_due_redraws(restored.now);
    assert_ne!(window.app.pacer.decide(restored.now), Decision::Idle);
    assert_eq!(window.overlay(), None);
    assert_eq!(window.app.drawn_contact, None);
    assert_eq!(window.app.connection_id, connection);
    assert!(window.app.sender.is_some() && !window.app.recovering());

    restored.lose_contact(&mut window);
    assert_eq!(restored.shown(&window), Some(3));
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_restoration_delivered_after_sleep_does_not_confirm_a_reply() {
    use crate::prepared_tests::{stub_ssh, Mode};
    use yinz_client::remote_sessions::{TunnelReport, TunnelStatus};
    const TEST: &str =
        "window::tests::quic_contact_restoration_delivered_after_sleep_does_not_confirm_a_reply";
    if stub_ssh() {
        return;
    }
    for seconds in [60, 610] {
        let (mut window, _) = RemoteWindow::attach_over(
            Mode::DefaultTunnel,
            TEST,
            true,
            &Replacements::default(),
            |_| {},
        );
        let start = Clocks::before_sleep(seconds);
        start.tick(&mut window);
        // The window misses the entire outage. The restoration reaches the
        // reader at wake with the helper's pre-sleep timestamp.
        window.fixture.tell("contact-lost");
        await_report(&window.app, TunnelStatus::ContactLost);
        let line = TunnelReport::restoration_line(start.wall);
        let wake = start.asleep(Duration::from_secs(seconds));
        window.fixture.tell(&line);
        await_report(&window.app, TunnelStatus::InContact);
        wake.tick(&mut window);
        if seconds == 610 {
            assert_eq!(
                window.overlay(),
                Some(window.notice("Checking connection…\nTyping may be lost."))
            );
        } else {
            for tick in 1..15 {
                let next = wake.awake(Duration::from_millis(500 * tick));
                next.tick(&mut window);
                assert_eq!(next.shown(&window), None);
            }
            let lost = wake.awake(Duration::from_millis(7500));
            lost.lose_contact(&mut window);
            assert_eq!(lost.shown(&window), Some(68));
        }
        window.finish();
    }
}

#[cfg(unix)]
#[test]
fn quic_contact_warns_on_wake_after_a_backward_clock_step() {
    use crate::prepared_tests::{stub_ssh, Mode};
    const TEST: &str = "window::tests::quic_contact_warns_on_wake_after_a_backward_clock_step";
    if stub_ssh() {
        return;
    }
    let (mut window, _) = RemoteWindow::attach_over(
        Mode::DefaultTunnel,
        TEST,
        true,
        &Replacements::default(),
        |_| {},
    );
    Clocks::start().lose_contact(&mut window);
    let restored = Clocks::start();
    restored.restore_contact(&mut window);
    let mut corrected = restored.awake(Duration::from_secs(10));
    corrected.wall -= Duration::from_secs(45);
    corrected.tick(&mut window);
    let idle = corrected.awake(Duration::from_secs(110));
    idle.tick(&mut window);
    assert_eq!(window.overlay(), None);

    // The window wakes before the helper can report CheckingContact.
    let wake = idle.asleep(Duration::from_secs(605));
    wake.tick(&mut window);
    assert_eq!(
        window.overlay(),
        Some(window.notice("Checking connection…\nTyping may be lost."))
    );
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_warns_before_a_direct_timeout_after_wake() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use yinz_client::remote_sessions::TunnelStatus;
    use yinz_types::data::BareKey;
    const TEST: &str =
        "window::tests::quic_contact_notice_warns_before_a_direct_timeout_after_wake";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let (mut window, _) =
        RemoteWindow::attach_over(Mode::DefaultTunnel, TEST, true, &replacements, |_| {});
    assert!(!window.app.settings.predictive_echo_enabled());
    let start = Clocks::start();
    start.tick(&mut window);
    let idle = start.awake(Duration::from_secs(660));
    idle.tick(&mut window);
    assert_eq!(window.overlay(), None, "throttling is not sleep");

    let wake = idle.asleep(Duration::from_secs(660));
    wake.tick(&mut window);
    let warning = "Checking connection…\nTyping may be lost.";
    assert_eq!(window.overlay(), Some(window.notice(warning)));
    // The last report can still be Ready at five seconds with the default cadence.
    wake.awake(Duration::from_secs(5)).tick(&mut window);
    assert_eq!(window.overlay(), Some(window.notice(warning)));
    window.press(Key::Character("a".into()), ModifiersState::empty(), false);
    assert!(!window.app.has_prediction());
    assert!(matches!(
        window.peer.as_mut().unwrap().recv(),
        ClientToServerMsg::Key { key, .. } if key.bare_key == BareKey::Char('a')
    ));

    // No ContactLost report. Even if the helper exits before we see a status
    // change, the window must remember that typing may have been lost.
    let (replacement, prepared) = Fixture::start(TEST, Mode::Tunnel);
    replacements.push(Ok(prepared));
    window.fixture.tell("exit");
    await_report(&window.app, TunnelStatus::Ended);
    wake.awake(Duration::from_millis(7500)).tick(&mut window);
    assert!(window.app.recovering());
    let scene = window.overlay();
    assert_eq!(window.app.drawn_contact, None);
    let text = window.app.drawn_recovery.as_ref().unwrap().text(100, 12);
    assert!(text.contains("Any unsent typing was lost."), "{text}");
    assert_eq!(scene, Some(window.notice(&text)));

    let mut peer = RemotePeer::new(replacement.accept_peer());
    peer.opened(&window.app.paints);
    remote_switch::negotiate(&mut window.app, &window.wakes, &mut peer);
    peer.send(destination_frame());
    window.pump("replacement adoption", |app| !app.recovering());
    window.app.recovery_frame_presented(Instant::now());
    assert_eq!(window.overlay(), None);
    window.press(Key::Character("b".into()), ModifiersState::empty(), false);
    // The first key on the replacement is the new one.
    loop {
        match peer.recv() {
            ClientToServerMsg::HostTerminalFocusChanged { .. }
            | ClientToServerMsg::RenderFrameAck { .. }
            | ClientToServerMsg::TerminalPixelDimensions { .. }
            | ClientToServerMsg::TerminalResize { .. } => {},
            ClientToServerMsg::Key { key, .. } => {
                assert_eq!(key.bare_key, BareKey::Char('b'));
                break;
            },
            other => panic!("unexpected message {other:?}"),
        }
    }
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_waits_for_fresh_contact_after_wake() {
    use crate::prepared_tests::stub_ssh;
    use yinz_client::remote_sessions::TunnelStatus;
    const TEST: &str = "window::tests::quic_contact_notice_waits_for_fresh_contact_after_wake";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    let start = Clocks::before_sleep(600);
    start.tick(&mut window);
    let wake = start.asleep(Duration::from_secs(600));
    window.fixture.tell("checking-contact");
    await_report(&window.app, TunnelStatus::CheckingContact);
    wake.tick(&mut window);
    let late = wake.awake(Duration::from_secs(6));
    late.tick(&mut window);
    assert_eq!(out_of_contact_since(&window.app), None);
    assert_eq!(
        window.app.contact_overlay(late.now).unwrap().text(20, 2),
        "Checking connection…\nTyping may be lost."
    );
    late.restore_contact(&mut window);
    assert_eq!(window.overlay(), None);
    window.app.lose_connection("later loss".into(), late.now);
    assert!(!window.app.recovery_overlay(late.now).unwrap().typing_lost);
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_hands_over_to_recovery() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str = "window::tests::quic_contact_notice_hands_over_to_recovery";
    if stub_ssh() {
        return;
    }
    // Whether a write stalls or the helper exits, and whether the replacement is lost before it
    // was presented.
    for (stalled, lost_early) in [(false, false), (true, false), (false, true)] {
        let replacements = Replacements::default();
        let mut window = quic_window(TEST, &replacements);
        let clocks = Clocks::start();
        clocks.tick(&mut window);
        clocks.lose_contact(&mut window);
        assert_contact_notice_drawn(&mut window);
        // The tick that finds the loss also starts the first attempt.
        let (replacement, prepared) = Fixture::start(TEST, Mode::Tunnel);
        replacements.push(Ok(prepared));
        if stalled {
            stall_writes(&mut window);
        } else {
            window.fixture.tell("exit");
            tick_until(&mut window.app, "the helper's exit", App::recovering);
        }
        assert_eq!(window.app.contact_overlay(Instant::now()), None);
        let scene = window.overlay();
        assert_eq!(window.app.drawn_contact, None);
        let recovery = window.app.drawn_recovery.clone().expect("recovery overlay");
        let text = recovery.text(100, 12);
        assert!(text.contains("\nAny unsent typing was lost. "), "{text}");
        assert_eq!(scene, Some(window.notice(&text)));

        window.tick(Instant::now());
        let mut peer = RemotePeer::new(replacement.accept_peer());
        peer.opened(&window.app.paints);
        peer.send(advertisement(Some(
            yinz_types::render_negotiation::REVISION,
        )));
        window.pump("the replacement's offer", |app| {
            app.pending_switch
                .as_ref()
                .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
        });
        peer.select();
        peer.send(destination_frame());
        window.pump("replacement adoption", |app| !app.recovering());

        // Contact lost again before the replacement was presented waits for that, because pane
        // input does.
        window.fixture = replacement;
        let adopted = Clocks::start();
        adopted.tick(&mut window);
        assert_eq!(adopted.shown(&window), None);
        assert_eq!(window.overlay(), None);
        adopted.lose_contact(&mut window);
        assert!(!window.app.pane_ready());
        assert_eq!(adopted.shown(&window), None);
        assert_eq!(window.overlay(), None);
        if !lost_early {
            window.app.recovery_frame_presented(adopted.now);
            assert_eq!(adopted.shown(&window), Some(3));
            adopted.restore_contact(&mut window);
            assert_eq!(adopted.shown(&window), None);
        }

        // Nobody has seen yet that the first typing was lost, or this loss had no notice.
        window.app.lose_connection("lost".into(), adopted.now);
        let text = window
            .app
            .recovery_overlay(adopted.now)
            .unwrap()
            .text(100, 12);
        assert_eq!(text.contains("unsent typing"), lost_early, "{text}");
        window.finish();
    }
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_fits_a_small_window() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_contact_notice_fits_a_small_window";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    let clocks = Clocks::start();
    clocks.tick(&mut window);
    clocks.lose_contact(&mut window);
    let metrics = window.app.cache.metrics();
    let inset = metrics.stroke.max(2);
    for (columns, rows) in [(4, 1), (10, 3), (17, 1), (20, 2), (24, 4), (60, 1), (60, 9)] {
        let target = (
            columns * metrics.width + 2 * inset,
            rows * metrics.height + 2 * inset,
        );
        let scene = window.app.switch_overlay(target, (0, 0)).unwrap();
        let drawn = window.app.drawn_contact.clone().unwrap();
        let text = drawn.text(columns, rows);
        assert!(
            text.contains(&drawn.seconds.unwrap().to_string()),
            "{text:?}"
        );
        let expected = notice_scene(
            Notice::Text(&text),
            &mut window.app.cache,
            target,
            (0, 0),
            crate::render::scene::Margins::default(),
        );
        assert_eq!(scene, expected, "{columns}x{rows}");
        let panel = scene.rects[0];
        assert!(panel.width <= target.0 && panel.height <= target.1);
    }
    for target in [
        (0, 0),
        (2 * inset, 2 * inset),
        (metrics.width + 2 * inset, metrics.height + 2 * inset),
        (768, metrics.height),
    ] {
        let scene = window.app.switch_overlay(target, (0, 0)).unwrap();
        assert_eq!(scene, RowScene::default(), "{target:?}");
    }
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_closing_the_window_during_an_outage() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_contact_notice_closing_the_window_during_an_outage";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = quic_window(TEST, &replacements);
    let clocks = Clocks::start();
    clocks.tick(&mut window);
    clocks.lose_contact(&mut window);
    assert_contact_notice_drawn(&mut window);
    let mut exited = false;
    window
        .app
        .dispatch_window_event(WindowEvent::CloseRequested, || exited = true);
    assert!(exited);
    // What the loop does as it exits.
    window.app.release_attachment();
    let message = window.peer.as_mut().unwrap().recv();
    assert!(
        matches!(message, ClientToServerMsg::ClientExited),
        "{message:?}"
    );
    window.app.teardowns.join();
    assert!(window.fixture.reaped());
    assert!(replacements.names.lock().unwrap().is_empty());
    assert_eq!(window.app.cancelled, None);
    assert!(window.app.error.is_none() && window.app.startup_error.is_none());
    window.finish();
}

/// A draw with a notice does not count as the first live presentation, so a contact notice before
/// it would block pane input for the whole outage.
#[cfg(unix)]
#[test]
fn quic_contact_notice_waits_for_the_first_live_presentation() {
    use crate::prepared_tests::{stub_ssh, Mode};
    const TEST: &str = "window::tests::quic_contact_notice_waits_for_the_first_live_presentation";
    if stub_ssh() {
        return;
    }
    let (_root, paths) = own_paths();
    let (mut window, _) =
        RemoteWindow::attach_over(Mode::Tunnel, TEST, true, &Replacements::default(), |app| {
            app.paths = paths;
            app.splash = splash::Splash::configured(&Config::default(), &Options::default());
            app.awaiting_live_presentation = true;
        });
    let clocks = Clocks::start();
    clocks.tick(&mut window);
    clocks.lose_contact(&mut window);
    assert!(window.app.splash.is_some());
    assert_eq!(clocks.shown(&window), None);
    window.app.frame_presented(clocks.now, true, None).unwrap();
    assert_eq!(clocks.shown(&window), None);

    window.app.splash = None;
    let notice = window.overlay();
    assert_eq!(notice, None);
    window
        .app
        .frame_presented(clocks.now, false, notice.as_ref())
        .unwrap();
    assert!(window.app.pane_ready());
    assert_eq!(clocks.shown(&window), Some(3));
    assert_contact_notice_drawn(&mut window);
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_shows_bookmark_results_and_keeps_escape_for_the_pane() {
    use crate::prepared_tests::{stub_ssh, Mode};
    const TEST: &str =
        "window::tests::quic_contact_notice_shows_bookmark_results_and_keeps_escape_for_the_pane";
    if stub_ssh() {
        return;
    }
    let (_root, paths) = own_paths();
    let (mut window, _) =
        RemoteWindow::attach_over(Mode::Tunnel, TEST, true, &Replacements::default(), |app| {
            app.paths = paths;
        });
    let clocks = Clocks::start();
    clocks.tick(&mut window);
    clocks.lose_contact(&mut window);
    let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
    for (key, modifiers, result, saved) in [
        (
            "b",
            chord,
            "Saved bookmark 2 · Ctrl+Shift+2 returns to work",
            true,
        ),
        ("b", chord, "Removed bookmark 2 for host / work", false),
        (
            "2",
            chord | ModifiersState::ALT,
            "That bookmark is empty",
            false,
        ),
    ] {
        window.press(Key::Character(key.into()), modifiers, false);
        let scene = window.overlay();
        let warning = window.app.drawn_contact.as_ref().unwrap().text(100, 12);
        assert_eq!(scene, Some(window.notice(&format!("{warning}\n{result}"))));
        let list = bookmarks::load(window.app.paths.data_dir()).unwrap();
        assert_eq!(list.first().map(|b| b.slot), saved.then_some(2));
    }
    window.press(Key::Named(NamedKey::Escape), ModifiersState::empty(), false);
    assert!(
        matches!(window.peer.as_mut().unwrap().recv(), ClientToServerMsg::Key { key, .. }
        if key.bare_key == yinz_types::data::BareKey::Esc)
    );
    clocks.restore_contact(&mut window);
    assert_eq!(
        window.overlay(),
        Some(window.notice("That bookmark is empty · Esc dismisses"))
    );
    window.press(Key::Named(NamedKey::Escape), ModifiersState::empty(), false);
    assert_eq!(window.overlay(), None);
    window.finish();
}

#[cfg(unix)]
#[test]
fn quic_contact_notice_outranks_a_switch_notice() {
    use crate::prepared_tests::stub_ssh;
    use yinz_types::data::BareKey;
    const TEST: &str = "window::tests::quic_contact_notice_outranks_a_switch_notice";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    window
        .app
        .show_switch_notice("destination", &anyhow!("not over a forward"));
    let text = window.app.switch_notice.clone().unwrap();
    let switch_notice = Some(window.notice(&text));
    assert_eq!(window.overlay(), switch_notice);
    let clocks = Clocks::start();
    clocks.tick(&mut window);
    clocks.lose_contact(&mut window);
    assert_contact_notice_drawn(&mut window);
    window.press(Key::Named(NamedKey::Escape), ModifiersState::empty(), false);
    let message = window.peer.as_mut().unwrap().recv();
    assert!(
        matches!(&message, ClientToServerMsg::Key { key, .. } if key.bare_key == BareKey::Esc),
        "{message:?}"
    );

    clocks.restore_contact(&mut window);
    assert_eq!(window.overlay(), switch_notice);
    window.press(Key::Named(NamedKey::Escape), ModifiersState::empty(), false);
    assert_eq!(window.app.switch_notice, None);
    assert_eq!(window.overlay(), None);
    window.finish();
}

/// The window sees the end of the stream and the end of the helper, in either order.
#[cfg(unix)]
#[test]
fn quic_helper_exit_starts_one_recovery() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_helper_exit_starts_one_recovery";
    if stub_ssh() {
        return;
    }
    for wake_first in [false, true] {
        let replacements = Replacements::default();
        let mut window = quic_window(TEST, &replacements);
        window.fixture.tell("contact-lost");
        tick_until(&mut window.app, "lost contact", |app| {
            out_of_contact_since(app).is_some()
        });
        window.fixture.tell("exit");
        if wake_first {
            window.pump("the end of the stream", App::recovering);
        } else {
            tick_until(&mut window.app, "the helper's exit", App::recovering);
        }
        assert!(window.app.prepared.is_none() && window.app.error.is_none());
        assert_eq!(out_of_contact_since(&window.app), None);
        let connection = window.app.connection_id;
        // The first attempt starts at once and fails, because there is no replacement. The lost
        // reader's wakes are delivered on the way.
        window.tick(Instant::now());
        window.pump("the first attempt to fail", |app| {
            app.pending_switch.is_none()
        });
        assert!(window.app.recovering());
        assert_eq!(window.app.connection_id, connection);
        assert_eq!(window.app.recovery.as_ref().unwrap().attempt_number, 1);
        assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
        window.app.teardowns.join();
        assert!(window.fixture.reaped());
        window.finish();
    }
}

#[cfg(unix)]
#[test]
fn quic_session_end_wins_over_the_helper_exit_behind_it() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_session_end_wins_over_the_helper_exit_behind_it";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    let peer = window.peer.as_mut().unwrap();
    peer.send(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    // The reader has queued both, and the window has taken neither.
    for _ in 0..2 {
        let id = window
            .wakes
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert_eq!(id, window.app.connection_id);
    }
    window.fixture.tell("exit");
    tick_until(&mut window.app, "the session's end", |app| {
        app.exit_requested || app.recovering()
    });
    assert!(window.app.exit_requested && !window.app.recovering());
    assert!(window.app.error.is_none(), "{:?}", window.app.error);
    assert_eq!(window.app.session_label(), "renamed");
    window.finish();
}

/// A helper whose buffer is full stops reading.
#[cfg(unix)]
#[test]
fn quic_helper_that_stops_reading_starts_recovery() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::quic_helper_that_stops_reading_starts_recovery";
    if stub_ssh() {
        return;
    }
    let mut window = quic_window(TEST, &Replacements::default());
    stall_writes(&mut window);
    window.finish();
}

/// A write to a stalled forward fails within its bound and becomes a loss.
#[cfg(unix)]
#[test]
fn remote_recovery_turns_a_stalled_write_into_a_loss() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::remote_recovery_turns_a_stalled_write_into_a_loss";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    stall_writes(&mut window);
    window.finish();
}

/// Write to a peer that does not read until the window counts its forward as lost.
#[cfg(unix)]
fn stall_writes(window: &mut RemoteWindow) {
    // The forward's connection opened with the recovery write bound.
    assert_eq!(
        window.app.write_timeout,
        Some(yinz_client::remote_recovery::WRITE_TIMEOUT)
    );
    // The peer stops reading. Shorten the bound so the test need not wait three seconds.
    window.app.write_timeout = Some(Duration::from_millis(100));
    let started = Instant::now();
    while window.app.lost.borrow().is_none() {
        assert!(
            started.elapsed() < yinz_test_support::default_timeout(),
            "writes never stalled"
        );
        window
            .app
            .send(ClientToServerMsg::Paste("x".repeat(64 * 1024)))
            .unwrap();
    }
    window.app.recovery_tick(Instant::now(), SystemTime::now());
    assert!(window.app.recovering());
    window.app.teardowns.join();
    assert!(window.fixture.reaped());
}

#[cfg(unix)]
#[test]
fn remote_recovery_bounds_a_partially_written_paste_by_one_deadline() {
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    let mut app = switch_app(Default::default());
    let (socket, mut peer) = UnixStream::pair().unwrap();
    // Partial progress can consume this entire socket timeout before the first write returns.
    let bound = Duration::from_secs(2);
    socket.set_write_timeout(Some(bound)).unwrap();
    let sender = yinz_ipc::ipc::IpcSenderWithContext::new(Stream::from(socket).into());
    app.sender = Some(AttachedSender::new(Arc::new(Mutex::new(sender))));
    app.write_timeout = Some(bound);
    let bytes = 4 * 1024 * 1024;
    let paste = ClientToServerMsg::Paste("x".repeat(bytes));
    let start = Instant::now();
    let error = app.send(paste).unwrap_err();
    let elapsed = start.elapsed();
    assert!(connection_lost(&error), "{error:#}");
    assert!(
        elapsed < bound + Duration::from_secs(1),
        "one paste took {elapsed:?}"
    );
    drop(app.sender.take());
    let mut partial = Vec::new();
    peer.read_to_end(&mut partial).unwrap();
    assert!(!partial.is_empty() && partial.len() < bytes);
}

#[cfg(unix)]
fn stalled_sender() -> (AttachedSender, std::os::unix::net::UnixStream) {
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::os::unix::net::UnixStream;
    let (socket, unread) = UnixStream::pair().unwrap();
    fill_send_buffer(&socket);
    let sender = yinz_ipc::ipc::IpcSenderWithContext::new(Stream::from(socket).into());
    (AttachedSender::new(Arc::new(Mutex::new(sender))), unread)
}

#[cfg(unix)]
fn fill_send_buffer(socket: &std::os::unix::net::UnixStream) -> usize {
    let mut bytes = 0;
    use nix::sys::socket::{send, MsgFlags};
    use std::os::fd::AsRawFd;
    // Per-write nonblocking I/O keeps the active reader and normal writer blocking.
    for chunk in [&[0u8; 8192][..], &[0][..]] {
        loop {
            match send(socket.as_raw_fd(), chunk, MsgFlags::MSG_DONTWAIT) {
                Ok(count) => {
                    assert!(count > 0);
                    bytes += count;
                },
                Err(nix::errno::Errno::EAGAIN) => break,
                Err(error) => panic!("fill the socket: {error}"),
            }
        }
    }
    bytes
}

#[cfg(unix)]
#[test]
fn staged_confirmation_restores_the_destinations_socket_write_timeout() {
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::os::unix::net::UnixStream;
    use yinz_client::remote_recovery::WRITE_TIMEOUT;

    let mut app = switch_app(Default::default());
    let now = Instant::now();
    let _ = begin_test_switch(&mut app, Some("destination"), now);
    let local_switch = app.pending_switch.take().unwrap();
    let recovery = PendingSwitch::stage_recovery(
        &app,
        Replacements::default().reattach(),
        "host".into(),
        2,
        1,
        now + FIRST_FRAME_TIMEOUT,
        "destination".into(),
    )
    .unwrap();

    for (mut pending, timeout) in [(local_switch, None), (recovery, Some(WRITE_TIMEOUT))] {
        let (local, _peer) = UnixStream::pair().unwrap();
        let socket = local.try_clone().unwrap();
        let sender = yinz_ipc::ipc::IpcSenderWithContext::new(Stream::from(local).into());
        pending.opening = None;
        pending.sender = Some(AttachedSender::new(Arc::new(Mutex::new(sender))));
        // A successful confirmation writes using the shorter remaining attempt deadline.
        pending.deadline = Instant::now() + WRITE_TIMEOUT / 2;
        pending.report_ready(None, true, Some(9)).unwrap();
        assert_eq!(socket.write_timeout().unwrap(), timeout);
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_backoff_starts_after_a_staged_write_fails() {
    for confirming_frame in [false, true] {
        let mut app = switch_app(Default::default());
        app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
        app.recovery = Some(Recovery::new(
            "host".into(),
            Replacements::default().reattach(),
        ));
        let lost = Instant::now();
        app.lose_connection("lost".into(), lost);
        app.recovery_tick(lost, SystemTime::now());

        // Install an open replacement with a full send buffer, then deliver a message
        // whose reply is written in poll (the native offer) or report_ready (the frame).
        let pending = app.pending_switch.as_mut().unwrap();
        let (sender, _unread) = stalled_sender();
        pending.opening = None;
        pending.sender = Some(sender);
        let (events, messages) = reader_queue();
        pending.messages = messages;
        let message = if confirming_frame {
            pending.handshake = session::Handshake::Selected(Default::default(), None);
            destination_frame()
        } else {
            advertisement(Some(yinz_types::render_negotiation::REVISION))
        };
        events.send(Ok(message)).unwrap();
        let id = pending.id;
        let wake = Instant::now();
        // The first retry waits 800..=1200 ms. Blocking longer than that jitter range
        // distinguishes backoff from the start and the end of the write for every sample.
        let deadline = wake + Duration::from_millis(500);
        pending.deadline = deadline;
        app.receive_switch(id, wake).unwrap();
        assert!(app.pending_switch.is_none());
        let recovery = app.recovery.as_ref().unwrap();
        let retry = recovery.reconnecting.as_ref().unwrap().next_retry.unwrap();
        assert!(retry >= deadline + Duration::from_millis(800));
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_queued_chord_after_a_blocked_ack_waits_for_presentation() {
    let (sender, _unread) = stalled_sender();
    let mut app = switch_app(Default::default());
    app.sender = Some(sender);
    app.write_timeout = Some(Duration::from_millis(100));
    app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    app.recovery = Some(Recovery::new(
        "host".into(),
        Replacements::default().reattach(),
    ));
    app.handle_message(destination_frame(), || panic!("frame ended the attachment"))
        .unwrap();
    assert!(app.lost.borrow().is_some(), "the ACK should have timed out");
    let lost = Instant::now();
    app.take_write_loss(lost);
    let queued = lost + recovery::RECOVERY_CANCEL_ARMING;
    let chord = keyboard::Press::new(
        Key::Character("q".into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT,
    );
    app.key_pressed_at(&chord, false, queued).unwrap();
    assert!(app.recovering() && !app.exit_requested);
    app.draw().unwrap(); // No surface, so no overlay was presented.
    app.key_pressed_at(&chord, false, queued).unwrap();
    assert!(!app.exit_requested);
    app.recovery_frame_presented(queued);
    app.key_pressed_at(&chord, false, queued).unwrap();
    assert!(!app.exit_requested);
    app.key_pressed_at(&chord, false, queued + recovery::RECOVERY_CANCEL_ARMING)
        .unwrap();
    assert_eq!(app.cancelled, Some(yinz_client::INTERRUPTED_EXIT_STATUS));
}

#[cfg(unix)]
#[test]
fn remote_recovery_close_remembers_the_resized_window() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = switch_app(Default::default());
    let inputs = yinz_runtime::PathInputs::for_root(directory.path());
    app.paths = Arc::new(yinz_runtime::RuntimePaths::resolve(&inputs).unwrap());
    app.startup_mode = StartupMode::Remember;
    let path = window_state_path(&app.paths);
    std::fs::create_dir_all(app.paths.cache_dir()).unwrap();
    std::fs::write(&path, "[800,600]").unwrap();

    app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    app.recovery = Some(Recovery::new(
        "host".into(),
        Replacements::default().reattach(),
    ));
    app.lose_connection("lost".into(), Instant::now());
    assert!(app.recovering());

    let resized = (1000, 750);
    app.close_window(Some(resized)).unwrap();
    assert_eq!(app.cancelled, Some(yinz_client::INTERRUPTED_EXIT_STATUS));
    assert_eq!(remembered_size(app.startup_mode, &path), Some(resized));
}

/// While recovering only Ctrl+Shift+Q, pressed fresh after a second of overlay, or a close
/// cancels, with 130; Esc, Ctrl-C and other keys are discarded. A signal gives 128+N.
#[cfg(unix)]
#[test]
fn remote_recovery_cancels_only_on_its_chord_close_or_a_signal() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use yinz_types::data::{BareKey, KeyModifier};
    const TEST: &str = "window::tests::remote_recovery_cancels_only_on_its_chord_close_or_a_signal";
    if stub_ssh() {
        return;
    }
    let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
    // Not recovering, the chord reaches the session as a key.
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.press(Key::Character("Q".into()), chord, false);
    let peer = window.peer.as_mut().unwrap();
    let key = peer.recv();
    assert!(
        matches!(
            &key,
            ClientToServerMsg::Key { key, .. }
                if matches!(key.bare_key, BareKey::Char('q' | 'Q'))
                    && key.key_modifiers.contains(&KeyModifier::Ctrl)
        ),
        "{key:?}"
    );
    window.lose();
    let (staged, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let _peer = staged.accept_peer();
    let shown = Instant::now();
    window.app.recovery_frame_presented(shown);
    let armed = shown + recovery::RECOVERY_CANCEL_ARMING;
    for (at, advertised) in [(armed - Duration::from_nanos(1), false), (armed, true)] {
        let prompt = window.app.recovery_overlay(at).unwrap().text(100, 12);
        assert_eq!(prompt.contains("Ctrl+Shift+Q"), advertised);
        assert!(prompt.to_lowercase().contains("close"));
        assert!(prompt.contains("Input is discarded"));
    }
    for (key, modifiers, repeat) in [
        (Key::Named(NamedKey::Escape), ModifiersState::empty(), false),
        (Key::Named(NamedKey::Escape), ModifiersState::empty(), true),
        (Key::Character("c".into()), ModifiersState::CONTROL, false),
        (Key::Character("a".into()), ModifiersState::empty(), false),
        // Before the overlay has been up for a second, the chord is ignored.
        (Key::Character("Q".into()), chord, false),
    ] {
        window
            .app
            .key_pressed_at(
                &keyboard::Press::new(key, modifiers),
                repeat,
                armed - Duration::from_nanos(1),
            )
            .unwrap();
    }
    assert!(!window.app.exit_requested && window.app.cancelled.is_none());
    assert!(window.app.pending_switch.is_some());
    // Armed, a held repeat still does nothing; a fresh press cancels.
    let press = keyboard::Press::new(Key::Character("Q".into()), chord);
    window.app.recovery_frame_presented(armed); // A countdown redraw keeps the original time.
    window.app.key_pressed_at(&press, true, armed).unwrap();
    assert!(!window.app.exit_requested);
    window.app.key_pressed_at(&press, false, armed).unwrap();
    assert!(window.app.exit_requested);
    assert_eq!(
        window.app.cancelled,
        Some(yinz_client::INTERRUPTED_EXIT_STATUS)
    );
    assert!(window.app.pending_switch.is_none());
    assert!(staged.reaped(), "the cancelled attempt kept its forward");
    window.finish();

    // A close cancels during backoff even before the notice arms the shortcut.
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    window.tick(Instant::now());
    window.pump("the first attempt to fail", |app| {
        app.pending_switch.is_none()
    });
    assert!(window.app.recovery_wake(Instant::now()).is_some());
    let mut exited = false;
    window
        .app
        .dispatch_window_event(WindowEvent::CloseRequested, || exited = true);
    assert!(exited);
    assert_eq!(
        window.app.cancelled,
        Some(yinz_client::INTERRUPTED_EXIT_STATUS)
    );
    window.tick(Instant::now() + FIRST_FRAME_TIMEOUT);
    assert!(window.app.pending_switch.is_none());
    assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
    window.finish();

    // A signal ends the run with 128+N and releases the staged attempt's forward.
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    let (staged, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let _peer = staged.accept_peer();
    assert!(!window.attachment.cancel(143), "the run had attached");
    deliver_wake(&mut window.app, REMOTE_WAKE);
    assert!(window.app.exit_requested);
    assert_eq!(window.app.cancelled, Some(143));
    window.finish();
    assert!(staged.reaped(), "the signalled attempt kept its forward");
}

#[cfg(unix)]
#[test]
fn remote_recovery_close_retires_an_idle_or_queue_blocked_reader() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use recovery::RecoveryEvent;
    use yinz_ipc::ipc::IpcRecv;
    const TEST: &str =
        "window::tests::remote_recovery_close_retires_an_idle_or_queue_blocked_reader";
    if stub_ssh() {
        return;
    }
    for blocked in [false, true] {
        let replacements = Replacements::default();
        let mut window = RemoteWindow::attach(TEST, true, &replacements);
        window.lose();
        let (observe, observations) = mpsc::channel();
        window.app.recovery_observer = Some(Arc::new(move |event| {
            let _ = observe.send((event, Instant::now()));
        }));
        let (forward, prepared) = Fixture::start(TEST, Mode::Relay);
        replacements.push(Ok(prepared));
        window.tick(Instant::now());
        let mut peer = RemotePeer::new(forward.accept_peer());
        peer.opened(&window.app.paints);
        let id = window.app.pending_switch.as_ref().unwrap().id;
        window.pump("the staged connection", |app| {
            app.pending_switch.as_ref().unwrap().opening.is_none()
        });
        assert!(forward.alive() && forward.socket().exists());
        if blocked {
            // Hold both wakes so the reader has to wait for space on the third send.
            for _ in 0..=READER_QUEUE_CAPACITY {
                peer.send(ServerToClientMsg::SetMouseMode { enabled: true });
            }
            assert_eq!(
                observations
                    .recv_timeout(yinz_test_support::default_timeout())
                    .unwrap()
                    .0,
                RecoveryEvent::ReaderWaitingForSpace(id)
            );
            for _ in 0..READER_QUEUE_CAPACITY {
                assert_eq!(
                    window
                        .wakes
                        .recv_timeout(yinz_test_support::default_timeout()),
                    Ok(id)
                );
            }
        }
        let mut exited = false;
        window
            .app
            .dispatch_window_event(WindowEvent::CloseRequested, || exited = true);
        assert!(exited);
        let (event, claimed) = observations
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert_eq!(event, RecoveryEvent::CancelClaimed);
        let deadline = claimed + Duration::from_secs(2);
        let mut finished = [false; 2];
        for _ in 0..2 {
            let (event, at) = observations
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("worker and reader must complete within the cleanup budget");
            assert!(
                at <= deadline,
                "{event:?} completed after the cleanup budget"
            );
            match event {
                RecoveryEvent::WorkerJoined(generation) if generation == id => finished[0] = true,
                RecoveryEvent::ReaderFinished(generation) if generation == id => finished[1] = true,
                _ => panic!("unexpected event {event:?}"),
            }
        }
        assert_eq!(finished, [true; 2]);
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("cleanup budget");
        peer.receiver.set_recv_timeout(Some(remaining)).unwrap();
        let mut received = peer.receiver.recv_client_msg();
        if matches!(received, IpcRecv::Msg(ClientToServerMsg::ClientExited, _)) {
            received = peer.receiver.recv_client_msg();
        }
        assert!(
            matches!(received, IpcRecv::Eof),
            "expected the relay peer to close"
        );
        assert!(forward.reaped() && !forward.socket().exists());
        assert!(Instant::now() <= deadline);
        assert_eq!(window.app.cancelled, Some(130));
        assert!(window.app.pending_switch.is_none() && window.app.sender.is_none());
        deliver_wake(&mut window.app, id);
        window.tick(deadline + FIRST_FRAME_TIMEOUT);
        assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
        window.finish();
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_dispatches_enqueued_close_during_replacement_output() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    use recovery::RecoveryEvent;
    use std::sync::atomic::{AtomicBool, Ordering};
    use yinz_ipc::ipc::IpcRecv;
    use yinz_types::structured_render::{FrameBuilder, WireCell};
    const TEST: &str =
        "window::tests::remote_recovery_dispatches_enqueued_close_during_replacement_output";
    if stub_ssh() {
        return;
    }
    enum Event {
        Wake(u64),
        Window(WindowEvent),
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    let (post, events) = mpsc::channel();
    let (ready, published) = mpsc::channel();
    let loading = Arc::new(AtomicBool::new(false));
    window.app.wake_reader = Arc::new({
        let post = post.clone();
        let loading = loading.clone();
        move |id| {
            // Sample the flag before posting. The test sets it only after consuming every
            // staging wake, so a staging wake cannot also publish a stale frame token that
            // would let the producer run one frame ahead of the event queue.
            let publishing = loading.load(Ordering::Acquire);
            if post.send(Event::Wake(id)).is_err() {
                return false;
            }
            if publishing {
                let _ = ready.send(id);
            }
            true
        }
    });
    let (claimed, claim) = mpsc::channel();
    window.app.recovery_observer = Some(Arc::new(move |event| {
        if event == RecoveryEvent::CancelClaimed {
            claimed.send(Instant::now()).unwrap();
        }
    }));
    let (forward, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let id = window.app.pending_switch.as_ref().unwrap().id;
    let mut peer = RemotePeer::new(forward.accept_peer());
    peer.opened(&window.app.paints);
    peer.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    let next_wake = || match events
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
    {
        Event::Wake(id) => id,
        Event::Window(_) => panic!("unexpected window event"),
    };
    let mut staging_wakes = 0;
    while !matches!(
        window.app.pending_switch.as_ref().unwrap().handshake,
        session::Handshake::Offered(..)
    ) {
        deliver_wake(&mut window.app, next_wake());
        staging_wakes += 1;
    }
    peer.select();
    peer.send(destination_frame());
    while window.app.recovering() {
        deliver_wake(&mut window.app, next_wake());
        staging_wakes += 1;
    }
    // A wake can consume a message that already waits in the queue. Drain the exact four wakes
    // for the opening, advertisement, selection and first frame before observing load.
    for _ in staging_wakes..4 {
        deliver_wake(&mut window.app, next_wake());
    }
    assert_eq!(window.app.connection_id, id);
    assert!(window.app.recovery_blocks_input());
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { .. }
    ));
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::RenderFrameAck { seq: 9 }
    ));
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::TerminalPixelDimensions { .. }
    ));
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::TerminalResize { .. }
    ));

    loading.store(true, Ordering::Release);
    let (posted, enqueued) = mpsc::channel();
    let (acknowledged, output_progress) = mpsc::channel();
    let producer = std::thread::spawn(move || {
        let send_frame = |peer: &mut RemotePeer, seq, character| {
            let mut frame = FrameBuilder::new(18, 2, seq);
            frame.push_row(
                0,
                0,
                &[WireCell {
                    ch: character,
                    ..WireCell::BLANK
                }],
            );
            peer.send(ServerToClientMsg::RenderFrame {
                frame: frame.finish(),
            });
        };
        for seq in 10..22 {
            send_frame(&mut peer, seq, 'w' as u32);
            assert_eq!(
                published.recv_timeout(yinz_test_support::default_timeout()),
                Ok(id)
            );
            assert!(
                matches!(peer.recv(), ClientToServerMsg::RenderFrameAck { seq: ack } if ack == seq)
            );
        }
        send_frame(&mut peer, 22, 'A' as u32);
        assert_eq!(
            published.recv_timeout(yinz_test_support::default_timeout()),
            Ok(id)
        );
        post.send(Event::Window(WindowEvent::CloseRequested))
            .unwrap();
        send_frame(&mut peer, 23, 'B' as u32);
        // Frame 23's wake follows the close in the event queue, so the close is dispatched
        // while replacement output is still queued behind it.
        assert_eq!(
            published.recv_timeout(yinz_test_support::default_timeout()),
            Ok(id)
        );
        posted.send(()).unwrap();
        // Keep the producer and peer running through dispatch, draining the replies.
        assert!(matches!(
            peer.recv(),
            ClientToServerMsg::RenderFrameAck { seq: 22 }
        ));
        acknowledged.send(()).unwrap();
        loop {
            match peer.receiver.recv_client_msg() {
                IpcRecv::Msg(ClientToServerMsg::ClientExited, _) => {},
                IpcRecv::Eof => break,
                _ => panic!("expected detach or EOF while closing under output"),
            }
        }
    });
    for _ in 10..22 {
        deliver_wake(&mut window.app, next_wake());
    }
    enqueued
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    assert_eq!(window.app.state.screen().cell(0, 0).character(), 'w');
    let mut exited = false;
    let mut wakes_before_close = 0;
    while !exited {
        match events
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
        {
            Event::Wake(generation) => {
                wakes_before_close += 1;
                deliver_wake(&mut window.app, generation);
            },
            Event::Window(event) => {
                // Only frame 22 precedes the close. A stale publication token
                // from staging would let the producer post the close too early.
                assert_eq!(wakes_before_close, 1);
                // Ordering, not wall-clock time, is the behaviour: the close dispatches after
                // frame 22's acknowledgement and before frame 23 applies.
                output_progress
                    .recv_timeout(yinz_test_support::default_timeout())
                    .expect("the producer must observe frame progress before cancellation");
                assert!(!producer.is_finished());
                assert_eq!(window.app.connection_id, id);
                assert!(window.app.recovery_blocks_input());
                assert_eq!(window.app.state.screen().cell(0, 0).character(), 'A');
                window.app.dispatch_window_event(event, || exited = true);
            },
        }
    }
    // The close claims the cancellation while it dispatches, not from a later wake or timer.
    let claim = claim
        .try_recv()
        .expect("the close dispatch must claim the cancellation");
    assert_eq!(window.app.state.screen().cell(0, 0).character(), 'A');
    assert_eq!(window.app.cancelled, Some(130));
    producer.join().unwrap();
    assert!(forward.reaped() && !forward.socket().exists());
    deliver_wake(&mut window.app, id);
    window.tick(claim + FIRST_FRAME_TIMEOUT);
    assert!(window.app.sender.is_none() && window.app.pending_switch.is_none());
    assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
    window.finish();
}

#[cfg(unix)]
#[test]
fn remote_recovery_displays_definitive_active_protocol_faults() {
    for show_errors in [true, false] {
        for (message, cause) in [
            (
                ServerToClientMsg::RenderFrame { frame: vec![0] },
                "unnegotiated compressed render frame",
            ),
            (
                ServerToClientMsg::RenderFrame { frame: vec![1] },
                "apply native render frame",
            ),
            (advertisement(None), "duplicate Connected"),
        ] {
            let (mut app, _peer, queued) = connection_lost_app(show_errors);
            app.recovery = Some(Recovery::new(
                "host".into(),
                Replacements::default().reattach(),
            ));
            app.handshake = session::Handshake::Selected(Default::default(), None);
            let id = app.connection_id;
            queued.send(Ok(message)).unwrap();
            queued
                .send(Ok(ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Normal,
                }))
                .unwrap();
            deliver_wake(&mut app, id);
            assert_stopped(&app, show_errors, cause);
            if show_errors {
                assert_live_attachment_ended_notice(&app);
            }
            assert!(recovery::definitive_native_fault(
                app.error.as_ref().unwrap()
            ));
            deliver_wake(&mut app, id);
            assert_stopped(&app, show_errors, cause);
        }
    }
}

#[cfg(unix)]
#[test]
fn remote_recovery_stops_on_a_malformed_compressed_frame() {
    use yinz_types::render_negotiation as caps;
    for staged in [false, true] {
        let (mut app, _peer, active) = connection_lost_app(true);
        app.recovery = Some(Recovery::new(
            "host".into(),
            Replacements::default().reattach(),
        ));
        let mut agreement = caps::Agreement::default();
        agreement.features |= caps::QUIC_ZSTD;
        let handshake = session::Handshake::Selected(agreement, None);
        let _replacement_peer;
        let (id, queued) = if staged {
            let now = Instant::now();
            app.lose_connection("lost".into(), now);
            app.recovery_tick(now, SystemTime::now());
            let pending = app.pending_switch.as_mut().unwrap();
            let (sender, peer) = switch_peer();
            _replacement_peer = peer;
            pending.opening = None;
            pending.sender = Some(sender);
            pending.handshake = handshake;
            let (queued, messages) = reader_queue();
            pending.messages = messages;
            (pending.id, queued)
        } else {
            app.handshake = handshake;
            (app.connection_id, active)
        };
        queued
            .send(Ok(ServerToClientMsg::RenderFrame { frame: vec![0] }))
            .unwrap();
        deliver_wake(&mut app, id);
        assert_stopped(&app, true, "invalid compressed render header");
        if staged {
            assert_eq!(app.error_title, "Yinz: stopped reconnecting");
        } else {
            assert_live_attachment_ended_notice(&app);
        }
    }
}

#[cfg(unix)]
fn assert_live_attachment_ended_notice(app: &App) {
    assert_eq!(app.error_title, "Yinz: remote attachment ended");
    let notice = app.startup_error.as_deref().unwrap();
    assert_eq!(
        notice.lines().nth(1).unwrap(),
        format!(
            "The remote attachment to host / {} ended.",
            app.session_label()
        )
    );
}

#[cfg(unix)]
#[test]
fn remote_recovery_describes_a_live_server_error_as_an_ended_attachment() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str =
        "window::tests::remote_recovery_describes_a_live_server_error_as_an_ended_attachment";
    const CAUSE: &str = "operator ended the attachment";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    let peer = window.peer.as_mut().unwrap();
    peer.send(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error(CAUSE.into()),
    });
    window.pump("the server exit", |app| app.recovery.is_none());
    assert_stopped(&window.app, true, CAUSE);
    assert_eq!(window.app.session_label(), "renamed");
    assert_live_attachment_ended_notice(&window.app);
    assert!(window
        .app
        .startup_error
        .as_deref()
        .unwrap()
        .contains("yinz terminal --remote host -- renamed"));
    assert!(window.fixture.reaped() && !window.fixture.socket().exists());
    assert!(replacements.names.lock().unwrap().is_empty());
    window.finish();
}

#[cfg(unix)]
#[test]
fn remote_recovery_claimed_signal_prevents_a_due_retry_or_a_ready_adoption() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str =
        "window::tests::remote_recovery_claimed_signal_prevents_a_due_retry_or_a_ready_adoption";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    window.tick(Instant::now());
    window.pump("transient failure", |app| app.pending_switch.is_none());
    let deadline = window
        .app
        .recovery
        .as_ref()
        .unwrap()
        .reconnecting
        .as_ref()
        .unwrap()
        .next_retry
        .unwrap();
    let shown = deadline - recovery::RECOVERY_CANCEL_ARMING - Duration::from_millis(5);
    window.app.recovery_frame_presented(shown);
    let at = shown + recovery::RECOVERY_CANCEL_ARMING;
    let retry = keyboard::Press::new(
        Key::Character("r".into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT,
    );
    window.app.key_pressed_at(&retry, false, at).unwrap();
    assert_eq!(
        window
            .app
            .recovery
            .as_ref()
            .unwrap()
            .reconnecting
            .as_ref()
            .unwrap()
            .next_retry,
        Some(at)
    );
    window.attachment.cancel(143);
    window.tick(at);
    assert_eq!(window.app.cancelled, Some(143));
    assert!(window.app.exit_requested && window.app.pending_switch.is_none());
    assert_eq!(*replacements.names.lock().unwrap(), ["work"]);
    window.finish();

    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    let (forward, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let id = window.app.pending_switch.as_ref().unwrap().id;
    let mut peer = RemotePeer::new(forward.accept_peer());
    peer.opened(&window.app.paints);
    assert_eq!(
        window
            .wakes
            .recv_timeout(yinz_test_support::default_timeout()),
        Ok(id)
    );
    deliver_wake(&mut window.app, id);
    peer.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    assert_eq!(
        window
            .wakes
            .recv_timeout(yinz_test_support::default_timeout()),
        Ok(id)
    );
    deliver_wake(&mut window.app, id);
    peer.select();
    assert_eq!(
        window
            .wakes
            .recv_timeout(yinz_test_support::default_timeout()),
        Ok(id)
    );
    deliver_wake(&mut window.app, id);
    peer.send(destination_frame());
    assert_eq!(
        window
            .wakes
            .recv_timeout(yinz_test_support::default_timeout()),
        Ok(id)
    );
    window.attachment.cancel(143);
    // Dispatch the full-frame wake ahead of the separate signal wake.
    deliver_wake(&mut window.app, id);
    assert_eq!(window.app.cancelled, Some(143));
    assert_ne!(window.app.connection_id, id);
    assert!(window.app.exit_requested && window.app.pending_switch.is_none());
    assert!(window.app.sender.is_none() && window.app.prepared.is_none());
    assert!(forward.reaped() && !forward.socket().exists());
    window.finish();
}

#[cfg(unix)]
#[test]
fn remote_recovery_expiry_never_adopts_a_published_opening_success() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str =
        "window::tests::remote_recovery_expiry_never_adopts_a_published_opening_success";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    window.lose();
    let (forward, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let pending = window.app.pending_switch.as_mut().unwrap();
    let id = pending.id;
    let mut peer = RemotePeer::new(forward.accept_peer());
    peer.opened(&window.app.paints);
    assert_eq!(
        window
            .wakes
            .recv_timeout(yinz_test_support::default_timeout()),
        Ok(id)
    );
    let now = Instant::now();
    pending.deadline = now;
    window.tick(now);
    deliver_wake(&mut window.app, id);
    assert!(window.app.recovering() && window.app.error.is_none());
    assert!(window.app.sender.is_none() && window.app.pending_switch.is_none());
    assert_ne!(window.app.connection_id, id);
    window.app.teardowns.join();
    assert!(forward.reaped() && !forward.socket().exists());
    assert!(window.app.recovery_wake(now).is_some());
    window.finish();
}

#[cfg(unix)]
#[test]
fn remote_recovery_retries_when_the_opener_has_yet_to_publish_at_expiry() {
    use std::sync::atomic::Ordering;
    use yinz_client::remote_failure::{BootstrapCategory, BootstrapError};
    let (mut app, _peer, _) = connection_lost_app(true);
    let (began, started) = mpsc::channel();
    app.recovery = Some(Recovery::new(
        "host".into(),
        Arc::new(move |_, cancelled, _| {
            began.send(()).unwrap();
            let limit = Instant::now() + yinz_test_support::default_timeout();
            while !cancelled.load(Ordering::Acquire) {
                assert!(Instant::now() < limit, "expiry did not cancel the opener");
                std::thread::yield_now();
            }
            // This definitive result is produced after the expiry decision, before the join.
            Err(BootstrapError {
                category: BootstrapCategory::Permission,
                diagnostic: anyhow!("late credential failure"),
            }
            .into())
        }),
    ));
    let now = Instant::now();
    app.lose_connection("forward lost".into(), now);
    app.recovery_tick(now, SystemTime::now());
    started
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    let pending = app.pending_switch.as_ref().unwrap();
    let id = pending.id;
    app.recovery_tick(pending.deadline, SystemTime::now());
    deliver_wake(&mut app, id);
    assert!(app.recovering() && app.error.is_none());
    assert!(app.pending_switch.is_none());
    assert!(app
        .recovery
        .as_ref()
        .unwrap()
        .reconnecting
        .as_ref()
        .unwrap()
        .next_retry
        .is_some());
}

#[path = "window_tests/mixed_cell_sizes.rs"]
mod mixed_cell_sizes;
#[cfg(unix)]
#[path = "window_tests/prediction.rs"]
mod prediction;
#[cfg(unix)]
#[path = "window_tests/remembered_host.rs"]
mod remembered_host;
#[cfg(unix)]
#[path = "window_tests/remote_restart.rs"]
mod remote_restart;
#[cfg(unix)]
#[path = "window_tests/remote_switch.rs"]
mod remote_switch;
#[cfg(unix)]
#[path = "window_tests/screensaver.rs"]
mod screensaver;
#[cfg(unix)]
#[path = "window_tests/session_commit.rs"]
mod session_commit;
#[cfg(all(unix, feature = "attachment-test-support"))]
#[path = "session_inventory.rs"]
mod session_inventory;
#[path = "window_tests/session_picker.rs"]
mod session_picker;
#[cfg(unix)]
#[path = "window_tests/session_requests.rs"]
mod session_requests;
#[path = "window_tests/updates.rs"]
mod updates;

#[test]
fn native_resurrection_graphical_write_failure_waits_for_the_server_on_its_reader() {
    use interprocess::os::unix::uds_local_socket::Stream;
    use yinz_ipc::ipc::IpcSenderWithContext;
    use yinz_types::render_negotiation as caps;
    for (palette, ending) in [
        (false, "queued"),
        (false, "delayed"),
        (true, "delayed"),
        (true, "eof"),
        (true, "close"),
    ] {
        let (_dir, mut app) = startup_error_app(true);
        let (local, remote) = std::os::unix::net::UnixStream::pair().unwrap();
        remote.shutdown(std::net::Shutdown::Read).unwrap();
        let mut peer = IpcSenderWithContext::<ServerToClientMsg>::new(Stream::from(remote).into());
        let tx = IpcSenderWithContext::<ClientToServerMsg>::new(Stream::from(local).into());
        let (wake, ready) = mpsc::channel();
        app.wake_reader = Arc::new(move |id| wake.send(id).is_ok());
        app.open_connection(
            Some(session::Connection {
                receiver: tx.get_receiver().unwrap(),
                sender: Arc::new(Mutex::new(tx)),
                endpoint: session::Endpoint::Local,
                name: "restored".into(),
                indexed: false,
                named_startup: true,
                write_timeout: None,
            }),
            Host::Embedding,
        )
        .unwrap();
        let dispatch = |app: &mut App| {
            let id = ready.recv_timeout(Duration::from_secs(5)).unwrap();
            app.dispatch_user_event(id, || panic!("desktop error closed the window"));
        };
        let rejection = || ServerToClientMsg::Exit {
            exit_reason: ExitReason::Error("checkpoint publication changed".into()),
        };
        if palette {
            app.publish_initial_attachment_state(|| panic!("premature palette failure"));
        } else {
            peer.send_server_msg(advertisement(Some(caps::REVISION)))
                .unwrap();
            if ending == "queued" {
                peer.send_server_msg(rejection()).unwrap();
            }
            dispatch(&mut app);
        }
        assert!(app.opening_writes.pending());
        assert!(app.error.is_none() && app.sender.is_some());
        if ending == "close" {
            let mut exited = false;
            app.event(WindowEvent::CloseRequested, || exited = true)
                .unwrap();
            assert!(exited);
            continue;
        }
        if ending == "delayed" {
            peer.send_server_msg(rejection()).unwrap();
        }
        drop(peer);
        dispatch(&mut app);
        let message = app.startup_error.as_deref().unwrap();
        let expected = if ending == "eof" {
            "yinz terminal -- restored"
        } else {
            "checkpoint publication changed"
        };
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn native_resurrection_graphical_initial_palette_respects_first_frame_deadline() {
    let (_dir, mut app) = startup_error_app(true);
    let (sender, _unread_peer) = stalled_sender();
    // A longer socket timeout keeps the test itself bounded if startup loses its deadline.
    let watchdog = Duration::from_secs(5);
    sender
        .0
        .lock()
        .unwrap()
        .set_send_timeout(Some(watchdog))
        .unwrap();
    app.sender = Some(sender);
    app.opening_writes = session::OpeningWrites::named(true);
    let start = Instant::now();
    app.connection_geometry.first_frame_deadline = start + Duration::from_millis(100);
    app.publish_initial_attachment_state(|| panic!("premature exit"));
    assert!(app.opening_writes.pending());
    assert!(start.elapsed() < watchdog);
    let rejection = app
        .handle_message(
            ServerToClientMsg::Exit {
                exit_reason: ExitReason::Error("checkpoint changed".into()),
            },
            || panic!("premature exit"),
        )
        .unwrap_err();
    assert!(rejection.to_string().contains("checkpoint changed"));
}

#[test]
fn native_resurrection_graphical_first_repaint_restores_the_socket_timeout() {
    use interprocess::os::unix::uds_local_socket::Stream;
    let (_dir, mut app) = startup_error_app(true);
    let (local, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let socket = local.try_clone().unwrap();
    let sender = yinz_ipc::ipc::IpcSenderWithContext::new(Stream::from(local).into());
    app.sender = Some(AttachedSender::new(Arc::new(Mutex::new(sender))));
    app.opening_writes = session::OpeningWrites::named(true);
    app.handshake = session::Handshake::Selected(Default::default(), None);
    app.send(ClientToServerMsg::TerminalResize {
        new_size: app.connection_geometry.seed,
    })
    .unwrap();
    assert!(socket.write_timeout().unwrap().is_some());
    app.handle_message(destination_frame(), || panic!("frame ended the attachment"))
        .unwrap();
    assert!(app.connection_geometry.received_frame);
    assert_eq!(socket.write_timeout().unwrap(), None);
}

#[test]
fn native_resurrection_staged_switch_prepares_its_own_held_checkpoint() {
    let root = tempfile::tempdir().unwrap();
    let mut app = switch_app(CliArgs::default());
    app.paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap()
            .into();
    app.connection_geometry.received_frame = false;
    let target = app.args.session_name.clone().unwrap();
    let directory = app.paths.session_info_folder(&target.clone().into());
    yinz_runtime::session_checkpoint::write_checkpoint(
        &directory,
        "",
        &(
            "layout { pane command=\"/usr/bin/true\" start_suspended=true; }".into(),
            Default::default(),
        ),
    )
    .unwrap();
    app.args.force_run_commands = true;
    let (source, _peer) = switch_peer();
    app.sender = Some(source);
    for launch in [&target, &"another-source".to_string()] {
        app.args.session_name = Some(launch.clone());
        let connection = SessionConnection {
            name: Some(target.clone().into()),
            ..Default::default()
        };
        app.begin_switch(connection, |app,_id,target,_| {
            let prepared=session::prepare_connection(&app.paths,&app.args,&app.opts,app.connection_geometry.seed,Some(&target),&[])?;
            let ClientToServerMsg::FirstClientConnected {cli_assets}=prepared.opening else {panic!("expected restore");};
            assert!(!cli_assets.force_run_layout_commands && cli_assets.supports_session_requests);
            assert!(matches!(cli_assets.layout, Some(yinz_types::data::LayoutInfo::File(path,_)) if std::path::Path::new(&path)==directory.join("session-layout.kdl")));
            Err(anyhow!("destination preparation interrupted"))
        });
        assert!(app
            .switch_notice
            .as_deref()
            .unwrap()
            .contains("destination preparation interrupted"));
        assert!(app.sender.is_some());
        assert_eq!(app.args.session_name.as_ref(), Some(launch));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn clipboard_binding_logs_null_for_a_non_utf8_wayland_socket() {
    use crate::input::clipboard_context::{Binding, DesktopContext};
    use crate::input::clipboard_helper::WaylandSeat;
    use std::os::unix::ffi::OsStrExt;

    let context = DesktopContext::Wayland {
        socket: std::ffi::OsStr::from_bytes(b"/tmp/run-\xff/wayland-0").into(),
        seat: WaylandSeat {
            global: 7,
            name: "seat0".into(),
        },
        primary: true,
    };
    let mut clipboard = Clipboard::in_memory();
    let lines = logged_during(log::Level::Info, || clipboard.bind(Binding::Bound(context)));
    assert_eq!(
        lines,
        [r#"native clipboard binding {"context":null,"refused":null}"#]
    );
}

/// A paste read off the window thread keeps its place among the user's input: keys, typed
/// text and a further paste gesture that follow it wait and are sent after it, in order.
#[cfg(target_os = "linux")]
mod deferred_paste {
    use super::*;

    fn deferred_app() -> (
        App,
        yinz_ipc::ipc::IpcReceiverWithContext<ClientToServerMsg>,
        mpsc::Receiver<u64>,
    ) {
        let mut app = switch_app(CliArgs::default());
        let (sender, peer) = switch_peer();
        app.sender = Some(sender);
        let (wake, wakes) = mpsc::channel();
        let wake = Mutex::new(wake);
        app.wake_reader = Arc::new(move |id| wake.lock().is_ok_and(|wake| wake.send(id).is_ok()));
        (app, peer, wakes)
    }

    /// A read that returns `text` once `release` fires.
    pub(super) fn gated(text: Option<&str>) -> (PasteJob, mpsc::Sender<()>) {
        let (release, gate) = mpsc::channel::<()>();
        let text = text.map(str::to_owned);
        let read: PasteJob = Box::new(move || {
            let _ = gate.recv();
            text
        });
        (read, release)
    }

    pub(super) fn resolve(app: &mut App, release: mpsc::Sender<()>, wakes: &mpsc::Receiver<u64>) {
        release.send(()).unwrap();
        assert_eq!(
            wakes.recv_timeout(yinz_test_support::default_timeout()),
            Ok(PASTE_WAKE)
        );
        app.finish_paste().unwrap();
    }

    #[test]
    #[ignore = "window on the clipboard desktop fixture's private display"]
    fn desktop_window() {
        use crate::input::clipboard_context::{Binding, DesktopContext};
        use ClipboardTarget::{Primary, Regular};
        let context: Option<DesktopContext> =
            serde_json::from_str(&std::env::var("YINZ_TEST_PASTE_CONTEXT").unwrap()).unwrap();
        let binding = context.map_or_else(|| Binding::Refused("test".into()), Binding::Bound);
        let (mut app, mut peer, wakes) = deferred_app();
        let mut clipboard = Clipboard::open();
        assert!(!clipboard.in_memory_mode());
        clipboard.read_from(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap().into());
        clipboard.bind(binding);
        *app.clipboard.lock().unwrap() = clipboard;
        let finish = |app: &mut App| {
            let id = wakes
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
            assert_eq!(id, PASTE_WAKE);
            app.dispatch_user_event(id, || panic!("window exited"));
            assert!(app.error.is_none());
        };

        let start = Instant::now();
        app.paste().unwrap();
        app.type_text("after".into()).unwrap();
        assert!(
            app.paste_worker.pending(),
            "paste blocked for {:?}",
            start.elapsed()
        );
        assert!(app.clipboard.try_lock().is_ok());
        app.write_clipboard(Primary, "primary".into());
        app.paste_from(Primary).unwrap();
        app.write_clipboard(Primary, "replacement".into());
        app.paste_from(Primary).unwrap();
        app.type_text("last".into()).unwrap();
        assert!(wakes.try_recv().is_err(), "stalled read already returned");
        finish(&mut app);
        assert!(start.elapsed() >= Duration::from_secs(2));
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "after")
        );
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Paste(s), _)) if s == "primary")
        );
        finish(&mut app);
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Paste(s), _)) if s == "replacement")
        );
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "last")
        );

        for (target, text) in [(Regular, "regular"), (Primary, "new primary")] {
            app.write_clipboard(target, text.into());
            app.paste_from(target).unwrap();
            finish(&mut app);
            assert!(
                matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Paste(s), _)) if s == text)
            );
        }
        // A displaced regular copy belongs to its gesture. A later gesture still
        // reads the desktop if another provider has since taken ownership.
        let (read, release) = gated(None);
        app.start_paste(read);
        app.set_clipboard("first".into());
        app.paste().unwrap();
        app.set_clipboard("second".into());
        let mut other = arboard::Clipboard::new().unwrap();
        other.set_text("external").unwrap();
        app.paste().unwrap();
        resolve(&mut app, release, &wakes);
        finish(&mut app);
        for expected in ["first", "external"] {
            assert!(
                matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Paste(s), _)) if s == expected)
            );
        }
        check_paste_limit(&mut app);
    }

    fn check_paste_limit(app: &mut App) {
        use crate::input::clipboard::PasteRead;
        // Run the job on this test thread to capture its warning before any IPC encoding.
        let mut paste = |text: &str| {
            app.set_clipboard(text.into());
            let read = app
                .clipboard
                .lock()
                .unwrap()
                .paste(ClipboardTarget::Regular);
            let PasteRead::Later(read) = read else {
                panic!("system paste must be deferred");
            };
            read()
        };
        let mut text = "é".repeat(2 * 1024 * 1024);
        assert!(paste(&text).as_ref() == Some(&text));
        text.push('x');
        let warnings = logged_during(log::Level::Warn, || assert!(paste(&text).is_none()));
        assert!(
            warnings
                .iter()
                .any(|line| line.contains("4 MiB paste limit")),
            "{warnings:?}"
        );
    }

    #[test]
    fn paste_preserves_a_new_drag_and_its_finalized_text() {
        for dragging in [true, false] {
            let (mut app, _peer, wakes) = deferred_app();
            let (read, release) = gated(Some("pasted"));
            app.start_paste(read);
            app.set_clipboard("queued".into());
            app.paste().unwrap();
            let (x, y) = app.content_origin((0, 0));
            let width = f64::from(app.cache.metrics().width);
            app.pointer = (f64::from(x) + 0.5 * width, f64::from(y) + 1.);
            app.start_selection();
            app.pointer.0 += 5. * width;
            app.extend_selection();
            if !dragging {
                app.finish_selection();
            }
            resolve(&mut app, release, &wakes);
            assert_eq!(app.selection_dragging(), dragging);
            assert_eq!(app.selected_text().as_deref(), Some("source"));
            if dragging {
                app.pointer.0 += 8. * width;
                app.extend_selection();
                app.finish_selection();
                assert_eq!(app.selected_text().as_deref(), Some("source content"));
            }
            app.paste().unwrap();
            assert!(!app.has_local_selection());
        }
    }

    #[test]
    fn input_after_a_deferred_paste_is_sent_after_it() {
        let (mut app, mut peer, wakes) = deferred_app();
        app.set_clipboard("second".into());
        let (read, release) = gated(Some("pasted"));
        app.start_paste(read);
        app.type_text("after".into()).unwrap();
        let enter = keyboard::Press::new(Key::Named(NamedKey::Enter), ModifiersState::empty());
        app.key_pressed(&enter, false).unwrap();
        app.paste_from(ClipboardTarget::Regular).unwrap();
        app.type_text("last".into()).unwrap();
        assert!(app.paste_worker.pending());
        resolve(&mut app, release, &wakes);
        assert!(!app.paste_worker.pending());
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Paste(s), _)) if s == "pasted")
        );
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "after")
        );
        assert!(matches!(
            peer.recv_client_msg().msg(),
            Some((ClientToServerMsg::Key { .. }, _))
        ));
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Paste(s), _)) if s == "second")
        );
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "last")
        );
        // Nothing is held once the paste resolved.
        app.type_text("live".into()).unwrap();
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "live")
        );
    }

    #[test]
    fn held_input_follows_an_empty_paste_and_drops_with_its_connection() {
        let (mut app, mut peer, wakes) = deferred_app();
        let (read, release) = gated(None);
        app.start_paste(read);
        app.type_text("kept".into()).unwrap();
        resolve(&mut app, release, &wakes);
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "kept")
        );

        let (read, release) = gated(Some("stale"));
        app.start_paste(read);
        app.type_text("old".into()).unwrap();
        app.connection_id += 1;
        app.type_text("new".into()).unwrap();
        resolve(&mut app, release, &wakes);
        assert!(
            matches!(peer.recv_client_msg().msg(), Some((ClientToServerMsg::Text(s), _)) if s == "new")
        );
    }
}

#[cfg(unix)]
#[test]
fn startup_splash_animates_until_the_live_session_is_revealed() {
    for hold_alt in [false, true] {
        check_splash_presentation(hold_alt);
    }
}

#[cfg(unix)]
fn check_splash_presentation(hold_alt: bool) {
    use crate::testing::painter::Painter;
    use yinz_client::splash::{DURATION, FRAME_INTERVAL};
    let mut app = startup_app(Default::default(), None, Options::default());
    assert!(!app.startup_allows_input());
    let (sender, mut peer) = switch_peer();
    app.sender = Some(sender);
    let change_modifiers = |app: &mut App, state: ModifiersState| {
        app.event(WindowEvent::ModifiersChanged(state.into()), || panic!())
            .unwrap();
        assert_eq!(app.modifiers, state);
    };
    let grid = Some(Size {
        rows: 30,
        cols: 100,
    });
    let extent = (1000, 600);
    let origin = (5, 7);
    let now = Instant::now();
    let first = app.splash_scene(now, grid, extent, origin).unwrap();
    assert!(first.rects.len() > 1 && !first.glyphs.is_empty());
    assert_eq!((first.rects[0].x, first.rects[0].y), (-5, -7));
    let splash = app.splash.as_mut().unwrap();
    assert_eq!(splash.wake_at(), None);
    let presented = now + DURATION;
    splash.presented(presented);
    assert_eq!(splash.wake_at(), Some(presented + FRAME_INTERVAL));
    let between_ticks = presented + FRAME_INTERVAL / 2;
    let cached = app
        .splash_scene(between_ticks, grid, extent, origin)
        .unwrap();
    assert!(std::rc::Rc::ptr_eq(&first, &cached));
    app.update_fonts(1.1, 1.0);
    let resized = app
        .splash_scene(between_ticks, grid, extent, origin)
        .unwrap();
    assert!(!std::rc::Rc::ptr_eq(&cached, &resized));
    app.cache.flush();
    let renewed = app
        .splash_scene(between_ticks, grid, extent, origin)
        .unwrap();
    assert!(!std::rc::Rc::ptr_eq(&resized, &renewed));
    let later = presented + DURATION / 2;
    assert_ne!(
        app.splash_scene(later, grid, extent, origin).unwrap().rects,
        renewed.rects
    );
    let frame = Painter::frame(30, 100, |p| {
        p.full_repaint();
        p.text(0, 0, "ready");
    });
    app.event(
        WindowEvent::MouseInput {
            device_id: winit::event::DeviceId::dummy(),
            state: ElementState::Pressed,
            button: MouseButton::Middle,
        },
        || panic!(),
    )
    .unwrap();
    assert!(app
        .buttons_pressed_before_repaint
        .contains(&MouseButton::Middle));
    app.set_clipboard("hidden paste".into());
    app.paste().unwrap();
    app.key_pressed(
        &keyboard::Press::new(Key::Character("x".into()), ModifiersState::empty()),
        false,
    )
    .unwrap();
    app.connection_geometry.received_frame = false;
    change_modifiers(&mut app, ModifiersState::ALT);
    app.handshake = session::Handshake::Selected(Default::default(), None);
    app.handle_frame(&frame, || later).unwrap();
    assert!(matches!(
        peer.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::RenderFrameAck { .. }
    ));
    assert!(!app.pane_ready());
    if !hold_alt {
        change_modifiers(&mut app, ModifiersState::empty());
    }
    assert!(app.splash_scene(later, grid, extent, origin).is_some());
    assert!(app
        .splash_scene(presented + DURATION, grid, extent, origin)
        .is_none());
    assert!(app.splash.is_none());
    assert!(app.switch_overlay(extent, origin).is_none());
    app.draw().unwrap(); // No drawable surface, so input is still blocked.
    assert!(!app.pane_ready());
    assert!(!app.startup_allows_input());
    app.event(
        WindowEvent::Ime(winit::event::Ime::Commit("あ".into())),
        || panic!(),
    )
    .unwrap();
    // The marker must be next even after the frame ACK and the draw without a surface.
    app.send(ClientToServerMsg::RequestSessionList).unwrap();
    assert!(matches!(
        peer.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::RequestSessionList
    ));
    let reveal = presented + DURATION;
    app.frame_presented(reveal, false, None).unwrap();
    assert!(app.startup_allows_input());
    assert!(app.pane_ready());
    let expected = hold_alt
        .then_some(yinz_types::keys::KeyModifier::Alt)
        .into_iter()
        .collect();
    assert!(matches!(
        peer.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::ModifiersHeld { modifiers } if modifiers == expected
    ));
    app.frame_presented(reveal + FRAME_INTERVAL, false, None)
        .unwrap();
    if hold_alt {
        change_modifiers(&mut app, ModifiersState::empty());
        assert!(matches!(
            peer.recv_client_msg().msg().unwrap().0,
            ClientToServerMsg::ModifiersHeld { modifiers } if modifiers.is_empty()
        ));
    }
    drop(app.sender.take());
    assert!(matches!(
        peer.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::ClientExited
    ));
    assert_eq!(app.state.screen().cell(0, 0).character(), 'r');
}

#[cfg(unix)]
#[test]
fn startup_splash_waits_for_replacement_presentation() {
    let (_root, paths) = own_paths();
    let mut app = startup_app(Default::default(), None, Options::default());
    app.paths = paths;
    app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    app.recovery = Some(Recovery::new(
        "host".into(),
        Replacements::default().reattach(),
    ));
    let (sender, _source) = switch_peer();
    app.sender = Some(sender);
    let now = Instant::now();
    app.frame_presented(now, true, None).unwrap();
    app.event(
        WindowEvent::ModifiersChanged(ModifiersState::ALT.into()),
        || panic!(),
    )
    .unwrap();
    app.lose_connection("lost link".into(), now);
    assert!(app.splash_scene(now, None, (768, 384), (0, 0)).is_none());
    let notice = app.switch_overlay((768, 384), (0, 0)).unwrap();
    app.frame_presented(now, false, Some(&notice)).unwrap();
    assert!(app.awaiting_live_presentation);

    let (sender, mut replacement) = switch_peer();
    app.sender = Some(sender);
    app.handshake = session::Handshake::Selected(Default::default(), None);
    app.handle_message(destination_frame(), || panic!())
        .unwrap();
    assert!(matches!(
        replacement.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::RenderFrameAck { .. }
    ));
    assert!(!app.pane_ready());
    app.frame_presented(now, false, None).unwrap();
    assert!(app.pane_ready());
    assert!(matches!(replacement.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::ModifiersHeld { modifiers } if modifiers == [yinz_types::keys::KeyModifier::Alt].into_iter().collect()
    ));
    app.frame_presented(now, false, None).unwrap();
    app.send(ClientToServerMsg::RequestSessionList).unwrap();
    assert!(matches!(
        replacement.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::RequestSessionList
    ));
    // The window saves its host in this test's own directory, which goes away here.
    app.finish_remembering_host();
}

#[cfg(unix)]
#[test]
fn startup_splash_resizes_and_yields_to_small_windows_and_errors() {
    let mut app = startup_app(Default::default(), None, Options::default());
    let now = Instant::now();
    let scene = |app: &mut App, cols, rows| {
        app.splash_scene(now, Some(Size { rows, cols }), (800, 600), (0, 0))
    };
    assert!(!scene(&mut app, 80, 28).unwrap().glyphs.is_empty());
    assert!(scene(&mut app, 80, 16).unwrap().glyphs.is_empty());
    assert!(scene(&mut app, 12, 8).is_none());
    assert!(scene(&mut app, 80, 28).is_none());

    let mut app = startup_app(Default::default(), None, Options::default());
    app.enter_startup_error(anyhow!("startup failed"));
    assert!(scene(&mut app, 80, 28).is_none());
    assert!(app.switch_overlay((800, 600), (0, 0)).is_some());
    assert!(splash::Splash::configured(
        &Config::default(),
        &Options {
            disable_splash_screen: Some(true),
            ..Default::default()
        }
    )
    .is_none());
}

#[cfg(unix)]
#[test]
fn disabled_startup_splash_forwards_modifiers_before_first_frame() {
    let options = Options {
        disable_splash_screen: Some(true),
        ..Default::default()
    };
    let mut app = startup_app(Default::default(), None, options);
    assert!(app.startup_allows_input());
    app.connection_geometry.received_frame = false;
    let (sender, mut peer) = switch_peer();
    app.sender = Some(sender);

    for (state, expected) in [
        (
            ModifiersState::ALT,
            Some(yinz_types::keys::KeyModifier::Alt),
        ),
        (ModifiersState::empty(), None),
    ] {
        app.event(WindowEvent::ModifiersChanged(state.into()), || panic!())
            .unwrap();
        assert!(matches!(
            peer.recv_client_msg().msg().unwrap().0,
            ClientToServerMsg::ModifiersHeld { modifiers } if modifiers == expected.into_iter().collect()
        ));
    }
}

#[cfg(unix)]
#[test]
fn startup_splash_skips_duration_bounded_captures() {
    let mut app = startup_app(Default::default(), Some(1), Options::default());
    assert!(app.splash.is_none());
    assert!(app.pane_ready());
    let grid = Size { rows: 24, cols: 80 };
    assert!(app
        .screensaver_scene(Instant::now(), Some(grid), (800, 600), (0, 0), false)
        .is_none());
    assert_eq!(app.artwork_wake(), None);
}

/// A focused App on a five-row screen painted by `paint`, its scene settled and its pacer
/// idle, for driving the blink timer with explicit clocks.
#[cfg(unix)]
fn blink_app(paint: impl FnOnce(&mut crate::testing::painter::Painter)) -> (App, Instant) {
    let mut app = switch_app(CliArgs::default());
    app.focused = true;
    app.settings.cursor_blink = None;
    app.settings.cursor_style = None;
    app.settings.cursor_unfocused_hollow = None;
    app.state = crate::testing::painter::Painter::state(5, 18, paint);
    refresh_cursor_scene(&mut app);
    refresh_cursor_scene(&mut app);
    let now = Instant::now();
    app.pacer.drawn(now);
    (app, now)
}

#[cfg(unix)]
fn blinking_text(painter: &mut crate::testing::painter::Painter, row: usize) {
    painter.styled(row, 0, "blinks", |cell| {
        cell.attrs |= yinz_types::structured_render::ATTR_SLOW_BLINK
    });
}

/// Asserts the blink timer is idle: no deadline, the phase at rest, no damage, no draw and
/// no wake of its own.
#[cfg(unix)]
fn assert_blink_idle(app: &mut App, now: Instant, context: &str) {
    assert_eq!(app.next_blink, None, "{context}: armed");
    assert_eq!(app.blink, BlinkPhase::On, "{context}: phase");
    assert_eq!(app.pacer.decide(now), Decision::Idle, "{context}: draw");
    assert_eq!(app.next_wake(now, Decision::Idle), None, "{context}: wake");
    refresh_cursor_scene(app);
    assert!(
        app.retained.rebuilt_rows().is_empty() && !app.retained.rebuilt_everything(),
        "{context}: damage"
    );
}

#[test]
#[cfg(unix)]
fn monitor_refresh_follows_the_output_without_waking_an_idle_window() {
    let (mut app, now) = blink_app(|p| p.hidden_cursor(1, 3));
    for (reported, nanos) in [
        (None, 16_666_666),
        (Some(144_000), 6_944_444),
        (None, 6_944_444),
        (Some(0), 6_944_444),
        (Some(144_000), 6_944_444),
        (Some(60_000), 16_666_666),
        (None, 16_666_666),
    ] {
        app.apply_monitor_refresh(reported);
        assert_eq!(app.pacer.interval(), Duration::from_nanos(nanos));
        assert_blink_idle(&mut app, now, "monitor refresh");
    }
}

#[test]
#[cfg(unix)]
fn monitor_refresh_retimes_a_pending_draw_from_the_last_present() {
    let (mut app, now) = blink_app(|p| p.hidden_cursor(1, 3));
    app.pacer.schedule();
    app.apply_monitor_refresh(Some(144_000));
    let due = now + Duration::from_nanos(6_944_444);
    assert_eq!(app.pacer.decide(now), Decision::At(due));
    assert_eq!(app.pacer.decide(due), Decision::Now);
}

#[test]
#[cfg(unix)]
fn blink_timer_stays_idle_when_nothing_blinks() {
    type Case = (
        &'static str,
        fn(&mut App),
        fn(&mut crate::testing::painter::Painter),
    );
    let cases: [Case; 4] = [
        (
            "focused with cursor_blink false",
            |app| app.settings.cursor_blink = Some(false),
            |p| p.blinking_cursor(1, 3, CursorShape::Block),
        ),
        (
            "unfocused with the default hollow cursor",
            |app| app.focused = false,
            |p| p.blinking_cursor(1, 3, CursorShape::Block),
        ),
        ("hidden cursor", |_| {}, |p| p.hidden_cursor(1, 3)),
        (
            "steady cursor",
            |_| {},
            |p| p.cursor(1, 3, CursorShape::Block),
        ),
    ];
    for (context, configure, paint) in cases {
        let (mut app, now) = blink_app(|p| {
            p.text(0, 0, "steady text");
            paint(p);
        });
        configure(&mut app);
        refresh_cursor_scene(&mut app);
        for at in [now, now + BLINK_INTERVAL, now + 3 * BLINK_INTERVAL] {
            app.blink_tick(at);
            assert_blink_idle(&mut app, at, context);
        }
    }
}

#[test]
#[cfg(unix)]
fn blink_tick_damages_only_blinking_rows_and_the_cursor_row() {
    let (mut app, now) = blink_app(|p| {
        p.text(0, 0, "steady text");
        p.text(2, 0, "more steady text");
        blinking_text(p, 3);
        p.blinking_cursor(1, 3, CursorShape::Block);
    });
    app.blink_tick(now);
    assert_eq!(app.next_blink, Some(now + BLINK_INTERVAL), "arming");
    assert_eq!(app.blink, BlinkPhase::On);
    assert_eq!(
        app.pacer.decide(now),
        Decision::Idle,
        "arming draws nothing"
    );
    assert_eq!(
        app.next_wake(now, Decision::Idle),
        Some(now + BLINK_INTERVAL)
    );
    app.blink_tick(now + BLINK_INTERVAL - Duration::from_millis(1));
    assert_eq!(app.blink, BlinkPhase::On, "flipped early");

    let mut at = now;
    for phase in [BlinkPhase::Off, BlinkPhase::On, BlinkPhase::Off] {
        at += BLINK_INTERVAL;
        app.blink_tick(at);
        assert_eq!(app.blink, phase);
        assert_eq!(app.next_blink, Some(at + BLINK_INTERVAL));
        assert_ne!(app.pacer.decide(at), Decision::Idle, "{phase:?}: no draw");
        refresh_cursor_scene(&mut app);
        assert!(!app.retained.rebuilt_everything(), "{phase:?}");
        assert_eq!(app.retained.rebuilt_rows(), [1, 3], "{phase:?}");
        assert_eq!(
            app.retained.flatten(),
            fresh_unfocused_hollow_scene(&mut app),
            "{phase:?}"
        );
        app.pacer.drawn(at);
    }
}

#[test]
#[cfg(unix)]
fn blink_timer_rearms_on_each_trigger() {
    use crate::testing::painter::Painter;
    type Case = (
        &'static str,
        fn(&mut Painter),
        fn(&mut App),
        fn(&mut App, Instant),
    );
    let cases: [Case; 6] = [
        (
            "a frame with blinking cells",
            |p| p.cursor(1, 3, CursorShape::Block),
            |_| {},
            |app, now| {
                let frame = Painter::applied(&mut app.state, |p| {
                    blinking_text(p, 3);
                    p.cursor(1, 3, CursorShape::Block);
                });
                app.present_frame(frame, now);
            },
        ),
        (
            "a blinking DECSCUSR",
            |p| p.cursor(1, 3, CursorShape::Block),
            |_| {},
            |app, now| {
                let frame = Painter::applied(&mut app.state, |p| {
                    p.blinking_cursor(1, 3, CursorShape::Block)
                });
                app.present_frame(frame, now);
            },
        ),
        (
            "cursor_blink unset again",
            |p| p.blinking_cursor(1, 3, CursorShape::Block),
            |app| app.settings.cursor_blink = Some(false),
            |app, _| {
                let previous = app.cursor_options();
                app.settings.cursor_blink = None;
                app.cursor_options_changed(previous);
            },
        ),
        (
            "cursor_blink forced on",
            |p| p.cursor(1, 3, CursorShape::Block),
            |app| app.settings.cursor_blink = Some(false),
            |app, _| {
                let previous = app.cursor_options();
                app.settings.cursor_blink = Some(true);
                app.cursor_options_changed(previous);
            },
        ),
        (
            "focus regained without the hollow cursor",
            |p| p.blinking_cursor(1, 3, CursorShape::Block),
            |app| app.focused = false,
            |app, _| app.set_focused(true).unwrap(),
        ),
        (
            "a hidden cursor shown",
            |p| p.hidden_cursor(1, 3),
            |_| {},
            |app, now| {
                let frame = Painter::applied(&mut app.state, |p| {
                    p.blinking_cursor(1, 3, CursorShape::Block)
                });
                app.present_frame(frame, now);
            },
        ),
    ];
    for (context, paint, configure, trigger) in cases {
        let (mut app, now) = blink_app(|p| {
            p.text(0, 0, "steady text");
            paint(p);
        });
        let (sender, _peer) = switch_peer();
        app.sender = Some(sender);
        configure(&mut app);
        refresh_cursor_scene(&mut app);
        app.blink_tick(now);
        assert_blink_idle(&mut app, now, context);

        let armed = now + Duration::from_millis(1);
        trigger(&mut app, armed);
        app.blink_tick(armed);
        assert_eq!(app.next_blink, Some(armed + BLINK_INTERVAL), "{context}");
        assert_eq!(app.blink, BlinkPhase::On, "{context}");
        refresh_cursor_scene(&mut app);
        assert_eq!(
            app.retained.flatten(),
            fresh_unfocused_hollow_scene(&mut app),
            "{context}: armed"
        );
        app.pacer.drawn(armed);

        let flip = armed + BLINK_INTERVAL;
        app.blink_tick(flip);
        assert_eq!(app.blink, BlinkPhase::Off, "{context}: first tick");
        assert_ne!(app.pacer.decide(flip), Decision::Idle, "{context}");
        refresh_cursor_scene(&mut app);
        assert_eq!(
            app.retained.flatten(),
            fresh_unfocused_hollow_scene(&mut app),
            "{context}: first tick"
        );
    }
}

#[test]
#[cfg(unix)]
fn blink_stop_while_off_leaves_scene_correct() {
    use crate::testing::painter::Painter;
    type Case = (&'static str, fn(&mut Painter), fn(&mut App, Instant));
    let cases: [Case; 4] = [
        (
            "focus lost with the hollow cursor",
            |p| p.blinking_cursor(1, 3, CursorShape::Block),
            |app, _| app.set_focused(false).unwrap(),
        ),
        (
            "cursor_blink false",
            |p| p.blinking_cursor(1, 3, CursorShape::Block),
            |app, _| {
                let previous = app.cursor_options();
                app.settings.cursor_blink = Some(false);
                app.cursor_options_changed(previous);
            },
        ),
        (
            "a steady DECSCUSR",
            |p| p.blinking_cursor(1, 3, CursorShape::Block),
            |app, now| {
                let frame =
                    Painter::applied(&mut app.state, |p| p.cursor(1, 3, CursorShape::Block));
                app.present_frame(frame, now);
            },
        ),
        (
            "a frame clearing the cell blink attribute",
            |p| {
                blinking_text(p, 3);
                p.cursor(1, 3, CursorShape::Block);
            },
            |app, now| {
                let frame = Painter::applied(&mut app.state, |p| {
                    p.text(3, 0, "blinks");
                    p.cursor(1, 3, CursorShape::Block);
                });
                app.present_frame(frame, now);
            },
        ),
    ];
    for (context, paint, stop) in cases {
        let (mut app, now) = blink_app(|p| {
            p.text(0, 0, "steady text");
            paint(p);
        });
        let (sender, _peer) = switch_peer();
        app.sender = Some(sender);
        app.blink_tick(now);
        let off = now + BLINK_INTERVAL;
        app.blink_tick(off);
        assert_eq!(app.blink, BlinkPhase::Off, "{context}");
        refresh_cursor_scene(&mut app);
        let blinked = app.retained.flatten();
        assert_eq!(blinked, fresh_unfocused_hollow_scene(&mut app), "{context}");
        app.pacer.drawn(off);

        let stopped = off + Duration::from_millis(100);
        stop(&mut app, stopped);
        app.blink_tick(stopped);
        assert_eq!(app.next_blink, None, "{context}: still armed");
        assert_eq!(app.blink, BlinkPhase::On, "{context}: phase left Off");
        refresh_cursor_scene(&mut app);
        let healed = app.retained.flatten();
        assert_eq!(healed, fresh_unfocused_hollow_scene(&mut app), "{context}");
        assert_ne!(healed, blinked, "{context}: the stop changed nothing");
    }
}

#[test]
#[cfg(unix)]
fn blink_idle_wake_merge_keeps_every_other_deadline() {
    let (mut app, now) = blink_app(|p| p.cursor(1, 3, CursorShape::Block));
    app.blink_tick(now);
    assert_eq!(
        app.next_wake(now, Decision::Idle),
        None,
        "an idle window sleeps"
    );
    assert_eq!(
        app.next_wake(now, Decision::Now),
        None,
        "a redraw is not a wake"
    );
    let paced = now + Duration::from_millis(7);
    assert_eq!(app.next_wake(now, Decision::At(paced)), Some(paced));

    // A deadline later than an absent one is still kept, and the earliest of several wins.
    app.args.duration_secs = Some(30);
    let capture = app.capture_deadline().unwrap();
    assert_eq!(app.next_wake(now, Decision::Idle), Some(capture));
    app.connection_geometry.received_frame = false;
    let first_frame = app.connection_geometry.first_frame_deadline;
    assert_eq!(
        app.next_wake(now, Decision::Idle),
        Some(capture.min(first_frame))
    );
    app.connection_geometry.received_frame = true;
    let _peer = stage_test_switch(&mut app, 7, now, Err(anyhow!("not opened")));
    let pending = now + FIRST_FRAME_TIMEOUT;
    assert_eq!(
        app.next_wake(now, Decision::Idle),
        Some(capture.min(pending))
    );
    assert_eq!(app.next_wake(now, Decision::At(paced)), Some(paced));
    app.pending_switch = None;
    app.args.duration_secs = None;

    // The armed blink timer wakes the window unless something is due sooner.
    let frame = crate::testing::painter::Painter::applied(&mut app.state, |p| {
        p.blinking_cursor(1, 3, CursorShape::Block)
    });
    app.present_frame(frame, now);
    app.blink_tick(now);
    assert_eq!(
        app.next_wake(now, Decision::Idle),
        Some(now + BLINK_INTERVAL)
    );
    assert_eq!(app.next_wake(now, Decision::At(paced)), Some(paced));
}

#[test]
#[cfg(unix)]
fn blink_idle_window_still_wakes_to_retry_an_atlas_overflow() {
    use crate::render::atlas::GlyphCache;
    use crate::text::font::{FontStack, DEFAULT_FONT_SIZE};
    let (mut app, _) = blink_app(|p| {
        p.text(0, 0, "abcdefghijklmnopqrstuvwxyz0123456789");
        p.text(1, 0, "ABCDEFGHIJKLMNOPQRSTUVWXYZ!?#$%&*+-=");
        p.text(
            2,
            0,
            "\u{4f60}\u{597d}\u{4e16}\u{754c}\u{6f22}\u{5b57}\u{4e2d}\u{6587}",
        );
        p.text(
            3,
            0,
            "\u{3042}\u{3044}\u{3046}\u{3048}\u{304a}\u{30a2}\u{30a4}\u{30a6}",
        );
        p.cursor(4, 0, CursorShape::Block);
    });
    app.cache = GlyphCache::tiny(FontStack::embedded(DEFAULT_FONT_SIZE).unwrap());
    app.retained.mark_everything();
    refresh_cursor_scene(&mut app);
    assert!(
        app.cache.exhausted(),
        "the screen must overflow the tiny atlas"
    );
    let retry = app.cache.retry_at().expect("an overflow leaves a retry");
    let before = retry - Duration::from_millis(1);
    app.blink_tick(before);
    assert_eq!(app.next_blink, None, "nothing blinks");

    app.schedule_due_redraws(before);
    assert_eq!(app.pacer.decide(before), Decision::Idle, "retried early");
    assert_eq!(app.next_wake(before, Decision::Idle), Some(retry));

    app.schedule_due_redraws(retry);
    assert_ne!(
        app.pacer.decide(retry),
        Decision::Idle,
        "no retry at the deadline"
    );
    assert_eq!(
        app.next_wake(retry, Decision::Idle),
        None,
        "a past retry is not a wake"
    );
}

#[test]
#[cfg(unix)]
fn suspend_wake_replaces_the_blink_wake_only_for_a_connected_recoverable_attachment() {
    use crate::prepared_tests::stub_ssh;
    const TEST: &str = "window::tests::suspend_wake_replaces_the_blink_wake_only_for_a_connected_recoverable_attachment";
    if stub_ssh() {
        return;
    }
    // A local window, attached or not, never wakes to sample the detector.
    let (mut local, now) = blink_app(|p| p.cursor(1, 3, CursorShape::Block));
    assert_eq!(local.suspend_wake(now), None);
    local.sender = Some(switch_peer().0);
    assert_eq!(local.suspend_wake(now), None);
    assert_eq!(local.next_wake(now, Decision::Idle), None);

    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    let now = Instant::now();
    // Whatever the cursor does, the detector's wake stands on its own.
    window.app.next_blink = None;
    let poll = super::recovery::SUSPEND_POLL;
    assert_eq!(window.app.suspend_wake(now), Some(now + poll));
    assert_eq!(window.app.next_wake(now, Decision::Idle), Some(now + poll));

    // Once the attachment is lost, the recovery wake takes over.
    window.lose();
    let now = Instant::now();
    assert_eq!(window.app.suspend_wake(now), None);
    assert!(window.app.recovery_wake(now).is_some());
    window.finish();
}

/// Walks a recovery overlay through `steps` wakes from `from`, emulating a draw at each.
/// Every wake is the first instant the overlay's text changes. The loop schedules a draw
/// then and not a nanosecond before, although the blink timer stays idle.
#[cfg(unix)]
fn assert_recovery_redraws_follow_the_overlay(
    app: &mut App,
    from: Instant,
    steps: usize,
    context: &str,
) {
    let mut at = from;
    for step in 0..steps {
        let context = format!("{context}, step {step}");
        // What a draw at `at` records.
        app.drawn_recovery = app.recovery_overlay(at);
        app.pacer.drawn(at);
        let wake = app.recovery_wake(at).unwrap();
        assert!(
            wake > at && wake <= at + Duration::from_secs(1),
            "{context}: wake"
        );
        assert!(
            app.next_wake(at, Decision::Idle)
                .is_some_and(|next| next <= wake),
            "{context}: loop wake"
        );
        let before = wake - Duration::from_nanos(1);
        assert_eq!(
            app.recovery_overlay(before),
            app.drawn_recovery,
            "{context}: changed before the wake"
        );
        app.blink_tick(before);
        app.schedule_due_redraws(before);
        assert_eq!(
            app.pacer.decide(before),
            Decision::Idle,
            "{context}: early draw"
        );
        assert_ne!(
            app.recovery_overlay(wake),
            app.drawn_recovery,
            "{context}: unchanged at the wake"
        );
        app.blink_tick(wake);
        assert_eq!(app.next_blink, None, "{context}: blink armed");
        app.schedule_due_redraws(wake);
        assert_ne!(app.pacer.decide(wake), Decision::Idle, "{context}: no draw");
        at = wake;
    }
}

#[test]
#[cfg(unix)]
fn blink_idle_recovery_overlay_redraws_as_its_countdown_advances() {
    use crate::prepared_tests::{stub_ssh, Fixture, Mode};
    const TEST: &str =
        "window::tests::blink_idle_recovery_overlay_redraws_as_its_countdown_advances";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let mut window = RemoteWindow::attach(TEST, true, &replacements);
    // Unfocused, the default hollow cursor does not blink, so no blink tick repaints.
    window.app.focused = false;
    window.app.settings.cursor_unfocused_hollow = None;
    window.lose();
    window.tick(Instant::now());
    window.pump("the first attempt to fail", |app| {
        app.pending_switch.is_none()
    });
    let shown = Instant::now();
    // A backoff of a fractional number of seconds, so the countdown's whole-second text
    // changes between the loop's one-second wakes.
    let next_retry = shown + Duration::from_millis(4_300);
    window
        .app
        .recovery
        .as_mut()
        .and_then(|recovery| recovery.reconnecting.as_mut())
        .unwrap()
        .next_retry = Some(next_retry);
    window.app.recovery_frame_presented(shown);
    window.app.blink_tick(shown);
    assert_eq!(window.app.next_blink, None, "nothing blinks");

    // A draw records the overlay it showed, and a drawn overlay is not stale.
    assert!(window.overlay().is_some());
    let drawn = window.app.drawn_recovery.clone().expect("recorded overlay");
    assert!(drawn.progress.contains("next retry"), "{drawn:?}");
    window.app.drawn_recovery = window.app.recovery_overlay(shown);
    window.app.pacer.drawn(shown);
    window.app.schedule_due_redraws(shown);
    assert_eq!(window.app.pacer.decide(shown), Decision::Idle);

    // The backoff countdown and the arming of the Ctrl+Shift+Q and retry hints.
    let armed = shown + recovery::RECOVERY_CANCEL_ARMING;
    assert!(!drawn.cancel_armed);
    assert!(window.app.recovery_overlay(armed).unwrap().cancel_armed);
    // 5s, then 4s at 0.3 s, the hints at 1 s, then 3s, 2s and 1s a second apart.
    assert_recovery_redraws_follow_the_overlay(&mut window.app, shown, 5, "backoff");

    // A staged attempt counts down its connection deadline the same way.
    let (staged, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(next_retry);
    let _peer = staged.accept_peer();
    assert!(window
        .app
        .recovery_overlay(next_retry)
        .unwrap()
        .progress
        .contains("connecting"));
    assert_recovery_redraws_follow_the_overlay(&mut window.app, next_retry, 3, "attempt");
    window.finish();
}

/// Notch mode: the band replaces the top margin, the rows that fit are centred in it,
/// every other row starts at its bottom edge, and the pointer anywhere in the band is on
/// one of its rows.
#[test]
fn notch_band_geometry_origins_and_pointer() {
    let metrics = padding_test_metrics(20, 30);
    let band = notch::NotchBand {
        notch: notch::NotchGeometry {
            width: 330,
            height: 64,
        },
        window_width: 2560,
        compact: None,
        multirow: false,
        text: crate::text::font::TextSpan { top: 4, height: 24 },
        gap: 2,
        most_rows: u32::MAX,
        group_row: false,
    };
    for balance in [false, true] {
        let layout = PaddingLayout {
            margins: Margins {
                left: 10,
                top: 12,
                right: 3,
                bottom: 4,
            },
            balance,
            band: Some(band),
        };
        // 1664 high: one band row, then (1664 - 64 - 4) / 30 = 53 rows.
        let geometry = Geometry::calculate(2560, 1664, layout, metrics).unwrap();
        assert_eq!(geometry.grid.rows, 54);
        assert_eq!(geometry.grid.cols, (2560 - 13) / 20);
        let origin = layout.origin(2560, 1664, geometry.grid, metrics);
        assert_eq!(origin.0, 13, "the band shares the centred columns");
        assert_eq!(origin.1, 64 - 30, "rows are not balanced vertically");
        let first = layout.band_origin(origin, metrics).unwrap();
        assert_eq!(first.origin, (origin.0, 17));
        assert_eq!((first.height, first.rows), (64, 1));
        assert_eq!((first.cell, first.pitch, first.crop), (30, 30, 0));

        let size = crate::emulation::screen_buffer::TermSize {
            rows: geometry.grid.rows,
            cols: geometry.grid.cols,
        };
        let x = f64::from(origin.0) + 5.0;
        let row_at = |layout: PaddingLayout, origin: (i32, i32), y: f64| {
            let pointer = (x, layout.grid_y(y, origin, metrics));
            assert!(!pointer_past_grid(pointer, origin, metrics, size), "{y}");
            pointer_cell(pointer, origin, metrics, size).0
        };
        for y in [0.0, 16.0, 17.0, 46.0, 63.9] {
            assert_eq!(row_at(layout, origin, y), 0, "y = {y}");
        }
        assert_eq!(row_at(layout, origin, 64.0), 1);
        assert_eq!(row_at(layout, origin, 93.9), 1);
        assert_eq!(row_at(layout, origin, 94.0), 2);

        // Two 30-pixel rows fit in the 64-pixel band, from y = 2.
        let two = PaddingLayout {
            band: Some(notch::NotchBand {
                multirow: true,
                ..band
            }),
            ..layout
        };
        let geometry = Geometry::calculate(2560, 1664, two, metrics).unwrap();
        assert_eq!(geometry.grid.rows, 55);
        let origin = two.origin(2560, 1664, geometry.grid, metrics);
        assert_eq!(origin.1, 64 - 2 * 30);
        let first = two.band_origin(origin, metrics).unwrap();
        assert_eq!((first.origin.1, first.rows), (2, 2));
        for (y, row) in [
            (0.0, 0),
            (2.0, 0),
            (31.9, 0),
            (32.0, 1),
            (61.9, 1),
            (63.9, 1),
            (64.0, 2),
            (94.0, 3),
        ] {
            assert_eq!(row_at(two, origin, y), row, "y = {y}");
        }

        // Three rows fit without the blank space around their letters, 21 pixels apart. The
        // grid then starts above the window, so that the fourth row is at the band's edge.
        let text = crate::text::font::TextSpan { top: 6, height: 19 };
        let three = PaddingLayout {
            band: two.band.map(|band| notch::NotchBand { text, ..band }),
            ..layout
        };
        let geometry = Geometry::calculate(2560, 1664, three, metrics).unwrap();
        assert_eq!(geometry.grid.rows, 56);
        let origin = three.origin(2560, 1664, geometry.grid, metrics);
        assert_eq!(origin.1, 64 - 3 * 30);
        let first = three.band_origin(origin, metrics).unwrap();
        assert_eq!((first.origin.1, first.height, first.rows), (0, 64, 3));
        assert_eq!((first.cell, first.pitch, first.crop), (30, 21, 5));
        assert_eq!([0, 1, 2].map(|row| first.cell_y(row)), [-5, 16, 37]);
        for (y, row) in [
            (0.0, 0),
            (20.9, 0),
            (21.0, 1),
            (41.9, 1),
            (42.0, 2),
            (63.9, 2),
            (64.0, 3),
            (93.9, 3),
            (94.0, 4),
        ] {
            assert_eq!(row_at(three, origin, y), row, "y = {y}");
        }
        // Above the window it is past the grid, on the first row, however far up that starts.
        let spread = PaddingLayout {
            band: three.band.map(|band| notch::NotchBand {
                text: crate::text::font::TextSpan { top: 2, height: 10 },
                ..band
            }),
            ..three
        };
        let high = spread.origin(2560, 1664, geometry.grid, metrics);
        assert!(high.1 < -30, "{high:?}");
        for (layout, origin) in [(two, (origin.0, 4)), (three, origin), (spread, high)] {
            for y in [-0.5, -1.0, -20.0, -500.0] {
                let pointer = (x, layout.grid_y(y, origin, metrics));
                assert!(pointer_past_grid(pointer, origin, metrics, size), "{y}");
                assert_eq!(pointer_cell(pointer, origin, metrics, size).0, 0, "{y}");
            }
        }
        // The pointer is where the cell under it was drawn.
        assert_eq!(
            three.grid_y(23.0, origin, metrics),
            -26.0 + 30.0 + 2.0 + 5.0
        );
    }
    // A row for tab groups takes a cell more, so that the grid keeps its rows.
    for text in [
        band.text,
        crate::text::font::TextSpan { top: 6, height: 19 },
    ] {
        for height in [1080, 1440, 1664, 1665, 1690] {
            let layout = |group_row| PaddingLayout {
                band: Some(notch::NotchBand {
                    notch: notch::NotchBand::tall(64),
                    multirow: true,
                    text,
                    group_row,
                    ..band
                }),
                ..PaddingLayout::default()
            };
            let [plain, grouped] = [false, true].map(layout);
            let grid = |layout| {
                Geometry::calculate(2560, height, layout, metrics)
                    .unwrap()
                    .grid
            };
            assert_eq!(grid(plain), grid(grouped), "{height}");
            assert_eq!(
                plain.band_rows(metrics) + 1,
                grouped.band_rows(metrics),
                "{height}"
            );
            // Everything below the band stays where it is.
            assert_eq!(
                plain.origin(2560, height, grid(plain), metrics),
                grouped.origin(2560, height, grid(grouped), metrics)
            );
        }
    }
    // Cells taller than the notch make the band one cell high.
    let tall = padding_test_metrics(20, 80);
    let layout = PaddingLayout {
        band: Some(band),
        ..PaddingLayout::default()
    };
    let geometry = Geometry::calculate(2560, 1664, layout, tall).unwrap();
    let origin = layout.origin(2560, 1664, geometry.grid, tall);
    assert_eq!(origin.1, 0);
    assert_eq!(layout.band_origin(origin, tall).unwrap().origin.1, 0);
    // Without a band nothing changes.
    let plain = PaddingLayout::default();
    assert_eq!(plain.band_origin((0, 0), metrics), None);
    assert_eq!(
        Geometry::calculate(2560, 1664, plain, metrics)
            .unwrap()
            .grid
            .rows,
        1664 / 30
    );
}

#[cfg(unix)]
#[test]
fn pane_grid_only_tagged_graphical_offers_opt_in_and_accept_old_agreements() {
    use yinz_types::render_negotiation as caps;
    let endpoint = session::Endpoint::Forwarded(Some("old".into()));
    let mut app = switch_app(Default::default());
    let mut window = |record, duration_secs| {
        app.args.record = record;
        app.args.duration_secs = duration_secs;
        app.opening_handshake(&endpoint)
    };
    let wheel = caps::CTRL_WHEEL_TEXT_SIZE;
    let grids = caps::PANE_GRIDS
        | caps::COMPACT_TAB_BAR
        | caps::PANE_TEXT_SCALES
        | caps::PANE_TITLES
        | caps::TALL_TABS
        | caps::NAVIGATION
        | caps::INPUT_ACKS;
    // A remote session can have panes for the apps of this computer.
    let apps = if cfg!(target_os = "linux") {
        caps::PANE_HEADERS | caps::APP_PANES | caps::LOCKED_MODE | caps::APP_KEYS
    } else {
        0
    };
    for (tagged, mut handshake, extra_features) in [
        (true, session::Handshake::Opening, 0),
        (false, window(None, None), wheel | apps),
        (true, window(Some("recording.frames".into()), None), wheel),
        (true, window(None, Some(5)), wheel),
        (true, window(None, None), wheel | grids | apps),
        (
            true,
            session::Handshake::CaptureOpening { input_acks: false },
            wheel | grids | apps,
        ),
    ] {
        let (sender, mut peer) = switch_peer();
        if tagged {
            peer.bind_server_attachment(caps::AttachmentGeneration([7; 16]))
                .unwrap();
        }
        let mut server = peer.get_sender::<ServerToClientMsg>().unwrap();
        let mut reader = sender
            .0
            .lock()
            .unwrap()
            .get_receiver::<ServerToClientMsg>()
            .unwrap();
        server
            .send_server_msg(advertisement(Some(caps::REVISION)))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut receive = || {
            let message = reader
                .recv_native_server_msg(Some(deadline))
                .msg()
                .unwrap()
                .0;
            handshake
                .control(&message, &endpoint, "work", &sender.0, deadline, None)
                .unwrap()
        };
        assert!(receive());
        let ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(mut offer)) = peer
            .recv_attachment_request(Some(deadline))
            .unwrap()
            .msg()
            .unwrap()
            .0
        else {
            panic!("missing offer")
        };
        // The whole offer: the yinz `native_terminal` test of a forwarded window pins the same
        // features against a real session, so a new one belongs in both.
        let mut whole = caps::Offer::reader(None);
        whole.features |= extra_features;
        assert_eq!(offer, whole);
        offer.features &= !(caps::PANE_GRIDS | caps::INPUT_ACKS | wheel | apps);
        server
            .send_server_msg(ServerToClientMsg::NativeRenderResult(
                caps::Decision::Selected(offer.select(None).unwrap()),
            ))
            .unwrap();
        assert!(receive());
        let mut state = crate::emulation::terminal::TerminalState::new(1, 1);
        handshake.begin_frames(&mut state).unwrap();
        assert!(!state.negotiated(wheel));
        assert!(!state.negotiated(caps::PANE_GRIDS));
        assert!(!state.negotiated(caps::NAVIGATION));
        assert!(!state.negotiated(caps::INPUT_ACKS));
        assert!(!state.negotiated(caps::PANE_HEADERS));
        assert!(!state.negotiated(caps::APP_PANES));
        assert!(!state.negotiated(caps::LOCKED_MODE));
        assert!(!state.negotiated(caps::APP_KEYS));
    }
}

#[cfg(unix)]
#[test]
fn parked_bookmarks_release_tunnel_before_signal_deadline() {
    session_commit::signal_switch(session_commit::BlockedSwitch::Idle);
}

#[cfg(unix)]
#[test]
fn signal_interrupts_a_blocked_bookmark_confirmation() {
    session_commit::signal_switch(session_commit::BlockedSwitch::Return);
}

#[cfg(unix)]
#[test]
fn signal_interrupts_targeted_confirmation_with_parked_tunnel() {
    session_commit::signal_switch(session_commit::BlockedSwitch::Target);
}

#[cfg(unix)]
#[test]
fn signal_interrupts_staged_query_with_parked_tunnel() {
    session_commit::signal_switch(session_commit::BlockedSwitch::Query);
}

#[cfg(unix)]
#[test]
fn native_window_settings_skip_unselected_unreadable_theme() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().canonicalize().unwrap();
    let main = config_dir.join("config.kdl");
    let themes = config_dir.join("themes");
    std::fs::create_dir(&themes).unwrap();
    let missing = themes.join("missing.kdl");
    std::os::unix::fs::symlink("absent", &missing).unwrap();
    std::fs::write(
        themes.join("good.kdl"),
        "themes { good { fg 1; bg 2; red 3; green 4; yellow 5; blue 6; magenta 7; orange 8; cyan 9; black 10; white 11; }; }",
    )
    .unwrap();
    let opts = CliArgs {
        config: Some(main.clone()),
        config_dir: Some(config_dir),
        ..Default::default()
    };
    let settings = "terminal { system_fonts false; }";
    std::fs::write(&main, format!("theme \"good\"\n{settings}")).unwrap();
    let paths = crate::testing::paths();
    let (config, _) = load_native_config(&opts, &paths).unwrap();
    assert!(config.themes.get_theme("good").is_some());
    let active = effective_font_options(&config.terminal, 1.0, 1.0);
    PreparedReload::load(&paths, &opts, &active, 1.0, 1.0).unwrap();

    std::fs::write(&main, format!("theme \"missing\"\n{settings}")).unwrap();
    let errors = [
        load_native_config(&opts, &paths).err(),
        PreparedReload::load(&paths, &opts, &active, 1.0, 1.0).err(),
    ];
    for error in errors {
        let error = format!("{:#}", error.expect("a selected theme is required"));
        assert!(
            error.contains(missing.to_str().unwrap())
                && error.contains("Restore a readable regular file at the reported path"),
            "{error}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_font_reload_retries_each_window_and_logs_once() {
    check_font_reload(false);
}

#[cfg(target_os = "linux")]
#[test]
fn scanner_font_reload_retries_each_window_and_logs_once() {
    check_font_reload(true);
}

#[cfg(target_os = "linux")]
fn check_font_reload(scanner: bool) {
    use crate::text::discovery::Discovery;
    use crate::text::font::{FaceStyle, LabelKind};
    use std::fs;

    // Isolate Fontconfig and the process logger from other tests.
    const ROOT: &str = "YINZ_TEST_NATIVE_FONT_ROOT";
    let Some(root) = std::env::var_os(ROOT).map(std::path::PathBuf::from) else {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("fonts.conf");
        fs::write(
            &file,
            format!(
                "<fontconfig><dir>{}/fonts</dir><cachedir>{}/cache</cachedir></fontconfig>",
                root.display(),
                root.display()
            ),
        )
        .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(ROOT, root)
            .env("FONTCONFIG_FILE", file)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let fonts = root.join("fonts");
    fs::create_dir(&fonts).unwrap();
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    // Fontconfig compares a directory's modification time with its cache in whole seconds, so it
    // misses a font added within a second of the last scan. Give each change its own second.
    let mut changes = 0;
    let mut install = |asset: &str, name: &str| {
        fs::copy(assets.join(asset), fonts.join(name)).unwrap();
        changes += 1;
        let modified = std::time::UNIX_EPOCH + Duration::from_secs(changes);
        fs::File::open(&fonts)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    };
    let (_log_root, paths) = own_paths();
    yinz_runtime::logging::configure_logger(&paths).unwrap();
    let file = root.join("config.kdl");
    let opts = CliArgs {
        config: Some(file.clone()),
        config_dir: Some(root),
        ..Default::default()
    };
    let mut windows = [switch_app(opts.clone()), switch_app(opts)];
    let finish = |app: &mut App| {
        app.dispatch_user_event(FONT_WAKE, || panic!("unexpected exit"));
        assert!(app.font_reload.is_none());
    };
    let wake_channel = |app: &mut App| {
        let (sender, wakes) = mpsc::channel();
        app.wake_reader = Arc::new(move |id| sender.send(id).is_ok());
        wakes
    };
    let timeout = yinz_test_support::default_timeout();
    let app = &mut windows[0];
    fs::write(&file, "terminal { padding 8; }").unwrap();
    let wakes = wake_channel(app);
    let (release, blocked) = mpsc::channel();
    app.reload_with(ReloadSource::Server, move || {
        blocked.recv_timeout(timeout).unwrap();
        Discovery::refresh()
    })
    .unwrap();
    assert!(app.font_reload.is_some());
    app.update_fonts(1.25, 1.5);
    assert!(!app.active_fonts.system_fonts);
    release.send(()).unwrap();
    assert_eq!(wakes.recv_timeout(timeout).unwrap(), FONT_WAKE);
    finish(app);
    assert_eq!(app.settings.padding, Some(8.0));
    assert!(!app.active_fonts.system_fonts);

    // Start with system fonts enabled but no usable database.
    app.settings.system_fonts = None;
    app.update_fonts(1.0, 1.0);
    assert!(!app.cache.fonts().has_discovery());
    let reload = |app: &mut App| {
        let wakes = wake_channel(app);
        if scanner {
            let directory = fonts.clone();
            app.reload_with(ReloadSource::Local, move || {
                Discovery::refresh_scanner(&directory)
            })
            .unwrap();
        } else {
            app.reload().unwrap();
        }
        assert_eq!(wakes.recv_timeout(timeout).unwrap(), FONT_WAKE);
    };
    fs::write(&file, "terminal { padding 12; }").unwrap();
    reload(app);
    finish(app);
    assert_eq!(app.settings.padding, Some(12.0));
    app.settings.button_font = Some("Absent".into());
    app.update_fonts(1.0, 1.0);
    assert!(app.cache.fonts().is_missing("Absent"));
    let stamp = app.cache.atlases().mask.stamp();
    fs::write(&file, r#"terminal { padding 14; button_font "Absent"; }"#).unwrap();
    for count in 1..=2 {
        reload(app);
        finish(app);
        assert_eq!(app.settings.padding, Some(14.0));
        assert_eq!(app.cache.atlases().mask.stamp(), stamp);
        assert_eq!(
            fs::read_to_string(paths.log_file())
                .unwrap()
                .matches(r#"font family "Absent" could not be resolved: font rescan failed"#)
                .count(),
            count
        );
    }

    install("fonts/IosevkaTerm-Regular.ttf", "initial.ttf");
    // Keep Fontconfig on the initial directory contents for the scanner run.
    if scanner {
        assert!(Discovery::refresh());
    }
    fs::write(&file, "terminal { padding 12; }").unwrap();
    reload(&mut windows[1]);
    finish(&mut windows[1]);
    assert!(windows[1].active_fonts.system_fonts);
    let warnings = || {
        fs::read_to_string(paths.log_file())
            .unwrap()
            .matches("no font family named \"Inter\"")
            .count()
    };
    fs::write(&file, "terminal { button_font \"Inter\"; }").unwrap();
    for app in &mut windows {
        reload(app);
        finish(app);
        assert!(app.cache.fonts().needs_discovery());
        app.update_fonts(1.25, 1.5);
        app.compact_row();
    }
    assert_eq!(warnings(), 2);
    reload(&mut windows[0]);
    finish(&mut windows[0]);
    assert_eq!(warnings(), 3);
    install("test-fonts/Inter-Regular.otf", "added.otf");
    fs::write(&file, "terminal { button_font \"Inter\"; }").unwrap();
    for app in &mut windows {
        reload(app);
        app.update_fonts(1.5, 2.0);
        finish(app);
        assert_eq!(
            app.active_fonts,
            effective_font_options(&app.settings, 1.5, 2.0)
        );
        assert!(!app.cache.fonts().needs_discovery());
        for kind in [LabelKind::Button, LabelKind::Title] {
            let style = FaceStyle::Regular;
            assert_ne!(
                app.cache.label_face(kind, style).unwrap().font,
                app.cache.primary_of(style)
            );
        }
        let stamp = app.cache.atlases().mask.stamp();
        app.reload().unwrap();
        assert!(app.font_reload.is_none());
        assert_eq!(app.cache.atlases().mask.stamp(), stamp);
    }
    assert_eq!(warnings(), 3);

    let app = &mut windows[0];
    fs::write(&file, "terminal { font \"Not installed\"; }").unwrap();
    reload(app);
    fs::write(&file, "terminal { button_font \"Inter\"; }").unwrap();
    app.reload().unwrap();
    finish(app);
    assert!(app.active_fonts.family.is_none());
    install("fonts/NotoSansMonoCJK-Regular.otf", "new.otf");
    for key in [
        "font",
        "font_bold",
        "font_italic",
        "font_bold_italic",
        "title_font",
    ] {
        fs::write(
            &file,
            format!("terminal {{ {key} \"Noto Sans Mono CJK SC\"; }}"),
        )
        .unwrap();
        reload(app);
        finish(app);
        assert!(!app.cache.fonts().needs_discovery(), "{key}");
        fs::write(&file, "terminal { button_font \"Inter\"; }").unwrap();
        reload(app);
        finish(app);
    }
    let stamp = app.cache.atlases().mask.stamp();
    fs::rename(&fonts, fonts.with_file_name("offline")).unwrap();
    fs::write(
        &file,
        r#"terminal { padding 16; font_size 20; font "Not installed"; }"#,
    )
    .unwrap();
    reload(app);
    finish(app);
    assert_eq!(app.cache.atlases().mask.stamp(), stamp);
    assert!(app.active_fonts.buttons.is_some());
    assert_eq!(app.settings.padding, Some(16.0));
    assert_eq!(app.settings.button_font.as_deref(), Some("Inter"));
    assert_eq!(app.settings.font_family, None);
    assert_eq!(
        fs::read_to_string(paths.log_file())
            .unwrap()
            .matches(r#"font family "Not installed" could not be resolved: font rescan failed"#)
            .count(),
        1
    );
}

#[test]
fn a_new_attachment_starts_without_the_pixel_mouse_motion_of_the_last_one() {
    use yinz_types::pointer::WantedMotion;
    for asks in [false, true] {
        let now = Instant::now();
        let mut app = switch_app(Default::default());
        let (source, _source_peer) = switch_peer();
        app.sender = Some(source);
        app.handle_message(
            ServerToClientMsg::SetPixelMotion(WantedMotion::Pixels),
            || panic!(),
        )
        .unwrap();
        assert_eq!(app.pixel_motion, WantedMotion::Pixels);
        let (sender, _peer) = switch_peer();
        let messages = stage_test_switch(&mut app, 7, now, Ok(("destination".into(), sender)));
        app.receive_switch(7, now).unwrap();
        if asks {
            messages
                .send(Ok(ServerToClientMsg::SetPixelMotion(WantedMotion::Pixels)))
                .unwrap();
            app.receive_switch(7, now).unwrap();
        }
        messages.send(Ok(destination_frame())).unwrap();
        app.receive_switch(7, now).unwrap();
        assert_eq!(app.connection_id, 7);
        assert_eq!(app.pixel_motion == WantedMotion::Pixels, asks);
    }
}
