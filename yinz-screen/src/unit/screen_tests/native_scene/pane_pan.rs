//! One shell that several clients see through windows onto its grid. Every step goes through
//! `process_instruction`, and is compared with the cells each client then has.
use super::compact_panes::Window;
use super::*;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use yinz_types::geometry::Direction;
use yinz_types::internal_ids::TabNumber;
use yinz_types::keys::{BareKey, KeyWithModifier};
use yinz_types::structured_render::{
    PaneGrid, PaneMetrics, PaneMouse, PaneTextSize, ScaledCells, TextScale,
};

const SHELL: PaneId = PaneId::Terminal(TerminalId::new(1));
const NEIGHBOUR: PaneId = PaneId::Terminal(TerminalId::new(2));
const HOME: TabId = TabId::new(0);
const ELSEWHERE: TabId = TabId::new(1);
const KITTY: ClientId = ClientId::new(4);
const WATCHER: ClientId = ClientId::new(9);
const CELL: (u16, u16) = (8, 16);
/// Cells of half the width and height, and of three quarters.
const HALF: (u16, u16) = (4, 8);
const LARGER: (u16, u16) = (6, 12);
/// The only cell larger than a normal one that windows measure here.
const DOUBLE: (u16, u16) = (16, 32);
/// The shell's content rect, and its grid once `NATIVE` has compact text.
const FRAME: (usize, usize) = (39, 20);
const GRID: (usize, usize) = (78, 40);
/// The own grid of a viewer whose compact cell is `LARGER`.
const LARGER_GRID: (usize, usize) = (52, 26);

/// The letter in each cell of the test pattern. Neighbouring cells differ in both directions.
fn letter(x: usize, y: usize) -> char {
    char::from(b'a' + ((x + 7 * y) % 26) as u8)
}

fn pattern((x, y): (usize, usize), (cols, rows): (usize, usize)) -> Vec<String> {
    (y..y + rows)
        .map(|y| (x..x + cols).map(|x| letter(x, y)).collect())
        .collect()
}

struct Rig {
    screen: Screen,
    state: EventLoopState,
    frames: channels::Receiver<(ServerInstruction, ErrorContext)>,
    writes: channels::Receiver<(PtyWriteInstruction, ErrorContext)>,
    own: channels::Receiver<(ScreenInstruction, ErrorContext)>,
    windows: Vec<Window>,
    /// Windows that apply frames without acknowledging them.
    silent: Vec<ClientId>,
    terminals: Vec<AnsiView>,
    /// Clients that were sent cells since the last instruction began. A frame can also carry
    /// nothing but its cursor.
    sent: Vec<ClientId>,
    /// Panes whose process was resized since `resized` was last cleared.
    resized: Vec<PaneId>,
    /// What was written to the shell's process.
    input: String,
}

impl Rig {
    /// Two shells side by side in the tab `NATIVE` views, and one more tab.
    fn new() -> Self {
        let mut screen = create_non_mirrored_screen(SIZE);
        let frames = screen_wired_to_server(&mut screen);
        let (tx, writes) = channels::unbounded();
        screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
        let (tx, own) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
        screen.nested.nested_session_handling =
            yinz_types::input::options::NestedSessionHandling::Ask;
        new_tab(&mut screen, 9, ELSEWHERE);
        apply_test_layout(&mut screen, side_by_side(), 2);
        let mut rig = Rig {
            screen,
            state: EventLoopState::default(),
            frames,
            writes,
            own,
            windows: vec![],
            silent: vec![],
            terminals: vec![],
            sent: vec![],
            resized: vec![],
            input: String::new(),
        };
        rig.negotiate(NATIVE, HALF);
        rig.focus(NATIVE, SHELL);
        rig.resized.clear();
        rig
    }

    /// The same with compact text for `NATIVE` and the grid full of the pattern.
    fn compact() -> Self {
        let mut rig = Rig::new();
        rig.text_size(NATIVE, PaneTextSize::Compact);
        rig.fill();
        assert_eq!(rig.resized, [SHELL]);
        assert_eq!(rig.pane(SHELL).logical_size(), GRID);
        rig.assert_sees(NATIVE, (0, 0), GRID);
        rig.resized.clear();
        rig
    }

    fn run(&mut self, instruction: ScreenInstruction) {
        self.sent.clear();
        self.process(instruction);
        while let Ok((instruction, _)) = self.own.try_recv() {
            self.process(instruction);
        }
        self.settle();
    }

    fn go_to(&mut self, client: ClientId, tab: TabId) {
        self.run(ScreenInstruction::GoToTab {
            tab: TabTarget::Id(tab),
            client: Some(client),
            completion: None,
        });
        assert_eq!(self.screen.core.active_tab_ids[&client], tab);
    }

    /// Brings `client` back to the shell's tab and delivers only the next frame.
    fn return_home(&mut self, client: ClientId) {
        self.sent.clear();
        self.process(ScreenInstruction::GoToTab {
            tab: TabTarget::Id(HOME),
            client: Some(client),
            completion: None,
        });
        self.screen.render_to_clients().unwrap();
        self.deliver();
        assert!(self.sent.contains(&client), "{:?}", self.sent);
    }

    fn process(&mut self, instruction: ScreenInstruction) {
        assert!(
            process_instruction(&mut self.screen, &mut self.state, instruction)
                .unwrap()
                .is_continue()
        );
    }

    /// Renders until nobody is sent anything more.
    fn settle(&mut self) {
        for _ in 0..8 {
            self.screen.render_to_clients().unwrap();
            if !self.deliver() {
                break;
            }
        }
        for (write, _) in self.writes.try_iter() {
            match write {
                PtyWriteInstruction::ResizePty(id, ..) => {
                    let id = PaneId::Terminal(id);
                    if !self.resized.contains(&id) {
                        self.resized.push(id);
                    }
                },
                PtyWriteInstruction::Write(bytes, id, _) if PaneId::Terminal(id) == SHELL => {
                    self.input.push_str(&String::from_utf8(bytes).unwrap())
                },
                _ => {},
            }
        }
    }

    fn deliver(&mut self) -> bool {
        let mut delivered = false;
        while let Ok((instruction, _)) = self.frames.try_recv() {
            match instruction {
                ServerInstruction::RenderFrames(sent) => {
                    for window in &mut self.windows {
                        let client = window.viewer.client;
                        if let Some(bytes) = sent.get(&client) {
                            window.apply(bytes);
                            delivered = true;
                            let frame = decode(bytes).unwrap();
                            let grids = frame.pane_grids.as_ref();
                            if frame.rows().next().is_some()
                                || grids.is_some_and(|grids| {
                                    grids.panes.iter().any(|grid| !grid.cells.is_empty())
                                })
                            {
                                self.sent.push(client);
                            }
                            let seq = window.viewer.seq.unwrap();
                            if !self.silent.contains(&client) {
                                self.screen.acknowledge_native_frame(client, seq).unwrap();
                            }
                        }
                    }
                },
                ServerInstruction::Render(Some(mut sent)) => {
                    for view in &mut self.terminals {
                        if let Some(output) = sent.remove(&view.client)
                            && !output.is_empty()
                        {
                            take_snapshot_and_cursor_coordinates(&output, &mut view.grid);
                            delivered = true;
                            // Every run of cells starts by resetting the style.
                            if output.contains("\x1b[m") {
                                self.sent.push(view.client);
                            }
                        }
                    }
                },
                _ => {},
            }
        }
        delivered
    }

