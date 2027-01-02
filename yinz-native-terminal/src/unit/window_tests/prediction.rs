//! Typed text drawn in a remote window before the server answers. Frames go through
//! `handle_frame`, and a peer reads what the window sent.
use super::*;
use yinz_ipc::ipc::IpcReceiverWithContext;
use yinz_types::data::BareKey;
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::*;

const COLS: u16 = 24;
const ROWS: u16 = 3;
/// A link this slow shows predictions and underlines them.
const SLOW: Duration = Duration::from_millis(400);
/// A link this slow shows them without an underline.
const MEDIUM: Duration = Duration::from_millis(90);
const PIXELS: Option<(u32, u32)> = Some((900, 600));

fn forwarded() -> session::Endpoint {
    session::Endpoint::Forwarded(Some("host".into()))
}

fn cells(text: &str, style: impl Fn(&mut WireCell)) -> Vec<WireCell> {
    text.chars()
        .map(|character| {
            let mut cell = WireCell {
                ch: character as u32,
                ..WireCell::BLANK
            };
            style(&mut cell);
            cell
        })
        .collect()
}

/// A window attached to `endpoint` whose session agreed to what the window's offer asks for.
struct Remote {
    app: App,
    peer: IpcReceiverWithContext<ClientToServerMsg>,
    seq: u64,
    panes: Vec<PaneRect>,
    /// The numbers of `panes`, if frames carry them.
    grids: Option<PaneGrids>,
    /// How long after the newest input each frame arrives.
    latency: Duration,
}

impl Remote {
    fn new(setting: Option<bool>) -> Self {
        Self::open(setting, forwarded(), 0)
    }

    fn open(setting: Option<bool>, endpoint: session::Endpoint, features: u32) -> Self {
        let mut app = switch_app(CliArgs::default());
        app.clear_selection();
        app.settings.predictive_echo = setting;
        app.endpoint = endpoint;
        let (sender, peer) = switch_peer();
        app.sender = Some(sender);
        app.state = TerminalState::new(ROWS.into(), COLS.into());
        app.connection_geometry.received_frame = false;
        let mut remote = Self {
            app,
            peer,
            seq: 0,
            panes: vec![PaneRect {
                cols: COLS,
                rows: ROWS,
                ..Default::default()
            }],
            grids: None,
            latency: SLOW,
        };
        let mut offer = remote.offer();
        offer.features |= features;
        remote.app.handshake = session::Handshake::Selected(offer.select(None).unwrap(), None);
        remote
    }

    /// The offer this window writes when it opens its attachment.
    fn offer(&self) -> caps::Offer {
        offer_of(
            self.app.opening_handshake(&self.app.endpoint),
            &self.app.endpoint,
        )
    }

    /// The first frame shows `$ `, and nothing was handled yet.
    fn at_prompt(setting: Option<bool>) -> Self {
        let mut remote = Self::new(setting);
        remote.line("$ ", 0);
        remote
    }

    /// At a prompt that echoed one typed `a`.
    fn echoed(setting: Option<bool>) -> Self {
        let mut remote = Self::at_prompt(setting);
        remote.key('a');
        remote.line("$ a", 1);
        remote.refresh();
        remote
    }

    fn build(&mut self) -> FrameBuilder {
        self.seq += 1;
        let mut builder = FrameBuilder::new(COLS, ROWS, self.seq);
        builder.set_full_repaint(self.seq == 1);
        builder.push_geometry(&GeometryRecord {
            panes: self.panes.clone(),
        });
        if let Some(grids) = &mut self.grids {
            grids.metrics.epoch = self.seq;
            builder.push_pane_grids(grids);
        }
        builder
    }

    fn apply(&mut self, mut builder: FrameBuilder, handled: u64) {
        // As the server does, which says nothing before it handled any input.
        if handled > 0 && self.app.handshake_agreed_to_acks() {
            builder.push_input_ack(handled);
        }
        let received = Instant::now() + self.latency;
        self.app
            .handle_frame(&builder.finish(), || received)
            .unwrap();
    }

    /// Frames number the panes from now on.
    fn number_panes(&mut self, tokens: &[u64]) {
        let session::Handshake::Selected(agreement, _) = &self.app.handshake else {
            unreachable!()
        };
        self.app.state.negotiate(agreement.clone(), None);
        self.grids = Some(PaneGrids {
            metrics: PaneMetrics {
                epoch: 1,
                revision: 1,
                ..self.app.measured_metrics()
            },
            panes: tokens
                .iter()
                .map(|token| PaneGrid {
                    token: *token,
                    ..Default::default()
                })
                .collect(),
        });
    }

    /// Show Claude's composer with `text` or its placeholder in `cols` columns, with the rule at
    /// (`row`, `col`).
    fn composer(&mut self, (row, col): (u16, u16), cols: u16, text: &str, handled: u64) {
        let mut builder = self.build();
        let rule = "─".repeat(cols.into());
        builder.push_row(row, col, &cells(&rule, |_| {}));
        let mut line = cells("❯\u{a0}", |_| {});
        line.extend(match text {
            "" => cells("Try it", |cell| cell.attrs |= ATTR_DIM),
            text => cells(text, |_| {}),
        });
        line.resize(cols.into(), WireCell::BLANK);
        builder.push_row(row + 1, col, &line);
        builder.set_cursor(CursorState {
            x: col + 2 + text.chars().count() as u16,
            y: row + 1,
            visible: true,
            ..Default::default()
        });
        self.apply(builder, handled);
    }

    /// Show `text` at (`row`, `col`) with the cursor behind it.
    fn text(&mut self, (row, col): (u16, u16), cells: &[WireCell], handled: u64) {
        let mut builder = self.build();
        builder.push_row(row, col, cells);
        builder.set_cursor(CursorState {
            x: col + cells.len() as u16,
            y: row,
            visible: true,
            ..Default::default()
        });
        self.apply(builder, handled);
    }

    fn line(&mut self, text: &str, handled: u64) {
        self.text((0, 0), &cells(text, |_| {}), handled);
    }

    fn key(&mut self, typed: char) {
        let press = keyboard::Press::new(
            Key::Character(typed.to_string().into()),
            ModifiersState::empty(),
        );
        self.app.key_pressed(&press, false).unwrap();
    }

    fn named(&mut self, key: NamedKey) {
        let press = keyboard::Press::new(Key::Named(key), ModifiersState::empty());
        self.app.key_pressed(&press, false).unwrap();
    }

    fn type_text(&mut self, text: &str) {
        text.chars().for_each(|typed| self.key(typed));
    }

