//! A plugin pane shown with compact text: its own grid beside the frame that every other client
//! and watcher sees, and every way back to the normal grid.
use super::*;
use std::path::{Path, PathBuf};
use yinz_config::config::PluginTextSize;
use yinz_types::internal_ids::{PluginId, TabNumber};
use yinz_types::structured_render::{
    PaneGrid, PaneGrids, PaneMetrics, PaneMouse, PaneTextSize, ScaledCells, TextScale, TitleRows,
};

const PLUGIN: PluginId = PluginId::new(7);
const PANE: PaneId = PaneId::Plugin(PLUGIN);
const TAB: TabId = TabId::new(0);
const CELL: (u16, u16) = (8, 16);
const COMPACT: (u16, u16) = (4, 8);

/// What a window keeps: the frame, and each pane's grid under it.
pub(super) struct Window {
    pub(super) viewer: Viewer,
    pub(super) grids: PaneGrids,
    navigation: Option<yinz_types::structured_render::Navigation>,
    /// The pane titles with cells of their own, as the window completes them.
    titles: Option<TitleRows>,
}

impl Window {
    pub(super) fn new(client: ClientId) -> Self {
        Window {
            viewer: Viewer::new(client),
            navigation: None,
            grids: PaneGrids {
                metrics: PaneMetrics::default(),
                panes: vec![],
            },
            titles: None,
        }
    }