    fn report_cell(&mut self, client: ClientId) {
        self.run(ScreenInstruction::TerminalPixelDimensions(
            client,
            grid_dimensions(CELL.0.into()),
        ));
    }

    fn add(&mut self, client: ClientId) {
        let home = self.screen.core.tabs[&HOME].position();
        self.run(ScreenInstruction::AddClient(
            client,
            SIZE,
            Some(TabNumber::try_from(home).unwrap()),
            None,
            None,
        ));
        assert_eq!(self.screen.core.active_tab_ids[&client], HOME);
    }

    /// Attaches an ordinary terminal and focuses the shell.
    fn attach(&mut self, client: ClientId) {
        self.terminals.push(AnsiView::new(client, SIZE));
        self.add(client);
        self.report_cell(client);
        self.focus(client, SHELL);
    }

    /// Attaches a window with its own compact cell and focuses the shell.
    fn attach_window(&mut self, client: ClientId, compact: (u16, u16)) {
        self.add(client);
        self.negotiate(client, compact);
        self.focus(client, SHELL);
    }

    fn negotiate(&mut self, client: ClientId, compact: (u16, u16)) {
        self.windows.push(Window::new(client));
        let index = self.windows.len() - 1;
        self.report_cell(client);
        let mut offer = Offer::reader(None);
        offer.features |= caps::PANE_GRIDS | caps::PANE_TEXT_SCALES;
        self.run(ScreenInstruction::NativeRenderRequest(
            client,
            Request::Offer(offer),
        ));
        let last = self.windows[index].grids.metrics;
        self.run(ScreenInstruction::PaneMetrics(
            client,
            PaneMetrics {
                epoch: last.epoch,
                revision: last.revision + 1,
                normal: CELL,
                scaled: ScaledCells::measure(|scale| match scale.percent() {
                    80 => compact,
                    200 => DOUBLE,
                    _ => (0, 0),
                }),
            },
        ));
        assert_eq!(
            self.windows[index].grids.metrics.cell(TextScale::COMPACT),
            compact
        );
    }

    fn watch(&mut self) {
        assert_eq!(self.screen.core.followed_client_id, Some(NATIVE));
        self.terminals.push(AnsiView::new(WATCHER, SIZE));
        self.run(ScreenInstruction::AddWatcherClient(WATCHER, SIZE));
    }

    fn focus(&mut self, client: ClientId, pane: PaneId) {
        self.run(ScreenInstruction::FocusPaneWithId(
            pane, false, false, client, None,
        ));
        assert_eq!(self.screen.get_active_pane_id(&client), Some(pane));
    }

    fn text_size(&mut self, client: ClientId, choice: PaneTextSize) {
        self.run(ScreenInstruction::PaneTextSize(client, choice));
    }

    fn pan(&mut self, client: ClientId, direction: Direction) {
        self.run(ScreenInstruction::PanPane(direction, client, None));
    }

    fn follow(&mut self, client: ClientId) {
        self.run(ScreenInstruction::FollowPaneCursor(client, None));
    }

    fn output(&mut self, bytes: &str) {
        self.run(ScreenInstruction::PtyBytes(
            TerminalId::new(1),
            bytes.as_bytes().to_vec(),
        ));
    }

    /// Writes the pattern in every cell and leaves the cursor in the first.
    fn fill(&mut self) {
        let (cols, rows) = self.pane(SHELL).logical_size();
        let lines: String = pattern((0, 0), (cols, rows))
            .iter()
            .enumerate()
            .map(|(y, line)| format!("\x1b[{};1H{line}", y + 1))
            .collect();
        self.output(&format!("\x1b[?7l\x1b[2J{lines}\x1b[H"));
    }

    fn cursor_to(&mut self, (x, y): (usize, usize)) {
        self.output(&format!("\x1b[{};{}H", y + 1, x + 1));
    }

    fn pane(&mut self, pane: PaneId) -> &mut dyn crate::tab::Pane {
        self.screen
            .tab_containing_pane_mut(pane)
            .unwrap()
            .get_pane_with_id_mut(pane)
            .unwrap()
            .as_mut()
    }

    /// Where the shell's content starts on every client's screen.
    fn origin(&mut self) -> (usize, usize) {
        let pane = self.pane(SHELL);
        assert_eq!((pane.get_content_columns(), pane.get_content_rows()), FRAME);
        (pane.get_content_x(), pane.get_content_y())
    }

    /// The shell as `client`'s frame shows it.
    fn frame(&mut self, client: ClientId) -> Vec<String> {
        let (x, y) = self.origin();
        let rows: Vec<String> = match self.windows.iter().find(|w| w.viewer.client == client) {
            Some(window) => window.viewer.rows(),
            None => {
                let view = self.terminals.iter().find(|view| view.client == client);
                view.unwrap().rows()
            },
        };
        (y..y + FRAME.1)
            .map(|y| {
                let row = rows[y].chars().chain(std::iter::repeat(' '));
                row.skip(x).take(FRAME.0).collect()
            })
            .collect()
    }

    fn entry(&mut self, client: ClientId) -> (PaneRect, PaneGrid) {
        let pane = self.pane(SHELL);
        let at = (pane.x() as u16, pane.y() as u16);
        let window = self.windows.iter().find(|w| w.viewer.client == client);
        let window = window.unwrap();
        let index = window
            .viewer
            .geometry()
            .iter()
            .position(|rect| (rect.x, rect.y) == at && !rect.popup())
            .unwrap();
        (
            window.viewer.geometry()[index],
            window.grids.panes[index].clone(),
        )
    }

    /// The shell as `client`'s own compact grid shows it, if it has one.
    fn own(&mut self, client: ClientId) -> Option<Vec<String>> {
        let (_, grid) = self.entry(client);
        let cols = usize::from(grid.size.0);
        grid.has_grid().then(|| {
            assert!(!grid.cells.is_empty(), "a grid is sent once it is complete");
            grid.cells
                .chunks(cols)
                .map(|row| {
                    let mut skip = 0;
                    row.iter()
                        .filter(|cell| {
                            let shown = skip == 0;
                            skip = if shown {
                                cell.width.saturating_sub(1)
                            } else {
                                skip - 1
                            };
                            shown
                        })
                        .map(|cell| cell.text(&grid.clusters))
                        .collect()
                })
                .collect()
        })
    }

    /// The cells of `client`'s own grid that show another client's cursor.
    fn marked(&mut self, client: ClientId) -> Vec<(usize, usize)> {
        let grid = self.entry(client).1;
        let cols = usize::from(grid.size.0);
        let base = grid.cells[cols * 20 + 10].bg;
        let marked = grid.cells.iter().enumerate();
        marked
            .filter(|(_, cell)| cell.bg != base)
            .map(|(index, _)| (index % cols, index / cols))
            .collect()
    }

    /// `client` sees `size` cells of the pattern from `offset`, in its own grid if it has one.
    #[track_caller]
    fn assert_sees(&mut self, client: ClientId, offset: (usize, usize), size: (usize, usize)) {
        let has_window = self.windows.iter().any(|w| w.viewer.client == client);
        let shown = if has_window { self.own(client) } else { None };
        let shown = shown.unwrap_or_else(|| self.frame(client));
        assert_eq!(shown, pattern(offset, size), "{client:?}");
    }