    /// Rebuild rows as a draw does. Returns those of the grid that were rebuilt.
    fn refresh(&mut self) -> Vec<usize> {
        self.app.refresh_rows(PIXELS).unwrap().expect("a drawable");
        if self.app.retained.rebuilt_everything() {
            return (0..usize::from(ROWS)).collect();
        }
        self.app.retained.rebuilt_rows().to_vec()
    }

    #[track_caller]
    fn draws(&self, row: usize, text: &str) {
        assert_eq!(self.app.drawn_rows()[row].trim_end(), text);
    }

    /// The window draws again without waiting for a frame.
    #[track_caller]
    fn redraws(&self) {
        assert_ne!(self.app.pacer.decide(Instant::now()), Decision::Idle);
    }

    /// The input messages the window wrote since the last call.
    fn sent(&mut self) -> Vec<String> {
        self.app.send(ClientToServerMsg::RequestRepaint).unwrap();
        let mut sent = Vec::new();
        loop {
            let message = self.peer.recv_client_msg().msg().expect("a message").0;
            match message {
                ClientToServerMsg::RequestRepaint => return sent,
                message => sent.push(format!("{message:?}")),
            }
        }
    }
}

impl App {
    fn handshake_agreed_to_acks(&self) -> bool {
        matches!(&self.handshake, session::Handshake::Selected(agreement, _)
            if agreement.features & caps::INPUT_ACKS != 0)
    }
}

/// The offer `handshake` writes to a session at `endpoint`.
fn offer_of(mut handshake: session::Handshake, endpoint: &session::Endpoint) -> caps::Offer {
    let (sender, mut peer) = switch_peer();
    peer.bind_server_attachment(caps::AttachmentGeneration([7; 16]))
        .unwrap();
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
    let message = reader
        .recv_native_server_msg(Some(deadline))
        .msg()
        .unwrap()
        .0;
    assert!(handshake
        .control(&message, endpoint, "work", &sender.0, deadline, None)
        .unwrap());
    let message = peer.recv_attachment_request(Some(deadline)).unwrap().msg();
    let Some((ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)), _)) = message
    else {
        panic!("missing offer")
    };
    offer
}

#[test]
fn typed_text_is_drawn_before_its_echo_and_only_on_its_row() {
    let mut remote = Remote::at_prompt(Some(true));
    remote.refresh();
    // Nothing is known to echo yet.
    remote.key('l');
    remote.draws(0, "$");
    assert!(remote.refresh().is_empty());
    remote.line("$ l", 1);
    remote.refresh();

    remote.app.pacer.drawn(Instant::now());
    remote.type_text("s -a");
    remote.redraws();
    remote.draws(0, "$ ls -a");
    assert_eq!(remote.refresh(), [0]);
    assert!(remote.refresh().is_empty());
    let shown = remote.app.shown_preedit().unwrap();
    let context = remote.app.drawn_context(&remote.app.state, Some(&shown));
    assert_eq!(context.cursor_trail_state().0.col, 7);
    // The session's own screen never has it, and neither does a copy.
    let screen = remote.app.state.screen();
    assert_eq!(screen.cell(0, 3).character(), ' ');
    remote.app.selection.start(&remote.app.state, 0, 0);
    remote.app.selection.extend(0, 10);
    assert_eq!(remote.app.selected_text().as_deref(), Some("$ l"));
    remote.app.clear_selection();
    remote.refresh();

    remote.line("$ ls", 2);
    remote.draws(0, "$ ls -a");
    assert_eq!(remote.refresh(), [0]);
    remote.line("$ ls -a", 5);
    remote.draws(0, "$ ls -a");
    assert_eq!(remote.app.shown_preedit(), None);
    assert_eq!(remote.refresh(), [0]);
}

/// The row with the old prediction is rebuilt too when the line moves.
#[test]
fn a_prediction_that_ends_on_another_row_leaves_nothing_behind() {
    let mut remote = Remote::echoed(Some(true));
    remote.key('b');
    remote.refresh();
    // The cursor moves to a new prompt, and the frame repaints only that row.
    remote.text((1, 0), &cells("$ ", |_| {}), 1);
    remote.draws(0, "$ a");
    assert_eq!(remote.app.shown_preedit(), None);
    assert_eq!(remote.refresh(), [0, 1]);
}

#[test]
fn backspace_covers_shown_cells() {
    let mut remote = Remote::at_prompt(Some(true));
    for (count, line) in ["$ a", "$ ab", "$ abc"].into_iter().enumerate() {
        remote.key(line.chars().last().unwrap());
        remote.line(line, count as u64 + 1);
    }
    remote.refresh();
    remote.named(NamedKey::Backspace);
    remote.draws(0, "$ ab");
    remote.named(NamedKey::Backspace);
    remote.draws(0, "$ a");
    remote.key('x');
    remote.draws(0, "$ ax");
    let shown = remote.app.shown_preedit().unwrap();
    let context = remote.app.drawn_context(&remote.app.state, Some(&shown));
    assert_eq!(context.cursor_trail_state().0.col, 4);
    assert_eq!(remote.refresh(), [0]);
}

/// `sl` was meant to be `ls`.
#[test]
fn a_deleted_word_does_not_come_back() {
    let mut remote = Remote::at_prompt(Some(true));
    for (count, line) in ["$ s", "$ sl"].into_iter().enumerate() {
        remote.key(line.chars().last().unwrap());
        remote.line(line, count as u64 + 1);
    }
    remote.refresh();
    remote.named(NamedKey::Backspace);
    remote.draws(0, "$ s");
    remote.named(NamedKey::Backspace);
    remote.draws(0, "$");
    assert_eq!(remote.refresh(), [0]);
    let shown = remote.app.shown_preedit().unwrap();
    let context = remote.app.drawn_context(&remote.app.state, Some(&shown));
    assert_eq!(context.cursor_trail_state().0.col, 2);
    // One too many, and the replacement, which waits for its echo.
    remote.named(NamedKey::Backspace);
    remote.draws(0, "$");
    remote.type_text("ls");
    remote.draws(0, "$");
    // The program deletes the word, with the cursor behind the prompt.
    let mut builder = remote.build();
    builder.push_row(0, 0, &cells("$   ", |_| {}));
    builder.set_cursor(CursorState {
        x: 2,
        y: 0,
        visible: true,
        ..Default::default()
    });
    remote.apply(builder, 4);
    remote.draws(0, "$");
    assert_eq!(remote.app.shown_preedit(), None);
    remote.line("$ ls", 7);
    remote.draws(0, "$ ls");
    assert_eq!(remote.app.shown_preedit(), None);
}

