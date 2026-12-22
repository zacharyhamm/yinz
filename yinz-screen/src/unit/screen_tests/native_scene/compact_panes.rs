//! A plugin pane shown with compact text: its own grid beside the frame that every other client
//! and watcher sees, and every way back to the normal grid.
use super::*;
use yinz_types::internal_ids::{PluginId, TabNumber};
use yinz_types::structured_render::{PaneGrid, PaneGrids, PaneMetrics, PaneMouse, PaneTextSize};

const PLUGIN: PluginId = PluginId::new(7);
const PANE: PaneId = PaneId::Plugin(PLUGIN);
const TAB: TabId = TabId::new(0);
const CELL: (u16, u16) = (8, 16);
const COMPACT: (u16, u16) = (4, 8);

/// What a window keeps: the frame, and each pane's grid under it.
struct Window {
    viewer: Viewer,
    grids: PaneGrids,
}

impl Window {
    fn new(client: ClientId) -> Self {
        Window {
            viewer: Viewer::new(client),
            grids: PaneGrids {
                metrics: PaneMetrics::default(),
                panes: vec![],
            },
        }
    }

    fn apply(&mut self, bytes: &[u8]) {
        self.viewer.apply(bytes);
        let Some(mut next) = decode(bytes).unwrap().pane_grids else {
            return;
        };
        for pane in &mut next.panes {
            if pane.has_grid() && pane.cells.is_empty() {
                let kept = self.grids.panes.iter().find(|old| old.same_binding(pane));
                let kept = kept.expect("an unchanged grid was sent before").clone();
                pane.cells = kept.cells;
                pane.clusters = kept.clusters;
            }
        }
        self.grids = next;
    }
}

struct Scene {
    screen: Screen,
    receiver: channels::Receiver<(ServerInstruction, ErrorContext)>,
    windows: Vec<Window>,
    ansi: Option<AnsiView>,
}

impl Scene {
    /// A terminal beside a focused plugin pane, which `NATIVE` can show with compact text.
    fn new() -> Self {
        let mut screen = create_non_mirrored_screen(SIZE);
        let receiver = screen_wired_to_server(&mut screen);
        new_tab(&mut screen, 1, TAB);
        add_pane_to_tab(&mut screen, TAB, PANE, false);
        screen.core.compact_plugin_panes = true;
        tab(&mut screen)
            .focus_pane_with_id(PANE, false, false, NATIVE)
            .unwrap();
        enable_grid(&mut screen, NATIVE);
        let mut scene = Scene {
            screen,
            receiver,
            windows: vec![Window::new(NATIVE)],
            ansi: None,
        };
        scene.screen.force_client_repaint(NATIVE);
        scene.settle();
        scene.accept_metrics(0, COMPACT);
        scene
    }

    /// The same with compact text on and the grid full of `a`.
    fn compact() -> Self {
        let mut scene = Scene::new();
        scene.choose(PaneTextSize::Compact);
        scene.settle();
        scene.fill(NATIVE, 'a');
        scene.settle();
        scene.assert_compact('a');
        scene
    }

    fn accept_metrics(&mut self, window: usize, compact: (u16, u16)) {
        let client = self.windows[window].viewer.client;
        self.screen
            .update_pixel_dimensions(client, grid_dimensions(CELL.0.into()));
        self.settle();
        let state = self.screen.core.native_render_clients.get_mut(&client);
        let state = state.unwrap();
        let last = state.pane_metrics();
        assert!(state.accept_metrics(
            PaneMetrics {
                epoch: last.epoch,
                revision: last.revision + 1,
                normal: CELL,
                compact,
            },
            grid_dimensions(CELL.0.into()).character_cell_size,
        ));
        self.settle();
    }

    fn choose(&mut self, choice: PaneTextSize) {
        self.screen.choose_pane_text_size(NATIVE, choice).unwrap();
    }

    /// Deliver what the server sent. Returns the frames the first window received.
    fn deliver(&mut self) -> usize {
        let mut frames = 0;
        while let Ok((instruction, _)) = self.receiver.try_recv() {
            match instruction {
                ServerInstruction::RenderFrames(sent) => {
                    for (index, window) in self.windows.iter_mut().enumerate() {
                        let client = window.viewer.client;
                        if let Some(bytes) = sent.get(&client) {
                            window.apply(bytes);
                            frames += usize::from(index == 0);
                            let seq = window.viewer.seq.unwrap();
                            self.screen.acknowledge_native_frame(client, seq).unwrap();
                        }
                    }
                },
                ServerInstruction::Render(Some(mut sent)) => {
                    if let Some(ansi) = &mut self.ansi
                        && let Some(output) = sent.remove(&ansi.client)
                    {
                        take_snapshot_and_cursor_coordinates(&output, &mut ansi.grid);
                        ansi.raw.push_str(&output);
                    }
                },
                _ => {},
            }
        }
        frames
    }