    /// The cursor's cell in the shell's part of a client's frame.
    fn frame_cursor(&mut self, client: ClientId) -> Option<(usize, usize)> {
        let origin = self.origin();
        let cursor = match self.windows.iter().find(|w| w.viewer.client == client) {
            Some(window) => window.viewer.cursor,
            None => {
                let view = self.terminals.iter().find(|view| view.client == client);
                let cursor = view.unwrap().grid.cursor_coordinates();
                cursor.and_then(|(x, y, visible)| visible.then_some((x, y)))
            },
        };
        cursor.map(|(x, y)| (x - origin.0, y - origin.1))
    }

    fn mouse(
        &mut self,
        client: ClientId,
        (x, y): (usize, usize),
        event: fn(Position) -> MouseEvent,
    ) {
        let origin = self.origin();
        let has_window = self.windows.iter().any(|w| w.viewer.client == client);
        if !has_window {
            let at = Position::new((origin.1 + y) as i32, (origin.0 + x) as u16);
            self.run(ScreenInstruction::MouseEvent(event(at), client, None));
            return;
        }
        let window = self.windows.iter().find(|w| w.viewer.client == client);
        let window = window.unwrap();
        let metrics = window.grids.metrics;
        let cell = metrics.cell(self.entry(client).1.scale);
        let (px, py) = (x as u16 * cell.0, y as u16 * cell.1);
        let (column, line) = (origin.0 as u16 + px / CELL.0, origin.1 as u16 + py / CELL.1);
        let window = self.windows.iter().find(|w| w.viewer.client == client);
        let window = window.unwrap();
        let geometry = window.viewer.geometry.clone().unwrap();
        let mouse = PaneMouse {
            epoch: metrics.epoch,
            revision: metrics.revision,
            token: window.grids.target(&geometry, column, line),
            dx: px % CELL.0,
            dy: py % CELL.1,
            event: event(Position::new(line.into(), column)),
        };
        self.run(ScreenInstruction::PaneMouse(client, mouse));
    }

    fn key(&mut self, client: ClientId, key: BareKey, bytes: &[u8]) {
        self.run(ScreenInstruction::WriteCharacter(
            Some(KeyWithModifier::new(key)),
            bytes.to_vec(),
            false,
            client,
            None,
        ));
    }

    fn announce(&mut self) {
        self.run(ScreenInstruction::NestedSessionMessageFromPane {
            pane_id: SHELL,
            message: guest_announce_message(),
        });
    }
}

#[test]
fn every_kind_of_client_pans_its_own_view_alone() {
    let mut rig = Rig::compact();
    rig.attach(ANSI);
    rig.attach(KITTY);
    rig.run(ScreenInstruction::SetKittyGraphicsSupport {
        client_id: KITTY,
        supported: true,
    });
    rig.attach_window(SECOND_NATIVE, LARGER);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    let own = LARGER_GRID;
    // The first viewer to choose compact text keeps the size.
    assert_eq!(rig.pane(SHELL).logical_size(), GRID);
    rig.resized.clear();
    let scroll = rig.pane(SHELL).viewport_scroll_state();

    let mut offsets = BTreeMap::from([
        (ANSI, ((0, 0), FRAME)),
        (KITTY, ((0, 0), FRAME)),
        (SECOND_NATIVE, ((0, 0), own)),
        (NATIVE, ((0, 0), GRID)),
    ]);
    for client in [ANSI, KITTY, SECOND_NATIVE] {
        let size = offsets[&client].1;
        let step = (size.0 / 2, size.1 / 2);
        let last = (GRID.0 - size.0, GRID.1 - size.1);
        let mut at = (0, 0);
        for direction in [
            Direction::Right,
            Direction::Right,
            Direction::Down,
            Direction::Down,
            Direction::Left,
            Direction::Up,
        ] {
            let before = at;
            match direction {
                Direction::Right => at.0 = (at.0 + step.0).min(last.0),
                Direction::Down => at.1 = (at.1 + step.1).min(last.1),
                Direction::Left => at.0 = at.0.saturating_sub(step.0),
                Direction::Up => at.1 = at.1.saturating_sub(step.1),
            }
            rig.pan(client, direction);
            assert_eq!(rig.sent.is_empty(), at == before);
            assert!(
                rig.sent.iter().all(|sent| *sent == client),
                "{:?}",
                rig.sent
            );
            offsets.get_mut(&client).unwrap().0 = at;
            for (client, (offset, size)) in offsets.clone() {
                rig.assert_sees(client, offset, size);
            }
        }
    }
    // The size's owner sees everything already.
    rig.pan(NATIVE, Direction::Right);
    assert_eq!(rig.sent, []);
    assert_eq!(rig.resized, []);
    assert_eq!(rig.input, "");
    assert_eq!(rig.pane(SHELL).viewport_scroll_state(), scroll);

    // Held views stay while the cursor moves, and come back to it on request.
    rig.cursor_to((77, 39));
    rig.assert_sees(ANSI, offsets[&ANSI].0, FRAME);
    assert_eq!(rig.frame_cursor(ANSI), None);
    rig.follow(ANSI);
    rig.assert_sees(ANSI, (39, 20), FRAME);
    assert_eq!(rig.frame_cursor(ANSI), Some((38, 19)));
    rig.follow(SECOND_NATIVE);
    rig.assert_sees(SECOND_NATIVE, (26, 14), own);
}

#[test]
fn leaving_and_closing_forget_a_view_and_switching_tabs_keeps_it() {
    let mut rig = Rig::compact();
    rig.attach(ANSI);
    rig.pan(ANSI, Direction::Right);
    rig.assert_sees(ANSI, (19, 0), FRAME);
    rig.go_to(ANSI, ELSEWHERE);
    rig.go_to(ANSI, HOME);
    rig.assert_sees(ANSI, (19, 0), FRAME);
    rig.run(ScreenInstruction::RemoveClient(ANSI));
    assert_eq!(rig.pane(SHELL).client_view(ANSI).unwrap().frame, (0, 0));
    // The next client with this id starts on the cursor.
    rig.terminals.clear();
    rig.attach(ANSI);
    rig.assert_sees(ANSI, (0, 0), FRAME);
    rig.run(ScreenInstruction::ClosePane(SHELL, None, None, None));
    assert!(rig.screen.tab_containing_pane(SHELL).is_none());
    // A pane that takes its place has nothing to pan.
    rig.focus(ANSI, NEIGHBOUR);
    rig.pan(ANSI, Direction::Right);
    assert_eq!(rig.pane(NEIGHBOUR).client_view(ANSI), None);
}