/// Frames from before the deletion arrive while the replacement is typed.
#[test]
fn old_frames_do_not_bring_a_deleted_word_back() {
    // The old word, the Backspaces, the new word, and the old letter that can be the new one.
    for (old, erased, new, ambiguous) in [("gti", 3, "git", "g"), ("sl", 3, "ls", "")] {
        let mut remote = Remote::at_prompt(Some(true));
        for (at, typed) in old.char_indices() {
            remote.key(typed);
            remote.line(&format!("$ {}", &old[..=at]), at as u64 + 1);
        }
        for _ in 0..erased {
            remote.named(NamedKey::Backspace);
        }
        remote.draws(0, "$");
        remote.type_text(new);
        remote.draws(0, "$");
        for left in (0..=old.len()).rev() {
            let mut builder = remote.build();
            let line = format!("$ {:<8}", &old[..left]);
            builder.push_row(0, 0, &cells(&line, |_| {}));
            builder.set_cursor(CursorState {
                x: 2 + left as u16,
                y: 0,
                visible: true,
                ..Default::default()
            });
            remote.apply(builder, old.len() as u64);
            let shown = if left == ambiguous.len() {
                ambiguous
            } else {
                ""
            };
            remote.draws(0, format!("$ {shown}").trim_end());
        }
        remote.line(&format!("$ {new}"), (old.len() + erased + new.len()) as u64);
        remote.draws(0, &format!("$ {new}"));
        assert_eq!(remote.app.shown_preedit(), None);
    }
}

/// Nothing tells an SSH window that its link went silent, so the text itself must.
#[test]
fn text_without_an_answer_is_underlined_and_its_loss_is_reported() {
    for typed in ["bcdef", ""] {
        let mut remote = Remote::new(Some(true));
        remote.latency = MEDIUM;
        remote.line("$ ", 0);
        remote.key('a');
        remote.line("$ a", 1);
        let before = Instant::now();
        remote.type_text(typed);
        let after = Instant::now();
        remote.refresh();
        remote.app.recovery = Some(Recovery::new(
            "host".into(),
            Replacements::default().reattach(),
        ));
        if !typed.is_empty() {
            assert_eq!(
                drawn_cell(&remote.app, 0, 3).underline_style(),
                UNDERLINE_NONE
            );
            let limit = Duration::from_secs(3);
            let at = remote.app.prediction_overdue_at().unwrap();
            assert!((before + limit..=after + limit).contains(&at));
            remote.app.pacer.drawn(before);
            // The window sleeps until then, and draws again without a frame.
            remote
                .app
                .schedule_due_redraws(at - Duration::from_millis(1));
            assert_eq!(remote.app.pacer.decide(at), Decision::Idle);
            let recovery = remote.app.recovery.take();
            assert_eq!(
                remote
                    .app
                    .next_wake(at - Duration::from_millis(1), Decision::Idle),
                Some(at)
            );
            remote.app.recovery = recovery;
            remote.app.schedule_due_redraws(at);
            assert_ne!(remote.app.pacer.decide(at), Decision::Idle);
            assert_eq!(remote.app.prediction_overdue_at(), None);
            remote.draws(0, "$ abcdef");
            assert_eq!(remote.refresh(), [0]);
            for column in 3..8 {
                let drawn = drawn_cell(&remote.app, 0, column);
                assert_eq!(drawn.underline_style(), UNDERLINE_DOTTED);
            }
        }

        remote.app.lose_connection("lost".into(), Instant::now());
        remote.draws(0, "$ a");
        let notice = remote.app.recovery_overlay(Instant::now()).unwrap();
        let text = notice.text(100, 12);
        assert_eq!(
            text.contains("Any unsent typing was lost."),
            !typed.is_empty(),
            "{text}"
        );
    }
}

/// How the cell at (`row`, `col`) is drawn.
fn drawn_cell(app: &App, row: usize, col: usize) -> WireCell {
    let shown = app.shown_preedit().expect("text at the cursor");
    let surface = app.cursor_surface();
    let state = surface.map_or(&app.state, |surface| surface.state());
    app.drawn_context(state, Some(&shown)).drawn_cell(row, col)
}

#[test]
fn predicted_text_looks_like_the_text_before_it_and_a_slow_link_underlines_it() {
    let bold_red = |cell: &mut WireCell| {
        cell.fg = WireColor::Rgb(200, 0, 0).pack();
        cell.bg = WireColor::Rgb(0, 0, 40).pack();
        cell.attrs = ATTR_BOLD;
    };
    for (latency, underline) in [(SLOW, UNDERLINE_DOTTED), (MEDIUM, UNDERLINE_NONE)] {
        let mut remote = Remote::new(Some(true));
        remote.latency = latency;
        remote.text((0, 0), &cells("> ", bold_red), 0);
        remote.key('a');
        remote.text((0, 0), &cells("> a", bold_red), 1);
        remote.key('b');
        let before = remote.app.state.screen().cell(0, 2);
        let drawn = drawn_cell(&remote.app, 0, 3);
        assert_eq!(drawn.character(), 'b');
        assert_eq!((drawn.fg, drawn.bg), (before.fg, before.bg));
        assert!(drawn.has(ATTR_BOLD));
        assert_eq!(drawn.underline_style(), underline, "{latency:?}");
    }
}

#[test]
fn a_fast_link_draws_nothing_early() {
    let mut remote = Remote::new(Some(true));
    remote.latency = Duration::from_millis(5);
    remote.line("$ ", 0);
    remote.key('a');
    remote.line("$ a", 1);
    remote.key('b');
    remote.draws(0, "$ a");
}

/// Text stops at the edge of the pane's content, and where another pane covers the row.
#[test]
fn predicted_text_stays_inside_its_pane() {
    let left = PaneRect {
        cols: 10,
        rows: ROWS,
        left: 1,
        right: 1,
        ..Default::default()
    };
    let beside = PaneRect {
        x: 10,
        cols: COLS - 10,
        rows: ROWS,
        ..Default::default()
    };
    let popup = PaneRect {
        x: 7,
        cols: 6,
        rows: 1,
        flags: PANE_POPUP,
        ..Default::default()
    };
    for (panes, drawn) in [
        (vec![left, beside], " $ abcdef neighbour"),
        (vec![left, beside, popup], " $ abcd   neighbour"),
    ] {
        let mut remote = Remote::new(Some(true));
        remote.panes = panes;
        let mut builder = remote.build();
        builder.push_row(0, 10, &cells("neighbour", |_| {}));
        builder.push_row(0, 1, &cells("$ ", |_| {}));
        builder.set_cursor(CursorState {
            x: 3,
            y: 0,
            visible: true,
            ..Default::default()
        });
        remote.apply(builder, 0);
        remote.key('a');
        remote.text((0, 1), &cells("$ a", |_| {}), 1);
        remote.type_text("bcdefghijkl");
        remote.draws(0, drawn);
    }
}