    /// One render pass.
    fn step(&mut self) -> usize {
        self.screen.render_to_clients().unwrap();
        self.deliver()
    }

    /// Render until nothing changes. An animated toast never stops, so this gives up.
    fn settle(&mut self) {
        self.deliver();
        for _ in 0..8 {
            if self.step() == 0 {
                return;
            }
        }
    }

    fn tab(&mut self) -> &mut Tab {
        self.screen.core.tabs.get_mut(&TAB).unwrap()
    }

    fn content_size(&mut self) -> (usize, usize) {
        let pane = self.screen.core.tabs.values();
        let pane = pane.filter_map(|tab| tab.get_pane_with_id(PANE)).next();
        let pane = pane.unwrap();
        (pane.get_content_columns(), pane.get_content_rows())
    }

    fn grid_size(&self, client: ClientId) -> Option<(usize, usize)> {
        let mut tabs = self.screen.core.tabs.values();
        tabs.find_map(|tab| tab.get_pane_with_id(PANE))
            .unwrap()
            .client_grid_size(client)
    }

    fn plugin(&mut self, client: ClientId, bytes: &str) {
        let mut tabs = self.screen.core.tabs.values_mut();
        tabs.find(|tab| tab.has_pane_with_pid(&PANE))
            .unwrap()
            .handle_plugin_bytes(PLUGIN, client, bytes.as_bytes().to_vec())
            .unwrap();
    }

    /// Draw `letter` in every cell the client has for the pane, with `Z` in the last one.
    fn fill(&mut self, client: ClientId, letter: char) {
        let content = self.content_size();
        let (cols, rows) = self.grid_size(client).unwrap_or(content);
        let line = letter.to_string().repeat(cols);
        let lines: String = (1..=rows)
            .map(|row| format!("\x1b[{row};1H{line}"))
            .collect();
        self.plugin(
            client,
            &format!("\x1b[?7l\x1b[2J{lines}\x1b[{rows};{cols}HZ"),
        );
    }