/// The viewer keeps its own grid while it is away, but the shell's size belongs to whoever is
/// looking at it.
#[test]
fn a_viewer_that_returns_to_the_shell_it_sized_first_sees_all_of_it() {
    for shared in [false, true] {
        let mut rig = Rig::compact();
        if shared {
            rig.attach(ANSI);
        }
        rig.go_to(NATIVE, ELSEWHERE);
        let size = if shared { FRAME } else { GRID };
        assert_eq!(rig.pane(SHELL).logical_size(), size);
        assert_eq!(rig.pane(SHELL).client_grid_size(NATIVE), Some(GRID));
        rig.fill();
        rig.output("\x1b[1;30Hnews\x1b[H");
        let mut expected = pattern((0, 0), size);
        expected[0].replace_range(29..33, "news");
        if shared {
            assert_eq!(rig.frame(ANSI), expected);
        }

        rig.resized.clear();
        rig.return_home(NATIVE);
        assert_eq!(rig.pane(SHELL).logical_size(), GRID);
        let first = rig.own(NATIVE).unwrap();
        assert_eq!(first.len(), GRID.1);
        if shared {
            // The taller grid also shows rows from the scrollback above these.
            let shown: Vec<_> = first.iter().map(|row| row.trim_end()).collect();
            assert!(
                shown.windows(FRAME.1).any(|rows| rows == expected),
                "{shown:#?}"
            );
        } else {
            assert_eq!(first, expected);
        }
        rig.settle();
        assert_eq!(rig.own(NATIVE).unwrap(), first);
        // Only taking the size back resizes the process.
        assert_eq!(rig.resized, if shared { vec![SHELL] } else { vec![] });
        rig.fill();
        rig.assert_sees(NATIVE, (0, 0), GRID);
    }
}

#[test]
fn a_panned_grid_is_whole_and_in_place_in_the_first_frame_after_its_viewer_returns() {
    let mut rig = Rig::compact();
    rig.attach(ANSI);
    rig.attach_window(SECOND_NATIVE, LARGER);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.pan(SECOND_NATIVE, Direction::Right);
    rig.pan(SECOND_NATIVE, Direction::Down);
    let offset = (26, 13);
    rig.assert_sees(SECOND_NATIVE, offset, LARGER_GRID);
    let view = rig.pane(SHELL).client_view(SECOND_NATIVE);

    // The shell prints and moves its cursor meanwhile.
    rig.go_to(SECOND_NATIVE, ELSEWHERE);
    rig.output("\x1b[14;30Hnews\x1b[H");
    rig.return_home(SECOND_NATIVE);
    let mut expected = pattern(offset, LARGER_GRID);
    expected[0].replace_range(3..7, "news");
    assert_eq!(rig.own(SECOND_NATIVE), Some(expected));
    assert_eq!(rig.pane(SHELL).client_view(SECOND_NATIVE), view);

    // A shell that is too small for the view for a while does not move it.
    rig.go_to(SECOND_NATIVE, ELSEWHERE);
    rig.go_to(NATIVE, ELSEWHERE);
    assert_eq!(rig.pane(SHELL).logical_size(), FRAME);
    rig.go_to(NATIVE, HOME);
    assert_eq!(rig.pane(SHELL).logical_size(), GRID);
    rig.fill();
    rig.return_home(SECOND_NATIVE);
    rig.assert_sees(SECOND_NATIVE, offset, LARGER_GRID);
    assert_eq!(rig.pane(SHELL).client_view(SECOND_NATIVE), view);

    // It is still held.
    rig.cursor_to((77, 39));
    rig.assert_sees(SECOND_NATIVE, offset, LARGER_GRID);
}

/// Watchers keep a departed client as their source, and its id can be given out again.
#[test]
fn a_reused_id_that_watchers_followed_starts_fresh() {
    let mut rig = Rig::compact();
    rig.text_size(NATIVE, PaneTextSize::Reset);
    rig.attach_window(SECOND_NATIVE, HALF);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.fill();
    rig.pan(NATIVE, Direction::Right);
    rig.watch();
    rig.assert_sees(WATCHER, (19, 0), FRAME);
    rig.run(ScreenInstruction::RemoveClient(NATIVE));
    rig.windows.retain(|window| window.viewer.client != NATIVE);
    rig.attach(NATIVE);
    rig.assert_sees(NATIVE, (0, 0), FRAME);
}

#[test]
fn a_watcher_sees_the_cursor_of_the_viewer_that_sized_the_shell() {
    let mut rig = Rig::compact();
    rig.watch();
    rig.assert_sees(WATCHER, (0, 0), FRAME);
    let last = (GRID.0 - 1, GRID.1 - 1);
    let corner = (GRID.0 - FRAME.0, GRID.1 - FRAME.1);
    let see = |rig: &mut Rig, cursor: (usize, usize), offset: (usize, usize)| {
        rig.cursor_to(cursor);
        rig.assert_sees(NATIVE, (0, 0), GRID);
        for client in [NATIVE, WATCHER] {
            assert_eq!(rig.frame(client), pattern(offset, FRAME), "{client:?}");
            let shown = (cursor.0 - offset.0, cursor.1 - offset.1);
            assert_eq!(rig.frame_cursor(client), Some(shown), "{client:?}");
        }
    };
    see(&mut rig, last, corner);
    see(&mut rig, (0, last.1), (0, corner.1));
    see(&mut rig, (0, 0), (0, 0));
    see(&mut rig, last, corner);
    // Once that viewer detaches, the watcher's own pass is what draws the shell.
    rig.run(ScreenInstruction::RemoveClient(NATIVE));
    rig.windows.clear();
    assert_eq!(rig.pane(SHELL).logical_size(), GRID);
    rig.assert_sees(WATCHER, corner, FRAME);
    rig.cursor_to((0, 0));
    rig.assert_sees(WATCHER, (0, 0), FRAME);
    assert_eq!(rig.frame_cursor(WATCHER), Some((0, 0)));
}

#[test]
fn a_watcher_sees_what_the_client_it_follows_panned_to() {
    let mut rig = Rig::new();
    rig.attach_window(SECOND_NATIVE, HALF);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.fill();
    rig.watch();
    rig.resized.clear();
    for (direction, offset) in [
        (Direction::Right, (19, 0)),
        (Direction::Down, (19, 10)),
        (Direction::Right, (38, 10)),
    ] {
        rig.pan(NATIVE, direction);
        assert!(!rig.sent.contains(&SECOND_NATIVE));
        rig.assert_sees(NATIVE, offset, FRAME);
        rig.assert_sees(WATCHER, offset, FRAME);
        assert_eq!(rig.frame_cursor(WATCHER), None);
    }
    rig.output("\x1b[11;40HX");
    assert_eq!(rig.frame(WATCHER), rig.frame(NATIVE));
    assert!(rig.frame(WATCHER)[0].starts_with(&format!("{}X", letter(38, 10))));
    assert_eq!(rig.resized, []);
}

#[test]
fn a_completed_frame_positions_the_native_grid_and_watcher_cursors() {
    let mut rig = Rig::compact();
    rig.watch();
    rig.output("\x1b[?2026h\x1b[40;78H\x1b[6 q");
    assert_eq!(rig.frame_cursor(WATCHER), None);
    rig.output("\x1b[?2026l\x1b[?2026h\x1b[H\x1b[2 q\x1b[?25l");
    for client in [NATIVE, WATCHER] {
        assert_eq!(rig.frame_cursor(client), Some((38, 19)));
    }
    let cursor = rig.entry(NATIVE).1.cursor.unwrap();
    assert_eq!((cursor.x, cursor.y, cursor.visible), (77, 39, true));
    assert_eq!(
        cursor.shape_kind(),
        yinz_types::structured_render::CURSOR_SHAPE_BEAM
    );
    rig.output("\x1b[?2026l");
    assert_eq!(rig.frame_cursor(WATCHER), None);
    assert_eq!(rig.entry(NATIVE).1.cursor, None);
}