/// A pane with its own text size has its own cells. The frame's grid shows no cursor.
struct ScaledPane {
    remote: Remote,
    grids: PaneGrids,
}

impl ScaledPane {
    const TOKEN: u64 = 7;

    /// A prompt that echoed one typed `a`.
    fn echoed() -> Self {
        let mut remote = Remote::open(Some(true), forwarded(), caps::PANE_GRIDS);
        // The agreement decides which text sizes the window measures.
        let session::Handshake::Selected(agreement, _) = &remote.app.handshake else {
            unreachable!()
        };
        remote.app.state.negotiate(agreement.clone(), None);
        let metrics = PaneMetrics {
            epoch: 1,
            revision: 1,
            ..remote.app.measured_metrics()
        };
        let size = metrics
            .capacity(&remote.panes[0], TextScale::COMPACT)
            .unwrap();
        let mut pane = Self {
            remote,
            grids: PaneGrids {
                metrics,
                panes: vec![PaneGrid {
                    token: Self::TOKEN,
                    scale: TextScale::COMPACT,
                    changeable: true,
                    size,
                    ..Default::default()
                }],
            },
        };
        pane.line("$ ", 0);
        pane.remote.key('a');
        pane.line("$ a", 1);
        pane.remote.refresh();
        pane
    }

    fn line(&mut self, text: &str, handled: u64) {
        let grid = &mut self.grids.panes[0];
        let (cols, rows) = (usize::from(grid.size.0), usize::from(grid.size.1));
        grid.cells = vec![WireCell::BLANK; cols * rows];
        grid.cells[..text.len()].copy_from_slice(&cells(text, |_| {}));
        grid.cursor = Some(CursorState {
            x: text.len() as u16,
            y: 0,
            visible: true,
            ..Default::default()
        });
        self.grids.metrics.epoch = self.remote.seq + 1;
        let mut builder = self.remote.build();
        builder.push_pane_grids(&self.grids);
        self.remote.apply(builder, handled);
    }

    /// Show Claude's composer from the pane's first row on.
    fn composer(&mut self, text: &str, handled: u64) {
        let grid = &mut self.grids.panes[0];
        let (cols, rows) = (usize::from(grid.size.0), usize::from(grid.size.1));
        grid.cells = vec![WireCell::BLANK; cols * rows];
        grid.cells[..cols].copy_from_slice(&cells(&"─".repeat(cols), |_| {}));
        let line = cells(&format!("❯\u{a0}{text}"), |_| {});
        grid.cells[cols..cols + line.len()].copy_from_slice(&line);
        grid.cursor = Some(CursorState {
            x: line.len() as u16,
            y: 1,
            visible: true,
            ..Default::default()
        });
        self.grids.metrics.epoch = self.remote.seq + 1;
        let mut builder = self.remote.build();
        builder.push_pane_grids(&self.grids);
        self.remote.apply(builder, handled);
    }

    fn row(&self) -> String {
        self.drawn_row(0)
    }

    fn composer_row(&self) -> String {
        self.drawn_row(1)
    }

    fn drawn_row(&self, row: usize) -> String {
        let app = &self.remote.app;
        let surface = app.cursor_surface().expect("the pane has the cursor");
        let shown = app.shown_preedit();
        let rows = app
            .drawn_context(surface.state(), shown.as_ref())
            .text_rows();
        rows[row].trim_end().to_owned()
    }

    fn rebuilt(&mut self) -> Vec<usize> {
        assert!(self.remote.refresh().is_empty(), "the frame's grid changed");
        let id = self.remote.app.cursor_surface().unwrap().id();
        let scene = self.remote.app.pane_scene(id).unwrap();
        assert!(!scene.rebuilt_everything());
        scene.rebuilt_rows().to_vec()
    }
}

#[test]
fn a_pane_with_its_own_text_size_draws_typed_text_in_its_cells() {
    let mut pane = ScaledPane::echoed();
    pane.remote.type_text("bc");
    assert_eq!(pane.row(), "$ abc");
    assert_eq!(pane.rebuilt(), [0]);
    assert!(pane.rebuilt().is_empty());
    let drawn = drawn_cell(&pane.remote.app, 0, 4);
    assert_eq!(drawn.character(), 'c');
    assert_eq!(drawn.underline_style(), UNDERLINE_DOTTED);
    // The frame's own grid shows none of it.
    pane.remote.draws(0, "");

    pane.line("$ abc", 3);
    pane.remote.refresh();
    pane.remote.named(NamedKey::Backspace);
    pane.remote.named(NamedKey::Backspace);
    assert_eq!(pane.row(), "$ a");
    assert_eq!(pane.rebuilt(), [0]);
}

/// The last frame that was compared had the cursor in a pane that is gone.
#[test]
fn a_dropped_pane_takes_its_prediction_along() {
    let mut pane = ScaledPane::echoed();
    pane.remote.key('b');
    assert_eq!(pane.row(), "$ ab");
    pane.remote.app.change_scale(2.0, 1.0).unwrap();
    pane.remote.app.sync_pane_surfaces();
    assert!(pane.remote.app.cursor_surface().is_none());
    assert_eq!(pane.remote.app.shown_preedit(), None);
}

#[test]
fn input_method_text_replaces_typed_text_and_gives_way_again() {
    let mut remote = Remote::echoed(Some(true));
    remote.type_text("bc");
    remote.draws(0, "$ abc");
    remote.refresh();
    let compose = |remote: &mut Remote, text: &str| {
        let range = (!text.is_empty()).then_some((text.len(), text.len()));
        let event = winit::event::Ime::Preedit(text.into(), range);
        remote
            .app
            .event(WindowEvent::Ime(event), || panic!())
            .unwrap();
    };
    compose(&mut remote, "ni");
    remote.draws(0, "$ ani");
    assert_eq!(
        drawn_cell(&remote.app, 0, 3).underline_style(),
        UNDERLINE_STRAIGHT
    );
    remote.refresh();
    compose(&mut remote, "");
    remote.draws(0, "$ abc");
    remote.refresh();
    remote.line("$ abc", 3);
    remote.draws(0, "$ abc");
    assert_eq!(remote.app.shown_preedit(), None);
}

#[test]
fn a_recording_has_only_the_sessions_frames() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("frames");
    let mut remote = Remote::new(Some(true));
    remote.app.recorder = Recorder::new(Some(&path));
    remote.line("$ ", 0);
    remote.key('a');
    remote.line("$ a", 1);
    let recorded = std::fs::read(&path).unwrap();
    remote.type_text("bc");
    remote.draws(0, "$ abc");
    remote.refresh();
    assert_eq!(std::fs::read(&path).unwrap(), recorded);
}