    pub(super) fn apply(&mut self, bytes: &[u8]) {
        self.viewer.apply(bytes);
        let view = decode(bytes).unwrap();
        let kept = self
            .titles
            .take()
            .filter(|_| !view.header().full_repaint() && !view.header().clear());
        self.navigation = view.navigation;
        self.titles = match view.title_rows {
            Some(titles) => Some(
                titles
                    .complete(kept.as_ref())
                    .expect("an unchanged title was sent before"),
            ),
            None => kept,
        };
        let Some(mut next) = view.pane_grids else {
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
    to_plugins: channels::Receiver<(PluginInstruction, ErrorContext)>,
    windows: Vec<Window>,
    /// Clients that apply frames without acknowledging them.
    silent: Vec<ClientId>,
    ansi: Option<AnsiView>,
}

impl Scene {
    /// A terminal beside a focused plugin pane, which `NATIVE` can show with compact text.
    fn new() -> Self {
        Self::offering(0)
    }

    /// The same for a window with these extra features.
    fn offering(features: u32) -> Self {
        let mut screen = create_non_mirrored_screen(SIZE);
        let receiver = screen_wired_to_server(&mut screen);
        let (sender, to_plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        new_tab(&mut screen, 1, TAB);
        add_pane_to_tab(&mut screen, TAB, PANE, false);
        tab(&mut screen)
            .focus_pane_with_id(PANE, false, false, NATIVE)
            .unwrap();
        enable_grid_with(&mut screen, NATIVE, features);
        let mut scene = Scene {
            screen,
            receiver,
            to_plugins,
            windows: vec![Window::new(NATIVE)],
            silent: vec![],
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

    /// Apply a configuration with these default sizes and these aliases for `file:` locations.
    fn configure(&mut self, sizes: &[(&str, PluginTextSize)], aliases: &[(&str, &str)]) {
        let mut config = test_screen_config();
        config.plugin_text_sizes = sizes
            .iter()
            .map(|(name, size)| ((*name).to_owned(), *size))
            .collect();
        for (alias, location) in aliases {
            let run = yinz_runtime::plugin_location::run_plugin_from_url(location).unwrap();
            config
                .plugin_aliases
                .aliases
                .insert((*alias).to_owned(), run);
        }
        self.screen
            .reconfigure(config, Keybinds::default(), NATIVE)
            .unwrap();
        self.settle();
    }

    /// What the plugin host publishes once it has selected a plugin's manifest.
    fn publish(&mut self, plugin: PluginId, manifest: &Path) {
        let identities = &mut self.screen.core.manifest_identities;
        identities.insert(plugin, manifest.to_owned());
        self.settle();
    }

    fn directories(&mut self, directories: &[&Path]) {
        let directories = directories.iter().map(|path| (*path).to_owned()).collect();
        self.screen
            .set_plugin_search_directories(directories)
            .unwrap();
        self.settle();
    }

    fn is_compact(&self, plugin: PluginId) -> bool {
        let mut tabs = self.screen.core.tabs.values();
        tabs.find_map(|tab| tab.get_pane_with_id(PaneId::Plugin(plugin)))
            .unwrap()
            .client_grid_size(NATIVE)
            .is_some()
    }

    /// The sizes sent to the host since the last call for `client` in the pane.
    fn sizes_sent(&self, client: ClientId) -> Vec<Option<(usize, usize)>> {
        self.to_plugins
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::ResizeClient {
                    plugin_id: PLUGIN,
                    client_id,
                    size,
                } if client_id == client => Some(size),
                _ => None,
            })
            .collect()
    }

    /// A frame from the host, full of `letter`, laid out for `size`.
    fn frame(
        &mut self,
        client: ClientId,
        letter: char,
        size: Option<(usize, usize)>,
    ) -> PluginRenderAsset {
        let (cols, rows) = size.unwrap_or(self.content_size());
        let line = letter.to_string().repeat(cols);
        let lines = vec![line; rows].join("\r\n");
        let bytes = format!("\x1b[?7l{lines}\x1b[{rows};{cols}HZ").into_bytes();
        let mut asset = PluginRenderAsset::new(PLUGIN, client, bytes);
        asset.client_size = size;
        asset
    }

    fn receive(&mut self, assets: Vec<PluginRenderAsset>) {
        let unhandled = self.screen.handle_plugin_render_assets(assets).unwrap();
        assert!(unhandled.is_empty());
        self.settle();
    }

    fn accept_metrics(&mut self, window: usize, compact: (u16, u16)) {
        self.accept_cells(window, ScaledCells::compact(compact));
    }

    fn accept_cells(&mut self, window: usize, scaled: ScaledCells) {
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
                scaled,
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
                            if !self.silent.contains(&client) {
                                self.screen.acknowledge_native_frame(client, seq).unwrap();
                            }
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
        assert!((grid.scale == TextScale::COMPACT) && grid.changeable);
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

/// Compact text in a shell sizes its shared grid and gives the viewer a grid of its own for it.
/// Neither touches the plugin pane's grid beside it.
#[test]
fn compact_pane_and_a_shell_sized_by_the_same_viewer_stay_independent() {
    let mut scene = Scene::compact();
    let shell = PaneId::Terminal(TerminalId::new(1));
    let choose = |scene: &mut Scene, pane, choice| {
        scene
            .tab()
            .focus_pane_with_id(pane, false, false, NATIVE)
            .unwrap();
        scene.choose(choice);
        scene.screen.reconcile_shell_density().unwrap();
        scene.settle();
    };
    for compact in [true, false] {
        let choice = match compact {
            true => PaneTextSize::Compact,
            false => PaneTextSize::Reset,
        };
        choose(&mut scene, shell, choice);
        let pane = scene.tab().get_pane_with_id(shell).unwrap();
        let (cols, rows) = (pane.get_content_columns(), pane.get_content_rows());
        let scale = if compact { 2 } else { 1 };
        assert_eq!(pane.logical_size(), (cols * scale, rows * scale));
        let own = compact.then_some((cols * 2, rows * 2));
        assert_eq!(pane.client_grid_size(NATIVE), own);
        let grids = &scene.windows[0].grids.panes;
        let shown = grids.iter().filter(|grid| grid.has_grid()).count();
        assert_eq!(shown, 1 + usize::from(compact));
        scene.assert_compact('a');
    }
    choose(&mut scene, shell, PaneTextSize::Compact);
    choose(&mut scene, PANE, PaneTextSize::Reset);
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

/// Grid sizes come from the inputs of one pass. A repaint for one viewer alone still has the
/// other viewer's, so that one keeps its grid and is sent nothing.
#[test]
fn compact_pane_keeps_each_viewers_grid_when_a_slow_one_recovers() {
    let clients = [NATIVE, SECOND_NATIVE];
    for slow in [0, 1] {
        let healthy = 1 - slow;
        let mut scene = Scene::compact();
        scene.screen.add_client(SECOND_NATIVE).unwrap();
        enable_grid(&mut scene.screen, SECOND_NATIVE);
        scene.windows.push(Window::new(SECOND_NATIVE));
        scene.screen.force_client_repaint(SECOND_NATIVE);
        scene.settle();
        scene.accept_metrics(1, COMPACT);
        scene
            .screen
            .choose_pane_text_size(SECOND_NATIVE, PaneTextSize::Compact)
            .unwrap();
        scene.settle();
        let (cols, rows) = scene.content_size();
        let fill = |scene: &mut Scene, letter: char| {
            for client in clients {
                assert_eq!(scene.grid_size(client), Some((cols * 2, rows * 2)));
                scene.fill(client, letter);
            }
            scene.settle();
        };
        let shows = |scene: &mut Scene, window: usize| {
            let (_, grid) = scene.entry(window);
            assert!((grid.scale == TextScale::COMPACT));
            assert_eq!(grid.size, (cols as u16 * 2, rows as u16 * 2));
            grid.cells[0].character()
        };
        let seq = |scene: &Scene, window: usize| scene.windows[window].viewer.seq.unwrap();
        fill(&mut scene, 'b');
        scene.silent = vec![clients[slow]];
        while !scene.screen.native_window_is_full(clients[slow]) {
            fill(&mut scene, 'h');
        }
        let mut held_at = seq(&scene, slow);
        type Change = fn(&mut Scene, ClientId);
        let cases: [(&str, Change); 3] = [
            ("cells", |scene, client| {
                scene.fill(client, 'c');
            }),
            ("cursor", |scene, client| {
                let (cols, rows) = scene.content_size();
                let at = Some((2 * cols - 3, 2 * rows - 2));
                scene.screen.show_plugin_cursor(PLUGIN, client, at);
            }),
            ("size", |scene, client| {
                let normal = PaneTextSize::Normal;
                scene.screen.choose_pane_text_size(client, normal).unwrap();
            }),
        ];
        for (name, change) in cases {
            scene.sizes_sent(clients[healthy]);
            change(&mut scene, clients[slow]);
            if name == "cells" {
                change(&mut scene, clients[healthy]);
            }
            scene.screen.render().unwrap();
            scene.settle();
            let state = &scene.screen.core.native_render_clients[&clients[slow]];
            assert!(state.skipped_frames().is_some(), "{name}");
            assert_eq!(seq(&scene, slow), held_at, "{name}");
            let healthy_at = seq(&scene, healthy);

            scene
                .screen
                .acknowledge_native_frame(clients[slow], held_at)
                .unwrap();
            scene.settle();
            assert_eq!(seq(&scene, slow), held_at + 1, "{name}: one repaint");
            assert_eq!(seq(&scene, healthy), healthy_at, "{name}");
            assert_eq!(scene.sizes_sent(clients[healthy]), [], "{name}");
            assert_eq!(shows(&mut scene, healthy), 'c', "{name}");
            let (_, grid) = scene.entry(slow);
            match name {
                "cells" => assert_eq!(shows(&mut scene, slow), 'c'),
                "cursor" => {
                    let cursor = grid.cursor.unwrap();
                    let at = (usize::from(cursor.x), usize::from(cursor.y));
                    assert_eq!(at, (2 * cols - 3, 2 * rows - 2));
                },
                _ => assert!(!grid.has_grid() && !(grid.scale == TextScale::COMPACT)),
            }
            // The repaint alone fills the window, unless it had no cells to repeat.
            held_at = seq(&scene, slow);
            while !scene.screen.native_window_is_full(clients[slow]) {
                scene.fill(clients[slow], 'c');
                scene.screen.render().unwrap();
                scene.settle();
                held_at = seq(&scene, slow);
            }
        }
    }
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

        let before = scene.ansi.as_ref().unwrap().rows();
        scene.screen.remove_client(NATIVE).unwrap();
        assert_eq!(scene.grid_size(NATIVE), None);
        if !successor {
            // Nobody may draw for this pane again, so what the watcher saw has to last.
            scene.settle();
            assert_eq!(scene.ansi.as_ref().unwrap().rows(), before);
        }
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
    let size = scene.grid_size(NATIVE);
    assert_eq!(scene.sizes_sent(NATIVE), [size]);
    new_tab(&mut scene.screen, 5, other);
    scene.settle();
    // The first frame after coming back shows the whole pane, before the plugin draws again.
    scene.screen.go_to_tab(TabNumber::new(1), NATIVE).unwrap();
    assert!(scene.step() > 0);
    scene.assert_compact('a');
    // It also shows what the plugin drew in the meantime.
    scene.screen.go_to_tab(TabNumber::new(2), NATIVE).unwrap();
    scene.settle();
    let frame = scene.frame(NATIVE, 'b', size);
    scene.receive(vec![frame]);
    scene.screen.go_to_tab(TabNumber::new(1), NATIVE).unwrap();
    assert!(scene.step() > 0);
    scene.assert_compact('b');
    assert!(scene.sizes_sent(NATIVE).is_empty());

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
        let (sender, to_plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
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
            to_plugins,
            windows: vec![Window::new(NATIVE)],
            silent: vec![],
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
    assert_eq!(scene.step(), 0);
    // What the pane does with the mouse is part of the geometry a press is checked against.
    scene.selectable();
    assert_eq!(scene.step(), 1);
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
    let chosen: Vec<_> = state.text_sizes().collect();
    assert_eq!(chosen, [(PaneId::Plugin(second), TextScale::COMPACT)]);
}

#[test]
fn compact_pane_choice_is_refused_where_it_cannot_apply() {
    let chosen = |scene: &Scene| {
        let state = &scene.screen.core.native_render_clients[&NATIVE];
        state.text_sizes().count()
    };
    let mut scene = Scene::new();
    scene.screen.toggle_command_palette(NATIVE);
    scene.choose(PaneTextSize::Compact);
    assert_eq!(chosen(&scene), 0);
    scene.screen.toggle_command_palette(NATIVE);

    // A tiled shell is not refused.
    scene
        .tab()
        .focus_pane_with_id(terminal(1), false, false, NATIVE)
        .unwrap();
    scene.choose(PaneTextSize::Compact);
    assert_eq!(chosen(&scene), 1);
    scene.choose(PaneTextSize::Reset);
    assert_eq!(chosen(&scene), 0);

    // Nor is a floating pane.
    let floating = PaneId::Plugin(PluginId::new(8));
    add_pane_to_tab(&mut scene.screen, TAB, floating, true);
    scene
        .tab()
        .focus_pane_with_id(floating, true, false, NATIVE)
        .unwrap();
    assert_eq!(scene.screen.get_active_pane_id(&NATIVE), Some(floating));
    scene.choose(PaneTextSize::Compact);
    assert_eq!(chosen(&scene), 1);
    scene.choose(PaneTextSize::Reset);

    // An overlay is, and its window zooms instead.
    let (_, overlay) = super::super::overlays::open_overlay_plugin(
        &mut scene.screen,
        PluginId::new(9),
        TAB,
        super::super::overlays::popup_coordinates(),
    );
    scene.settle();
    assert_eq!(scene.screen.get_active_pane_id(&NATIVE), Some(overlay));
    scene.choose(PaneTextSize::Compact);
    assert_eq!(chosen(&scene), 0);
    let geometry = scene.windows[0].viewer.geometry().to_vec();
    let entries = geometry.iter().zip(&scene.windows[0].grids.panes);
    let fixed: Vec<_> = entries
        .filter(|(_, grid)| !grid.changeable)
        .map(|(rect, _)| rect.focused())
        .collect();
    assert_eq!(fixed, [true]);
}

/// Float the scene's plugin pane over the others and give it the focus.
fn float(scene: &mut Scene) {
    scene
        .tab()
        .toggle_pane_embed_or_floating_for_pane_id(PANE, Some(NATIVE))
        .unwrap();
    scene.tab().show_floating_panes();
    assert!(scene.tab().pane_id_is_floating(&PANE));
    assert_eq!(scene.screen.get_active_pane_id(&NATIVE), Some(PANE));
    scene.settle();
}

#[test]
fn floating_pane_has_its_own_text_size_over_a_tiled_one_with_another() {
    let mut scene = Scene::new();
    let shell = terminal(1);
    scene
        .tab()
        .focus_pane_with_id(shell, false, false, NATIVE)
        .unwrap();
    scene.choose(PaneTextSize::Compact);
    scene.screen.reconcile_shell_density().unwrap();
    scene
        .tab()
        .focus_pane_with_id(PANE, false, false, NATIVE)
        .unwrap();
    float(&mut scene);
    let under = |scene: &mut Scene| {
        let pane = scene.tab().get_pane_with_id(shell).unwrap();
        (pane.client_grid_size(NATIVE), pane.logical_size())
    };
    let tiled = under(&mut scene);
    assert!(tiled.0.is_some());

    scene.choose(PaneTextSize::Compact);
    scene.settle();
    scene.fill(NATIVE, 'a');
    scene.settle();
    scene.assert_compact('a');
    assert!(scene.entry(0).0.floating());
    let shown = scene.windows[0].grids.panes.iter();
    assert_eq!(shown.filter(|grid| grid.has_grid()).count(), 2);
    assert_eq!(under(&mut scene), tiled);

    scene.choose(PaneTextSize::Reset);
    scene.settle();
    scene.assert_normal();
    assert_eq!(under(&mut scene), tiled);
}

/// Each step gives the pane another grid. That ends a selection in it, but not the drag itself.
#[test]
fn scaled_pane_follows_a_mouse_resize_to_its_end() {
    for floats in [true, false] {
        let mut scene = Scene::compact();
        // The edges are cells of the frame.
        frames(&mut scene, yinz_types::input::options::PaneFrameStyle::Full);
        if floats {
            float(&mut scene);
        }
        let (x, y, cols, rows) = pane_bounds(&mut scene.screen, PANE);
        // The tiled pane is at the window's right edge, so take the side that can move.
        let (edge, step) = if floats { (x + cols - 1, 1) } else { (x, -1) };
        let line = y + rows / 2;
        let send = |scene: &mut Scene, column: i32, event: fn(Position) -> MouseEvent| {
            let geometry = scene.windows[0].viewer.geometry.clone().unwrap();
            let grids = &scene.windows[0].grids;
            let column = column as u16;
            // Without Ctrl a drag on its frame moves a floating pane.
            let mut event = event(Position::new(line.into(), column));
            event.ctrl = true;
            let mouse = PaneMouse {
                epoch: grids.metrics.epoch,
                revision: grids.metrics.revision,
                token: grids.target(&geometry, column, line),
                dx: 0,
                dy: 0,
                event,
            };
            scene.screen.pane_mouse(NATIVE, mouse);
            scene.settle();
        };
        let edge = i32::from(edge);
        send(&mut scene, edge, MouseEvent::new_left_press_event);
        for moved in 1..=3 {
            let to = edge + step * moved;
            send(&mut scene, to, MouseEvent::new_left_motion_event);
            let now = pane_bounds(&mut scene.screen, PANE).2;
            assert_eq!(i32::from(now), i32::from(cols) + moved);
            let (cols, rows) = scene.content_size();
            assert_eq!(scene.grid_size(NATIVE), Some((cols * 2, rows * 2)));
        }
        let dragged = pane_bounds(&mut scene.screen, PANE);
        send(
            &mut scene,
            edge + step * 3,
            MouseEvent::new_left_release_event,
        );
        send(
            &mut scene,
            edge + step * 5,
            MouseEvent::new_buttonless_motion,
        );
        assert_eq!(pane_bounds(&mut scene.screen, PANE), dragged);
        scene.fill(NATIVE, 'c');
        scene.settle();
        scene.assert_compact('c');
    }
}

/// A press beside the floating panes hides them all, and with click-through it also starts a
/// selection. That the hidden pane loses its grid is no reason to end it.
#[test]
fn a_press_that_hides_a_scaled_floating_pane_still_starts_a_selection() {
    for choice in [PaneTextSize::Normal, PaneTextSize::Compact] {
        let mut scene = Scene::new();
        let shell = terminal(1);
        let shows = TerminalId::new(1);
        scene
            .tab()
            .handle_pty_bytes(shows, b"hello world".to_vec())
            .unwrap();
        float(&mut scene);
        scene.choose(choice);
        scene.settle();
        scene.tab().update_mouse_click_through(true);
        let (x, y) = {
            let pane = scene.tab().get_pane_with_id(shell).unwrap();
            (pane.get_content_x() as u16, pane.get_content_y() as u16)
        };
        let send = |scene: &mut Scene, column: u16, event: fn(Position) -> MouseEvent| {
            let geometry = scene.windows[0].viewer.geometry.clone().unwrap();
            let grids = &scene.windows[0].grids;
            let mouse = PaneMouse {
                epoch: grids.metrics.epoch,
                revision: grids.metrics.revision,
                token: grids.target(&geometry, column, y),
                dx: 0,
                dy: 0,
                event: event(Position::new(y.into(), column)),
            };
            scene.screen.pane_mouse(NATIVE, mouse);
            scene.settle();
        };
        send(&mut scene, x, MouseEvent::new_left_press_event);
        assert!(!scene.tab().are_floating_panes_visible());
        send(&mut scene, x + 5, MouseEvent::new_left_motion_event);
        let pane = scene.tab().get_pane_with_id(shell).unwrap();
        let selected = pane.get_selected_text(NATIVE);
        assert_eq!(selected.as_deref(), Some("hello"), "{choice:?}");
        send(&mut scene, x + 5, MouseEvent::new_left_release_event);
        assert!(scene.tab().selecting_with_mouse_in_pane().is_empty());
    }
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

fn install(directory: &Path, name: &str) -> PathBuf {
    let plugin = directory.join(name);
    std::fs::create_dir_all(&plugin).unwrap();
    let manifest = plugin.join("plugin.kdl");
    std::fs::write(&manifest, "runner \"exec\"\ncommand \"./peer\"\n").unwrap();
    manifest
}

/// A directory without symlinks in its path, as published identities are canonical.
fn plugin_root() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    (directory, root)
}

fn url(manifest: &Path) -> String {
    format!("file:{}", manifest.display())
}

#[test]
fn plugin_default_applies_to_the_matching_plugin_only() {
    let (_directory, root) = plugin_root();
    let (panel, other) = (install(&root, "panel"), install(&root, "other"));
    let second = PluginId::new(8);
    let mut scene = Scene::new();
    add_pane_to_tab(&mut scene.screen, TAB, PaneId::Plugin(second), false);
    scene.publish(second, &other);
    scene.configure(&[(&url(&panel), PluginTextSize::COMPACT)], &[]);
    assert!(!scene.is_compact(PLUGIN) && !scene.is_compact(second));
    // The host can publish which manifest a pane runs after the pane is there.
    scene.publish(PLUGIN, &panel);
    assert!(scene.is_compact(PLUGIN) && !scene.is_compact(second));
    scene.fill(NATIVE, 'a');
    scene.settle();
    scene.assert_compact('a');
    float(&mut scene);
    scene.fill(NATIVE, 'f');
    scene.settle();
    scene.assert_compact('f');

    scene.configure(&[(&url(&panel), PluginTextSize::NORMAL)], &[]);
    scene.assert_normal();
    scene.configure(&[(&url(&other), PluginTextSize::COMPACT)], &[]);
    assert!(!scene.is_compact(PLUGIN) && scene.is_compact(second));
    scene.configure(&[], &[]);
    assert!(!scene.is_compact(PLUGIN) && !scene.is_compact(second));
}

/// A tab with only the builtin plugin `url`, for a window with these extra features.
fn builtin_scene(url: &str, features: u32) -> Scene {
    let mut screen = create_non_mirrored_screen(SIZE);
    let (sender, to_plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(url, &None, None, None)
        .unwrap();
    screen
        .new_tab(TAB, (vec![], vec![]), None, Some(NATIVE))
        .unwrap();
    screen
        .apply_layout(
            TiledPaneLayout {
                children: vec![TiledPaneLayout {
                    run: Some(Run::Plugin(run.clone())),
                    ..Default::default()
                }],
                ..Default::default()
            },
            vec![],
            vec![],
            vec![],
            HashMap::from([(run, vec![PLUGIN])]),
            TAB,
            true,
            NATIVE,
            None,
        )
        .unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    screen.set_client_size(NATIVE, SIZE).unwrap();
    let mut offer = Offer::reader(None);
    offer.features |= caps::PANE_GRIDS | features;
    screen
        .negotiate_render(NATIVE, Request::Offer(offer))
        .unwrap();
    let mut scene = Scene {
        screen,
        receiver,
        to_plugins,
        windows: vec![Window::new(NATIVE)],
        silent: vec![],
        ansi: None,
    };
    scene.screen.force_client_repaint(NATIVE);
    scene.settle();
    scene.accept_metrics(0, COMPACT);
    scene
}

#[test]
fn compact_tab_bar_is_the_default_in_windows_that_place_its_rows() {
    let mut scene = builtin_scene("yinz:tab-bar", caps::COMPACT_TAB_BAR);
    assert!(scene.is_compact(PLUGIN));
    scene.fill(NATIVE, 'a');
    scene.settle();
    let (_, entry) = scene.entry(0);
    assert_eq!((entry.scale, entry.bar), (TextScale::COMPACT, true));
    let aliases = [("bar", "yinz:tab-bar")];
    for (size, compact) in [
        (PluginTextSize::NORMAL, false),
        (PluginTextSize::COMPACT, true),
    ] {
        scene.configure(&[("bar", size)], &aliases);
        assert_eq!(scene.is_compact(PLUGIN), compact, "{size:?}");
    }
    scene.configure(&[], &aliases);
    assert!(scene.is_compact(PLUGIN));

    // Other windows show it compact only when asked, and hear nothing of the bar.
    let mut older = builtin_scene("yinz:tab-bar", 0);
    assert!(!older.is_compact(PLUGIN));
    older.configure(&[("bar", PluginTextSize::COMPACT)], &aliases);
    assert!(older.is_compact(PLUGIN));
    older.fill(NATIVE, 'a');
    older.settle();
    let (_, entry) = older.entry(0);
    assert_eq!((entry.scale, entry.bar), (TextScale::COMPACT, false));

    let other = builtin_scene("yinz:strider", caps::COMPACT_TAB_BAR);
    assert!(!other.is_compact(PLUGIN));
}

#[test]
fn compact_tab_bar_in_a_new_tab_includes_the_group_row_before_rendering() {
    let mut scene = builtin_scene("yinz:tab-bar", caps::COMPACT_TAB_BAR);
    let screen = &mut scene.screen;
    new_tab(screen, 2, TabId::new(1));
    screen.start_tab_group(1, TabId::new(1), None);
    super::super::tab_groups::tab_with_bar(screen, 2, 2, false);
    let plugin = PluginId::new(3);
    let pane = screen.core.tabs[&TabId::new(2)]
        .get_pane_with_id(PaneId::Plugin(plugin))
        .unwrap();
    assert_eq!(pane.get_content_rows(), 2);
    assert_eq!(pane.client_grid_size(NATIVE), Some((160, 4)));
    screen
        .core
        .render_blocker
        .register_blocking_plugin(plugin, NATIVE);
    for (height, waits) in [(2, true), (4, false)] {
        let mut frame = PluginRenderAsset::new(plugin, NATIVE, b"tabs".to_vec());
        frame.client_size = Some((160, height));
        screen.handle_plugin_render_assets(vec![frame]).unwrap();
        assert_eq!(
            screen
                .core
                .render_blocker
                .blocking_plugins
                .contains_key(&(plugin, NATIVE)),
            waits
        );
    }
}

/// A fullscreen window with tall tabs, which gives the bar two rows and one more for tab groups. It
/// shows a tab with a bar above two terminals. Another tab has one terminal and no bar.
struct TallTabs {
    scene: Scene,
    /// The rows the window last reported.
    rows: usize,
}

impl TallTabs {
    const BARE: TabId = TabId::new(1);

    fn new() -> Self {
        let mut screen = create_non_mirrored_screen(SIZE);
        let (sender, to_plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        super::super::tab_groups::tab_with_bar(&mut screen, 0, 1, false);
        let second = PaneId::Terminal(TerminalId::new(50));
        add_pane_to_tab(&mut screen, TAB, second, false);
        new_tab(&mut screen, 60, Self::BARE);
        screen.go_to_tab(TabNumber::new(1), NATIVE).unwrap();
        let receiver = screen_wired_to_server(&mut screen);
        enable_grid_with(&mut screen, NATIVE, caps::TALL_TABS);
        let scene = Scene {
            screen,
            receiver,
            to_plugins,
            windows: vec![Window::new(NATIVE)],
            silent: vec![],
            ansi: None,
        };
        let mut tall = TallTabs { scene, rows: 0 };
        tall.scene.screen.force_client_repaint(NATIVE);
        tall.settle();
        tall
    }

    fn told_of_groups(&self) -> bool {
        let panes = &self.scene.windows[0].grids.panes;
        panes.iter().any(|pane| pane.tab_groups)
    }

    /// The first row and the rows of the terminals below the bar.
    fn terminals(&mut self) -> Vec<(usize, usize)> {
        let tab = self.scene.tab();
        [1, 50]
            .map(|id| {
                let pane = PaneId::Terminal(TerminalId::new(id));
                let geom = tab.get_pane_with_id(pane).unwrap().position_and_size();
                (geom.y, geom.rows.as_usize())
            })
            .to_vec()
    }

    /// Render, with the window's answers, until nothing changes. Returns the terminals' places
    /// after each pass.
    fn settle(&mut self) -> Vec<Vec<(usize, usize)>> {
        let mut places = vec![self.terminals()];
        for _ in 0..12 {
            let frames = self.scene.step();
            places.push(self.terminals());
            let rows = 2 + usize::from(self.told_of_groups());
            if rows != self.rows {
                self.rows = rows;
                let cutout = Some(yinz_types::data::CutoutColumns::tall(rows));
                let screen = &mut self.scene.screen;
                screen.update_top_row_cutout(NATIVE, cutout).unwrap();
                places.push(self.terminals());
            } else if frames == 0 {
                return places;
            }
        }
        panic!("the window and the session keep answering each other");
    }

    /// The same where none of it may move or resize a terminal, or change what the window reports.
    fn settle_in_place(&mut self, what: &str) {
        let (rows, expected) = (self.rows, self.terminals());
        for places in self.settle() {
            assert_eq!(places, expected, "{what}");
        }
        assert_eq!(self.rows, rows, "{what}");
    }

    fn go_to(&mut self, tab: u32) {
        let screen = &mut self.scene.screen;
        screen.go_to_tab(TabNumber::new(tab), NATIVE).unwrap();
    }
}

/// Neither covering the bar nor a tab without one takes the row for the groups back, which would
/// resize every pane of the tab twice.
#[test]
fn the_window_keeps_the_group_row_while_no_tab_bar_is_shown() {
    for grouped in [false, true] {
        let mut tall = TallTabs::new();
        if grouped {
            let screen = &mut tall.scene.screen;
            screen.start_tab_group(1, TallTabs::BARE, None);
            screen.schedule_render().unwrap();
            tall.settle();
        }
        assert_eq!(tall.told_of_groups(), grouped);
        assert_eq!(tall.rows, 2 + usize::from(grouped));
        let terminals = tall.terminals();
        assert!(terminals.iter().any(|(y, _)| *y == tall.rows));

        for _ in 0..2 {
            // The covered terminal keeps its size, the other is as high as the window.
            let first = PaneId::Terminal(TerminalId::new(1));
            tall.scene.tab().toggle_pane_no_ui_fullscreen(first);
            assert!(tall.scene.tab().fullscreen_covers_ui());
            tall.scene.screen.schedule_render().unwrap();
            tall.settle_in_place("the bar is covered");
            assert_eq!(tall.told_of_groups(), grouped);
            tall.scene.tab().toggle_pane_no_ui_fullscreen(first);
            tall.scene.screen.schedule_render().unwrap();
            assert_eq!(tall.terminals(), terminals);
            tall.settle_in_place("the bar is back");

            tall.go_to(2);
            tall.settle_in_place("a tab without a bar");
            assert_eq!(tall.told_of_groups(), grouped);
            tall.go_to(1);
            tall.settle_in_place("the tab with the bar again");
            assert_eq!(tall.terminals(), terminals);
        }
    }
}

/// No cell changes with the number of groups if the tab has no bar, but the window has to know
/// before the user goes back to a tab with one. A window that is behind hears of it afterwards.
#[test]
fn the_window_hears_of_groups_in_a_tab_without_a_bar() {
    for behind in [false, true] {
        let mut tall = TallTabs::new();
        tall.go_to(2);
        tall.settle();
        assert_eq!((tall.told_of_groups(), tall.rows), (false, 2));
        if behind {
            tall.scene.silent.push(NATIVE);
            let state = |tall: &TallTabs| {
                let clients = &tall.scene.screen.core.native_render_clients;
                clients[&NATIVE].window_is_full()
            };
            for _ in 0..64 {
                if state(&tall) {
                    break;
                }
                tall.scene.screen.force_client_repaint(NATIVE);
                tall.scene.step();
            }
            assert!(state(&tall));
        }
        let screen = &mut tall.scene.screen;
        screen.start_tab_group(1, TAB, None);
        screen.schedule_render().unwrap();
        tall.scene.step();
        assert_eq!(tall.told_of_groups(), !behind);
        if behind {
            tall.scene.silent.clear();
            let seq = tall.scene.windows[0].viewer.seq.unwrap();
            let screen = &mut tall.scene.screen;
            screen.acknowledge_native_frame(NATIVE, seq).unwrap();
        }
        tall.settle();
        assert_eq!((tall.told_of_groups(), tall.rows), (true, 3));
        tall.go_to(1);
        tall.settle_in_place("the tab with the bar");
        assert!(tall.terminals().iter().any(|(y, _)| *y == 3));
    }
}

/// The bar gets its compact size with the switch, not from the first frame, which would show it
/// blank: only then can the plugin draw what fits. Frames wait for that and not for less.
#[test]
fn compact_tab_bar_has_its_size_before_a_tab_is_first_shown() {
    let mut scene = builtin_scene("yinz:tab-bar", caps::COMPACT_TAB_BAR);
    let size = scene.grid_size(NATIVE);
    assert!(size.is_some());
    new_tab(&mut scene.screen, 5, TabId::new(1));
    scene.settle();
    // As if the window had attached again, in the other tab.
    scene.tab().remove_client_pane_state(NATIVE);
    assert!(!scene.is_compact(PLUGIN));
    scene.sizes_sent(NATIVE);

    scene.screen.go_to_tab(TabNumber::new(1), NATIVE).unwrap();
    assert_eq!(scene.grid_size(NATIVE), size);
    assert_eq!(scene.sizes_sent(NATIVE), [size]);
    for (frame_size, waits) in [(None, true), (size, false)] {
        let frame = scene.frame(NATIVE, 'a', frame_size);
        scene.receive(vec![frame]);
        let blocker = &scene.screen.core.render_blocker;
        assert_eq!(
            blocker.blocking_plugins.contains_key(&(PLUGIN, NATIVE)),
            waits
        );
    }
}

#[test]
fn plugin_default_matches_a_builtin_by_its_resolved_location() {
    let mut scene = builtin_scene("yinz:strider", 0);
    let aliases = [("files", "yinz:strider"), ("bar", "yinz:tab-bar")];
    scene.configure(&[("bar", PluginTextSize::COMPACT)], &aliases);
    assert!(!scene.is_compact(PLUGIN));
    scene.configure(&[("files", PluginTextSize::COMPACT)], &aliases);
    assert!(scene.is_compact(PLUGIN));
}

/// Only the plugin directories can tell what this alias names. A reload sends the configuration
/// and the directories separately, in either order.
#[test]
fn plugin_default_finds_a_plugin_in_the_plugin_directories() {
    let (_directory, root) = plugin_root();
    let (user, moved) = (root.join("user"), root.join("moved"));
    let manifest = install(&user, "size-panel");
    let moved_manifest = install(&moved, "size-panel");
    let sizes = [("panel", PluginTextSize::COMPACT)];
    let aliases = [("panel", "file:size-panel")];

    let mut scene = Scene::new();
    scene.publish(PLUGIN, &manifest);
    scene.configure(&sizes, &aliases);
    assert!(!scene.is_compact(PLUGIN));
    scene.directories(&[&user]);
    assert!(scene.is_compact(PLUGIN));

    scene.configure(&[], &aliases);
    assert!(!scene.is_compact(PLUGIN));
    scene.configure(&sizes, &aliases);
    assert!(scene.is_compact(PLUGIN));

    for directories_first in [false, true] {
        let mut scene = Scene::new();
        scene.publish(PLUGIN, &moved_manifest);
        scene.directories(&[&user]);
        if directories_first {
            scene.directories(&[&moved]);
            scene.configure(&sizes, &aliases);
        } else {
            scene.configure(&sizes, &aliases);
            assert!(!scene.is_compact(PLUGIN));
            scene.directories(&[&moved]);
        }
        assert!(scene.is_compact(PLUGIN), "{directories_first}");
    }
}

#[test]
fn plugin_default_gives_way_to_a_choice_for_one_instance() {
    let (_directory, root) = plugin_root();
    let (panel, other) = (install(&root, "panel"), install(&root, "other"));
    let (twin, third) = (PluginId::new(8), PluginId::new(9));
    let mut scene = Scene::new();
    // Both in a tab with fewer panes, so that every pane keeps some rows.
    for plugin in [twin, third] {
        add_pane_to_tab(&mut scene.screen, TAB, PaneId::Plugin(plugin), false);
    }
    scene
        .tab()
        .focus_pane_with_id(PANE, false, false, NATIVE)
        .unwrap();
    scene.publish(PLUGIN, &panel);
    scene.publish(twin, &panel);
    scene.publish(third, &other);
    scene.configure(&[(&url(&panel), PluginTextSize::COMPACT)], &[]);
    let compact = |scene: &Scene| [PLUGIN, twin, third].map(|plugin| scene.is_compact(plugin));
    assert_eq!(compact(&scene), [true, true, false]);

    scene.choose(PaneTextSize::Normal);
    scene.settle();
    assert_eq!(compact(&scene), [false, true, false]);
    scene.choose(PaneTextSize::Reset);
    scene.settle();
    assert_eq!(compact(&scene), [true, true, false]);

    scene.configure(&[], &[]);
    scene.choose(PaneTextSize::Compact);
    scene.settle();
    assert_eq!(compact(&scene), [true, false, false]);
    scene.choose(PaneTextSize::Reset);
    scene.settle();
    assert_eq!(compact(&scene), [false; 3]);
}

#[test]
fn plugin_default_size_ignores_a_frame_for_another_size() {
    let mut scene = Scene::compact();
    let size = scene.grid_size(NATIVE);
    assert_eq!(scene.sizes_sent(NATIVE), [size]);
    let older = size.map(|(cols, rows)| (cols - 2, rows));
    for stale in [None, older] {
        let frame = scene.frame(NATIVE, 's', stale);
        scene.receive(vec![frame]);
        scene.assert_compact('a');
        // The host may not know the size, so it hears it again.
        assert_eq!(scene.sizes_sent(NATIVE), [size]);
    }
    let frame = scene.frame(NATIVE, 'b', size);
    scene.receive(vec![frame]);
    scene.assert_compact('b');
    assert!(scene.sizes_sent(NATIVE).is_empty());

    scene.choose(PaneTextSize::Reset);
    scene.settle();
    assert_eq!(scene.sizes_sent(NATIVE), [None]);
    let frame = scene.frame(NATIVE, 's', size);
    scene.receive(vec![frame]);
    assert_eq!(scene.sizes_sent(NATIVE), [None]);
    assert!(!scene.base(0).contains('s'));
    scene.assert_normal();
}

#[test]
fn plugin_default_size_leaves_an_ansi_viewer_the_normal_frame() {
    for native_first in [false, true] {
        let mut scene = Scene::compact();
        scene.screen.add_client(ANSI).unwrap();
        scene.screen.set_client_size(ANSI, SIZE).unwrap();
        scene.ansi = Some(AnsiView::new(ANSI, SIZE));
        scene.screen.force_client_repaint(ANSI);
        scene.settle();
        let size = scene.grid_size(NATIVE);
        assert_eq!(scene.grid_size(ANSI), None);
        let mut frames = vec![scene.frame(NATIVE, 'b', size), scene.frame(ANSI, 'm', None)];
        if !native_first {
            frames.reverse();
        }
        scene.receive(frames);
        scene.assert_compact('b');
        let (cols, rows) = scene.content_size();
        let shown = scene.ansi.as_ref().unwrap().rows().join("\n");
        assert_eq!(shown.matches('m').count(), cols * rows - 1, "{shown}");
        assert_eq!(shown.matches('Z').count(), 1);
        assert!(!shown.contains('b'));
        assert!(!scene.sizes_sent(ANSI).iter().any(Option::is_some));
    }
}

/// Nothing draws an unshared plugin for a viewer that left, so its watchers keep the part of the
/// last frame they were shown, cell for cell.
#[test]
fn plugin_default_size_leaves_watchers_what_they_were_shown() {
    let watcher = ClientId::new(9);
    let mut scene = Scene::compact();
    scene.screen.set_followed_client(NATIVE).unwrap();
    scene.screen.add_watcher_client(watcher).unwrap();
    scene.screen.set_watcher_size(watcher, SIZE);
    scene.ansi = Some(AnsiView::new(watcher, SIZE));
    let (cols, rows) = scene.content_size();
    let lines: String = (1..=rows * 2)
        .map(|row| {
            // The wide character starts in the last column that the frame shows.
            let start = format!("{row:02}{}", "x".repeat(cols - 3));
            let end = "y".repeat(cols - 1);
            format!("\x1b[{row};1H{start}界{end}")
        })
        .collect();
    scene.plugin(NATIVE, &format!("\x1b[?7l{lines}"));
    scene.settle();
    let rows_of = |scene: &Scene| scene.ansi.as_ref().unwrap().rows();
    let before = rows_of(&scene);
    assert!(before
        .iter()
        .any(|row| row.contains(&format!("{rows:02}xx"))));
    assert!(!before.join("").contains(['y', '界']));

    scene.screen.remove_client(NATIVE).unwrap();
    scene.settle();
    assert_eq!(rows_of(&scene), before);
    // Also in a window that has to be drawn from nothing.
    scene.ansi = Some(AnsiView::new(watcher, SIZE));
    let watchers = scene.screen.core.watcher_clients.values_mut();
    watchers.for_each(|state| state.set_force_render());
    scene.settle();
    assert_eq!(rows_of(&scene), before);

    let frame = scene.frame(NATIVE, 'n', None);
    scene.receive(vec![frame]);
    let shown = rows_of(&scene).join("\n");
    assert_eq!(shown.matches('n').count(), cols * rows - 1, "{shown}");
}

#[test]
fn plugin_default_size_is_withdrawn_once_when_its_viewer_leaves() {
    for (watched, away) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut scene = Scene::compact();
        if away {
            new_tab(&mut scene.screen, 5, TabId::new(1));
        }
        if watched {
            let watcher = ClientId::new(9);
            scene.screen.set_followed_client(NATIVE).unwrap();
            scene.screen.add_watcher_client(watcher).unwrap();
            scene.screen.set_watcher_size(watcher, SIZE);
        }
        scene.settle();
        assert_eq!(scene.sizes_sent(NATIVE).len(), 1);
        scene.screen.remove_client(NATIVE).unwrap();
        scene.settle();
        assert_eq!(scene.sizes_sent(NATIVE), [None], "{watched} {away}");
    }
}

/// Cells of 8 by 16 pixels scaled to every text size, rounded down.
fn every_cell() -> ScaledCells {
    ScaledCells::measure(|scale| {
        let length = |normal| scale.percent() * normal / 100;
        (length(CELL.0), length(CELL.1))
    })
}

fn scale(percent: u16) -> TextScale {
    TextScale::from_percent(percent).unwrap()
}

#[test]
fn enlarged_pane_fills_its_own_grid_and_leaves_blanks_in_the_frame() {
    let mut scene = Scene::new();
    scene.accept_cells(0, every_cell());
    scene.fill(NATIVE, 'n');
    scene.settle();
    let (cols, rows) = scene.content_size();
    let mut last = (cols, rows);
    let mut seen = vec![];
    while seen.len() < TextScale::COUNT {
        scene.choose(PaneTextSize::Larger);
        scene.settle();
        let (_, grid) = scene.entry(0);
        if seen.last() == Some(&grid.scale) {
            break;
        }
        seen.push(grid.scale);
        let cell = every_cell().get(grid.scale);
        let own = (
            cols * usize::from(CELL.0) / usize::from(cell.0),
            rows * usize::from(CELL.1) / usize::from(cell.1),
        );
        assert_eq!(scene.grid_size(NATIVE), Some(own));
        assert!(own.0 <= last.0 && own.1 <= last.1);
        last = own;
        scene.fill(NATIVE, 'a');
        scene.settle();
        let (_, grid) = scene.entry(0);
        assert_eq!(grid.size, (own.0 as u16, own.1 as u16));
        let text: String = (0..own.1).map(|row| scene.grid_row(row)).collect();
        assert_eq!(text.matches('a').count(), own.0 * own.1 - 1);
        // The frame has the same content at its top left and nothing of an older one.
        let base = scene.base(0);
        for (y, row) in base.chars().collect::<Vec<_>>().chunks(cols).enumerate() {
            let row: String = row.iter().collect();
            let mut expected = "a".repeat(if y < own.1 { own.0 } else { 0 });
            if y + 1 == own.1 {
                expected.replace_range(own.0 - 1.., "Z");
            }
            assert_eq!(row, format!("{expected:cols$}"), "{:?} {y}", grid.scale);
        }
    }
    let percents: Vec<_> = seen.iter().map(|scale| scale.percent()).collect();
    // 110% of 8 pixels rounds to 8, but the cell is still taller.
    assert_eq!(percents, [110, 125, 150, 175, 200, 250, 300]);
    scene.choose(PaneTextSize::Reset);
    scene.settle();
    scene.assert_normal();
}

/// With large text the pixels past the last whole cell can be rows high.
#[test]
fn enlarged_pane_takes_input_past_its_last_whole_cell() {
    let mut scene = Scene::new();
    scene.accept_cells(0, every_cell());
    let last = scene.content_size().1 - 1;
    // A size that leaves the pane's last row outside its grid.
    let found = TextScale::all().any(|_| {
        scene.choose(PaneTextSize::Larger);
        scene.settle();
        scene.fill(NATIVE, 'a');
        scene.settle();
        let (_, grid) = scene.entry(0);
        let used = grid.size.1 * every_cell().get(grid.scale).1;
        usize::from(used) <= last * usize::from(CELL.1)
    });
    assert!(found);
    let below = |scene: &mut Scene, event: fn(Position) -> MouseEvent| {
        let mut pointer = scene.at((0, 0), event);
        let line = pointer.event.position.line() + last as isize;
        pointer.event.position.change_line(line);
        let window = &scene.windows[0];
        let geometry = window.viewer.geometry.as_ref().unwrap();
        assert_eq!(window.grids.local(geometry, pointer), None);
        while scene.to_plugins.try_recv().is_ok() {}
        scene.screen.pane_mouse(NATIVE, pointer);
        let heard = scene.to_plugins.try_iter();
        let heard: Vec<_> = heard
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::Update(updates) => Some(updates),
                _ => None,
            })
            .flatten()
            .filter_map(|(_, _, event)| match event {
                Event::Mouse(mouse) => Some(mouse),
                _ => None,
            })
            .collect();
        scene.settle();
        heard
    };
    let panes = scene.tab().get_all_pane_ids();
    let other = panes.into_iter().find(|id| *id != PANE).unwrap();
    scene
        .tab()
        .focus_pane_with_id(other, false, false, NATIVE)
        .unwrap();
    scene.settle();
    // The press focuses the pane, but the plugin hears of no cell.
    for _ in 0..2 {
        assert_eq!(below(&mut scene, MouseEvent::new_left_press_event), []);
        assert_eq!(scene.screen.get_active_pane_id(&NATIVE), Some(PANE));
        assert!(scene.tab().selecting_with_mouse_in_pane().is_empty());
        assert_eq!(below(&mut scene, MouseEvent::new_left_release_event), []);
    }
    assert_eq!(
        below(&mut scene, MouseEvent::new_scroll_down_event),
        [Mouse::ScrollDown(3)]
    );
}

#[test]
fn pane_text_steps_start_at_the_plugins_default_and_stop_at_the_smallest() {
    let (_directory, root) = plugin_root();
    let panel = install(&root, "panel");
    let mut scene = Scene::new();
    scene.accept_cells(0, every_cell());
    scene.publish(PLUGIN, &panel);
    let default = PluginTextSize::from_name("150%").unwrap();
    scene.configure(&[(&url(&panel), default)], &[]);
    let shown = |scene: &mut Scene| scene.entry(0).1.scale;
    let step = |scene: &mut Scene, choice| {
        scene.choose(choice);
        scene.settle();
        scene.fill(NATIVE, 'a');
        scene.settle();
        shown(scene)
    };
    scene.fill(NATIVE, 'a');
    scene.settle();
    assert_eq!(shown(&mut scene), scale(150));
    for percent in [125, 110, 100, 90, 80, 70, 60, 50, 50] {
        assert_eq!(step(&mut scene, PaneTextSize::Smaller), scale(percent));
    }
    assert_eq!(step(&mut scene, PaneTextSize::Reset), scale(150));
    // Normal text is a choice too, and wins over the default.
    assert_eq!(step(&mut scene, PaneTextSize::Normal), TextScale::NORMAL);
    assert_eq!(step(&mut scene, PaneTextSize::Reset), scale(150));
}

#[test]
fn pane_text_steps_stay_within_what_an_older_window_measured() {
    let mut scene = Scene::new();
    let chosen = |scene: &Scene| scene.screen.core.native_render_clients[&NATIVE].text_size(PANE);
    scene.choose(PaneTextSize::Larger);
    assert_eq!(chosen(&scene), None);
    for _ in 0..2 {
        scene.choose(PaneTextSize::Smaller);
        assert_eq!(chosen(&scene), Some(TextScale::COMPACT));
    }
    scene.choose(PaneTextSize::Larger);
    assert_eq!(chosen(&scene), Some(TextScale::NORMAL));
}

#[test]
fn pane_text_size_is_kept_while_the_window_measures_other_cells() {
    let mut scene = Scene::new();
    scene.accept_cells(0, every_cell());
    scene.choose(PaneTextSize::Larger);
    scene.settle();
    // The window zoomed so far out that every size has the same cell.
    scene.accept_cells(0, ScaledCells::measure(|_| CELL));
    scene.assert_normal();
    scene.accept_cells(0, every_cell());
    scene.fill(NATIVE, 'a');
    scene.settle();
    assert_eq!(scene.entry(0).1.scale, scale(110));
}

/// The status and compact bars take the tab bar's size, unless an entry names them.
#[test]
fn compact_bars_follow_the_tab_bar() {
    for name in ["status-bar", "compact-bar"] {
        let url = format!("yinz:{name}");
        let mut scene = builtin_scene(&url, caps::COMPACT_TAB_BAR | caps::PANE_TEXT_SCALES);
        assert!(scene.is_compact(PLUGIN), "{name}");
        scene.fill(NATIVE, 'a');
        scene.settle();
        let (_, entry) = scene.entry(0);
        assert_eq!((entry.scale, entry.bar), (TextScale::COMPACT, true));
        let aliases = [("tabs", "yinz:tab-bar"), ("bar", url.as_str())];
        let (normal, compact) = (PluginTextSize::NORMAL, PluginTextSize::COMPACT);
        for (sizes, is_compact) in [
            (vec![("tabs", normal)], false),
            (vec![("tabs", compact)], true),
            (vec![("bar", normal)], false),
            (vec![("tabs", compact), ("bar", normal)], false),
            (vec![("tabs", normal), ("bar", compact)], true),
            (vec![], true),
        ] {
            scene.configure(&sizes, &aliases);
            assert_eq!(scene.is_compact(PLUGIN), is_compact, "{name} {sizes:?}");
        }
        // Windows that do not place a bar's rows keep it normal.
        assert!(!builtin_scene(&url, 0).is_compact(PLUGIN), "{name}");
    }
}

/// Each title the window has: its owner's place, its own row and columns, and its text.
fn shown_titles(scene: &Scene) -> Vec<(PaneRect, (u16, u16, u16), String)> {
    let window = &scene.windows[0];
    let titles = window.titles.iter().flat_map(|titles| &titles.rows);
    titles
        .map(|title| {
            assert_eq!(title.width, title.cols * 2);
            let text = title.cells.iter().map(|cell| cell.text(&title.clusters));
            (
                window.viewer.geometry()[usize::from(title.pane)],
                (title.x, title.y, title.cols),
                text.collect(),
            )
        })
        .collect()
}

fn frames(scene: &mut Scene, style: yinz_types::input::options::PaneFrameStyle) {
    scene.tab().set_pane_frames(style);
    scene.settle();
}

#[test]
fn pane_titles_follow_the_tab_bar_in_every_frame_style() {
    use yinz_types::input::options::PaneFrameStyle;
    let aliases = [("tabs", "yinz:tab-bar")];
    for (style, corners) in [(PaneFrameStyle::Titles, 0), (PaneFrameStyle::Full, 1)] {
        let mut scene = Scene::offering(caps::PANE_TITLES);
        frames(&mut scene, style);
        let titles = shown_titles(&scene);
        assert_eq!(titles.len(), 2, "{style:?} {titles:?}");
        for (rect, (x, y, cols), text) in &titles {
            assert_eq!((*x, *y), (rect.x + corners, rect.y), "{style:?}");
            assert!(*cols + 2 * corners <= rect.cols && *cols + 2 * corners + 1 >= rect.cols);
            // It says what the frame's own title says.
            let viewer = &scene.windows[0].viewer;
            let start = usize::from(*y) * viewer.cols + usize::from(*x);
            let normal = &viewer.cells[start..start + usize::from(*cols)];
            let normal: String = normal.iter().map(|cell| cell.character()).collect();
            let words = |text: &str| text.trim_matches([' ', '─']).to_owned();
            assert_eq!(words(text), words(&normal), "{style:?}");
        }
        assert!(titles.iter().any(|(.., text)| text.contains("Pane #")));
        // Nothing changed: the window keeps them, and so does one more pass.
        scene.step();
        assert_eq!(shown_titles(&scene), titles);

        // A reload of the configuration changes them, and only for the tab bar's entry.
        let resize = |scene: &mut Scene, sizes: &[(&str, PluginTextSize)]| {
            scene.configure(sizes, &aliases);
            // The configuration of these tests has no frames.
            frames(scene, style);
            shown_titles(scene).len()
        };
        assert_eq!(resize(&mut scene, &[("tabs", PluginTextSize::NORMAL)]), 0);
        assert_eq!(resize(&mut scene, &[]), 2);
        // One row has no space for larger text.
        let large = PluginTextSize::from_name("150%").unwrap();
        assert_eq!(resize(&mut scene, &[("tabs", large)]), 0);

        // An older window gets none.
        let mut older = Scene::new();
        frames(&mut older, style);
        assert!(shown_titles(&older).is_empty());
    }
}

#[test]
fn pane_titles_name_the_floating_and_overlay_pane_that_owns_them() {
    for overlay in [false, true] {
        let mut scene = Scene::offering(caps::PANE_TITLES);
        frames(&mut scene, yinz_types::input::options::PaneFrameStyle::Full);
        let id = if overlay {
            super::super::overlays::open_overlay_plugin(
                &mut scene.screen,
                PluginId::new(8),
                TAB,
                super::super::overlays::popup_coordinates(),
            )
            .1
        } else {
            scene
                .tab()
                .new_floating_pane(terminal(30), None, None, false, true, None, None)
                .unwrap();
            terminal(30)
        };
        scene.settle();
        let (x, y, _, _) = pane_bounds(&mut scene.screen, id);
        let titles = shown_titles(&scene);
        let owned: Vec<_> = titles
            .iter()
            .filter(|(rect, ..)| (rect.x, rect.y) == (x, y))
            .collect();
        assert_eq!(owned.len(), 1, "{overlay} {titles:?}");
        let (_, place, _) = owned[0];
        assert_eq!((place.0, place.1), (x + 1, y));
    }
}

/// An expanded agent that a width limit narrows also hides the titles beside its column, where the
/// window would draw them. Its own title stays, and so does one of a pane above it.
#[test]
fn pane_titles_beside_an_expanded_agent_are_hidden_with_their_panes() {
    let size = Size {
        cols: 200,
        rows: 20,
    };
    for overlay in [false, true] {
        let mut scene = Scene::offering(caps::PANE_TITLES);
        scene.screen.set_client_size(NATIVE, size).unwrap();
        frames(&mut scene, yinz_types::input::options::PaneFrameStyle::Full);
        scene.tab().set_max_agent_width(80);
        let agent = terminal(30);
        let float = terminal(31);
        for (id, placement) in [
            (float, NewPanePlacement::Floating(None)),
            (
                agent,
                if overlay {
                    NewPanePlacement::Overlay(Default::default())
                } else {
                    NewPanePlacement::Floating(None)
                },
            ),
        ] {
            scene
                .tab()
                .new_pane(id, None, None, false, true, placement, Some(NATIVE), None)
                .unwrap();
        }
        let pane = scene.tab().get_pane_with_id_mut(agent).unwrap();
        pane.terminal_mut().unwrap().set_detected_agent(true);
        scene.settle();
        let before = shown_titles(&scene);
        assert_eq!(before.len(), 4, "overlay={overlay} {before:?}");

        scene.tab().toggle_pane_fullscreen(agent);
        scene.settle();
        let drawn = |scene: &mut Scene, id| {
            let geom = scene.tab().get_pane_with_id(id).unwrap().render_geom();
            (geom.x as u16, geom.y as u16, geom.cols.as_usize())
        };
        let (x, y, cols) = drawn(&mut scene, agent);
        assert_eq!((x, cols), (59, 82));
        let titles = shown_titles(&scene);
        let owners: Vec<_> = titles.iter().map(|(rect, ..)| (rect.x, rect.y)).collect();
        assert_eq!(owners, [(x, y)], "overlay={overlay} {titles:?}");

        if overlay {
            let (_, popup) = super::super::overlays::open_overlay_plugin(
                &mut scene.screen,
                PluginId::new(9),
                TAB,
                super::super::overlays::popup_coordinates(),
            );
            scene.settle();
            assert_eq!(drawn(&mut scene, agent), (x, y, cols));
            let (left, top, _) = drawn(&mut scene, popup);
            let titles = shown_titles(&scene);
            let owners: Vec<_> = titles.iter().map(|(rect, ..)| (rect.x, rect.y)).collect();
            assert_eq!(owners, [(x, y), (left, top)], "{titles:?}");
            scene.tab().close_pane(popup, false, None);
            scene.settle();
        }

        // They return with their panes.
        scene.tab().toggle_pane_fullscreen(agent);
        scene.settle();
        assert_eq!(shown_titles(&scene), before, "overlay={overlay}");
    }
}

#[test]
fn stack_headers_are_titles_of_the_visible_member() {
    let mut scene = Scene::offering(caps::PANE_TITLES);
    scene.screen.core.stacked_pane_list.set(true);
    for id in [20, 21] {
        scene
            .tab()
            .new_pane(
                terminal(id),
                None,
                None,
                false,
                true,
                NewPanePlacement::Stacked {
                    pane_id_to_stack_under: None,
                    borderless: None,
                },
                Some(NATIVE),
                None,
            )
            .unwrap();
    }
    scene.settle();
    assert!(scene.tab().has_stack_lists());
    let (x, y, _, _) = pane_bounds(&mut scene.screen, terminal(21));
    let titles = shown_titles(&scene);
    let stacked: Vec<_> = titles
        .iter()
        .filter(|(rect, ..)| (rect.x, rect.y) == (x, y))
        .collect();
    // One header for every member, each in a row of its own.
    assert!(stacked.len() >= 3, "{titles:?}");
    assert!(stacked.is_sorted_by(|a, b| a.1 .1 < b.1 .1), "{titles:?}");
}

#[test]
fn navigation_metadata_classifies_resolved_plugins_before_bar_layout_arrives() {
    for name in ["status-bar", "strider", "compact-bar", "tab-bar"] {
        let mut scene = builtin_scene(
            &format!("yinz:{name}"),
            caps::COMPACT_TAB_BAR | caps::NAVIGATION,
        );
        scene.fill(NATIVE, 'a');
        scene.settle();
        let token = scene.entry(0).1.token;
        assert_ne!(token, 0);
        let nav = scene.windows[0].navigation.as_ref().unwrap();
        assert!(nav.bars.is_empty());
        if matches!(name, "status-bar" | "strider") {
            assert_eq!(nav.non_navigation_plugins, [token]);
        } else {
            assert!(nav.non_navigation_plugins.is_empty());
        }
    }
}

#[test]
fn navigation_metadata_classifies_only_visible_floating_content() {
    let mut scene = builtin_scene("yinz:strider", caps::COMPACT_TAB_BAR | caps::NAVIGATION);
    add_pane_to_tab(&mut scene.screen, TAB, terminal(1), false);
    let state = scene
        .screen
        .core
        .native_render_clients
        .get_mut(&NATIVE)
        .unwrap();
    let redirect = yinz_types::keys::KeyWithModifier::new(yinz_types::keys::BareKey::Char('g'));
    state.shortcuts.redirects.push(redirect.clone());
    state.shortcuts.direct.push((
        yinz_types::keys::KeyWithModifier::new(yinz_types::keys::BareKey::Char('n')),
        yinz_types::structured_render::NavigationAction::NextTab,
    ));
    float(&mut scene);
    scene.plugin(NATIVE, "browser");
    scene.settle();
    let (rect, grid) = scene.entry(0);
    assert!(rect.floating() && rect.plugin_ui());
    assert_ne!(grid.token, 0);
    let nav = scene.windows[0].navigation.as_ref().unwrap();
    assert_eq!(nav.non_navigation_plugins, [grid.token]);
    assert!(nav.bars.is_empty());
    assert!(nav.shortcuts.is_empty());
    assert_eq!(nav.redirects, Some(vec![]));

    // A terminal can take focus without hiding the browser.
    add_pane_to_tab(&mut scene.screen, TAB, terminal(2), true);
    scene
        .tab()
        .focus_pane_with_id(terminal(2), false, false, NATIVE)
        .unwrap();
    scene.settle();
    let nav = scene.windows[0].navigation.as_ref().unwrap();
    assert_eq!(nav.non_navigation_plugins, [grid.token]);
    assert_eq!(nav.shortcuts.len(), 1);
    assert_eq!(nav.redirects, Some(vec![redirect]));

    scene.tab().hide_floating_panes();
    scene.settle();
    let window = &scene.windows[0];
    assert!(window
        .grids
        .panes
        .iter()
        .all(|pane| pane.token != grid.token));
    assert!(window
        .navigation
        .as_ref()
        .unwrap()
        .non_navigation_plugins
        .is_empty());
}

#[test]
fn navigation_metadata_stays_absent_for_unknown_focused_float() {
    let mut scene = Scene::offering(caps::NAVIGATION);
    assert!(scene.windows[0].navigation.is_some());
    float(&mut scene);
    assert!(scene.windows[0].navigation.is_none());
}

#[test]
fn navigation_metadata_binds_hits_to_rendered_grid_and_rejects_stale_positions() {
    use yinz_types::tab_bar::{BarLayout, TabHit};
    let mut scene = builtin_scene("yinz:tab-bar", caps::COMPACT_TAB_BAR | caps::NAVIGATION);
    new_tab(&mut scene.screen, 2, TabId::new(1));
    scene.screen.go_to_tab(TabNumber::new(1), NATIVE).unwrap();
    scene.settle();
    let size = scene.grid_size(NATIVE).unwrap();
    let mut asset = scene.frame(NATIVE, 'a', Some(size));
    let id = |index| {
        scene.screen.core.tabs[&TabId::new(index)]
            .agent_tab_incarnation()
            .to_owned()
    };
    let (active, target) = (id(0), id(1));
    asset.bar_layout = Some(BarLayout {
        size,
        quic_tooltip: true,
        active: active.clone(),
        group_order: Some(vec![active.clone(), target.clone()]),
        positions: vec![(0, active), (1, target.clone())],
        hits: vec![TabHit {
            row: 0,
            columns: 2..5,
            target: target.clone(),
        }],
    });
    scene.receive(vec![asset.clone()]);
    let token = scene.entry(0).1.token;
    let snapshot = scene.windows[0].navigation.as_ref().unwrap();
    assert!(snapshot.quic_tooltip);
    assert_eq!(snapshot.destination(token, 0, 2), Some(target.as_str()));
    assert_eq!(snapshot.destination(token, 0, 5), None);
    assert_eq!(snapshot.destination(token + 1, 0, 2), None);
    // With a focused floating browser the bar is still identifiable for
    // capture, but the window must not predict any input from this frame.
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:strider",
        &None,
        None,
        None,
    )
    .unwrap();
    scene
        .tab()
        .new_floating_pane(
            PaneId::Plugin(PluginId::new(8)),
            None,
            Some(Run::Plugin(run)),
            false,
            true,
            None,
            None,
        )
        .unwrap();
    scene.tab().show_floating_panes();
    scene.settle();
    let snapshot = scene.windows[0].navigation.as_ref().unwrap();
    assert_eq!(snapshot.non_navigation_plugins.len(), 1);
    assert_eq!(snapshot.bars, [(token, vec![])]);
    assert!(snapshot.shortcuts.is_empty());
    scene.tab().hide_floating_panes();
    scene.settle();
    let snapshot = scene.windows[0].navigation.as_ref().unwrap();
    assert_eq!(snapshot.destination(token, 0, 2), Some(target.as_str()));
    assert!(snapshot.non_navigation_plugins.is_empty());

    let mut stale = asset.clone();
    stale.client_size = Some((size.0 - 1, size.1));
    scene.receive(vec![stale]);
    assert!(scene.windows[0]
        .navigation
        .as_ref()
        .unwrap()
        .bars
        .is_empty());
    scene.receive(vec![asset.clone()]);
    assert_eq!(scene.windows[0].navigation.as_ref().unwrap().bars.len(), 1);
    asset.bar_layout.as_mut().unwrap().positions[1].1 = "retired".into();
    scene.receive(vec![asset]);
    let stale = scene.windows[0].navigation.as_ref().unwrap();
    assert!(!stale.quic_tooltip);
    assert!(stale.non_navigation_plugins.is_empty());
    assert!(stale.bars.is_empty());
}

#[test]
fn a_mouse_offset_over_scaled_text_is_in_the_panes_own_cells() {
    let mut scene = Scene::compact();
    let mut mouse = scene.at((3, 3), MouseEvent::new_buttonless_motion);
    mouse.dx += 2;
    mouse.dy += 5;
    let expected = yinz_types::pointer::PointerOffset::new((2, 5), COMPACT).unwrap();
    scene.screen.pane_mouse(NATIVE, mouse);
    assert_eq!(
        scene.screen.pointer_offset(NATIVE),
        Some((Some(PANE), expected))
    );
    scene.to_plugins.try_iter().for_each(drop);
    // Motion in pixels moves the offset and is no event for the plugin.
    mouse.dx -= 1;
    let motion = yinz_types::pointer::PixelMotion::Pane(mouse);
    scene.screen.pixel_motion(NATIVE, motion);
    let expected = yinz_types::pointer::PointerOffset::new((1, 5), COMPACT).unwrap();
    assert_eq!(
        scene.screen.pointer_offset(NATIVE),
        Some((Some(PANE), expected))
    );
    assert!(scene.to_plugins.try_iter().next().is_none());
}