#[test]
fn a_pan_during_synchronized_output_reaches_only_its_client() {
    let mut rig = Rig::compact();
    rig.attach(ANSI);
    rig.output("\x1b[?2026h\x1b[2J\x1b[H");
    rig.pan(ANSI, Direction::Right);
    assert_eq!(rig.sent, [ANSI]);
    rig.assert_sees(ANSI, (19, 0), FRAME);
    rig.assert_sees(NATIVE, (0, 0), GRID);
    rig.output("\x1b[1;20Hdone\x1b[?2026l");
    assert!(rig.frame(ANSI)[0].starts_with("done  "));
    assert!(rig.frame(ANSI)[1].trim().is_empty());
}

/// Another client's cursor shows in the frame and in a viewer's own grid. The two show different
/// parts of the shell, so it can be in the grid alone.
#[test]
fn another_clients_cursor_shows_in_a_viewers_own_grid() {
    let mut rig = Rig::compact();
    rig.attach(ANSI);
    rig.focus(NATIVE, NEIGHBOUR);
    let framed = |rig: &mut Rig| {
        let (x, y) = rig.origin();
        let viewer = &rig.windows[0].viewer;
        let at = |cx: usize, cy: usize| &viewer.cells[(y + cy) * viewer.cols + x + cx];
        let base = at(20, 9).bg;
        (0..FRAME.1)
            .flat_map(|cy| (0..FRAME.0).map(move |cx| (cx, cy)))
            .filter(|(cx, cy)| at(*cx, *cy).bg != base)
            .collect::<Vec<_>>()
    };
    for cursor in [(3, 2), (60, 30), (77, 39), (0, 0)] {
        rig.cursor_to(cursor);
        assert_eq!(rig.marked(NATIVE), [cursor]);
        let view = rig.pane(SHELL).client_view(NATIVE).unwrap().frame;
        let shown = (cursor.0 - view.0, cursor.1 - view.1);
        assert_eq!(framed(&mut rig), [shown]);
    }
    // A grid held away from the cursor does not show it until it follows again.
    rig.attach_window(SECOND_NATIVE, LARGER);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.pan(SECOND_NATIVE, Direction::Right);
    let view = rig.pane(SHELL).client_view(SECOND_NATIVE).unwrap();
    assert_eq!(view.own.unwrap().offset, (26, 0));
    rig.assert_sees(SECOND_NATIVE, (26, 0), LARGER_GRID);
    rig.follow(SECOND_NATIVE);
    rig.pan(SECOND_NATIVE, Direction::Right);
    rig.focus(SECOND_NATIVE, NEIGHBOUR);
    rig.cursor_to((3, 2));
    assert_eq!(rig.marked(SECOND_NATIVE), []);
    rig.cursor_to((30, 2));
    assert_eq!(rig.marked(SECOND_NATIVE), [(4, 2)]);
    rig.cursor_to((3, 2));
    assert_eq!(rig.marked(SECOND_NATIVE), []);
}

#[test]
fn a_completed_frame_clips_the_peer_cursor_in_a_native_grid() {
    let mut rig = Rig::compact();
    rig.attach_window(SECOND_NATIVE, LARGER);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.output("\x1b[1;26H界Z\x1b[H");
    rig.pan(SECOND_NATIVE, Direction::Right);
    rig.focus(SECOND_NATIVE, NEIGHBOUR);
    rig.output("\x1b[?2026h");
    rig.output("\x1b[1;27H\x1b[?2026l\x1b[?2026h\x1b[H");
    assert!(rig.own(SECOND_NATIVE).unwrap()[0].starts_with(" Z"));
    assert_eq!(rig.marked(SECOND_NATIVE), [(0, 0)]);
    assert!(rig.frame(SECOND_NATIVE)[0].starts_with(" Z"));
}

/// A click into the shell ends the other client's cursor there without rendering the shell. The
/// cell is cleared by the next output, also when that client pans in between.
#[test]
fn a_pan_after_a_click_into_the_shell_leaves_no_cursor_behind() {
    for pans in [false, true] {
        let mut rig = Rig::compact();
        rig.attach(ANSI);
        rig.focus(NATIVE, NEIGHBOUR);
        rig.cursor_to((3, 2));
        assert_eq!(rig.marked(NATIVE), [(3, 2)]);
        rig.mouse(NATIVE, (30, 25), MouseEvent::new_left_press_event);
        rig.mouse(NATIVE, (30, 25), MouseEvent::new_left_release_event);
        assert_eq!(rig.screen.get_active_pane_id(&NATIVE), Some(SHELL));
        if pans {
            rig.pan(ANSI, Direction::Right);
            assert_eq!(rig.sent, [ANSI]);
        }
        rig.output("\x1b[11;1HX");
        assert_eq!(rig.marked(NATIVE), [], "pans: {pans}");
    }
}

#[test]
fn a_press_reports_the_cell_the_panned_client_sees() {
    let mut rig = Rig::compact();
    rig.attach(ANSI);
    rig.attach_window(SECOND_NATIVE, LARGER);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.output("\x1b[?1000h\x1b[?1006h");
    rig.pan(ANSI, Direction::Down);
    rig.pan(SECOND_NATIVE, Direction::Right);
    for (client, cell, reported) in [
        (NATIVE, (77, 39), (78, 40)),
        (ANSI, (4, 3), (5, 14)),
        (SECOND_NATIVE, (51, 25), (78, 26)),
    ] {
        rig.input.clear();
        rig.mouse(client, cell, MouseEvent::new_left_press_event);
        rig.mouse(client, cell, MouseEvent::new_left_release_event);
        let (x, y) = reported;
        let expected = format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m");
        assert_eq!(rig.input, expected, "{client:?}");
    }
}

/// A program can turn mouse reporting on or off without drawing. The window needs a frame that
/// says so, or its next press is refused as one on panes it no longer has.
#[test]
fn a_press_right_after_mouse_reporting_changes_is_accepted() {
    for (rig, last) in [
        (Rig::new as fn() -> Rig, (FRAME.0 - 1, FRAME.1 - 1)),
        (Rig::compact, (GRID.0 - 1, GRID.1 - 1)),
    ] {
        for (on, off) in [
            ("\x1b[?1000h", "\x1b[?1000l"),
            ("\x1b[?1002h", "\x1b[?1002l"),
            ("\x1b[?1003h", "\x1b[?1003l"),
            ("\x1b[?1000h", "\x1bc"),
        ] {
            let mut rig = rig();
            rig.fill();
            rig.output("\x1b[?1006h");
            assert!(!rig.entry(NATIVE).0.wants_mouse());

            rig.output(on);
            // An own grid is sent whole with any change to the panes. The shell drew nothing.
            if rig.own(NATIVE).is_none() {
                assert_eq!(rig.sent, [], "{on:?}");
            }
            assert!(rig.entry(NATIVE).0.wants_mouse(), "{on:?}");
            rig.input.clear();
            rig.mouse(NATIVE, last, MouseEvent::new_left_press_event);
            rig.mouse(NATIVE, last, MouseEvent::new_left_release_event);
            let (x, y) = (last.0 + 1, last.1 + 1);
            let expected = format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m");
            assert_eq!(rig.input, expected, "{on:?}");

            // Asking for what is already on changes nothing, so no frame says it again.
            let seq = rig.windows[0].viewer.seq;
            rig.output(on);
            assert_eq!(rig.windows[0].viewer.seq, seq, "{on:?} again");

            rig.output(off);
            assert!(!rig.entry(NATIVE).0.wants_mouse(), "{off:?}");
            rig.input.clear();
            // The drag now belongs to Yinz, which selects with it.
            rig.mouse(NATIVE, (0, 0), MouseEvent::new_left_press_event);
            rig.mouse(NATIVE, (3, 0), MouseEvent::new_left_motion_event);
            assert_eq!(rig.input, "", "{off:?}");
            assert!(
                rig.pane(SHELL).get_selected_text(NATIVE).is_some(),
                "{off:?}"
            );
        }
    }
}