/// The message that tells the session whether the window predicts.
fn reported(active: bool) -> String {
    format!("{:?}", ClientToServerMsg::PredictiveEcho { active })
}

/// Such a server closes the connection at a message that it does not know.
#[test]
fn a_server_without_echo_reports_is_not_told_about_predictions() {
    let mut remote = Remote::new(Some(true));
    let mut offer = remote.offer();
    offer.features &= !caps::ECHO_REPORTS;
    remote.app.handshake = session::Handshake::Selected(offer.select(None).unwrap(), None);
    remote.line("$ ", 0);
    assert!(remote.app.prediction.borrow().is_some());
    let sent = remote.sent();
    assert!(!sent.contains(&reported(true)), "{sent:?}");
}

/// Without the setting, and in a local session with it, the window asks for nothing new, sends
/// the same and draws the same.
#[test]
fn predictive_echo_changes_only_a_remote_window() {
    let local = || session::Endpoint::Local;
    let run = |setting, endpoint: session::Endpoint| {
        let mut remote = Remote::open(setting, endpoint, 0);
        let mut offer = remote.offer();
        // Each offer names a probe file of its own.
        offer.proof = None;
        remote.line("$ ", 0);
        remote.key('a');
        remote.line("$ a", 1);
        remote.refresh();
        remote.type_text("bc");
        remote.named(NamedKey::Backspace);
        let rebuilt = remote.refresh();
        (offer, remote.sent(), remote.app.drawn_rows(), rebuilt)
    };
    let unset = run(None, forwarded());
    assert_eq!(unset.0.features & caps::ECHO_REPORTS, 0);
    if unset.0.features & caps::NAVIGATION != 0 {
        assert_ne!(unset.0.features & caps::INPUT_ACKS, 0);
    }
    assert_eq!(unset.2[0].trim_end(), "$ a");
    assert!(unset.3.is_empty());
    assert_eq!(run(Some(false), forwarded()), unset);
    let unset_local = run(None, local());
    assert_eq!(run(Some(false), local()), unset_local);
    assert_eq!(run(Some(true), local()), unset_local);

    let (offer, mut sent, rows, _) = run(Some(true), forwarded());
    let mut asked = unset.0.clone();
    asked.features |= caps::INPUT_ACKS | caps::ECHO_REPORTS;
    assert_eq!(offer, asked);
    let report = sent.iter().position(|message| *message == reported(true));
    sent.remove(report.expect("a report"));
    assert_eq!(sent, unset.1, "input is sent as without the setting");
    assert_eq!(rows[0].trim_end(), "$ ab");
}

#[test]
fn predictive_echo_asks_nothing_in_a_window_that_records_or_ends_by_itself() {
    let mut app = switch_app(CliArgs::default());
    app.settings.predictive_echo = Some(true);
    app.endpoint = session::Endpoint::Forwarded(None);
    let asks = |app: &App, to: &session::Endpoint| {
        offer_of(app.opening_handshake(to), to).features & caps::INPUT_ACKS != 0
    };
    // Any forward counts, also one made by hand. The endpoint that opens decides, not the
    // window's current one.
    assert!(asks(&app, &session::Endpoint::Forwarded(None)));
    assert!(asks(&app, &forwarded()));
    assert!(!asks(&app, &session::Endpoint::Local));
    app.args.duration_secs = Some(5);
    assert!(!asks(&app, &forwarded()));
    app.args.duration_secs = None;
    app.args.record = Some("frames".into());
    assert!(!asks(&app, &forwarded()));
    app.args.record = None;
    app.args.duration_secs = Some(120);
    assert!(!asks(&app, &forwarded()));
}

#[test]
fn an_older_server_gets_one_warning_and_no_predictions() {
    let endpoint = forwarded();
    let mut remote = Remote::new(Some(true));
    let mut old = remote.offer();
    assert_ne!(old.features & caps::INPUT_ACKS, 0);
    for granted in [true, false] {
        let mut handshake = session::Handshake::Offered(old.clone(), None);
        if !granted {
            old.features &= !caps::INPUT_ACKS;
        }
        let decision = ServerToClientMsg::NativeRenderResult(caps::Decision::Selected(
            old.select(None).unwrap(),
        ));
        let (sender, _peer) = switch_peer();
        let warnings = logged_during(log::Level::Warn, || {
            handshake
                .control(
                    &decision,
                    &endpoint,
                    "work",
                    &sender.0,
                    Instant::now() + SLOW,
                    None,
                )
                .unwrap();
        });
        assert_eq!(warnings.len(), usize::from(!granted), "{warnings:?}");
        if !granted {
            assert!(warnings[0].contains("\"work\" does not report handled input"));
            remote.app.handshake = handshake;
        }
    }
    remote.line("$ ", 0);
    remote.key('a');
    remote.line("$ a", 1);
    remote.key('b');
    remote.draws(0, "$ a");
    assert!(remote.app.prediction.borrow().is_none());
}

/// A window whose settings come from a file that `ConfigFileUpdated` rereads.
struct Configured {
    remote: Remote,
    root: tempfile::TempDir,
}

impl Configured {
    fn new(setting: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut remote = Remote::new(None);
        remote.app.opts.config = Some(root.path().join("config.kdl"));
        remote.app.opts.config_dir = Some(root.path().to_owned());
        let mut configured = Self { remote, root };
        configured.reload(setting);
        // The attachment opens with the file's setting.
        let offer = configured.remote.offer();
        configured.remote.app.handshake =
            session::Handshake::Selected(offer.select(None).unwrap(), None);
        configured.remote.line("$ ", 0);
        configured.remote.key('a');
        configured.remote.line("$ a", 1);
        configured.remote.refresh();
        configured
    }

    fn reload(&mut self, setting: &str) {
        std::fs::write(
            self.root.path().join("config.kdl"),
            format!("terminal {{ system_fonts false; {setting} }}"),
        )
        .unwrap();
        self.remote
            .app
            .handle_message(ServerToClientMsg::ConfigFileUpdated, || panic!())
            .unwrap();
    }

    /// Lose the forward and adopt a new attachment to the same prompt.
    fn reconnect(&mut self) {
        let agreement = self.remote.offer().select(None).unwrap();
        self.remote.reconnect(agreement);
    }
}

impl Remote {
    fn reconnect(&mut self, agreement: caps::Agreement) {
        let (id, peer) = self.stage_reconnect(agreement);
        self.app.receive_switch(id, Instant::now()).unwrap();
        assert_eq!(self.app.connection_id, id);
        self.peer = peer;
    }