    fn entry(&mut self, window: usize) -> (PaneRect, PaneGrid) {
        let pane = self.tab().get_pane_with_id(PANE).unwrap();
        let at = (pane.x() as u16, pane.y() as u16);
        let window = &self.windows[window];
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

    fn grid_row(&mut self, row: usize) -> String {
        let (_, grid) = self.entry(0);
        let cols = usize::from(grid.size.0);
        let cells = &grid.cells[row * cols..(row + 1) * cols];
        cells.iter().map(|cell| cell.text(&grid.clusters)).collect()
    }

    /// The pane's content as the frame shows it, below `header` rows.
    fn base(&mut self, window: usize) -> String {
        let (rect, grid) = self.entry(window);
        let rect = rect.below_header(grid.header).unwrap();
        let viewer = &self.windows[window].viewer;
        let left = usize::from(rect.content_x());
        (rect.content_y()..rect.content_y() + rect.content_rows())
            .flat_map(|y| {
                let start = usize::from(y) * viewer.cols + left;
                &viewer.cells[start..start + usize::from(rect.content_cols())]
            })
            .map(|cell| cell.character())
            .collect()
    }

    #[track_caller]
    fn assert_compact(&mut self, letter: char) {
        let (cols, rows) = self.content_size();
        assert_eq!(self.grid_size(NATIVE), Some((cols * 2, rows * 2)));
        let (_, grid) = self.entry(0);
        assert!(grid.compact && grid.changeable);
        assert_eq!(grid.size, (cols as u16 * 2, rows as u16 * 2));
        let text: String = (0..rows * 2).map(|row| self.grid_row(row)).collect();
        assert_eq!(text.matches(letter).count(), cols * rows * 4 - 1, "{text}");
        assert!(text.ends_with('Z'));
        // The frame shows the part of the same content that fits.
        assert_eq!(self.base(0), letter.to_string().repeat(cols * rows));
    }

    /// The window shows the frame's cells, and a repaint by the plugin is whole there.
    #[track_caller]
    fn assert_normal(&mut self) {
        assert_eq!(self.grid_size(NATIVE), None);
        let (cols, rows) = self.content_size();
        self.fill(NATIVE, 'n');
        self.settle();
        let (_, grid) = self.entry(0);
        assert!(!grid.has_grid() && grid.cells.is_empty());
        assert_ne!(grid.token, 0);
        let expected = "n".repeat(cols * rows - 1) + "Z";
        assert_eq!(self.base(0), expected);
    }

    /// A pointer over a cell of the pane's compact grid.
    fn at(&mut self, (x, y): (usize, usize), event: fn(Position) -> MouseEvent) -> PaneMouse {
        let (rect, grid) = self.entry(0);
        let rect = rect.below_header(grid.header).unwrap();
        let (px, py) = (x as u16 * COMPACT.0, y as u16 * COMPACT.1);
        let (col, line) = (
            rect.content_x() + px / CELL.0,
            rect.content_y() + py / CELL.1,
        );
        let geometry = self.windows[0].viewer.geometry.clone().unwrap();
        PaneMouse {
            epoch: self.windows[0].grids.metrics.epoch,
            revision: self.windows[0].grids.metrics.revision,
            token: self.windows[0].grids.target(&geometry, col, line),
            dx: px % CELL.0,
            dy: py % CELL.1,
            event: event(Position::new(line.into(), col)),
        }
    }

    fn selected(&mut self) -> Option<String> {
        self.tab()
            .get_pane_with_id(PANE)
            .unwrap()
            .get_selected_text(NATIVE)
    }

    fn selectable(&mut self) {
        self.tab()
            .get_pane_with_id_mut(PANE)
            .unwrap()
            .plugin_control_mut()
            .unwrap()
            .set_mouse_selection_support(true);
    }
}

/// A shell's compact size is shared by every viewer, so its grid never travels as one viewer's
/// own, and sizing it leaves a plugin pane's grid beside it alone.
#[test]
fn compact_pane_and_a_shell_sized_by_the_same_viewer_stay_independent() {
    let mut scene = Scene::compact();
    let shell = PaneId::Terminal(TerminalId::new(1));
    for compact in [true, false] {
        scene.screen.set_pane_compact(NATIVE, shell, compact);
        scene.screen.reconcile_shell_density().unwrap();
        scene.settle();
        let pane = scene.tab().get_pane_with_id(shell).unwrap();
        let (cols, rows) = (pane.get_content_columns(), pane.get_content_rows());
        let scale = if compact { 2 } else { 1 };
        assert_eq!(pane.logical_size(), (cols * scale, rows * scale));
        assert_eq!(pane.client_grid_size(NATIVE), None);
        let grids = &scene.windows[0].grids.panes;
        assert_eq!(grids.iter().filter(|grid| grid.has_grid()).count(), 1);
        scene.assert_compact('a');
    }
    scene.screen.set_pane_compact(NATIVE, shell, true);
    scene.screen.reconcile_shell_density().unwrap();
    scene.choose(PaneTextSize::Reset);
    scene.settle();
    scene.assert_normal();
    let pane = scene.tab().get_pane_with_id(shell).unwrap();
    assert_eq!(pane.logical_size().0, pane.get_content_columns() * 2);
}

#[test]
fn compact_pane_leaves_a_second_attachment_alone() {
    let mut scene = Scene::new();
    scene.screen.add_client(SECOND_NATIVE).unwrap();
    enable_grid(&mut scene.screen, SECOND_NATIVE);
    scene.windows.push(Window::new(SECOND_NATIVE));
    scene.screen.force_client_repaint(SECOND_NATIVE);
    scene.settle();
    scene.accept_metrics(1, COMPACT);
    let (cols, rows) = scene.content_size();
    let second = |scene: &mut Scene, letter: char| {
        assert_eq!(scene.grid_size(SECOND_NATIVE), None);
        assert!(!scene.entry(1).1.has_grid());
        let whole = letter.to_string().repeat(cols * rows - 1) + "Z";
        assert_eq!(scene.base(1), whole);
    };
    scene.fill(SECOND_NATIVE, 's');
    scene.settle();
    scene.choose(PaneTextSize::Compact);
    scene.settle();
    scene.fill(NATIVE, 'a');
    scene.settle();
    scene.assert_compact('a');
    second(&mut scene, 's');
    scene.fill(SECOND_NATIVE, 't');
    scene.settle();
    second(&mut scene, 't');
    scene.choose(PaneTextSize::Reset);
    scene.settle();
    scene.assert_normal();
    second(&mut scene, 't');
    scene.screen.remove_client(NATIVE).unwrap();
    scene.windows.remove(0);
    scene.settle();
    assert_eq!(scene.grid_size(SECOND_NATIVE), None);
}

#[test]
fn compact_pane_reset_and_normal_return_to_the_frame() {
    for choice in [PaneTextSize::Reset, PaneTextSize::Normal] {
        let mut scene = Scene::compact();
        scene.choose(choice);
        scene.settle();
        scene.assert_normal();
        let state = &scene.screen.core.native_render_clients[&NATIVE];
        assert_eq!(
            state.text_size(PANE).is_some(),
            choice == PaneTextSize::Normal
        );
        scene.choose(PaneTextSize::Compact);
        scene.settle();
        scene.fill(NATIVE, 'b');
        scene.settle();
        scene.assert_compact('b');
    }
}

#[test]
fn compact_pane_followed_client_leaves_a_whole_pane_to_its_watchers() {
    let watcher = ClientId::new(9);
    for successor in [false, true] {
        let mut scene = Scene::compact();
        if successor {
            scene.screen.add_client(SECOND_NATIVE).unwrap();
            scene.screen.set_client_size(SECOND_NATIVE, SIZE).unwrap();
        }
        scene.screen.set_followed_client(NATIVE).unwrap();
        scene.screen.add_watcher_client(watcher).unwrap();
        scene.screen.set_watcher_size(watcher, SIZE);
        scene.ansi = Some(AnsiView::new(watcher, SIZE));
        scene.settle();
        // While the client is there, its watcher sees the crop and changes nothing.
        scene.assert_compact('a');
        assert_eq!(scene.step(), 0);
        let (cols, rows) = scene.content_size();
        let shown = |scene: &Scene, letter: char| {
            let rows = scene.ansi.as_ref().unwrap().rows().join("\n");
            (rows.matches(letter).count(), rows.matches('Z').count())
        };
        assert_eq!(shown(&scene, 'a'), (cols * rows, 0));

        scene.screen.remove_client(NATIVE).unwrap();
        assert_eq!(scene.grid_size(NATIVE), None);
        let drawn_for = if successor { SECOND_NATIVE } else { NATIVE };
        scene.fill(drawn_for, 'w');
        scene.settle();
        assert_eq!(shown(&scene, 'w'), (cols * rows - 1, 1), "{successor}");

        // The layout can change before anyone attaches again.
        let smaller = Size {
            cols: SIZE.cols - 10,
            rows: SIZE.rows - 2,
        };
        scene.tab().resize_whole_tab(smaller).unwrap();
        assert_ne!(scene.content_size(), (cols, rows));
        scene.fill(drawn_for, 'x');
        let pane = scene.tab().get_pane_with_id(PANE).unwrap();
        let dump = pane.dump_screen(false, Some(drawn_for));
        let (cols, rows) = scene.content_size();
        assert_eq!(dump.matches('x').count(), cols * rows - 1);
    }
}

#[test]
fn compact_pane_withdrawal_shows_the_whole_normal_grid() {
    let mut scene = Scene::compact();
    scene.ansi = Some(AnsiView::new(NATIVE, SIZE));
    scene
        .screen
        .negotiate_render(NATIVE, Request::Withdraw)
        .unwrap();
    scene.step();
    assert_eq!(scene.grid_size(NATIVE), None);
    scene.fill(NATIVE, 'w');
    scene.step();
    let (cols, rows) = scene.content_size();
    let shown = scene.ansi.as_ref().unwrap().rows().join("\n");
    assert_eq!(shown.matches('w').count(), cols * rows - 1, "{shown}");
}

#[test]
fn compact_pane_needs_an_agreement_and_distinguishable_metrics() {
    let mut scene = Scene::compact();
    let state = scene.screen.core.native_render_clients.get_mut(&NATIVE);
    state.unwrap().agreement.features &= !caps::PANE_GRIDS;
    scene.settle();
    assert_eq!(scene.grid_size(NATIVE), None);

    let mut scene = Scene::compact();
    scene.accept_metrics(0, CELL);
    scene.assert_normal();
    scene.accept_metrics(0, COMPACT);
    scene.fill(NATIVE, 'b');
    scene.settle();
    scene.assert_compact('b');
}

#[test]
fn compact_pane_follows_its_tab_and_its_moves() {
    let mut scene = Scene::compact();
    let other = TabId::new(1);
    new_tab(&mut scene.screen, 5, other);
    scene.settle();
    assert_eq!(scene.grid_size(NATIVE), None);
    scene.screen.go_to_tab(TabNumber::new(1), NATIVE).unwrap();
    scene.settle();
    scene.fill(NATIVE, 'b');
    scene.settle();
    scene.assert_compact('b');

    // Into a tab that nobody looks at.
    scene
        .screen
        .break_multiple_panes_to_tab_with_id(vec![PANE], other, false, NATIVE)
        .unwrap();
    assert!(scene.screen.core.tabs[&other].has_pane_with_pid(&PANE));
    scene.settle();
    assert_eq!(scene.grid_size(NATIVE), None);
    scene.fill(NATIVE, 'm');
    let pane = scene.screen.core.tabs[&other]
        .get_pane_with_id(PANE)
        .unwrap();
    let whole = pane.get_content_columns() * pane.get_content_rows();
    let dump = pane.dump_screen(false, Some(NATIVE));
    assert_eq!(dump.matches('m').count(), whole - 1);
}

#[test]
fn compact_pane_choice_ends_with_the_pane() {
    let mut scene = Scene::compact();
    let token = scene.entry(0).1.token;
    scene.screen.close_pane_explicitly(PANE, None);
    scene.settle();
    assert_eq!(
        scene.screen.core.native_render_clients[&NATIVE].text_size(PANE),
        None
    );
    add_pane_to_tab(&mut scene.screen, TAB, PANE, false);
    scene.settle();
    scene.assert_normal();
    assert_ne!(scene.entry(0).1.token, token);
}

#[test]
fn compact_pane_with_an_image_shows_the_frame_in_the_same_pass() {
    let placed = "a=T,f=24,s=1,v=1,i=5,q=2,c=4,r=1;AAAA";
    let kitty = format!("\x1b_G{placed}\x1b\\");
    let placeholder = format!("\x1b_GU=1,{placed}\x1b\\\x1b[38;5;5m\u{10eeee}\u{305}\u{305}\x1b[m");
    let sixel = format!("\x1bPq#0;2;0;0;0#0{}\x1b\\", "~".repeat(64));
    for (image, delete) in [
        (kitty, "\x1b_Ga=d,d=I,i=5,q=2\x1b\\"),
        (placeholder, "\x1b_Ga=d,d=I,i=5,q=2\x1b\\"),
        (sixel, "\x1b[2J"),
    ] {
        let mut scene = Scene::compact();
        let (cols, rows) = scene.content_size();
        scene.plugin(NATIVE, &format!("\x1b[1;{}H{image}", cols * 2 - 3));
        // The very next frame, not a later one.
        scene.screen.render_to_clients().unwrap();
        let (message, _) = scene
            .receiver
            .try_iter()
            .find(|(message, _)| matches!(message, ServerInstruction::RenderFrames(_)))
            .unwrap();
        let ServerInstruction::RenderFrames(frames) = message else {
            unreachable!()
        };
        scene.windows[0].apply(&frames[&NATIVE]);
        let (rect, grid) = scene.entry(0);
        assert_eq!(grid, grid.token_only(), "{image:?}");
        assert_eq!(scene.base(0).chars().count(), cols * rows);
        let edge = u32::from(rect.content_x() + rect.content_cols());
        let viewer = &scene.windows[0].viewer;
        for cover in viewer.covers().iter().chain(&viewer.sixels) {
            assert!(cover.x + cover.cols <= edge, "{image:?}: {cover:?}");
        }
        let seq = viewer.seq.unwrap();
        scene.screen.acknowledge_native_frame(NATIVE, seq).unwrap();
        for _ in 0..2 {
            scene.plugin(NATIVE, "\x1b[2;1Htext only");
            scene.settle();
            assert_eq!(scene.grid_size(NATIVE), None, "{image:?}");
        }
        scene.plugin(NATIVE, delete);
        scene.settle();
        scene.fill(NATIVE, 'b');
        scene.settle();
        scene.assert_compact('b');
    }
}

#[test]
fn compact_pane_clipped_by_a_refused_reflow_returns_when_it_fits() {
    for hidden in [false, true] {
        let mut screen = create_non_mirrored_screen(SIZE);
        let receiver = screen_wired_to_server(&mut screen);
        screen.core.compact_plugin_panes = true;
        let strip = super::super::pane_tab_layouts::strip(0);
        let run = super::super::pane_tab_layouts::plugin_run(&strip.tabs[0]);
        // The plugin is the first member, or the last one, wholly below two rows.
        let mut layout = three_pane_stack();
        layout.children[if hidden { 2 } else { 0 }].run = Some(Run::Plugin(run.clone()));
        screen
            .new_tab(TAB, (vec![], vec![]), None, Some(NATIVE))
            .unwrap();
        let terminals = [1, 2].map(|id| (crate::TerminalId::new(id), None));
        screen
            .apply_layout(
                layout,
                vec![],
                terminals.to_vec(),
                vec![],
                [(run, vec![PLUGIN])].into(),
                TAB,
                true,
                NATIVE,
                None,
            )
            .unwrap();
        tab(&mut screen)
            .focus_pane_with_id(PANE, false, false, NATIVE)
            .unwrap();
        enable_grid(&mut screen, NATIVE);
        let mut scene = Scene {
            screen,
            receiver,
            windows: vec![Window::new(NATIVE)],
            ansi: None,
        };
        scene.screen.force_client_repaint(NATIVE);
        scene.settle();
        scene.accept_metrics(0, COMPACT);
        scene.choose(PaneTextSize::Compact);
        scene.settle();
        scene.fill(NATIVE, 'a');
        scene.settle();
        scene.assert_compact('a');

        let two_rows = Size {
            cols: SIZE.cols,
            rows: 2,
        };
        scene.screen.set_client_size(NATIVE, two_rows).unwrap();
        scene.settle();
        assert_eq!(scene.grid_size(NATIVE), None);
        let window = &scene.windows[0];
        assert_eq!(window.viewer.rows, 2);
        assert!(window.grids.panes.iter().all(|pane| !pane.has_grid()));
        if !hidden {
            // One content row is left of the expanded member, drawn and hit like any other.
            scene.selectable();
            scene.fill(NATIVE, 'c');
            scene.settle();
            let base = scene.base(0);
            assert!(!base.is_empty() && base.chars().all(|c| c == 'c'), "{base}");
            let press = scene.at((0, 0), MouseEvent::new_left_press_event);
            scene.screen.pane_mouse(NATIVE, press);
            let motion = scene.at((6, 0), MouseEvent::new_left_motion_event);
            scene.screen.pane_mouse(NATIVE, motion);
            assert_eq!(scene.selected().as_deref(), Some("ccc"));
            let release = scene.at((6, 0), MouseEvent::new_left_release_event);
            scene.screen.pane_mouse(NATIVE, release);
        }
        // Choices made meanwhile count once there is room again.
        scene.choose(PaneTextSize::Reset);
        assert_eq!(
            scene.screen.core.native_render_clients[&NATIVE].text_size(PANE),
            None
        );
        scene.choose(PaneTextSize::Compact);
        scene.settle();
        assert_eq!(scene.grid_size(NATIVE), None);
        scene.screen.set_client_size(NATIVE, SIZE).unwrap();
        scene.settle();
        scene.fill(NATIVE, 'b');
        scene.settle();
        scene.assert_compact('b');
    }
}

#[test]
fn compact_pane_changes_outside_the_frame_send_one_frame_each() {
    let mut scene = Scene::compact();
    scene.selectable();
    let (cols, rows) = scene.grid_size(NATIVE).unwrap();
    assert_eq!(scene.step(), 0);

    scene.plugin(NATIVE, &format!("\x1b[{};1Hbelow", rows - 1));
    assert_eq!(scene.step(), 1);
    assert!(scene.grid_row(rows - 2).starts_with("below "));
    assert_eq!(scene.step(), 0);

    for (x, y) in [(cols - 1, rows - 1), (cols - 2, rows - 1)] {
        scene
            .screen
            .show_plugin_cursor(PLUGIN, NATIVE, Some((x, y)));
        assert_eq!(scene.step(), 1);
        let cursor = scene.entry(0).1.cursor.unwrap();
        assert_eq!((cursor.x as usize, cursor.y as usize), (x, y));
        assert_eq!(scene.step(), 0);
    }

    let before = scene.entry(0).1.cells;
    let press = scene.at((0, rows - 2), MouseEvent::new_left_press_event);
    scene.screen.pane_mouse(NATIVE, press);
    scene.settle();
    let motion = scene.at((5, rows - 2), MouseEvent::new_left_motion_event);
    scene.screen.pane_mouse(NATIVE, motion);
    assert_eq!(scene.step() + scene.step(), 1);
    assert_ne!(scene.entry(0).1.cells, before);
    assert_eq!(scene.selected().as_deref(), Some("below"));
}

#[test]
fn compact_pane_cursor_outside_the_frame_is_only_in_the_grid() {
    let watcher = ClientId::new(9);
    let mut scene = Scene::compact();
    scene.screen.set_followed_client(NATIVE).unwrap();
    scene.screen.add_watcher_client(watcher).unwrap();
    scene.screen.set_watcher_size(watcher, SIZE);
    scene.ansi = Some(AnsiView::new(watcher, SIZE));
    let (cols, rows) = scene.content_size();
    for ((x, y), inside) in [
        ((cols - 1, rows - 1), true),
        ((cols, rows - 1), false),
        ((2 * cols - 1, 2 * rows - 1), false),
        ((0, 0), true),
    ] {
        scene
            .screen
            .show_plugin_cursor(PLUGIN, NATIVE, Some((x, y)));
        scene.settle();
        let (rect, grid) = scene.entry(0);
        let cursor = grid.cursor.unwrap();
        assert_eq!((cursor.x as usize, cursor.y as usize), (x, y));
        let outer = (
            usize::from(rect.content_x()) + x,
            usize::from(rect.content_y()) + y,
        );
        let expected = inside.then_some(outer);
        assert_eq!(scene.windows[0].viewer.cursor, expected);
        let grid = &scene.ansi.as_ref().unwrap().grid;
        let watched = grid.cursor_coordinates();
        let watched = watched.and_then(|(x, y, visible)| visible.then_some((x, y)));
        assert_eq!(watched, expected);
    }
}

#[test]
fn compact_pane_choices_apply_in_order() {
    let size = |scene: &Scene| scene.screen.core.native_render_clients[&NATIVE].text_size(PANE);
    // With and without a render, and so a new epoch, between the two.
    for render in [false, true] {
        let mut scene = Scene::new();
        scene.choose(PaneTextSize::Compact);
        if render {
            scene.screen.render_to_clients().unwrap();
        }
        scene.choose(PaneTextSize::Reset);
        assert_eq!(size(&scene), None);
        scene.settle();
        scene.assert_normal();
    }
    // Around a toast.
    let mut scene = Scene::new();
    let now = Instant::now();
    scene.choose(PaneTextSize::Compact);
    open_popup(&mut scene.screen, Popup::Toast, now);
    scene.settle();
    assert!(scene.grid_size(NATIVE).is_some());
    scene.choose(PaneTextSize::Reset);
    close_popup(&mut scene.screen, Popup::Toast, now);
    scene.settle();
    scene.assert_normal();
    // After a focus change it is about the newly focused pane.
    let second = PluginId::new(8);
    add_pane_to_tab(&mut scene.screen, TAB, PaneId::Plugin(second), false);
    scene
        .tab()
        .focus_pane_with_id(PaneId::Plugin(second), false, false, NATIVE)
        .unwrap();
    scene.choose(PaneTextSize::Compact);
    scene.settle();
    let state = &scene.screen.core.native_render_clients[&NATIVE];
    let chosen: Vec<_> = state.compact_panes().collect();
    assert_eq!(chosen, [PaneId::Plugin(second)]);
}

#[test]
fn compact_pane_choice_is_refused_where_it_cannot_apply() {
    let chosen = |scene: &Scene| {
        let state = &scene.screen.core.native_render_clients[&NATIVE];
        state.compact_panes().count()
    };
    let mut scene = Scene::new();
    scene.screen.toggle_command_palette(NATIVE);
    scene.choose(PaneTextSize::Compact);
    assert_eq!(chosen(&scene), 0);
    scene.screen.toggle_command_palette(NATIVE);

    scene
        .tab()
        .focus_pane_with_id(terminal(1), false, false, NATIVE)
        .unwrap();
    scene.choose(PaneTextSize::Compact);
    assert_eq!(chosen(&scene), 0);

    let floating = PaneId::Plugin(PluginId::new(8));
    add_pane_to_tab(&mut scene.screen, TAB, floating, true);
    scene
        .tab()
        .focus_pane_with_id(floating, true, false, NATIVE)
        .unwrap();
    assert_eq!(scene.screen.get_active_pane_id(&NATIVE), Some(floating));
    scene.choose(PaneTextSize::Compact);
    assert_eq!(chosen(&scene), 0);

    // No pane kind supports it outside these tests.
    let mut scene = Scene::new();
    scene.screen.core.compact_plugin_panes = false;
    scene.screen.force_client_repaint(NATIVE);
    scene.settle();
    assert!(!scene.entry(0).1.changeable);
    scene.choose(PaneTextSize::Compact);
    assert_eq!(chosen(&scene), 0);
}

#[test]
fn compact_pane_mouse_reaches_cells_past_the_frame() {
    let mut scene = Scene::compact();
    scene.selectable();
    let (cols, rows) = scene.grid_size(NATIVE).unwrap();
    scene.plugin(NATIVE, &format!("\x1b[3;{}Hab界", cols - 3));
    scene.settle();
    for (to, expected) in [
        ((cols - 1, 2), "ab界"),
        // Past the right edge of the pane, which is the window's too.
        ((cols, 2), "ab界"),
    ] {
        let press = scene.at((cols - 4, 2), MouseEvent::new_left_press_event);
        scene.screen.pane_mouse(NATIVE, press);
        let motion = scene.at(to, MouseEvent::new_left_motion_event);
        scene.screen.pane_mouse(NATIVE, motion);
        assert_eq!(scene.selected().as_deref(), Some(expected), "{to:?}");
        let release = scene.at(to, MouseEvent::new_left_release_event);
        scene.screen.pane_mouse(NATIVE, release);
        assert!(scene.tab().selecting_with_mouse_in_pane().is_empty());
        scene.settle();
    }
    scene.fill(NATIVE, 'e');
    scene.settle();
    // Beyond the other edges the selection follows the pointer's row and column.
    let press = scene.at((2, rows - 1), MouseEvent::new_left_press_event);
    scene.screen.pane_mouse(NATIVE, press);
    let mut above = scene.at((4, 0), MouseEvent::new_left_motion_event);
    above.event.position = Position::new(0, above.event.position.column() as u16);
    scene.screen.pane_mouse(NATIVE, above);
    let selected = scene.selected().unwrap();
    assert!(selected.lines().count() >= rows - 1, "{selected}");
    let release = scene.at((4, 0), MouseEvent::new_left_release_event);
    scene.screen.pane_mouse(NATIVE, release);
    scene.settle();
    scene.fill(NATIVE, 'b');
    scene.settle();
    scene.assert_compact('b');
}

#[test]
fn compact_pane_context_menu_names_the_cell_under_the_pointer() {
    let mut scene = Scene::compact();
    scene.tab().update_context_menu_on_right_click(true);
    let (cols, rows) = scene.grid_size(NATIVE).unwrap();
    // The last cell is past the part of the grid that the frame shows.
    for cell in [(5, 3), (cols - 1, rows - 1)] {
        let press = scene.at(cell, MouseEvent::new_right_press_event);
        scene.screen.pane_mouse(NATIVE, press);
        let context = &scene.screen.menus.context_menus[&NATIVE].context;
        assert_eq!(context.pane_id, PANE);
        assert_eq!(context.click_in_pane, cell);
        let anchor = press.event.position;
        assert_eq!(context.click, (anchor.column(), anchor.line() as usize));
        scene.screen.close_context_menu(NATIVE);
        scene.settle();
    }
}

#[test]
fn compact_pane_under_a_toast_keeps_its_grid_and_uncovered_cells() {
    let mut scene = Scene::compact();
    scene.selectable();
    let token = scene.entry(0).1.token;
    open_popup(&mut scene.screen, Popup::Toast, Instant::now());
    scene.settle();
    let toast = scene.windows[0].viewer.popups()[0];
    let (rect, grid) = scene.entry(0);
    assert_eq!(grid.token, token);
    assert!(grid.has_grid());
    let covered = (
        usize::from(toast.x - rect.content_x()) * 2,
        usize::from(toast.y - rect.content_y()) * 2,
    );
    let press = scene.at(covered, MouseEvent::new_left_press_event);
    assert_eq!(press.token, 0);
    let row = usize::from(toast.y + toast.rows - rect.content_y()) * 2;
    for (x, event) in [
        (0, MouseEvent::new_left_press_event as fn(Position) -> _),
        (3, MouseEvent::new_left_motion_event),
    ] {
        let mouse = scene.at((x, row), event);
        assert_eq!(mouse.token, token);
        scene.screen.pane_mouse(NATIVE, mouse);
    }
    assert_eq!(scene.selected().as_deref(), Some("aaa"));
}

#[test]
fn compact_pane_header_rows_stay_with_the_frame() {
    let mut scene = Scene::compact();
    scene.selectable();
    let strip = super::super::pane_tab_layouts::strip(0);
    scene.tab().mount_pane_tabs(PANE, strip, 0, NATIVE).unwrap();
    scene.settle();
    scene.plugin(NATIVE, "\x1b[1;1Hfirst");
    scene.settle();
    let (rect, grid) = scene.entry(0);
    assert_eq!(grid.header, 1);
    assert!(scene.grid_row(0).starts_with("first "));
    assert!(scene.base(0).starts_with("first "));
    // The first logical row is just below the bar.
    let press = scene.at((0, 0), MouseEvent::new_left_press_event);
    assert_eq!(press.event.position.line() as u16, rect.content_y() + 1);
    scene.screen.pane_mouse(NATIVE, press);
    let motion = scene.at((5, 0), MouseEvent::new_left_motion_event);
    scene.screen.pane_mouse(NATIVE, motion);
    assert_eq!(scene.selected().as_deref(), Some("first"));
    let release = scene.at((5, 0), MouseEvent::new_left_release_event);
    scene.screen.pane_mouse(NATIVE, release);
    scene.settle();
    // The bar itself is the frame's: a press there selects nothing in the pane.
    let mut press = scene.at((0, 0), MouseEvent::new_left_press_event);
    press.event.position = Position::new(rect.content_y().into(), rect.content_x());
    scene.screen.pane_mouse(NATIVE, press);
    assert!(scene.tab().selecting_with_mouse_in_pane().is_empty());
}