/// The same for a window that shows only the last rows of the shell, while the one that shows
/// them all is behind and takes no frames.
#[test]
fn a_press_right_after_mouse_reporting_changes_is_accepted_in_a_panned_view() {
    let mut rig = Rig::new();
    rig.attach_window(SECOND_NATIVE, HALF);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.fill();
    for _ in 0..8 {
        rig.pan(NATIVE, Direction::Down);
    }
    let bottom = GRID.1 - FRAME.1;
    rig.assert_sees(NATIVE, (0, bottom), FRAME);
    rig.silent = vec![SECOND_NATIVE];
    for n in 0..5 {
        rig.cursor_to((30, 32 + n));
    }
    assert!(rig.screen.native_window_is_full(SECOND_NATIVE));
    rig.output("\x1b[?1000h\x1b[?1006h");
    rig.input.clear();
    rig.mouse(NATIVE, (4, 3), MouseEvent::new_left_press_event);
    assert_eq!(rig.input, format!("\x1b[<0;5;{}M", bottom + 4));
}

/// A viewer that is the size's owner, holds a panned view of a smaller own grid, and shares the
/// shell with an ordinary client.
fn guest_rig() -> Rig {
    let mut rig = Rig::new();
    rig.attach_window(SECOND_NATIVE, HALF);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.fill();
    // Smaller compact cells than the owner's would show the whole grid, so use larger ones.
    rig.attach_window(KITTY, LARGER);
    rig.text_size(KITTY, PaneTextSize::Compact);
    rig.pan(KITTY, Direction::Right);
    rig.assert_sees(KITTY, (26, 0), LARGER_GRID);
    rig.attach(ANSI);
    rig.screen.set_followed_client(KITTY).unwrap();
    rig.terminals.push(AnsiView::new(WATCHER, SIZE));
    rig.run(ScreenInstruction::AddWatcherClient(WATCHER, SIZE));
    rig.resized.clear();
    rig
}

/// The modal is on `client`'s screen and nothing hides it.
fn assert_modal(rig: &mut Rig, client: ClientId) -> usize {
    let frame = rig.frame(client);
    let text = frame.join("\n");
    assert!(
        text.contains("Nested Yinz session detected"),
        "{client:?}: {text}"
    );
    frame
        .iter()
        .rposition(|row| row.contains("2. Control this session"))
        .unwrap_or_else(|| panic!("no option to descend: {text}"))
}

#[test]
fn the_guest_modal_replaces_an_own_grid_until_it_is_answered() {
    for click in [false, true] {
        let mut rig = guest_rig();
        rig.announce();
        let row = assert_modal(&mut rig, KITTY);
        assert_eq!(rig.own(KITTY), None);
        assert_eq!(rig.own(SECOND_NATIVE), None);
        assert_eq!(assert_modal(&mut rig, WATCHER), row);
        assert_eq!(rig.frame(WATCHER), rig.frame(KITTY));

        let before = rig.pane(SHELL).client_view(KITTY);
        let frame = rig.frame(KITTY);
        rig.pan(KITTY, Direction::Right);
        rig.follow(KITTY);
        assert_eq!(rig.pane(SHELL).client_view(KITTY), before);
        assert_eq!(rig.frame(KITTY), frame);

        // A client that has answered gets the shell and what it prints.
        rig.key(ANSI, BareKey::Down, b"\x1b[B");
        rig.key(ANSI, BareKey::Enter, b"\r");
        rig.assert_sees(ANSI, (0, 0), FRAME);
        rig.output("\x1b[1;30Hnews\x1b[H");
        assert!(rig.frame(ANSI)[0].contains("news"));
        assert_modal(&mut rig, KITTY);
        // Every pass draws the modal again, but only where it shows.
        rig.pan(KITTY, Direction::Right);
        assert!(!rig.sent.contains(&ANSI), "{:?}", rig.sent);
        assert_eq!(rig.pane(SHELL).client_view(KITTY), before);

        if click {
            for event in [
                MouseEvent::new_left_press_event as fn(Position) -> _,
                MouseEvent::new_left_release_event,
            ] {
                rig.mouse(KITTY, (FRAME.0 / 2, row), event);
            }
        } else {
            rig.key(KITTY, BareKey::Down, b"\x1b[B");
            assert_modal(&mut rig, KITTY);
            rig.key(KITTY, BareKey::Enter, b"\r");
        }
        assert!(!rig.pane(SHELL).client_sees_frame_only(KITTY));
        let mut expected = pattern((26, 0), LARGER_GRID);
        expected[0].replace_range(3..7, "news");
        assert_eq!(rig.own(KITTY), Some(expected), "click: {click}");
        assert_eq!(rig.frame(WATCHER), rig.frame(KITTY));
        // The size's owner has not answered yet.
        assert_modal(&mut rig, SECOND_NATIVE);
        assert_eq!(rig.pane(SHELL).logical_size(), GRID);
        assert_eq!(rig.resized, []);
    }
}

#[test]
fn a_guest_that_ends_gives_every_grid_back() {
    let mut rig = guest_rig();
    rig.announce();
    assert_modal(&mut rig, KITTY);
    rig.output("\x1b[1;30Hnews\x1b[H");
    rig.run(ScreenInstruction::NestedSessionMessageFromPane {
        pane_id: SHELL,
        message: yinz_ipc::nested_session::NestedSessionMessage::Bye,
    });
    let mut expected = pattern((26, 0), LARGER_GRID);
    expected[0].replace_range(3..7, "news");
    assert_eq!(rig.own(KITTY), Some(expected));
    let mut expected = pattern((0, 0), GRID);
    expected[0].replace_range(29..33, "news");
    assert_eq!(rig.own(SECOND_NATIVE), Some(expected));
    assert_eq!(rig.frame(WATCHER), rig.frame(KITTY));
    assert_eq!(rig.resized, []);
}