    /// Lose the forward, and have the first frame of a new attachment wait for the window.
    fn stage_reconnect(
        &mut self,
        agreement: caps::Agreement,
    ) -> (u64, IpcReceiverWithContext<ClientToServerMsg>) {
        let now = Instant::now();
        let (sender, peer) = switch_peer();
        let (id, messages) = stage_test_recovery(&mut self.app, sender, now);
        self.app.pending_switch.as_mut().unwrap().handshake =
            session::Handshake::Selected(agreement, None);
        self.seq = 0;
        let mut builder = self.build();
        builder.push_row(0, 0, &cells("$ ", |_| {}));
        builder.set_cursor(CursorState {
            x: 2,
            y: 0,
            visible: true,
            ..Default::default()
        });
        let frame = builder.finish();
        messages
            .send(Ok(ServerToClientMsg::RenderFrame { frame }))
            .unwrap();
        (id, peer)
    }
}

/// The report is the first message on an adopted connection, which can already be gone.
#[test]
fn a_connection_lost_while_its_prediction_is_reported_is_recovered() {
    let mut remote = Remote::echoed(Some(true));
    let agreement = remote.offer().select(None).unwrap();
    let (id, peer) = remote.stage_reconnect(agreement);
    let now = Instant::now();
    let app = &mut remote.app;
    let mut pending = app.pending_switch.take().unwrap();
    let size = app.state.size();
    let size = Size {
        rows: size.rows,
        cols: size.cols,
    };
    let cell = app.cache.metrics();
    let shutdown = &app.requests.shutdown;
    let polled = pending.poll(size, cell, &app.paints, None, shutdown);
    let StagedUpdate::Frame(first) = polled.unwrap() else {
        panic!("missing first frame")
    };
    drop(peer);
    app.adopt_pending(pending, *first, None, size, now, false)
        .unwrap();
    assert_eq!(app.connection_id, id);
    assert!(app.lost.borrow().is_some());
    app.take_write_loss(now);
    assert!(app.recovering());
}

#[test]
fn turning_the_setting_off_removes_typed_text_at_the_reload() {
    let mut window = Configured::new("predictive_echo true;");
    window.remote.type_text("bc");
    window.remote.draws(0, "$ abc");
    window.remote.refresh();
    assert!(window.remote.sent().contains(&reported(true)));
    window.reload("predictive_echo false;");
    assert!(window.remote.sent().contains(&reported(false)));
    window.remote.draws(0, "$ a");
    assert_eq!(window.remote.refresh(), [0]);

    // On again: this connection has missed no message, but it never predicts again.
    window.reload("predictive_echo true;");
    window.remote.line("$ abc", 3);
    window.remote.key('d');
    window.remote.line("$ abcd", 4);
    window.remote.key('e');
    window.remote.draws(0, "$ abcd");
    assert!(!window.remote.sent().contains(&reported(true)));

    window.reconnect();
    assert!(window.remote.sent().contains(&reported(true)));
    window.remote.app.recovery_frame_presented(Instant::now());
    window.remote.key('x');
    window.remote.line("$ x", 1);
    window.remote.key('y');
    window.remote.draws(0, "$ xy");
}

#[test]
fn turning_the_setting_on_waits_for_the_next_connection() {
    let mut window = Configured::new("");
    window.remote.refresh();
    window.reload("predictive_echo true;");
    assert_eq!(window.remote.app.settings.predictive_echo, Some(true));
    assert!(window.remote.refresh().is_empty());
    window.remote.key('b');
    window.remote.line("$ ab", 2);
    window.remote.key('c');
    window.remote.draws(0, "$ ab");

    window.reconnect();
    window.remote.app.recovery_frame_presented(Instant::now());
    window.remote.key('x');
    window.remote.line("$ x", 1);
    window.remote.key('y');
    window.remote.draws(0, "$ xy");
}

/// The draw compares the prediction itself, so the setting alone repaints nothing.
#[test]
fn a_change_of_only_the_setting_marks_no_row() {
    let mut remote = Remote::echoed(Some(true));
    let mut change = |edit: fn(&mut TerminalConfig)| {
        let app = &mut remote.app;
        let mut next = app.settings.clone();
        edit(&mut next);
        let paints = app.paints;
        apply_settings(
            &mut app.settings,
            &mut app.paints,
            &mut app.retained,
            next,
            paints,
        );
        remote.refresh()
    };
    assert!(change(|next| next.predictive_echo = Some(false)).is_empty());
    assert!(change(|next| next.predictive_echo = Some(true)).is_empty());
    assert!(change(|next| next.predictive_echo = None).is_empty());
    let everything: Vec<usize> = (0..usize::from(ROWS)).collect();
    assert_eq!(
        change(|next| {
            next.predictive_echo = Some(true);
            next.cursor_blink = Some(false);
        }),
        everything
    );
}

#[test]
fn a_reconnect_with_text_pending_starts_empty() {
    let mut remote = Remote::echoed(Some(true));
    remote.type_text("bc");
    remote.draws(0, "$ abc");
    remote.refresh();
    let agreement = remote.offer().select(None).unwrap();

    // Input is refused from the loss until the replacement was presented.
    remote.app.recovery = Some(Recovery::new(
        "host".into(),
        Replacements::default().reattach(),
    ));
    remote
        .app
        .lose_connection("lost test forward".into(), Instant::now());
    remote.draws(0, "$ a");
    assert_eq!(remote.refresh(), [0]);
    remote.key('d');
    remote.draws(0, "$ a");
    remote.app.recovery = None;

    remote.reconnect(agreement);
    remote.draws(0, "$");
    assert_eq!(remote.app.shown_preedit(), None);
    remote.app.recovery_frame_presented(Instant::now());
    // The count starts again, and nothing from before the loss is in it.
    remote.key('x');
    remote.draws(0, "$");
    remote.line("$ x", 1);
    remote.key('y');
    remote.draws(0, "$ xy");
    remote.line("$ xy", 2);
    assert_eq!(remote.app.shown_preedit(), None);
}

/// A write that fails loses the attachment, and what it dropped was never counted.
#[test]
fn dropped_input_is_not_counted_or_drawn() {
    let mut remote = Remote::echoed(Some(true));
    *remote.app.lost.borrow_mut() = Some(anyhow!("lost"));
    remote.type_text("zz");
    remote.draws(0, "$ a");
    remote.app.lost.take();
    remote.draws(0, "$ a");
    assert_eq!(
        remote.sent().iter().filter(|m| m.contains("Key")).count(),
        1
    );
    // The next key is number 2 for the server and for the window. If the dropped ones had been
    // counted, this frame would show input the window took for unhandled.
    remote.key('b');
    remote.draws(0, "$ ab");
    remote.line("$ a", 2);
    assert_eq!(remote.app.shown_preedit(), None);
}