#[test]
fn an_image_in_the_scrollback_leaves_the_compact_grid_alone() {
    let mut rig = Rig::new();
    let image = "\x1b_Ga=T,f=24,s=1,v=1,i=5,q=2,c=4,r=1;AAAA\x1b\\";
    rig.output(image);
    // The size is chosen while the image is only in the scrollback.
    rig.output(&"\r\n".repeat(60));
    rig.text_size(NATIVE, PaneTextSize::Compact);
    rig.fill();
    assert_eq!(rig.pane(SHELL).logical_size(), GRID);
    rig.assert_sees(NATIVE, (0, 0), GRID);
    rig.resized.clear();
    // In view it needs the frame, and the grid returns once it has scrolled out.
    rig.output(image);
    assert_eq!(rig.own(NATIVE), None);
    rig.output(&format!("\x1b[40;1H{}", "\r\n".repeat(60)));
    rig.fill();
    rig.assert_sees(NATIVE, (0, 0), GRID);
    assert_eq!(rig.resized, []);
}

#[test]
fn searches_and_prompt_jumps_show_their_target_to_every_following_client() {
    let mut rig = Rig::compact();
    rig.attach(KITTY);
    let history = "\r\n".repeat(80);
    rig.output(&format!("\x1b[2J\x1b[H\x1b]133;A\x07$ needle{history}"));
    let first = |rows: Vec<String>| rows[0].trim_end().to_owned();
    assert_eq!(rig.frame_cursor(KITTY), Some((0, FRAME.1 - 1)));
    rig.resized.clear();

    rig.run(ScreenInstruction::ScrollToPreviousPrompt(KITTY, None));
    assert_eq!(first(rig.frame(KITTY)), "$ needle");
    // Also in the frame under the own grid, which is what watchers see.
    assert_eq!(first(rig.frame(NATIVE)), "$ needle");
    assert_eq!(first(rig.own(NATIVE).unwrap()), "$ needle");
    rig.run(ScreenInstruction::ClearScroll(None, KITTY));
    assert_eq!(rig.frame_cursor(KITTY), Some((0, FRAME.1 - 1)));

    rig.run(ScreenInstruction::UpdateSearch(
        b"needle".to_vec(),
        KITTY,
        None,
    ));
    rig.run(ScreenInstruction::SearchUp(KITTY, None));
    assert_eq!(first(rig.frame(KITTY)), "$ needle");
    rig.follow(KITTY);
    assert_eq!(rig.frame_cursor(KITTY), Some((0, FRAME.1 - 1)));
    assert_eq!(first(rig.frame(NATIVE)), "$ needle");
    assert_eq!(rig.resized, []);
}

#[test]
fn a_command_is_selected_from_the_view_of_the_client_that_asks() {
    let mut rig = Rig::compact();
    rig.attach(KITTY);
    let commands: String = (10..60)
        .map(|n| {
            format!("\x1b]133;A\x07$ \x1b]133;B\x07c{n}\x1b]133;C\x07\r\no{n}\x1b]133;D;0\x07\r\n")
        })
        .collect();
    rig.output(&format!("\x1b[2J\x1b[H{commands}\x1b]133;A\x07$ "));
    rig.run(ScreenInstruction::Scroll {
        target: PaneTarget::Focused(KITTY),
        motion: ScrollMotion::Up,
        completion: None,
    });
    let first = |rows: Vec<String>| rows[0].trim_end().to_owned();
    for client in [KITTY, NATIVE] {
        let shown = match client {
            NATIVE => rig.own(NATIVE).unwrap(),
            _ => rig.frame(client),
        };
        let top = first(shown);
        let number = &top[top.len() - 2..];
        rig.run(ScreenInstruction::SelectCommandAtScrollPosition(
            client, None,
        ));
        let selected = rig.pane(SHELL).get_selected_text(client);
        assert_eq!(selected, Some(format!("c{number}\no{number}")), "{top:?}");
    }
    assert_ne!(first(rig.frame(KITTY)), first(rig.own(NATIVE).unwrap()));
    assert_eq!(rig.resized, []);
}

/// A window that missed frames is repainted alone, from the grid that everyone shares. The others
/// keep their own grids and parts of the shell, and the cursors they were drawn.
#[test]
fn a_slow_window_recovers_without_changing_what_the_others_see() {
    for slow in [NATIVE, SECOND_NATIVE] {
        let mut rig = Rig::compact();
        rig.attach(ANSI);
        rig.attach_window(SECOND_NATIVE, LARGER);
        rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
        rig.pan(SECOND_NATIVE, Direction::Right);
        rig.pan(ANSI, Direction::Right);
        rig.watch();
        // Only the terminal is in the shell, so both windows are drawn its cursor.
        rig.focus(NATIVE, NEIGHBOUR);
        rig.focus(SECOND_NATIVE, NEIGHBOUR);
        rig.resized.clear();

        rig.silent = vec![slow];
        for n in 0..5 {
            rig.cursor_to((30, 2 + n));
        }
        assert!(rig.screen.native_window_is_full(slow));
        let shown = rig.marked(slow);
        rig.output("\x1b[11;41HX\x1b[8;34H");
        let mut second = (26, 0);
        if slow == SECOND_NATIVE {
            // Its view moves in a pass whose frame it does not get.
            rig.focus(slow, SHELL);
            rig.pan(slow, Direction::Down);
            rig.focus(slow, NEIGHBOUR);
            second = (26, 13);
        }
        assert_eq!(rig.marked(slow), shown, "the window got a frame");
        let state = &rig.screen.core.native_render_clients[&slow];
        assert!(state.skipped_frames().is_some());

        rig.silent.clear();
        rig.sent.clear();
        let window = rig.windows.iter().find(|w| w.viewer.client == slow);
        let seq = window.unwrap().viewer.seq.unwrap();
        rig.screen.acknowledge_native_frame(slow, seq).unwrap();
        rig.settle();
        assert_eq!(rig.sent, [slow], "one repaint, for that window alone");
        assert_eq!(rig.resized, []);

        let views = [
            (NATIVE, (0, 0), GRID),
            (SECOND_NATIVE, second, LARGER_GRID),
            (ANSI, (19, 0), FRAME),
        ];
        let assert_current = |rig: &mut Rig, cursor: (usize, usize)| {
            for (client, offset, size) in views {
                let shown = match client {
                    ANSI => rig.frame(client),
                    _ => rig.own(client).unwrap(),
                };
                let mut expected = pattern(offset, size);
                if let Some(y) = 10_usize.checked_sub(offset.1) {
                    let x = 40 - offset.0;
                    expected[y].replace_range(x..=x, "X");
                }
                assert_eq!(shown, expected, "{client:?} beside {slow:?}");
                if client != ANSI {
                    assert_eq!(rig.pane(SHELL).client_grid_size(client), Some(size));
                    let (x, y) = (cursor.0 - offset.0, cursor.1.checked_sub(offset.1));
                    let marked: Vec<_> = y.map(|y| (x, y)).into_iter().collect();
                    assert_eq!(rig.marked(client), marked, "{client:?} beside {slow:?}");
                }
            }
            assert_eq!(rig.frame(WATCHER), rig.frame(NATIVE));
        };
        assert_current(&mut rig, (33, 7));
        // Every window still has its old cursor cell cleared.
        rig.cursor_to((35, 15));
        assert_current(&mut rig, (35, 15));

        let picture = |rig: &mut Rig| {
            let grid = rig.entry(slow).1;
            let window = rig.windows.iter().find(|w| w.viewer.client == slow);
            let viewer = &window.unwrap().viewer;
            (viewer.cells.clone(), viewer.cursor, grid.cells)
        };
        let recovered = picture(&mut rig);
        rig.screen.force_client_repaint(slow);
        rig.settle();
        assert!(recovered == picture(&mut rig), "a fresh repaint differs");
    }
}