#[cfg(target_os = "linux")]
#[test]
fn input_held_behind_a_paste_is_counted_when_it_is_written() {
    let mut remote = Remote::echoed(Some(true));
    let (wake, wakes) = mpsc::channel();
    let wake = Mutex::new(wake);
    remote.app.wake_reader =
        Arc::new(move |id| wake.lock().is_ok_and(|wake| wake.send(id).is_ok()));
    let (release, gate) = mpsc::channel::<()>();
    let read: paste::PasteJob = Box::new(move || {
        gate.recv().unwrap();
        None
    });
    remote.app.start_paste(read);
    remote.type_text("bc");
    remote.draws(0, "$ a");
    release.send(()).unwrap();
    assert_eq!(
        wakes.recv_timeout(yinz_test_support::default_timeout()),
        Ok(PASTE_WAKE)
    );
    remote.app.pacer.drawn(Instant::now());
    remote.app.finish_paste().unwrap();
    remote.redraws();
    remote.draws(0, "$ abc");
    let keys: Vec<_> = remote.sent();
    assert_eq!(keys.iter().filter(|sent| sent.contains("Key")).count(), 3);
    remote.line("$ ab", 2);
    remote.draws(0, "$ abc");
}

/// What Enter leaves drawn is the line it submits, until the program shows it.
#[test]
fn enter_keeps_the_typed_line_and_hides_what_follows() {
    let mut remote = Remote::echoed(Some(true));
    remote.type_text("bc");
    remote.named(NamedKey::Enter);
    remote.type_text("secret");
    remote.draws(0, "$ abc");
    remote.line("$ abc", 3);
    remote.draws(0, "$ abc");
    assert_eq!(remote.app.shown_preedit(), None);
}

#[test]
fn nothing_is_drawn_while_the_cursor_is_hidden() {
    let mut remote = Remote::echoed(Some(true));
    remote.key('b');
    remote.draws(0, "$ ab");
    let mut builder = remote.build();
    builder.set_cursor(CursorState {
        x: 3,
        y: 0,
        visible: false,
        ..Default::default()
    });
    remote.apply(builder, 1);
    remote.draws(0, "$ a");
}

/// The peer receives keys as they were typed, not what is drawn.
#[test]
fn typed_keys_are_sent_once_and_at_once() {
    let mut remote = Remote::echoed(Some(true));
    remote.sent();
    remote.type_text("bb");
    remote.named(NamedKey::Backspace);
    remote.app.send(ClientToServerMsg::RequestRepaint).unwrap();
    let mut keys = Vec::new();
    while let Some((ClientToServerMsg::Key { key, .. }, _)) = remote.peer.recv_client_msg().msg() {
        keys.push(key.bare_key);
    }
    assert_eq!(
        keys,
        [BareKey::Char('b'), BareKey::Char('b'), BareKey::Backspace]
    );
}

// Empty composers.

/// The whole window is one pane with an empty composer.
fn composer(setting: Option<bool>) -> Remote {
    let mut remote = Remote::new(setting);
    remote.composer((0, 0), COLS, "", 0);
    remote.refresh();
    remote
}

#[test]
fn the_first_character_is_drawn_over_the_placeholder() {
    let mut remote = composer(Some(true));
    remote.draws(1, "❯\u{a0}Try it");
    remote.key('h');
    remote.redraws();
    remote.draws(1, "❯\u{a0}h");
    assert_eq!(remote.refresh(), [1]);
    let shown = remote.app.shown_preedit().unwrap();
    let context = remote.app.drawn_context(&remote.app.state, Some(&shown));
    assert_eq!(context.cursor_trail_state().0.col, 3);
    assert_eq!(context.drawn_cell(1, 2).attrs & ATTR_DIM, 0);
    // The session's screen, the selection and the copy have the placeholder.
    let screen = remote.app.state.screen();
    assert_eq!(screen.cell(1, 2).character(), 'T');
    remote.app.selection.start(&remote.app.state, 1, 2);
    remote.app.selection.extend(1, 7);
    assert_eq!(remote.app.selected_text().as_deref(), Some("Try it"));
    remote.app.clear_selection();
    remote.refresh();

    remote.key('i');
    remote.composer((0, 0), COLS, "h", 1);
    remote.draws(1, "❯\u{a0}hi");
    remote.composer((0, 0), COLS, "hi", 2);
    remote.draws(1, "❯\u{a0}hi");
    assert_eq!(remote.app.shown_preedit(), None);
}

#[test]
fn an_empty_composer_predicts_nothing_with_the_setting_off() {
    for setting in [None, Some(false)] {
        let mut remote = composer(setting);
        remote.key('h');
        assert_eq!(remote.app.shown_preedit(), None);
        remote.draws(1, "❯\u{a0}Try it");
        assert!(remote.refresh().is_empty());
    }
}

#[test]
fn a_shell_prompt_with_claudes_character_waits_for_its_echo() {
    let whole = PaneRect {
        cols: COLS,
        rows: ROWS,
        ..Default::default()
    };
    // A separator as `pane_frame_style "none"` draws it: outside of both panes' content.
    let separated = vec![
        PaneRect {
            rows: 2,
            bottom: 1,
            ..whole
        },
        PaneRect {
            y: 2,
            rows: 1,
            ..whole
        },
    ];
    // The bottom border of a floating pane that covers the row above the cursor.
    let floating = vec![
        whole,
        PaneRect {
            rows: 2,
            top: 1,
            bottom: 1,
            flags: PANE_FLOATING | PANE_FRAMED,
            ..whole
        },
    ];
    for (panes, above) in [
        (vec![whole], ""),
        (separated, "─"),
        (floating, "─"),
        // A frame without panes does not say what the line belongs to.
        (vec![], "─"),
    ] {
        let mut remote = Remote::new(Some(true));
        remote.panes = panes.clone();
        let mut builder = remote.build();
        builder.push_row(1, 0, &cells(&above.repeat(COLS.into()), |_| {}));
        builder.push_row(2, 0, &cells("❯ ", |_| {}));
        builder.set_cursor(CursorState {
            x: 2,
            y: 2,
            visible: true,
            ..Default::default()
        });
        remote.apply(builder, 0);
        remote.key('l');
        assert_eq!(remote.app.shown_preedit(), None, "{panes:?}");
        remote.text((2, 0), &cells("❯ l", |_| {}), 1);
        remote.key('s');
        remote.draws(2, "❯ ls");
    }
}