/// The part of a frame a smaller grid does not reach is blank.
fn padded(size: (usize, usize)) -> Vec<String> {
    let mut rows = pattern((0, 0), size);
    rows.resize(FRAME.1, String::new());
    rows.iter()
        .map(|row| format!("{row:width$}", width = FRAME.0))
        .collect()
}

#[test]
fn an_enlarged_shell_is_smaller_for_everybody_and_blank_around() {
    let mut rig = Rig::new();
    rig.attach(ANSI);
    rig.attach_window(SECOND_NATIVE, LARGER);
    rig.fill();
    rig.assert_sees(ANSI, (0, 0), FRAME);
    rig.resized.clear();

    rig.text_size(NATIVE, PaneTextSize::Larger);
    let small = (FRAME.0 / 2, FRAME.1 / 2);
    assert_eq!(rig.pane(SHELL).logical_size(), small);
    assert_eq!(rig.resized, [SHELL]);
    // Nothing of the larger screen is left before the program draws again.
    for client in [ANSI, NATIVE, SECOND_NATIVE] {
        for (y, row) in rig.frame(client).iter().enumerate() {
            let past: String = row
                .chars()
                .skip(if y < small.1 { small.0 } else { 0 })
                .collect();
            assert_eq!(past.trim(), "", "{client:?} row {y}");
        }
    }
    rig.fill();
    rig.assert_sees(NATIVE, (0, 0), small);
    for client in [ANSI, NATIVE, SECOND_NATIVE] {
        assert_eq!(rig.frame(client), padded(small), "{client:?}");
    }
    // One changed row leaves the blanks alone.
    rig.output("\x1b[2;1H\x1b[2Kchanged\x1b[H");
    let changed = format!("{:width$}", "changed", width = FRAME.0);
    assert_eq!(rig.frame(ANSI)[1], changed);
    assert_eq!(rig.frame(ANSI)[2..], padded(small)[2..]);
    assert_eq!(rig.frame_cursor(ANSI), Some((0, 0)));

    // A press beside the shell is not its program's, and one on its last cell is.
    rig.output("\x1b[?1000h\x1b[?1006h");
    rig.input.clear();
    rig.mouse(ANSI, (small.0, 0), MouseEvent::new_left_press_event);
    rig.mouse(ANSI, (small.0, 0), MouseEvent::new_left_release_event);
    rig.mouse(ANSI, (0, small.1), MouseEvent::new_left_press_event);
    rig.mouse(ANSI, (0, small.1), MouseEvent::new_left_release_event);
    assert_eq!(rig.input, "");
    for client in [ANSI, NATIVE] {
        rig.input.clear();
        let last = (small.0 - 1, small.1 - 1);
        rig.mouse(client, last, MouseEvent::new_left_press_event);
        let press = format!("\x1b[<0;{};{}M", small.0, small.1);
        assert_eq!(rig.input, press, "{client:?}");
        rig.mouse(client, last, MouseEvent::new_left_release_event);
    }

    // A viewer with smaller text sees all of it, with blanks in its own grid as well.
    rig.text_size(SECOND_NATIVE, PaneTextSize::Smaller);
    rig.fill();
    let own = rig.own(SECOND_NATIVE).unwrap();
    assert_eq!((own[0].len(), own.len()), LARGER_GRID);
    assert_eq!(own[0].trim_end(), pattern((0, 0), small)[0]);
    assert_eq!(own[small.1].trim(), "");

    // It takes the size over once the first viewer gives it up.
    rig.text_size(NATIVE, PaneTextSize::Reset);
    assert_eq!(rig.pane(SHELL).logical_size(), LARGER_GRID);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Reset);
    assert_eq!(rig.pane(SHELL).logical_size(), FRAME);
    rig.fill();
    for client in [ANSI, NATIVE, SECOND_NATIVE] {
        rig.assert_sees(client, (0, 0), FRAME);
    }
}

/// The viewer's own grid shows less than its frame can, of a shell larger than both.
#[test]
fn a_watcher_keeps_all_of_an_enlarged_view_in_sight() {
    let mut rig = Rig::new();
    rig.attach_window(SECOND_NATIVE, HALF);
    rig.text_size(SECOND_NATIVE, PaneTextSize::Compact);
    rig.text_size(NATIVE, PaneTextSize::Larger);
    rig.fill();
    rig.watch();
    assert_eq!(rig.pane(SHELL).logical_size(), GRID);
    let own = (FRAME.0 / 2, FRAME.1 / 2);
    rig.assert_sees(NATIVE, (0, 0), own);
    // The frame holds still until the view would leave it.
    for (direction, offset, frame) in [
        (Direction::Right, (9, 0), (0, 0)),
        (Direction::Right, (18, 0), (0, 0)),
        (Direction::Right, (27, 0), (7, 0)),
        (Direction::Down, (27, 5), (7, 0)),
        (Direction::Down, (27, 10), (7, 0)),
        (Direction::Down, (27, 15), (7, 5)),
        (Direction::Left, (18, 15), (7, 5)),
        (Direction::Left, (9, 15), (7, 5)),
        (Direction::Left, (0, 15), (0, 5)),
    ] {
        rig.pan(NATIVE, direction);
        rig.assert_sees(NATIVE, offset, own);
        rig.assert_sees(WATCHER, frame, FRAME);
    }
}

#[test]
fn an_image_in_an_enlarged_shell_covers_its_own_cells_alone() {
    let sixel = format!("\x1bPq#0;2;0;0;0#0!64~{}\x1b\\", "-#0!64~".repeat(5));
    for (image, cols, rows) in [
        ("\x1b_Ga=T,f=24,s=1,v=1,i=5,q=2,c=4,r=2;AAAA\x1b\\", 4, 2),
        // 64 by 36 pixels, in cells of 16 by 32.
        (&*sixel, 4, 2),
    ] {
        let mut rig = Rig::new();
        rig.text_size(NATIVE, PaneTextSize::Larger);
        rig.fill();
        assert_eq!(rig.pane(SHELL).logical_size(), (FRAME.0 / 2, FRAME.1 / 2));
        assert!(rig.own(NATIVE).is_some());
        rig.output(&format!("\x1b[2;3H{image}"));
        assert_eq!(rig.own(NATIVE), None, "{image:.20?}");
        let (x, y) = rig.origin();
        let cover = CellCover {
            x: x as u32 + 2,
            y: y as u32 + 1,
            cols,
            rows,
        };
        let viewer = &rig.windows[0].viewer;
        let covers: Vec<_> = viewer
            .covers()
            .into_iter()
            .chain(viewer.sixels.clone())
            .collect();
        assert_eq!(covers, [cover], "{image:.20?}");
        // More output leaves the image and its placement as they are.
        let placements = viewer.placements.clone();
        rig.output("\x1b[9;1Hmore");
        assert_eq!(rig.windows[0].viewer.placements, placements);
        rig.output("\x1b[2J\x1b_Ga=d,d=A,q=2\x1b\\");
        rig.fill();
        assert!(rig.own(NATIVE).is_some(), "{image:.20?}");
        assert!(rig.windows[0].viewer.covers().is_empty());
    }
}