#[test]
fn a_composer_is_recognized_in_its_own_pane() {
    let whole = PaneRect {
        cols: COLS,
        rows: ROWS,
        ..Default::default()
    };
    // Below a separator, with the rule inside its content.
    let lower = vec![
        PaneRect {
            rows: 1,
            bottom: 1,
            ..whole
        },
        PaneRect {
            y: 1,
            rows: 2,
            ..whole
        },
    ];
    let beside = vec![
        PaneRect { cols: 10, ..whole },
        PaneRect {
            x: 10,
            cols: COLS - 10,
            left: 1,
            ..whole
        },
    ];
    for (panes, at, cols, drawn) in [
        (lower, (1, 0), COLS, "❯\u{a0}h"),
        (beside, (0, 11), COLS - 11, "           ❯\u{a0}h"),
    ] {
        let mut remote = Remote::new(Some(true));
        remote.panes = panes;
        remote.composer(at, cols, "", 0);
        remote.key('h');
        remote.draws(usize::from(at.0) + 1, drawn);
    }
}

/// Text that a stalled program did not show blocks its pane until an echo, also after another pane
/// proved itself.
#[test]
fn panes_are_told_apart_by_their_numbers() {
    let left = PaneRect {
        cols: 12,
        rows: ROWS,
        ..Default::default()
    };
    let right = PaneRect { x: 12, ..left };
    // Popups have the number 0, and a frame can lack the record.
    for (tokens, flags) in [(&[4, 9][..], 0), (&[0, 0], PANE_POPUP), (&[], 0)] {
        let mut remote = Remote::open(Some(true), forwarded(), caps::PANE_GRIDS);
        remote.panes = [left, right]
            .map(|pane| PaneRect { flags, ..pane })
            .to_vec();
        if !tokens.is_empty() {
            remote.number_panes(tokens);
        }
        remote.composer((0, 0), 12, "", 0);
        remote.type_text("hello");
        remote.draws(1, "❯\u{a0}hello");
        remote.composer((0, 0), 12, "", 5);
        remote.draws(1, "❯\u{a0}Try it");
        // The other pane has a shell.
        remote.text((0, 12), &cells("$ ", |_| {}), 5);
        remote.type_text("is");
        remote.text((0, 12), &cells("$ i", |_| {}), 6);
        remote.text((0, 12), &cells("$ is", |_| {}), 7);
        remote.named(NamedKey::Enter);
        remote.composer((0, 0), 12, "", 8);
        remote.type_text(" wor");
        assert_eq!(remote.app.shown_preedit(), None, "{tokens:?}");
        // After an echo of its own only a pane with a number is trusted again.
        remote.composer((0, 0), 12, "hello wo", 11);
        remote.composer((0, 0), 12, "hello wor", 12);
        remote.named(NamedKey::Enter);
        remote.composer((0, 0), 12, "", 13);
        remote.key('x');
        assert_eq!(
            remote.app.shown_preedit().is_some(),
            tokens == [4, 9],
            "{tokens:?}"
        );
    }
}

/// The number stays when a pane gets its own text size, and so does what it proved.
#[test]
fn a_pane_keeps_its_proof_when_its_text_size_changes() {
    let mut pane = ScaledPane::echoed();
    pane.remote.type_text("b");
    pane.remote.named(NamedKey::Escape);
    pane.composer("", 3);
    pane.remote.key('x');
    assert_eq!(pane.remote.app.shown_preedit(), None);
    pane.composer("x", 4);
    pane.remote.named(NamedKey::Enter);
    pane.composer("", 5);
    pane.remote.key('y');
    assert_eq!(pane.composer_row(), "❯\u{a0}y");
    pane.composer("y", 6);
    pane.remote.named(NamedKey::Enter);
    // The same pane in the window's own cells.
    let grids = &pane.grids;
    pane.remote.grids = Some(PaneGrids {
        metrics: grids.metrics,
        panes: grids.panes.iter().map(PaneGrid::token_only).collect(),
    });
    pane.remote.composer((0, 0), COLS, "", 7);
    assert!(pane.remote.app.cursor_surface().is_none());
    pane.remote.key('z');
    pane.remote.draws(1, "❯\u{a0}z");
}

#[test]
fn local_recordings_keep_one_shared_file_per_image_for_replay() {
    let mut app = switch_app(CliArgs::default());
    let endpoint = session::Endpoint::Local;
    let parts = |app: &App| {
        let offer = offer_of(app.opening_handshake(&endpoint), &endpoint);
        assert!(offer.proof.is_some());
        assert_ne!(offer.media & caps::SHARED, 0);
        offer.features & caps::SHARED_PARTS != 0
    };
    assert!(parts(&app));
    app.args.duration_secs = Some(5);
    assert!(parts(&app));
    app.args.record = Some("frames".into());
    assert!(!parts(&app));
    app.args.duration_secs = None;
    assert!(!parts(&app));
}

#[test]
fn navigation_metadata_is_requested_only_on_forwarded_graphical_attachments() {
    let mut app = switch_app(CliArgs::default());
    let asks = |app: &App, endpoint: &session::Endpoint| {
        offer_of(app.opening_handshake(endpoint), endpoint).features & caps::NAVIGATION != 0
    };
    assert!(asks(&app, &forwarded()));
    assert!(!asks(&app, &session::Endpoint::Local));
    app.args.record = Some("frames".into());
    assert!(!asks(&app, &forwarded()));
}

#[path = "focus_preview.rs"]
mod focus_preview;
#[path = "tab_preview.rs"]
mod tab_preview;

#[test]
fn local_config_reload_after_reconnect() {
    let mut configured = Configured::new("padding 3;");
    let (tx, wakes) = mpsc::channel();
    configured.remote.app.wake_reader = Arc::new(move |id| tx.send(id).is_ok());
    let _watch = configured.remote.app.watch_config().unwrap();
    pump_wakes(&mut configured.remote.app, &wakes, "registration", |app| {
        app.config_registered
    });
    assert_eq!(configured.remote.app.settings.padding, Some(3.0));
    configured.reconnect();
    std::fs::write(
        configured.root.path().join("config.kdl"),
        "terminal { system_fonts false; padding 8; }",
    )
    .unwrap();
    pump_wakes(
        &mut configured.remote.app,
        &wakes,
        "padding after reconnect",
        |app| app.settings.padding == Some(8.0),
    );
    let app = &mut configured.remote.app;
    app.reload().unwrap();
    assert!(matches!(app.last_reload, Some((ReloadSource::Server, _))));
}
