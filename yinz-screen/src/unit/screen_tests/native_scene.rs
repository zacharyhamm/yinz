//! Production round trips of the native scene: `Screen` renders, `serialize_native` encodes, and
//! a viewer here decodes each frame into a persistent cell grid, geometry and cursor, as the
//! native terminal does. Every step compares the result with an ANSI client of the same tab, so
//! stale cells, rects or cursors left by a transition fail the comparison.
use super::*;
use crate::screen::Notification;
use crate::tab::Tab;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use yinz_types::animation::Tween;
use yinz_types::input::actions::Action;
use yinz_types::input::context_menu::ContextMenu;
use yinz_types::internal_ids::{NotificationId, TabId};
use yinz_types::pane_size::Viewport;
use yinz_types::pointer::WantedMotion;
use yinz_types::render_negotiation::{self as caps, Offer, Request};
use yinz_types::structured_render::{
    decode, GeometryRecord, GraphicsRecord, PaneRect, ScaledCells, WireCell, PANE_FLOATING,
    PANE_FOCUSED, PANE_POPUP, PANE_UNDER_FLOATING,
};
use {yinz_types::data::ContextMenuContext, yinz_types::data::ContextMenuItem};

mod compact_panes;
mod pane_pan;
mod scrolled_pane;

const SIZE: Size = Size { cols: 80, rows: 20 };
const NATIVE: ClientId = ClientId::new(1);
const ANSI: ClientId = ClientId::new(2);
const SECOND_NATIVE: ClientId = ClientId::new(3);

/// What a native terminal keeps between frames.
struct Viewer {
    client: ClientId,
    cols: usize,
    rows: usize,
    cells: Vec<WireCell>,
    geometry: Option<GeometryRecord>,
    cursor: Option<(usize, usize)>,
    seq: Option<u64>,
    frames: usize,
    /// Live Kitty placements by (image id, placement id), as the cells they cover.
    placements: BTreeMap<(u64, u64), CellCover>,
    /// The cells each Sixel chunk of the last frame covers.
    sixels: Vec<CellCover>,
}

/// The cells an image covers, at the session's 8x16 cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CellCover {
    x: u32,
    y: u32,
    cols: u32,
    rows: u32,
}

impl CellCover {
    fn of(x: u32, y: u32, width: u32, height: u32) -> Self {
        CellCover {
            x,
            y,
            cols: width.div_ceil(GRAPHICS_CELL.width as u32),
            rows: height.div_ceil(GRAPHICS_CELL.height as u32),
        }
    }

    fn intersects(&self, rect: &PaneRect) -> bool {
        let (x, y) = (u32::from(rect.x), u32::from(rect.y));
        self.x < x + u32::from(rect.cols)
            && x < self.x + self.cols
            && self.y < y + u32::from(rect.rows)
            && y < self.y + self.rows
    }
}

impl Viewer {
    fn new(client: ClientId) -> Self {
        Viewer {
            client,
            cols: 0,
            rows: 0,
            cells: vec![],
            geometry: None,
            cursor: None,
            seq: None,
            frames: 0,
            placements: BTreeMap::new(),
            sixels: vec![],
        }
    }

    /// Apply graphics in wire order, deletions before the placements that follow them.
    fn apply_graphics(&mut self, records: &[GraphicsRecord], cleared: bool) {
        if cleared {
            self.placements.clear();
        }
        self.sixels.clear();
        for record in records {
            match record {
                GraphicsRecord::Clear => self.placements.clear(),
                GraphicsRecord::DeleteImage { id } => {
                    self.placements.retain(|(image, _), _| image != id)
                },
                GraphicsRecord::DeletePlacement {
                    image_id,
                    placement_id,
                } => {
                    self.placements.remove(&(*image_id, *placement_id));
                },
                GraphicsRecord::Placement {
                    image_id,
                    placement_id,
                    cell_x,
                    cell_y,
                    source_width,
                    source_height,
                    ..
                } => {
                    self.placements.insert(
                        (*image_id, *placement_id),
                        CellCover::of(*cell_x, *cell_y, *source_width, *source_height),
                    );
                },
                GraphicsRecord::SixelChunk {
                    cell_x,
                    cell_y,
                    pixel_width,
                    pixel_height,
                    ..
                } => self
                    .sixels
                    .push(CellCover::of(*cell_x, *cell_y, *pixel_width, *pixel_height)),
                _ => {},
            }
        }
    }

    fn covers(&self) -> Vec<CellCover> {
        self.placements.values().copied().collect()
    }

    fn apply(&mut self, bytes: &[u8]) {
        let view = decode(bytes).expect("a valid native frame");
        let header = *view.header();
        match self.seq {
            None => assert!(header.full_repaint(), "the first frame is a full repaint"),
            Some(seq) => assert_eq!(header.seq, seq + 1, "frames arrive in sequence"),
        }
        self.seq = Some(header.seq);
        let size = (header.cols as usize, header.rows as usize);
        if size != (self.cols, self.rows) {
            assert!(header.full_repaint(), "a new grid size is a full repaint");
            (self.cols, self.rows) = size;
        }
        if header.full_repaint() || header.clear() {
            self.cells = vec![WireCell::BLANK; self.cols * self.rows];
        }
        for shift in view.shifts().entries {
            shift.apply(&mut self.cells, self.cols, self.rows);
        }
        view.apply(&mut self.cells, self.cols, self.rows);
        self.apply_graphics(&view.graphics(), header.full_repaint() || header.clear());
        if let Some(geometry) = view.geometry() {
            self.geometry = Some(geometry);
        }
        let cursor = view.cursor();
        self.cursor = cursor
            .visible
            .then_some((cursor.x as usize, cursor.y as usize));
        self.frames += 1;
    }

    fn row(&self, y: usize) -> String {
        let mut text = String::new();
        let mut skip = 0;
        for cell in &self.cells[y * self.cols..(y + 1) * self.cols] {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            skip = cell.width.saturating_sub(1) as usize;
            text.push(cell.character());
        }
        text.trim_end().to_owned()
    }

    fn rows(&self) -> Vec<String> {
        (0..self.rows).map(|y| self.row(y)).collect()
    }

    /// The rows of `size` at `offset`: what the tab painted, without presentation gutters.
    fn content_rows(&self, (dx, dy): (usize, usize), size: Size) -> Vec<String> {
        (dy..dy + size.rows)
            .map(|y| {
                self.row(y)
                    .chars()
                    .skip(dx)
                    .take(size.cols)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn text(&self) -> String {
        self.rows().join("\n")
    }

    fn geometry(&self) -> &[PaneRect] {
        &self
            .geometry
            .as_ref()
            .expect("the viewer has geometry")
            .panes
    }

    fn popups(&self) -> Vec<PaneRect> {
        self.geometry()
            .iter()
            .filter(|rect| rect.popup())
            .copied()
            .collect()
    }

    fn focused_pane(&self) -> PaneRect {
        let focused: Vec<_> = self
            .geometry()
            .iter()
            .filter(|rect| rect.focused() && !rect.popup())
            .collect();
        assert_eq!(focused.len(), 1, "one focused pane: {:?}", self.geometry());
        *focused[0]
    }

    /// A visible cursor inside the focused pane's content, never left behind by a transition.
    fn assert_cursor_in_focused_pane(&self) {
        let (x, y) = self.cursor.expect("the cursor is visible");
        let pane = self.focused_pane();
        assert!(
            pane.content_contains(x as u16, y as u16),
            "cursor {:?} is outside the focused pane {pane:?}",
            (x, y)
        );
    }
}

/// The ANSI client's view, rendered from the very same frames.
struct AnsiView {
    client: ClientId,
    grid: Grid,
    /// The bytes received since the last `take_raw`.
    raw: String,
}

impl AnsiView {
    fn new(client: ClientId, size: Size) -> Self {
        AnsiView {
            client,
            grid: grid_for_render_snapshot(size),
            raw: String::new(),
        }
    }

    fn take_raw(&mut self) -> String {
        std::mem::take(&mut self.raw)
    }

    fn rows(&self) -> Vec<String> {
        self.grid
            .as_character_lines()
            .iter()
            .map(|line| {
                line.iter()
                    .map(|character| character.character)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }
}

fn render(
    screen: &mut Screen,
    receiver: &channels::Receiver<(ServerInstruction, ErrorContext)>,
    viewers: &mut [&mut Viewer],
    ansi: Option<&mut AnsiView>,
) {
    screen.render_to_clients().expect("TEST");
    drain(receiver, viewers, ansi);
    // A viewer that keeps up is never held back.
    for viewer in viewers {
        if let Some(seq) = viewer.seq {
            screen
                .acknowledge_native_frame(viewer.client, seq)
                .expect("TEST");
        }
    }
}

fn drain(
    receiver: &channels::Receiver<(ServerInstruction, ErrorContext)>,
    viewers: &mut [&mut Viewer],
    mut ansi: Option<&mut AnsiView>,
) {
    while let Ok((instruction, _)) = receiver.try_recv() {
        match instruction {
            ServerInstruction::RenderFrames(frames) => {
                for viewer in viewers.iter_mut() {
                    if let Some(bytes) = frames.get(&viewer.client) {
                        viewer.apply(bytes);
                    }
                }
            },
            ServerInstruction::Render(Some(mut rendered)) => {
                if let Some(ansi) = ansi.as_deref_mut()
                    && let Some(output) = rendered.remove(&ansi.client)
                {
                    take_snapshot_and_cursor_coordinates(&output, &mut ansi.grid);
                    ansi.raw.push_str(&output);
                }
            },
            _ => {},
        }
    }
}

fn negotiate(screen: &mut Screen, client: ClientId) {
    screen
        .negotiate_render(client, Request::Offer(Offer::reader(None)))
        .expect("TEST");
    assert!(screen.core.native_render_clients.contains_key(&client));
}

fn print(screen: &mut Screen, pane: u32, text: &str) {
    screen
        .get_active_tab_mut(NATIVE)
        .expect("TEST")
        .handle_pty_bytes(crate::TerminalId::new(pane), text.as_bytes().to_vec())
        .expect("TEST");
}

fn tab(screen: &mut Screen) -> &mut Tab {
    screen.get_active_tab_mut(NATIVE).expect("TEST")
}

fn terminal(pane: u32) -> PaneId {
    PaneId::Terminal(crate::TerminalId::new(pane))
}

/// A tab laid out by `layout` with terminals `1..=panes`, each printing `MARKER-<n>`.
fn screen_with_layout(
    size: Size,
    layout: TiledPaneLayout,
    panes: u32,
) -> (
    Screen,
    channels::Receiver<(ServerInstruction, ErrorContext)>,
) {
    let mut screen = create_non_mirrored_screen(size);
    let receiver = screen_wired_to_server(&mut screen);
    apply_test_layout(&mut screen, layout, panes);
    (screen, receiver)
}

fn apply_test_layout(screen: &mut Screen, layout: TiledPaneLayout, panes: u32) {
    screen
        .new_tab(TabId::new(0), (vec![], vec![]), None, Some(NATIVE))
        .expect("TEST");
    screen
        .apply_layout(
            layout,
            vec![],
            (1..=panes)
                .map(|pane| (crate::TerminalId::new(pane), None))
                .collect(),
            vec![],
            HashMap::new(),
            TabId::new(0),
            true,
            NATIVE,
            None,
        )
        .expect("TEST");
    for pane in 1..=panes {
        print(screen, pane, &format!("MARKER-{pane}"));
    }
}

fn side_by_side() -> TiledPaneLayout {
    TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![TiledPaneLayout::default(), TiledPaneLayout::default()],
        ..Default::default()
    }
}

/// Two side-by-side panes, a native client and an ANSI client of the same size, rendered once.
fn two_pane_scene() -> (
    Screen,
    channels::Receiver<(ServerInstruction, ErrorContext)>,
    Viewer,
    AnsiView,
) {
    let (mut screen, receiver) = screen_with_layout(SIZE, side_by_side(), 2);
    screen.add_client(ANSI).expect("TEST");
    screen.set_client_size(ANSI, SIZE).expect("TEST");
    negotiate(&mut screen, NATIVE);
    let mut viewer = Viewer::new(NATIVE);
    let mut ansi = AnsiView::new(ANSI, SIZE);
    drain(&receiver, &mut [&mut viewer], Some(&mut ansi));
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    (screen, receiver, viewer, ansi)
}

fn bounds(rect: &PaneRect) -> (u16, u16, u16, u16) {
    (rect.x, rect.y, rect.cols, rect.rows)
}

fn pane_bounds(screen: &mut Screen, pane: PaneId) -> (u16, u16, u16, u16) {
    let pane = tab(screen).get_pane_with_id(pane).expect("TEST");
    (
        pane.x() as u16,
        pane.y() as u16,
        pane.cols() as u16,
        pane.rows() as u16,
    )
}

fn marker_column(viewer: &Viewer, marker: &str) -> Option<usize> {
    viewer
        .rows()
        .iter()
        .find_map(|row| row.find(marker).map(|byte| row[..byte].chars().count()))
}

#[test]
fn native_scene_floating_layer_shows_and_hides_without_stale_cells() {
    let (mut screen, receiver, mut viewer, mut ansi) = two_pane_scene();
    assert_eq!(viewer.geometry().len(), 2);
    assert!(viewer
        .geometry()
        .iter()
        .all(|rect| rect.flags & (PANE_UNDER_FLOATING | PANE_FLOATING) == 0));
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();

    tab(&mut screen)
        .new_floating_pane(terminal(3), None, None, false, true, None, None)
        .expect("TEST");
    print(&mut screen, 3, "FLOAT-MARKER");
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    let geometry = viewer.geometry().to_vec();
    assert_eq!(geometry.len(), 3);
    assert_eq!(bounds(&geometry[2]), pane_bounds(&mut screen, terminal(3)));
    assert_ne!(geometry[2].flags & PANE_FLOATING, 0);
    assert_eq!(geometry[2].flags & PANE_UNDER_FLOATING, 0);
    for tiled in &geometry[..2] {
        assert_ne!(tiled.flags & PANE_UNDER_FLOATING, 0, "{tiled:?}");
    }
    assert!(viewer.text().contains("FLOAT-MARKER"));
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();
    assert_eq!(viewer.focused_pane(), geometry[2]);

    tab(&mut screen)
        .toggle_floating_panes(Some(NATIVE), None, None)
        .expect("TEST");
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert_eq!(viewer.geometry().len(), 2);
    assert!(viewer
        .geometry()
        .iter()
        .all(|rect| rect.flags & (PANE_UNDER_FLOATING | PANE_FLOATING) == 0));
    assert!(!viewer.text().contains("FLOAT-MARKER"), "{}", viewer.text());
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();
}

#[test]
fn native_scene_fullscreen_and_pane_moves_leave_no_stale_cells() {
    let (mut screen, receiver, mut viewer, mut ansi) = two_pane_scene();
    tab(&mut screen)
        .focus_pane_with_id(terminal(1), false, false, NATIVE)
        .expect("TEST");
    let before = viewer.geometry().to_vec();

    tab(&mut screen).toggle_active_pane_fullscreen(NATIVE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert_eq!(viewer.geometry().len(), 1);
    assert_eq!(
        bounds(&viewer.geometry()[0]),
        pane_bounds(&mut screen, terminal(1))
    );
    assert!(viewer.text().contains("MARKER-1"));
    assert!(!viewer.text().contains("MARKER-2"), "{}", viewer.text());
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();

    tab(&mut screen).toggle_active_pane_fullscreen(NATIVE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert_eq!(
        viewer.geometry().iter().map(bounds).collect::<Vec<_>>(),
        before.iter().map(bounds).collect::<Vec<_>>()
    );
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();

    let left = marker_column(&viewer, "MARKER-1").expect("TEST");
    let right = marker_column(&viewer, "MARKER-2").expect("TEST");
    assert!(left < right);
    tab(&mut screen).move_active_pane(NATIVE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert_eq!(marker_column(&viewer, "MARKER-1"), Some(right));
    assert_eq!(marker_column(&viewer, "MARKER-2"), Some(left));
    assert_eq!(viewer.text().matches("MARKER-1").count(), 1);
    assert_eq!(viewer.text().matches("MARKER-2").count(), 1);
    assert_eq!(
        bounds(&viewer.focused_pane()),
        pane_bounds(&mut screen, terminal(1)),
        "the focused rect moved with its pane"
    );
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();
}

#[test]
fn native_scene_collapsed_stack_titles_follow_focus() {
    let (mut screen, receiver) = screen_with_layout(SIZE, three_pane_stack(), 3);
    screen.add_client(ANSI).expect("TEST");
    screen.set_client_size(ANSI, SIZE).expect("TEST");
    negotiate(&mut screen, NATIVE);
    let mut viewer = Viewer::new(NATIVE);
    let mut ansi = AnsiView::new(ANSI, SIZE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));

    let titles = |viewer: &Viewer| viewer.geometry().iter().filter(|r| r.rows == 1).count();
    assert_eq!(viewer.geometry().len(), 3, "collapsed members have rects");
    assert_eq!(titles(&viewer), 2);
    assert_eq!(viewer.rows(), ansi.rows());
    let expanded = viewer.focused_pane();
    assert!(expanded.rows > 1);
    viewer.assert_cursor_in_focused_pane();

    let moved = tab(&mut screen).move_focus_down(NATIVE).expect("TEST")
        || tab(&mut screen).move_focus_up(NATIVE).expect("TEST");
    assert!(moved, "focus moves within the stack");
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert_eq!(viewer.geometry().len(), 3);
    assert_eq!(titles(&viewer), 2);
    let now_expanded = viewer.focused_pane();
    assert_ne!(bounds(&now_expanded), bounds(&expanded));
    assert!(now_expanded.rows > 1);
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();
}

#[test]
fn native_scene_palette_owns_the_cursor_and_closes_cleanly() {
    let (mut screen, receiver, mut viewer, mut ansi) = two_pane_scene();
    let pane_cursor_before = viewer.cursor;

    screen.toggle_command_palette(NATIVE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    let popups = viewer.popups();
    assert_eq!(popups.len(), 1, "{:?}", viewer.geometry());
    let palette = popups[0];
    assert_eq!(
        *viewer.geometry().last().unwrap(),
        palette,
        "the palette is on top"
    );
    assert_eq!(palette.flags, PANE_POPUP | PANE_FOCUSED);
    // The pane cursor gives way to the palette's own input caret, inside the palette.
    let (x, y) = viewer.cursor.expect("the palette caret is visible");
    assert!(palette.contains(x as u16, y as u16), "{:?}", (x, y));
    // The palette is this client's alone.
    assert_ne!(viewer.rows(), ansi.rows());

    screen.toggle_command_palette(NATIVE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert!(viewer.popups().is_empty());
    assert_eq!(viewer.rows(), ansi.rows(), "no palette cell survives");
    assert_eq!(viewer.cursor, pane_cursor_before);
    viewer.assert_cursor_in_focused_pane();
}

#[test]
fn native_scene_context_menu_is_a_popup_only_for_its_client() {
    let (mut screen, receiver, mut viewer, mut ansi) = two_pane_scene();
    screen.add_client(SECOND_NATIVE).expect("TEST");
    screen.set_client_size(SECOND_NATIVE, SIZE).expect("TEST");
    negotiate(&mut screen, SECOND_NATIVE);
    let mut other = Viewer::new(SECOND_NATIVE);
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    screen.menus.context_menu = ContextMenu::from_items(vec![
        ContextMenuItem::new("Copy", vec![Action::Copy]),
        ContextMenuItem::new("Close pane", vec![Action::CloseFocus]),
    ]);
    let request = screen.open_context_menu(
        ContextMenuContext {
            pane_id: terminal(1),
            click: (5, 3),
            ..Default::default()
        },
        NATIVE,
    );
    let items = screen.menus.context_menu.items().to_vec();
    screen.set_context_menu_items(request, items, Some(crate::PluginId::new(7)), NATIVE);
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    let surface = Viewport {
        x: 0,
        y: 0,
        cols: SIZE.cols,
        rows: SIZE.rows,
    };
    let (_, menu) = screen
        .menus
        .context_menu_cell_rect(NATIVE, surface)
        .expect("the menu is laid out");
    let popups = viewer.popups();
    assert_eq!(popups.len(), 1);
    assert_eq!(
        bounds(&popups[0]),
        (
            menu[0].x as u16,
            menu[0].y as u16,
            menu[0].cols as u16,
            menu[0].rows as u16
        )
    );
    assert_eq!(popups[0].flags, PANE_POPUP | PANE_FOCUSED);
    assert!(other.popups().is_empty(), "the other viewer has no menu");
    assert_eq!(other.rows(), ansi.rows());
    assert!(viewer.text().contains("Close pane"));

    screen.close_context_menu(NATIVE);
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    assert!(viewer.popups().is_empty());
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();
}

#[test]
fn native_scene_toasts_are_popups_at_their_revealed_cells_until_reaped() {
    let (mut screen, receiver, mut viewer, mut ansi) = two_pane_scene();
    let start = Instant::now();
    screen.core.pinned_now = Some(start);
    let mut notification = Notification::new(
        NotificationId::new(0),
        "build finished".to_owned(),
        None,
        None,
        start,
    );
    // Half slid in: the box has not painted its leading columns yet.
    notification.reveal = Tween::settled(0.5);
    notification.y_offset = Tween::settled(0.0);
    screen.notices.notifications.push(notification);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    let surface = Viewport {
        x: 0,
        y: 0,
        cols: SIZE.cols,
        rows: SIZE.rows,
    };
    let layout = screen.notification_layout(surface, start, NATIVE);
    assert_eq!(layout.len(), 1);
    assert!(
        layout[0].visible_cols < layout[0].width,
        "the toast is mid-slide"
    );
    let revealed = screen.notification_cell_rects(surface, start, NATIVE);
    let popups = viewer.popups();
    assert_eq!(
        popups.iter().map(bounds).collect::<Vec<_>>(),
        revealed
            .iter()
            .map(|rect| (
                rect.x as u16,
                rect.y as u16,
                rect.cols as u16,
                rect.rows as u16
            ))
            .collect::<Vec<_>>(),
        "only the revealed cells belong to the toast"
    );
    assert_eq!(popups[0].flags, PANE_POPUP, "a toast takes no input");
    // Toasts are session-wide: the ANSI client sees the very same cells.
    assert_eq!(viewer.rows(), ansi.rows());

    screen
        .dismiss_notification(NotificationId::new(0), start)
        .expect("TEST");
    let gone = start + Duration::from_secs(1);
    screen.core.pinned_now = Some(gone);
    screen.reap_settled_notifications(gone);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert!(viewer.popups().is_empty());
    assert!(!viewer.text().contains("build finished"));
    assert_eq!(viewer.rows(), ansi.rows());
    viewer.assert_cursor_in_focused_pane();
}

/// A window has no system notification to hand a pane's request to, so the session shows it.
#[test]
fn native_scene_shows_the_desktop_notifications_of_a_session_with_only_a_window() {
    let (mut screen, receiver) = screen_with_layout(SIZE, side_by_side(), 2);
    negotiate(&mut screen, NATIVE);
    let mut viewer = Viewer::new(NATIVE);
    render(&mut screen, &receiver, &mut [&mut viewer], None);

    screen.forward_desktop_notifications(
        vec![crate::panes::grid::PendingNotification::Osc9 {
            body: "build finished".to_owned(),
        }],
        crate::TerminalId::new(1),
    );
    // Past the slide of a toast, and before its timeout.
    screen.core.pinned_now = Some(Instant::now() + Duration::from_secs(1));
    render(&mut screen, &receiver, &mut [&mut viewer], None);
    assert!(
        viewer.text().contains("build finished"),
        "nothing in the window tells of the notification:\n{}",
        viewer.text()
    );
}

#[test]
fn native_scene_simultaneous_native_clients_keep_their_own_focus_offsets_and_cursors() {
    let large = Size {
        cols: 100,
        rows: 26,
    };
    let (mut screen, receiver) = screen_with_layout(large, side_by_side(), 2);
    screen.add_client(ANSI).expect("TEST");
    screen.set_client_size(ANSI, SIZE).expect("TEST");
    screen.add_client(SECOND_NATIVE).expect("TEST");
    screen.set_client_size(SECOND_NATIVE, SIZE).expect("TEST");
    screen.resize_to_clients().expect("TEST");
    negotiate(&mut screen, NATIVE);
    negotiate(&mut screen, SECOND_NATIVE);
    tab(&mut screen)
        .focus_pane_with_id(terminal(1), false, false, NATIVE)
        .expect("TEST");
    screen
        .get_active_tab_mut(SECOND_NATIVE)
        .expect("TEST")
        .focus_pane_with_id(terminal(2), false, false, SECOND_NATIVE)
        .expect("TEST");
    let mut large_viewer = Viewer::new(NATIVE);
    let mut small_viewer = Viewer::new(SECOND_NATIVE);
    let mut ansi = AnsiView::new(ANSI, SIZE);
    render(
        &mut screen,
        &receiver,
        &mut [&mut large_viewer, &mut small_viewer],
        Some(&mut ansi),
    );

    let offset = screen.core.client_presentations[&NATIVE].1.offset();
    assert_eq!(offset, (10, 3));
    assert_eq!(
        (large_viewer.cols, large_viewer.rows),
        (large.cols, large.rows)
    );
    assert_eq!(
        (small_viewer.cols, small_viewer.rows),
        (SIZE.cols, SIZE.rows)
    );
    // Both native grids carry the ANSI client's cells, the larger one centered.
    assert_eq!(small_viewer.rows(), ansi.rows());
    assert_eq!(large_viewer.content_rows(offset, SIZE), ansi.rows());
    // The same panes, offset for the larger viewer, each focused as its own client chose.
    let small = small_viewer.geometry().to_vec();
    let large_rects = large_viewer.geometry().to_vec();
    assert_eq!(small.len(), 2);
    for (small, large) in small.iter().zip(&large_rects) {
        assert_eq!(
            (large.x, large.y),
            (small.x + offset.0 as u16, small.y + offset.1 as u16)
        );
        assert_eq!((large.cols, large.rows), (small.cols, small.rows));
    }
    assert_eq!(
        bounds(&small_viewer.focused_pane()),
        pane_bounds(&mut screen, terminal(2))
    );
    let (x, y, cols, rows) = pane_bounds(&mut screen, terminal(1));
    assert_eq!(
        bounds(&large_viewer.focused_pane()),
        (x + offset.0 as u16, y + offset.1 as u16, cols, rows)
    );
    small_viewer.assert_cursor_in_focused_pane();
    large_viewer.assert_cursor_in_focused_pane();

    // One client's palette is a popup for that client alone.
    screen.toggle_command_palette(SECOND_NATIVE);
    render(
        &mut screen,
        &receiver,
        &mut [&mut large_viewer, &mut small_viewer],
        Some(&mut ansi),
    );
    assert_eq!(small_viewer.popups().len(), 1);
    assert!(large_viewer.popups().is_empty());
    assert_eq!(large_viewer.content_rows(offset, SIZE), ansi.rows());
    large_viewer.assert_cursor_in_focused_pane();
}

fn three_pane_stack() -> TiledPaneLayout {
    TiledPaneLayout {
        children_are_stacked: true,
        children: vec![
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    }
}

#[test]
fn native_scene_cropped_recipient_hides_its_cursor_until_it_fits() {
    let (mut screen, receiver) = screen_with_layout(SIZE, three_pane_stack(), 3);
    screen.add_client(ANSI).expect("TEST");
    screen.set_client_size(ANSI, SIZE).expect("TEST");
    negotiate(&mut screen, NATIVE);
    let mut viewer = Viewer::new(NATIVE);
    let mut ansi = AnsiView::new(ANSI, SIZE);
    // Expand the bottom member, so the cursor sits low in the tab.
    while tab(&mut screen).move_focus_down(NATIVE).expect("TEST") {}
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    let (_, cursor_y) = viewer.cursor.expect("TEST");
    viewer.assert_cursor_in_focused_pane();
    let scene = viewer.geometry().to_vec();
    let uncropped = viewer.rows();
    assert_eq!(uncropped, ansi.rows());

    // A three-pane stack cannot be laid out in two rows, so its panes keep their places and
    // the recipient is smaller than the scene it is sent: a refused reflow.
    let cropped = Size {
        cols: SIZE.cols,
        rows: 2,
    };
    assert!(
        cursor_y >= cropped.rows,
        "the cursor is below the cropped grid"
    );
    screen.core.client_sizes.insert(NATIVE, cropped);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert_eq!((viewer.cols, viewer.rows), (cropped.cols, cropped.rows));
    assert_eq!(
        viewer.cursor, None,
        "the cursor is past the recipient's grid"
    );
    assert_eq!(
        viewer.rows(),
        uncropped[..cropped.rows].to_vec(),
        "the same cells, cropped to the grid"
    );
    // The two title rows retain their positions. The expanded pane is below the wire viewport.
    assert_eq!(
        viewer.geometry().iter().map(bounds).collect::<Vec<_>>(),
        scene[..2].iter().map(bounds).collect::<Vec<_>>()
    );

    screen.core.client_sizes.insert(NATIVE, SIZE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    assert_eq!(viewer.rows(), ansi.rows());
    assert_eq!(viewer.cursor.map(|(_, y)| y), Some(cursor_y));
    viewer.assert_cursor_in_focused_pane();
}

#[test]
fn native_scene_reattach_and_late_negotiation_rebuild_geometry_and_cursor() {
    let (mut screen, receiver, mut viewer, mut ansi) = two_pane_scene();
    tab(&mut screen).toggle_active_pane_fullscreen(NATIVE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    tab(&mut screen).toggle_active_pane_fullscreen(NATIVE);
    render(&mut screen, &receiver, &mut [&mut viewer], Some(&mut ansi));
    let scene = viewer.geometry().to_vec();
    let cursor = viewer.cursor;

    // Reattach: the new attachment starts a fresh sequence with the complete scene.
    screen.remove_client(NATIVE).expect("TEST");
    screen.add_client(NATIVE).expect("TEST");
    screen.set_client_size(NATIVE, SIZE).expect("TEST");
    negotiate(&mut screen, NATIVE);
    let mut reattached = Viewer::new(NATIVE);
    render(
        &mut screen,
        &receiver,
        &mut [&mut reattached],
        Some(&mut ansi),
    );
    assert_eq!(reattached.geometry(), scene.as_slice());
    assert_eq!(reattached.rows(), ansi.rows());
    assert_eq!(reattached.cursor, cursor);
    reattached.assert_cursor_in_focused_pane();

    // A client that rendered ANSI frames first and negotiates later gets the cursor back.
    screen.add_client(SECOND_NATIVE).expect("TEST");
    screen.set_client_size(SECOND_NATIVE, SIZE).expect("TEST");
    render(
        &mut screen,
        &receiver,
        &mut [&mut reattached],
        Some(&mut ansi),
    );
    render(
        &mut screen,
        &receiver,
        &mut [&mut reattached],
        Some(&mut ansi),
    );
    negotiate(&mut screen, SECOND_NATIVE);
    let mut late = Viewer::new(SECOND_NATIVE);
    render(
        &mut screen,
        &receiver,
        &mut [&mut reattached, &mut late],
        Some(&mut ansi),
    );
    assert_eq!(late.geometry().len(), 2);
    assert_eq!(late.rows(), ansi.rows());
    late.assert_cursor_in_focused_pane();
}

/// The cell size every client of a graphics scene reports.
const GRAPHICS_CELL: SizeInPixels = SizeInPixels {
    width: 8,
    height: 16,
};

/// `two_pane_scene` plus a second native viewer. Before any image is printed, every client
/// reports an 8x16 cell and the ANSI client answers the Kitty and Sixel probes, as production
/// clients do: without a cell size no Sixel is composed and no image is cut, and an ANSI host
/// that never answered receives no graphics at all.
fn graphics_scene() -> (
    Screen,
    channels::Receiver<(ServerInstruction, ErrorContext)>,
    Viewer,
    Viewer,
    AnsiView,
) {
    let (mut screen, receiver, mut viewer, mut ansi) = two_pane_scene();
    screen.add_client(SECOND_NATIVE).expect("TEST");
    screen.set_client_size(SECOND_NATIVE, SIZE).expect("TEST");
    negotiate(&mut screen, SECOND_NATIVE);
    let mut other = Viewer::new(SECOND_NATIVE);
    for client in [NATIVE, ANSI, SECOND_NATIVE] {
        screen.update_pixel_dimensions(
            client,
            PixelDimensions {
                text_area_grid_size: None,
                character_cell_size: Some(GRAPHICS_CELL),
                text_area_size: None,
            },
        );
    }
    screen.update_sixel_support(ANSI, true).expect("TEST");
    screen.update_kitty_graphics_support(ANSI, true);
    assert_eq!(
        *screen.core.character_cell_size.borrow(),
        Some(GRAPHICS_CELL)
    );
    assert_eq!(
        screen.core.kitty_host_capabilities.borrow().get(&ANSI),
        Some(&true)
    );
    assert_eq!(
        screen.core.sixel_host_capabilities.borrow().get(&ANSI),
        Some(&true)
    );
    for client in [NATIVE, SECOND_NATIVE] {
        let features = screen.core.native_render_clients[&client]
            .agreement
            .features;
        assert_eq!(
            features & (caps::KITTY | caps::SIXEL),
            caps::KITTY | caps::SIXEL
        );
    }
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    ansi.take_raw();
    (screen, receiver, viewer, other, ansi)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Image {
    /// 32x32 pixels, 4 x 2 cells, placed without moving the cursor.
    Kitty,
    /// 32x36 pixels, 4 x 3 cells.
    Sixel,
}

fn image_bytes(image: Image) -> Vec<u8> {
    match image {
        Image::Kitty => yinz_terminal::panes::kitty_graphics::test_support::apc_b64(
            "a=T,f=24,s=32,v=32,i=1,C=1,q=2",
            &[0x80; 32 * 32 * 3],
        ),
        Image::Sixel => {
            format!("\u{1b}Pq#1;2;100;0;0#1{}\u{1b}\\", ["!32~"; 6].join("-")).into_bytes()
        },
    }
}

/// Print `image` with its top left at tab cell `(x, y)` of terminal `pane`.
fn print_image(screen: &mut Screen, pane: u32, (x, y): (usize, usize), image: Image) {
    let (content_x, content_y) = {
        let pane = tab(screen).get_pane_with_id(terminal(pane)).expect("TEST");
        (pane.get_content_x(), pane.get_content_y())
    };
    let mut bytes = format!("\u{1b}[{};{}H", y - content_y + 1, x - content_x + 1).into_bytes();
    bytes.extend(image_bytes(image));
    tab(screen)
        .handle_pty_bytes(crate::TerminalId::new(pane), bytes)
        .expect("TEST");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Popup {
    ContextMenu,
    Toast,
    Palette,
}

const TOAST_TEXT: &str = "build finished";

fn open_popup(screen: &mut Screen, popup: Popup, now: Instant) {
    match popup {
        Popup::ContextMenu => {
            screen.menus.context_menu = ContextMenu::from_items(vec![
                ContextMenuItem::new("Copy", vec![Action::Copy]),
                ContextMenuItem::new("Close pane", vec![Action::CloseFocus]),
            ]);
            let request = screen.open_context_menu(
                ContextMenuContext {
                    pane_id: terminal(1),
                    click: (5, 3),
                    ..Default::default()
                },
                NATIVE,
            );
            let items = screen.menus.context_menu.items().to_vec();
            screen.set_context_menu_items(request, items, Some(crate::PluginId::new(7)), NATIVE);
        },
        Popup::Toast => {
            screen.core.pinned_now = Some(now);
            let mut notification = Notification::new(
                NotificationId::new(0),
                TOAST_TEXT.to_owned(),
                None,
                None,
                now,
            );
            notification.reveal = Tween::settled(1.0);
            notification.y_offset = Tween::settled(0.0);
            screen.notices.notifications.push(notification);
        },
        Popup::Palette => screen.toggle_command_palette(NATIVE),
    }
}

fn close_popup(screen: &mut Screen, popup: Popup, now: Instant) {
    match popup {
        Popup::ContextMenu => {
            screen.close_context_menu(NATIVE);
        },
        Popup::Toast => {
            screen
                .dismiss_notification(NotificationId::new(0), now)
                .expect("TEST");
            let gone = now + Duration::from_secs(1);
            screen.core.pinned_now = Some(gone);
            screen.reap_settled_notifications(gone);
        },
        Popup::Palette => screen.toggle_command_palette(NATIVE),
    }
}

/// Where `popup` paints for the native client, learnt from a scene of its own.
fn popup_rect(popup: Popup, now: Instant) -> PaneRect {
    let (mut screen, receiver, mut viewer, mut other, mut ansi) = graphics_scene();
    open_popup(&mut screen, popup, now);
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    let popups = viewer.popups();
    assert_eq!(popups.len(), 1, "{popup:?}: {:?}", viewer.geometry());
    popups[0]
}

/// The terminal and tab cell for an image of 4 x 3 cells that `popup` partly covers.
fn anchor_under(screen: &mut Screen, popup: PaneRect) -> (u32, (usize, usize)) {
    let (x, y) = (
        usize::from(popup.x).saturating_sub(2),
        usize::from(popup.y).saturating_sub(1),
    );
    for pane in [1, 2] {
        let pane_ref = tab(screen).get_pane_with_id(terminal(pane)).expect("TEST");
        let (left, top) = (pane_ref.get_content_x(), pane_ref.get_content_y());
        let (cols, rows) = (pane_ref.get_content_columns(), pane_ref.get_content_rows());
        if (pane_ref.x()..pane_ref.x() + pane_ref.cols()).contains(&usize::from(popup.x)) {
            return (
                pane,
                (x.clamp(left, left + cols - 4), y.clamp(top, top + rows - 3)),
            );
        }
    }
    panic!("no pane under {popup:?}");
}

/// The host image ids `viewer` shows placements of.
fn placed_images(viewer: &Viewer) -> std::collections::BTreeSet<u64> {
    viewer.placements.keys().map(|(image, _)| *image).collect()
}

fn covers_of(viewer: &Viewer, images: &std::collections::BTreeSet<u64>) -> Vec<CellCover> {
    viewer
        .placements
        .iter()
        .filter(|((image, _), _)| images.contains(image))
        .map(|(_, cover)| *cover)
        .collect()
}

/// No placement of `images`, and no Sixel chunk of the last frame, shows through a popup.
fn assert_nothing_under_popups(
    viewer: &Viewer,
    images: &std::collections::BTreeSet<u64>,
    what: &str,
) {
    for popup in viewer.popups() {
        for cover in covers_of(viewer, images) {
            assert!(
                !cover.intersects(&popup),
                "{what}: placement {cover:?} shows through {popup:?}"
            );
        }
        for cover in &viewer.sixels {
            assert!(
                !cover.intersects(&popup),
                "{what}: Sixel {cover:?} shows through {popup:?}"
            );
        }
    }
}

/// A clean pane holds `image` where `popup` opens over part of it. The popup's client sees
/// none of the image through it, a native client without the popup keeps the image whole,
/// and closing the popup restores the image. Returns the ANSI bytes of the popup's frames.
fn popup_over_a_clean_image(popup: Popup, image: Image) -> String {
    let now = Instant::now();
    let rect = popup_rect(popup, now);
    let (mut screen, receiver, mut viewer, mut other, mut ansi) = graphics_scene();
    let (pane, anchor) = anchor_under(&mut screen, rect);
    print_image(&mut screen, pane, anchor, image);
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    // Positive controls: the image really reaches every client before the popup opens.
    let delivered = ansi.take_raw();
    let images = placed_images(&viewer);
    let before = covers_of(&viewer, &images);
    let other_before = other.covers();
    match image {
        Image::Kitty => {
            assert_eq!(before.len(), 1, "{popup:?}: {:?}", viewer.placements);
            assert!(
                before[0].intersects(&rect),
                "{popup:?}: {before:?} {rect:?}"
            );
            assert_eq!(other_before, before);
            assert!(
                delivered.contains("\u{1b}_G"),
                "the ANSI host gets the Kitty image"
            );
        },
        Image::Sixel => {
            assert!(
                viewer.sixels.iter().any(|cover| cover.intersects(&rect)),
                "{popup:?}: {:?} {rect:?}",
                viewer.sixels
            );
            assert_eq!(other.sixels, viewer.sixels);
            assert!(
                delivered.contains("\u{1b}P"),
                "the ANSI host gets the Sixel"
            );
        },
    }

    open_popup(&mut screen, popup, now);
    if popup == Popup::Toast {
        // Half slid in, then fully revealed: the clean pane is cut at each step.
        screen.notices.notifications[0].reveal = Tween::settled(0.5);
        render(
            &mut screen,
            &receiver,
            &mut [&mut viewer, &mut other],
            Some(&mut ansi),
        );
        assert_nothing_under_popups(&viewer, &images, "half-revealed toast");
        screen.notices.notifications[0].reveal = Tween::settled(1.0);
    }
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    let popups = viewer.popups();
    assert!(
        popups.iter().any(|shown| bounds(shown) == bounds(&rect)),
        "{popup:?}: {popups:?}"
    );
    assert_nothing_under_popups(&viewer, &images, &format!("{popup:?}"));
    if image == Image::Kitty {
        assert!(
            !covers_of(&viewer, &images).is_empty(),
            "{popup:?}: the uncovered part of the image stays placed"
        );
    }
    if other.popups().is_empty() {
        assert_eq!(other.covers(), other_before, "{popup:?}: the other viewer");
    } else {
        assert_nothing_under_popups(&other, &images, &format!("{popup:?} (other viewer)"));
    }
    let during = ansi.take_raw();

    close_popup(&mut screen, popup, now);
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    assert!(viewer.popups().is_empty());
    if image == Image::Kitty {
        // A popup that repaints the pane on closing may re-send the image under a new id.
        assert_eq!(
            viewer.covers(),
            before,
            "{popup:?}: closing restores the image: {:?}",
            viewer.placements
        );
    }
    during
}

#[test]
fn native_graphics_context_menu_cuts_a_clean_kitty_placement_until_it_closes() {
    popup_over_a_clean_image(Popup::ContextMenu, Image::Kitty);
}

#[test]
fn native_graphics_toast_and_palette_cut_a_clean_kitty_placement_until_they_close() {
    popup_over_a_clean_image(Popup::Toast, Image::Kitty);
    popup_over_a_clean_image(Popup::Palette, Image::Kitty);
}

#[test]
fn native_graphics_clean_sixel_under_a_new_toast_or_menu_is_cut_and_not_re_emitted() {
    for popup in [Popup::Toast, Popup::ContextMenu] {
        let during = popup_over_a_clean_image(popup, Image::Sixel);
        // Sixel and Kitty capable ANSI hosts get no image drawn over the popup.
        assert!(!during.contains("\u{1b}P"), "{popup:?}: {during:?}");
        assert!(!during.contains("\u{1b}_G"), "{popup:?}: {during:?}");
    }
    // The native frame writes the popup's cells, which cut the client's earlier Sixel.
    let now = Instant::now();
    let (mut screen, receiver, mut viewer, mut other, mut ansi) = graphics_scene();
    open_popup(&mut screen, Popup::Toast, now);
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    assert!(viewer.text().contains(TOAST_TEXT));
}

#[test]
fn native_graphics_ansi_receives_pane_images_after_reporting() {
    let (mut screen, receiver, mut viewer, mut other, mut ansi) = graphics_scene();
    print_image(&mut screen, 1, (2, 2), Image::Kitty);
    print_image(&mut screen, 1, (2, 6), Image::Sixel);
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    let first = ansi.take_raw();
    assert!(
        first.contains("\u{1b}_Ga=T") || first.contains("\u{1b}_Ga=t"),
        "{first:?}"
    );
    assert!(first.contains("\u{1b}P"), "{first:?}");
    // A forced re-render re-sends the inline Sixel; the Kitty image stays resident.
    tab(&mut screen).set_force_render();
    render(
        &mut screen,
        &receiver,
        &mut [&mut viewer, &mut other],
        Some(&mut ansi),
    );
    let again = ansi.take_raw();
    assert!(again.contains("\u{1b}P"), "{again:?}");
    assert_eq!(viewer.placements.len(), 1);
    assert!(!viewer.sixels.is_empty());
}

#[test]
fn pane_grid_fallback_target_and_user_input_follow_live_replacement() {
    use yinz_types::{mouse::MouseEvent, position::Position, structured_render::PaneMouse};
    let mut screen = create_non_mirrored_screen(SIZE);
    let rx = screen_wired_to_server(&mut screen);
    let (tx, writes) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    apply_test_layout(&mut screen, side_by_side(), 2);
    let (tx, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    enable_grid(&mut screen, NATIVE);
    let repaint = |s: &mut Screen| {
        grid_frame(s, &rx, NATIVE)(MouseEvent::new_left_press_event(Position::new(5, 5)))
    };
    let notifications = || {
        plugins
            .try_iter()
            .filter_map(|(i, _)| match i {
                PluginInstruction::UserInput {
                    client_id: NATIVE,
                    action: Action::MouseEvent { event },
                    terminal_id: None,
                    cli_client_id: None,
                } => Some(event),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let a = repaint(&mut screen);
    screen.pane_mouse(NATIVE, PaneMouse { token: 0, ..a });
    assert!(notifications().is_empty());
    assert!(screen.replace_pane(
        terminal(8),
        None,
        None,
        None,
        yinz_bus::pty::ReplacedPane::Suppress,
        ClientTabIndexOrPaneId::PaneId(terminal(1)),
        &mut None
    ));
    screen.pane_mouse(NATIVE, a);
    print(&mut screen, 8, "\x1b[?1002h\x1b[?1006h");
    let b = repaint(&mut screen);
    assert_eq!(a.event, b.event);
    assert_ne!(a.token, b.token);
    screen.pane_mouse(NATIVE, a);
    assert!(notifications().is_empty());
    writes.try_iter().for_each(drop);
    let next = Position::new(5, 6);
    for event in [
        MouseEvent::new_left_motion_event(next),
        MouseEvent::new_left_release_event(next),
    ] {
        screen.pane_mouse(NATIVE, PaneMouse { event, ..b });
    }
    assert!(notifications().is_empty());
    assert!(writes.try_iter().next().is_none());
    screen.pane_mouse(NATIVE, b);
    assert_eq!(notifications(), [b.event]);
    assert!(writes.try_iter().any(|(msg, _)| matches!(msg, PtyWriteInstruction::Write(_, id, _) if id == crate::TerminalId::new(8))));
    let motion = MouseEvent::new_buttonless_motion(b.event.position);
    let fresh = repaint(&mut screen);
    screen.pane_mouse(
        NATIVE,
        PaneMouse {
            event: motion,
            ..fresh
        },
    );
    assert_eq!(notifications(), [motion]);
    screen.negotiate_render(NATIVE, Request::Withdraw).unwrap();
    screen.pane_mouse(NATIVE, fresh);
    assert!(notifications().is_empty());
}

fn enable_grid(screen: &mut Screen, client: ClientId) {
    enable_grid_with(screen, client, 0);
}

fn enable_grid_with(screen: &mut Screen, client: ClientId, features: u32) {
    screen.set_client_size(client, SIZE).unwrap();
    let mut offer = Offer::reader(None);
    offer.features |= caps::PANE_GRIDS | caps::PANE_TEXT_SCALES | features;
    screen
        .negotiate_render(client, Request::Offer(offer))
        .unwrap();
}

fn grid_frame(
    screen: &mut Screen,
    rx: &channels::Receiver<(ServerInstruction, ErrorContext)>,
    client: ClientId,
) -> impl Fn(MouseEvent) -> yinz_types::structured_render::PaneMouse + use<> {
    screen.force_client_repaint(client);
    screen.render_to_clients().unwrap();
    let mut latest = None;
    for (message, _) in rx.try_iter() {
        let ServerInstruction::RenderFrames(frames) = message else {
            continue;
        };
        for (recipient, bytes) in frames {
            let view = decode(&bytes).unwrap();
            screen
                .acknowledge_native_frame(recipient, view.header().seq)
                .unwrap();
            if recipient == client
                && let (Some(geometry), Some(grids)) = (view.geometry(), view.pane_grids)
            {
                latest = Some((geometry, grids));
            }
        }
    }
    let (geometry, grids) = latest.unwrap();
    move |event| yinz_types::structured_render::PaneMouse {
        epoch: grids.metrics.epoch,
        revision: grids.metrics.revision,
        token: grids.target(
            &geometry,
            event.position.column() as u16,
            event.position.line() as u16,
        ),
        dx: 0,
        dy: 0,
        event,
    }
}

#[test]
fn pane_grid_repaints_keep_both_mouse_targets_live() {
    let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
    enable_grid(&mut screen, NATIVE);
    // Read a fresh grid at every row. A reader that forgets to acknowledge
    // its frames exhausts its window partway through the sweep.
    for row in 1..SIZE.rows - 1 {
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        let target = |column| {
            frame(MouseEvent::new_left_press_event(Position::new(
                row as i32, column,
            )))
            .token
        };
        let (left, right) = (target(5), target(60));
        assert_ne!(left, 0, "left pane on row {row}");
        assert_ne!(right, 0, "right pane on row {row}");
        assert_ne!(left, right, "two distinct panes on row {row}");
    }
}

#[test]
fn pane_grid_resize_owner_and_stale_release() {
    for repaint in [false, true] {
        let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
        screen.add_client(SECOND_NATIVE).unwrap();
        tab(&mut screen).set_pane_frames(yinz_types::input::options::PaneFrameStyle::Full);
        enable_grid(&mut screen, NATIVE);
        enable_grid(&mut screen, SECOND_NATIVE);
        let a = grid_frame(&mut screen, &rx, NATIVE);
        let b = grid_frame(&mut screen, &rx, SECOND_NATIVE);
        let border = Position::new(6, 39);
        let dest = Position::new(6, 51);
        let press = a(MouseEvent::new_left_press_with_ctrl_event(border));
        screen.pane_mouse(NATIVE, press);
        assert!(tab(&mut screen).layout_drag_owned_by_other(SECOND_NATIVE));
        let (tx, plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let before = tab(&mut screen).native_geometry(NATIVE);
        screen.pane_mouse(SECOND_NATIVE, b(MouseEvent::new_left_press_event(dest)));
        screen.pane_mouse(SECOND_NATIVE, b(MouseEvent::new_buttonless_motion(dest)));
        screen.pane_mouse(SECOND_NATIVE, b(MouseEvent::new_left_release_event(dest)));
        assert!(!plugins
            .try_iter()
            .any(|(msg, _)| matches!(msg, PluginInstruction::UserInput { .. })));
        assert!(tab(&mut screen).layout_drag_owned_by_other(SECOND_NATIVE));
        assert_eq!(before, tab(&mut screen).native_geometry(NATIVE));
        screen.pane_mouse(NATIVE, a(MouseEvent::new_left_motion_with_ctrl_event(dest)));
        let resized = tab(&mut screen).native_geometry(NATIVE);
        assert_ne!(before, resized);
        if repaint {
            let _ = grid_frame(&mut screen, &rx, NATIVE);
        }
        screen.pane_mouse(
            NATIVE,
            a(MouseEvent::new_left_release_with_ctrl_event(dest)),
        );
        assert!(!tab(&mut screen).layout_drag_owned_by_other(SECOND_NATIVE));
        let fresh = grid_frame(&mut screen, &rx, NATIVE);
        screen.pane_mouse(NATIVE, fresh(MouseEvent::new_buttonless_motion(border)));
        assert_eq!(resized, tab(&mut screen).native_geometry(NATIVE));
        let edge = resized.panes.iter().min_by_key(|r| r.x).unwrap().cols - 1;
        screen.pane_mouse(
            NATIVE,
            fresh(MouseEvent::new_left_press_with_ctrl_event(Position::new(
                6, edge,
            ))),
        );
        assert!(tab(&mut screen).layout_drag_owned_by_other(SECOND_NATIVE));
        screen.pane_mouse(
            NATIVE,
            a(MouseEvent::new_left_release_with_ctrl_event(dest)),
        );
        assert!(tab(&mut screen).layout_drag_owned_by_other(SECOND_NATIVE));
        screen.negotiate_render(NATIVE, Request::Withdraw).unwrap();
        assert!(!tab(&mut screen).layout_drag_owned_by_other(SECOND_NATIVE));
    }
}

#[test]
fn pane_grid_pane_tab_rename_rejects_delayed_click() {
    let mut screen = create_non_mirrored_screen(SIZE);
    let rx = screen_wired_to_server(&mut screen);
    let (tx, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let mut strip = super::pane_tab_layouts::strip(0);
    for (slot, label) in strip.tabs.iter_mut().zip(["A", "B", "C"]) {
        slot.label = label.into();
    }
    let run = super::pane_tab_layouts::plugin_run(&strip.tabs[0]);
    let plugin = yinz_types::internal_ids::PluginId::new(7);
    let id = PaneId::Plugin(plugin);
    let tab_id = TabId::new(0);
    screen
        .new_tab(tab_id, (vec![], vec![]), None, Some(NATIVE))
        .unwrap();
    screen
        .apply_layout(
            TiledPaneLayout {
                run: Some(Run::Plugin(run.clone())),
                ..Default::default()
            },
            vec![],
            vec![],
            vec![],
            [(run, vec![plugin])].into(),
            tab_id,
            true,
            NATIVE,
            None,
        )
        .unwrap();
    let t = tab(&mut screen);
    t.set_pane_frames(yinz_types::input::options::PaneFrameStyle::Full);
    let info = t.mount_pane_tabs(id, strip, 0, NATIVE).unwrap();
    enable_grid(&mut screen, NATIVE);
    let frame = grid_frame(&mut screen, &rx, NATIVE);
    let pane = tab(&mut screen).get_pane_with_id(id).unwrap();
    let click = |col| {
        MouseEvent::new_left_press_event(Position::new(
            pane.get_content_y() as i32 - 1,
            (pane.get_content_x() + col) as u16,
        ))
    };
    let delayed = frame(click(5));
    let on_b = click(9);
    tab(&mut screen).rename_pane(b"Alpha".to_vec(), id).unwrap();
    screen.pane_mouse(NATIVE, delayed);
    let fresh = grid_frame(&mut screen, &rx, NATIVE);
    assert_ne!(fresh(on_b).epoch, delayed.epoch);
    screen.pane_mouse(NATIVE, delayed);
    assert!(!plugins
        .try_iter()
        .any(|(msg, _)| matches!(msg, PluginInstruction::UserInput { .. })));
    assert_eq!(tab(&mut screen).pane_tabs_info(info.id).unwrap().active, 0);
    screen.pane_mouse(NATIVE, fresh(on_b));
    assert_eq!(tab(&mut screen).pane_tabs_info(info.id).unwrap().active, 1);
}

#[test]
fn pane_grid_peer_resize_allows_pane_tab_click() {
    for negotiated in [false, true] {
        let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
        let (tx, _plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        screen.add_client(SECOND_NATIVE).unwrap();
        let t = tab(&mut screen);
        t.set_pane_frames(yinz_types::input::options::PaneFrameStyle::Full);
        t.focus_pane_with_id(terminal(1), false, false, SECOND_NATIVE)
            .unwrap();
        let info = t
            .mount_pane_tabs(terminal(2), super::pane_tab_layouts::strip(0), 0, NATIVE)
            .unwrap();
        let pane = t.get_pane_with_id(terminal(2)).unwrap();
        let cells = yinz_panes::pane_tabs::bar_cells(
            &info,
            Default::default(),
            false,
            pane.get_content_columns(),
        );
        let second = cells
            .iter()
            .find(|cell| cell.target == yinz_types::tab_bar::TabTarget::Tab(1))
            .unwrap();
        let click = MouseEvent::new_left_press_event(Position::new(
            pane.get_content_y() as i32 - 1,
            (pane.get_content_x() + second.x) as u16,
        ));
        if negotiated {
            enable_grid(&mut screen, NATIVE);
        }
        enable_grid(&mut screen, SECOND_NATIVE);
        let owner = grid_frame(&mut screen, &rx, SECOND_NATIVE);
        screen.pane_mouse(
            SECOND_NATIVE,
            owner(MouseEvent::new_left_press_with_ctrl_event(Position::new(
                6, 39,
            ))),
        );
        assert!(tab(&mut screen).layout_drag_owned_by_other(NATIVE));
        if negotiated {
            let frame = grid_frame(&mut screen, &rx, NATIVE);
            screen.pane_mouse(NATIVE, frame(click));
        } else {
            screen.handle_mouse_event(click, NATIVE);
        }
        assert_eq!(tab(&mut screen).pane_tabs_info(info.id).unwrap().active, 1);
        assert!(tab(&mut screen).layout_drag_owned_by_other(NATIVE));
        let owner = grid_frame(&mut screen, &rx, SECOND_NATIVE);
        screen.pane_mouse(
            SECOND_NATIVE,
            owner(MouseEvent::new_left_release_event(click.position)),
        );
        assert!(!tab(&mut screen).layout_drag_owned_by_other(NATIVE));
    }
}

#[test]
fn pane_grid_palette_releases_capture_during_peer_resize() {
    let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
    screen.add_client(SECOND_NATIVE).unwrap();
    tab(&mut screen).set_pane_frames(yinz_types::input::options::PaneFrameStyle::Full);
    enable_grid(&mut screen, NATIVE);
    enable_grid(&mut screen, SECOND_NATIVE);
    let owner = grid_frame(&mut screen, &rx, SECOND_NATIVE);
    screen.pane_mouse(
        SECOND_NATIVE,
        owner(MouseEvent::new_left_press_with_ctrl_event(Position::new(
            6, 39,
        ))),
    );
    assert!(tab(&mut screen).layout_drag_owned_by_other(NATIVE));

    for close_first in [false, true] {
        screen.toggle_command_palette(NATIVE);
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        let point = Position::new(3, 30);
        let press = frame(MouseEvent::new_left_press_event(point));
        assert_eq!(press.token, 0);
        screen.pane_mouse(NATIVE, press);
        assert!(screen.palette.palette_captures_mouse(NATIVE));
        if close_first {
            screen.toggle_command_palette(NATIVE);
        }
        screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_release_event(point)));
        assert!(!screen.palette.palette_captures_mouse(NATIVE));
        if !close_first {
            screen.toggle_command_palette(NATIVE);
        }
        assert!(!screen.palette.palette_captures_mouse(NATIVE));
        assert!(tab(&mut screen).layout_drag_owned_by_other(NATIVE));
    }
}

#[test]
fn pane_grid_toast_activates_during_peer_resize() {
    let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
    screen.add_client(SECOND_NATIVE).unwrap();
    tab(&mut screen).set_pane_frames(yinz_types::input::options::PaneFrameStyle::Full);
    enable_grid(&mut screen, NATIVE);
    enable_grid(&mut screen, SECOND_NATIVE);
    let owner = grid_frame(&mut screen, &rx, SECOND_NATIVE);
    screen.pane_mouse(
        SECOND_NATIVE,
        owner(MouseEvent::new_left_press_with_ctrl_event(Position::new(
            6, 39,
        ))),
    );
    assert!(tab(&mut screen).layout_drag_owned_by_other(NATIVE));

    let target = if screen.get_active_pane_id(&NATIVE) == Some(terminal(1)) {
        terminal(2)
    } else {
        terminal(1)
    };
    open_popup(&mut screen, Popup::Toast, Instant::now());
    screen.notices.notifications[0].pane_id = Some(target);
    let frame = grid_frame(&mut screen, &rx, NATIVE);
    let point = Position::new(2, 74);
    screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_press_event(point)));
    assert_eq!(screen.get_active_pane_id(&NATIVE), Some(target));
    assert!(screen.notices.notification_mouse_captures.contains(&NATIVE));
    screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_release_event(point)));
    assert!(!screen.notices.notification_mouse_captures.contains(&NATIVE));
    assert!(tab(&mut screen).layout_drag_owned_by_other(NATIVE));
}

#[test]
fn pane_grid_click_through_release_after_focus_change() {
    let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
    enable_grid(&mut screen, NATIVE);
    let t = tab(&mut screen);
    t.update_focus_follows_mouse(false);
    t.update_mouse_click_through(true);
    t.focus_pane_with_id(terminal(1), false, false, NATIVE)
        .unwrap();
    for (x, id) in [(60, 2), (10, 1)] {
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        let point = Position::new(5, x);
        screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_press_event(point)));
        assert_eq!(
            tab(&mut screen).selecting_with_mouse_in_pane().get(&NATIVE),
            Some(&terminal(id))
        );
        screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_release_event(point)));
        assert!(tab(&mut screen).selecting_with_mouse_in_pane().is_empty());
    }
}

#[test]
fn pane_grid_toast_passes_selection_and_activation_does_not_capture_next_input() {
    for activate in [false, true] {
        let mut screen = create_non_mirrored_screen(SIZE);
        let rx = screen_wired_to_server(&mut screen);
        let (tx, writes) = channels::unbounded();
        screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
        new_tab(&mut screen, 1, TabId::new(0));
        if activate {
            print(&mut screen, 1, "\x1b[?1002h\x1b[?1006h");
            new_tab(&mut screen, 2, TabId::new(1));
        }
        enable_grid(&mut screen, NATIVE);
        let now = Instant::now();
        open_popup(&mut screen, Popup::Toast, now);
        if activate {
            screen.notices.notifications[0].pane_id = Some(terminal(1));
        }
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        let point = Position::new(2, 74);
        let press = frame(MouseEvent::new_left_press_event(point));
        assert_eq!(press.token, 0);
        screen.pane_mouse(NATIVE, press);
        if activate {
            assert_eq!(screen.get_active_pane_id(&NATIVE), Some(terminal(1)));
            assert!(screen.notices.notification_mouse_captures.contains(&NATIVE));
        } else {
            assert_eq!(
                tab(&mut screen).selecting_with_mouse_in_pane().get(&NATIVE),
                Some(&terminal(1))
            );
        }
        screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_release_event(point)));
        assert!(tab(&mut screen).selecting_with_mouse_in_pane().is_empty());
        assert!(!screen.notices.notification_mouse_captures.contains(&NATIVE));
        if !activate {
            print(&mut screen, 1, "\x1b[?1002h\x1b[?1006h");
        }
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        let point = if activate { Position::new(7, 7) } else { point };
        writes.try_iter().for_each(drop);
        for event in [
            MouseEvent::new_scroll_up_event(point),
            MouseEvent::new_left_press_event(point),
        ] {
            screen.pane_mouse(NATIVE, frame(event));
            assert!(writes.try_iter().any(|(msg,_)|matches!(msg,PtyWriteInstruction::Write(_,id,_) if id == crate::TerminalId::new(1))));
        }
    }
}

fn assert_terminal_release(
    writes: &channels::Receiver<(PtyWriteInstruction, ErrorContext)>,
    terminal_id: u32,
    button: u8,
    count: usize,
) -> Vec<Vec<u8>> {
    let reports: Vec<_> = writes
        .try_iter()
        .filter_map(|(msg, _)| {
            if let PtyWriteInstruction::Write(bytes, recipient, _) = msg {
                assert_eq!(recipient, crate::TerminalId::new(terminal_id));
                Some(bytes)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(reports.len(), count);
    assert!(reports[0].starts_with(format!("\x1b[<{button};").as_bytes()));
    let mut expected = reports[0].clone();
    assert_eq!(expected.pop(), Some(b'M'));
    expected.push(b'm');
    assert_eq!(reports.last(), Some(&expected));
    reports
}

#[test]
fn pane_grid_tab_switch_finishes_press_only_on_source() {
    let mut screen = create_non_mirrored_screen(SIZE);
    let rx = screen_wired_to_server(&mut screen);
    let (tx, writes) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    for (index, id) in [1, 2].into_iter().enumerate() {
        new_tab(&mut screen, id, TabId::new(index));
        print(&mut screen, id, "\x1b[?1002h\x1b[?1006h");
    }
    enable_grid(&mut screen, NATIVE);
    let source = grid_frame(&mut screen, &rx, NATIVE);
    writes.try_iter().for_each(drop);
    let point = Position::new(5, 5);
    screen.pane_mouse(NATIVE, source(MouseEvent::new_left_press_event(point)));
    screen.switch_tab_prev(None, false, NATIVE).unwrap();
    assert_eq!(screen.get_active_pane_id(&NATIVE), Some(terminal(1)));
    let destination = grid_frame(&mut screen, &rx, NATIVE);
    let (tx, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.pane_mouse(
        NATIVE,
        destination(MouseEvent::new_left_release_event(point)),
    );
    assert_terminal_release(&writes, 2, 0, 2);
    assert!(plugins
        .try_iter()
        .all(|(msg, _)| !matches!(msg, PluginInstruction::UserInput { .. })));
}

#[test]
fn pane_grid_same_tab_focus_change_keeps_terminal_press_on_source() {
    let mut screen = create_non_mirrored_screen(SIZE);
    let rx = screen_wired_to_server(&mut screen);
    let (tx, writes) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    new_tab(&mut screen, 1, TabId::new(0));
    print(&mut screen, 1, "\x1b[?1002h\x1b[?1006h");
    enable_grid(&mut screen, NATIVE);
    let source = grid_frame(&mut screen, &rx, NATIVE);
    writes.try_iter().for_each(drop);
    screen.pane_mouse(
        NATIVE,
        source(MouseEvent::new_left_press_event(Position::new(5, 5))),
    );
    tab(&mut screen)
        .new_floating_pane(terminal(2), None, None, false, true, None, None)
        .unwrap();
    print(&mut screen, 2, "\x1b[?1002h\x1b[?1006h");
    let destination = grid_frame(&mut screen, &rx, NATIVE);
    assert_eq!(screen.get_active_pane_id(&NATIVE), Some(terminal(2)));
    let pane = tab(&mut screen).get_pane_with_id(terminal(2)).unwrap();
    let point = Position::new(
        pane.get_content_y() as i32 + 1,
        pane.get_content_x() as u16 + 1,
    );
    let (tx, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.pane_mouse(
        NATIVE,
        destination(MouseEvent::new_left_motion_event(point)),
    );
    let release = destination(MouseEvent::new_left_release_event(point));
    screen.pane_mouse(NATIVE, release);
    screen.pane_mouse(NATIVE, release);
    assert_terminal_release(&writes, 1, 0, 2);
    assert!(plugins
        .try_iter()
        .all(|(msg, _)| !matches!(msg, PluginInstruction::UserInput { .. })));
}

#[test]
fn pane_grid_disconnect_finishes_terminal_press_before_reattach() {
    let mut screen = create_non_mirrored_screen(SIZE);
    let rx = screen_wired_to_server(&mut screen);
    let (tx, writes) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(SECOND_NATIVE).unwrap();
    print(&mut screen, 1, "\x1b[?1002h\x1b[?1006h");
    enable_grid(&mut screen, NATIVE);
    let frame = grid_frame(&mut screen, &rx, NATIVE);
    writes.try_iter().for_each(drop);
    let point = Position::new(5, 5);
    screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_press_event(point)));
    screen.remove_client(NATIVE).unwrap();
    assert_eq!(screen.get_active_pane_id(&SECOND_NATIVE), Some(terminal(1)));
    assert_terminal_release(&writes, 1, 0, 2);

    let next = ClientId::new(4);
    screen.add_client(next).unwrap();
    enable_grid(&mut screen, next);
    let fresh = grid_frame(&mut screen, &rx, next);
    screen.pane_mouse(next, fresh(MouseEvent::new_left_release_event(point)));
    assert!(writes
        .try_iter()
        .all(|(msg, _)| !matches!(msg, PtyWriteInstruction::Write(..))));
}

#[test]
fn pane_grid_palette_and_alt_finish_terminal_press_once() {
    let mut screen = create_non_mirrored_screen(SIZE);
    let rx = screen_wired_to_server(&mut screen);
    let (tx, writes) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    new_tab(&mut screen, 1, TabId::new(0));
    print(&mut screen, 1, "\x1b[?1002h\x1b[?1006h");
    enable_grid(&mut screen, NATIVE);
    let point = Position::new(5, 5);
    for (palette, alt) in [(true, false), (false, true), (false, false)] {
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        writes.try_iter().for_each(drop);
        screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_press_event(point)));
        if palette {
            screen.toggle_command_palette(NATIVE);
        }
        let fresh = grid_frame(&mut screen, &rx, NATIVE);
        let mut release = fresh(MouseEvent::new_left_release_event(point));
        assert_eq!(screen.palette.command_palette_is_open(NATIVE), palette);
        release.event.alt = alt;
        assert_ne!(release.token, 0);
        screen.pane_mouse(NATIVE, release);
        screen.pane_mouse(NATIVE, release);
        assert_terminal_release(&writes, 1, 0, 2);
        if palette {
            screen.toggle_command_palette(NATIVE);
        }
    }
}

#[test]
fn pane_grid_interrupted_terminal_release_stays_at_the_press() {
    for (peer_drag, repaint) in [(false, false), (false, true), (true, false)] {
        let mut screen = create_non_mirrored_screen(SIZE);
        let rx = screen_wired_to_server(&mut screen);
        let (tx, writes) = channels::unbounded();
        screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
        apply_test_layout(&mut screen, side_by_side(), 2);
        screen.add_client(SECOND_NATIVE).unwrap();
        tab(&mut screen).set_pane_frames(yinz_types::input::options::PaneFrameStyle::Full);
        let id = if screen.get_active_pane_id(&NATIVE) == Some(terminal(1)) {
            1
        } else {
            2
        };
        print(&mut screen, id, "\x1b[?1002h\x1b[?1006h");
        enable_grid(&mut screen, NATIVE);
        enable_grid(&mut screen, SECOND_NATIVE);
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        let peer = grid_frame(&mut screen, &rx, SECOND_NATIVE);
        writes.try_iter().for_each(drop);
        let point = Position::new(5, if id == 1 { 5 } else { 45 });
        screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_press_event(point)));
        if peer_drag {
            screen.pane_mouse(
                SECOND_NATIVE,
                peer(MouseEvent::new_left_press_with_ctrl_event(Position::new(
                    6, 39,
                ))),
            );
        } else {
            open_popup(&mut screen, Popup::Toast, Instant::now());
        }
        if repaint {
            let _ = grid_frame(&mut screen, &rx, NATIVE);
        }
        let release = frame(MouseEvent::new_left_release_event(Position::new(7, 8)));
        screen.pane_mouse(NATIVE, release);
        screen.pane_mouse(NATIVE, release);
        assert_eq!(
            tab(&mut screen).layout_drag_owned_by_other(NATIVE),
            peer_drag
        );
        assert_terminal_release(&writes, id, 0, 2);
    }
}

#[test]
fn pane_grid_zoom_releases_only_the_reporting_terminal_once() {
    for (change_focus, scroll) in [(false, false), (true, false), (false, true)] {
        let mut screen = create_non_mirrored_screen(SIZE);
        let rx = screen_wired_to_server(&mut screen);
        let (tx, writes) = channels::unbounded();
        screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
        new_tab(&mut screen, 1, TabId::new(0));
        print(&mut screen, 1, "\x1b[?1002h\x1b[?1006h");
        enable_grid(&mut screen, NATIVE);
        screen.update_pixel_dimensions(NATIVE, grid_dimensions(8));
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        writes.try_iter().for_each(drop);
        screen.pane_mouse(
            NATIVE,
            frame(MouseEvent::new_left_press_event(Position::new(5, 5))),
        );
        if scroll {
            let mut wheel = MouseEvent::new_scroll_up_event(Position::new(6, 6));
            wheel.left = true;
            screen.pane_mouse(NATIVE, frame(wheel));
        }
        if change_focus {
            tab(&mut screen)
                .new_floating_pane(terminal(2), None, None, false, true, None, None)
                .unwrap();
            print(&mut screen, 2, "\x1b[?1002h\x1b[?1006h");
            assert_eq!(
                tab(&mut screen).get_active_pane_id(NATIVE),
                Some(terminal(2))
            );
        }
        screen.update_pixel_dimensions(NATIVE, grid_dimensions(9));
        screen.update_pixel_dimensions(NATIVE, grid_dimensions(10));
        let reports = assert_terminal_release(&writes, 1, 0, if scroll { 3 } else { 2 });
        if scroll {
            assert!(reports[1].starts_with(b"\x1b[<64;"));
        }
    }
}

fn grid_dimensions(width: usize) -> PixelDimensions {
    PixelDimensions {
        character_cell_size: Some(SizeInPixels { width, height: 16 }),
        ..Default::default()
    }
}

fn accept_grid_metrics(screen: &mut Screen, epoch: u64, revision: u64, width: u16) {
    assert!(screen
        .core
        .native_render_clients
        .get_mut(&NATIVE)
        .unwrap()
        .accept_metrics(
            yinz_types::structured_render::PaneMetrics {
                epoch,
                revision,
                normal: (width, 16),
                scaled: ScaledCells::compact((width - 2, 13))
            },
            grid_dimensions(width.into()).character_cell_size,
        ));
}

#[test]
fn pane_grid_right_release_before_and_after_zoom_echo() {
    for after_echo in [false, true] {
        let mut screen = create_non_mirrored_screen(SIZE);
        let rx = screen_wired_to_server(&mut screen);
        let (tx, writes) = channels::unbounded();
        screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
        new_tab(&mut screen, 1, TabId::new(0));
        print(&mut screen, 1, "\x1b[?1002h\x1b[?1006h");
        enable_grid(&mut screen, NATIVE);
        screen.update_pixel_dimensions(NATIVE, grid_dimensions(8));
        let point = Position::new(5, 5);
        let press = MouseEvent::new_right_press_event(point);
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        accept_grid_metrics(&mut screen, frame(press).epoch, 1, 8);
        let frame = grid_frame(&mut screen, &rx, NATIVE);
        writes.try_iter().for_each(drop);
        screen.pane_mouse(NATIVE, frame(press));
        if after_echo {
            screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_press_event(point)));
            screen.pane_mouse(NATIVE, frame(MouseEvent::new_left_release_event(point)));
        }
        screen.update_pixel_dimensions(NATIVE, grid_dimensions(9));
        assert_terminal_release(&writes, 1, 2, if after_echo { 4 } else { 2 });
        // Before the echo, dx 8 cannot be sent. After it, the release must not double up.
        accept_grid_metrics(&mut screen, frame(press).epoch, 2, 9);
        let fresh = grid_frame(&mut screen, &rx, NATIVE);
        if after_echo {
            let mut release = fresh(MouseEvent::new_right_release_event(point));
            release.dx = 8;
            screen.pane_mouse(NATIVE, release);
        }
        assert!(writes
            .try_iter()
            .all(|(msg, _)| !matches!(msg, PtyWriteInstruction::Write(..))));
    }
}

#[test]
fn pane_grid_rejected_release_offset_cancels_selection() {
    let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
    enable_grid(&mut screen, NATIVE);
    tab(&mut screen).update_mouse_click_through(true);
    screen.update_pixel_dimensions(NATIVE, grid_dimensions(8));
    let point = Position::new(5, 5);
    let press = MouseEvent::new_left_press_event(point);
    let frame = grid_frame(&mut screen, &rx, NATIVE);
    accept_grid_metrics(&mut screen, frame(press).epoch, 1, 8);
    let frame = grid_frame(&mut screen, &rx, NATIVE);
    screen.pane_mouse(NATIVE, frame(press));
    assert!(tab(&mut screen)
        .selecting_with_mouse_in_pane()
        .contains_key(&NATIVE));
    let mut release = frame(MouseEvent::new_left_release_event(point));
    release.dy = 16;
    screen.pane_mouse(NATIVE, release);
    assert!(tab(&mut screen).selecting_with_mouse_in_pane().is_empty());
    assert!(!screen.core.grid_press_epochs.contains_key(&NATIVE));
}

#[test]
fn pane_grid_zoom_cancels_selection_before_echo() {
    let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
    enable_grid(&mut screen, NATIVE);
    tab(&mut screen).update_mouse_click_through(true);
    screen.update_pixel_dimensions(NATIVE, grid_dimensions(8));
    let frame = grid_frame(&mut screen, &rx, NATIVE);
    let press = MouseEvent::new_left_press_event(Position::new(5, 5));
    accept_grid_metrics(&mut screen, frame(press).epoch, 1, 8);
    let frame = grid_frame(&mut screen, &rx, NATIVE);
    screen.pane_mouse(NATIVE, frame(press));
    assert_eq!(
        tab(&mut screen).selecting_with_mouse_in_pane().get(&NATIVE),
        Some(&terminal(1))
    );
    screen.update_pixel_dimensions(NATIVE, grid_dimensions(9));
    // No button-up arrives: dx 8 cannot be represented against the old echo.
    assert!(tab(&mut screen).selecting_with_mouse_in_pane().is_empty());
    accept_grid_metrics(&mut screen, frame(press).epoch, 2, 9);
    let fresh = grid_frame(&mut screen, &rx, NATIVE);
    screen.pane_mouse(
        NATIVE,
        fresh(MouseEvent::new_left_press_event(Position::new(5, 60))),
    );
    assert_eq!(
        tab(&mut screen).selecting_with_mouse_in_pane().get(&NATIVE),
        Some(&terminal(2))
    );
}

#[test]
fn pane_grid_move_owner_and_interruption() {
    for kind in ["floating", "overlay"] {
        for end in ["before", "after", "withdraw"] {
            let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
            screen.add_client(SECOND_NATIVE).unwrap();
            tab(&mut screen).set_pane_frames(yinz_types::input::options::PaneFrameStyle::Full);
            let id = if kind == "floating" {
                tab(&mut screen)
                    .new_floating_pane(terminal(3), None, None, false, true, None, None)
                    .unwrap();
                terminal(3)
            } else {
                super::overlays::open_overlay_plugin(
                    &mut screen,
                    yinz_types::internal_ids::PluginId::new(7),
                    TabId::new(0),
                    super::overlays::popup_coordinates(),
                )
                .1
            };
            for client in [NATIVE, SECOND_NATIVE] {
                enable_grid(&mut screen, client);
            }
            let (x, y, _, _) = pane_bounds(&mut screen, id);
            let start = Position::new(y as i32, x + 3);
            let dest = Position::new(y as i32, x + 4);
            let far = Position::new(y as i32 + 2, x + 10);
            let a = grid_frame(&mut screen, &rx, NATIVE);
            let b = grid_frame(&mut screen, &rx, SECOND_NATIVE);
            screen.pane_mouse(NATIVE, a(MouseEvent::new_left_press_event(start)));
            assert!(
                tab(&mut screen).layout_drag_owned_by_other(SECOND_NATIVE),
                "{kind}"
            );
            let before = tab(&mut screen).native_geometry(NATIVE);
            let (tx, plugins) = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
            for event in [
                MouseEvent::new_left_press_event(far),
                MouseEvent::new_left_motion_event(far),
                MouseEvent::new_left_release_event(far),
            ] {
                screen.pane_mouse(SECOND_NATIVE, b(event));
            }
            assert!(!plugins
                .try_iter()
                .any(|(msg, _)| matches!(msg, PluginInstruction::UserInput { .. })));
            assert_eq!(before, tab(&mut screen).native_geometry(NATIVE));
            screen.pane_mouse(NATIVE, a(MouseEvent::new_left_motion_event(dest)));
            assert!(
                plugins
                    .try_iter()
                    .any(|(msg, _)| matches!(msg, PluginInstruction::UserInput { .. })),
                "motion rejected {kind}"
            );
            let moved = tab(&mut screen).native_geometry(NATIVE);
            assert_ne!(before, moved, "{kind}");
            if end == "withdraw" {
                screen.negotiate_render(NATIVE, Request::Withdraw).unwrap();
            } else {
                if end == "after" {
                    let _ = grid_frame(&mut screen, &rx, NATIVE);
                }
                screen.pane_mouse(NATIVE, a(MouseEvent::new_left_release_event(far)));
            }
            assert!(!tab(&mut screen).layout_drag_owned_by_other(SECOND_NATIVE));
            assert_eq!(moved, tab(&mut screen).native_geometry(NATIVE));
            let fresh = grid_frame(&mut screen, &rx, SECOND_NATIVE);
            screen.pane_mouse(SECOND_NATIVE, fresh(MouseEvent::new_left_press_event(dest)));
            assert!(
                tab(&mut screen).layout_drag_owned_by_other(NATIVE),
                "{kind} {end}"
            );
        }
    }
}

/// The requests for pixel motion sent to `NATIVE` since the last call.
fn pixel_motion_requests(
    rx: &channels::Receiver<(ServerInstruction, ErrorContext)>,
) -> Vec<WantedMotion> {
    rx.try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::SetPixelMotion(NATIVE, wanted) => Some(wanted),
            _ => None,
        })
        .collect()
}

#[test]
fn pixel_mouse_motion_is_wanted_over_a_pane_that_asked_for_it() {
    use yinz_types::position::Position;
    let (mut screen, rx) = screen_with_layout(SIZE, side_by_side(), 2);
    screen.set_client_size(NATIVE, SIZE).unwrap();
    let right = SIZE.cols - 5;
    let hover = |screen: &mut Screen, column: usize| {
        let event = MouseEvent::new_buttonless_motion(Position::new(5, column as u16));
        screen.handle_mouse_event(event, NATIVE);
        pixel_motion_requests(&rx)
    };
    assert!(hover(&mut screen, 5).is_empty());
    print(&mut screen, 1, "\x1b[?1003;1006;1016h");
    // The program asks while the pointer rests there.
    screen.render_to_clients().unwrap();
    assert_eq!(pixel_motion_requests(&rx), [WantedMotion::Pixels]);
    assert!(hover(&mut screen, 6).is_empty(), "told once");
    assert_eq!(hover(&mut screen, right), [WantedMotion::PerCell]);
    assert_eq!(hover(&mut screen, 5), [WantedMotion::Pixels]);
    // A drag belongs to the pane it began in.
    let at = |column: usize| Position::new(5, column as u16);
    screen.handle_mouse_event(MouseEvent::new_left_press_event(at(5)), NATIVE);
    screen.handle_mouse_event(MouseEvent::new_left_motion_event(at(right)), NATIVE);
    assert!(pixel_motion_requests(&rx).is_empty());
    screen.handle_mouse_event(MouseEvent::new_left_release_event(at(right)), NATIVE);
    assert_eq!(pixel_motion_requests(&rx), [WantedMotion::PerCell]);
    hover(&mut screen, 5);
    screen.pointer_left(NATIVE);
    assert_eq!(pixel_motion_requests(&rx), [WantedMotion::PerCell]);
    hover(&mut screen, 5);
    print(&mut screen, 1, "\x1b[?1016l");
    screen.render_to_clients().unwrap();
    assert_eq!(pixel_motion_requests(&rx), [WantedMotion::PerCell]);
}

type Received<T> = channels::Receiver<(T, ErrorContext)>;

/// Two panes side by side, where the program in the focused left one tracks the mouse in pixels.
/// Returns what the server, the programs and the plugins get.
fn pixel_mouse_screen() -> (
    Screen,
    Received<ServerInstruction>,
    Received<PtyWriteInstruction>,
    Received<PluginInstruction>,
) {
    let mut screen = create_non_mirrored_screen(SIZE);
    let rx = screen_wired_to_server(&mut screen);
    let (tx, writes) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    apply_test_layout(&mut screen, side_by_side(), 2);
    screen.set_client_size(NATIVE, SIZE).unwrap();
    let (tx, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.update_pixel_dimensions(NATIVE, grid_dimensions(8));
    // A program gets hover reports while its pane has the focus.
    tab(&mut screen)
        .focus_pane_with_id(terminal(1), false, false, NATIVE)
        .unwrap();
    print(&mut screen, 1, "\x1b[?1003;1006;1016h");
    screen.render_to_clients().unwrap();
    (screen, rx, writes, plugins)
}

fn mouse_reports(
    writes: &channels::Receiver<(PtyWriteInstruction, ErrorContext)>,
) -> Vec<(yinz_types::internal_ids::TerminalId, String)> {
    writes
        .try_iter()
        .filter_map(|(message, _)| match message {
            PtyWriteInstruction::Write(bytes, id, _) => {
                Some((id, String::from_utf8(bytes).unwrap()))
            },
            _ => None,
        })
        .collect()
}

#[test]
fn pixel_mouse_motion_reaches_only_the_program_that_asked_for_it() {
    use yinz_types::pointer::{PixelMotion, PointerOffset};
    use yinz_types::position::Position;
    let (mut screen, rx, writes, plugins) = pixel_mouse_screen();
    let event = MouseEvent::new_buttonless_motion(Position::new(5, 5));
    let offset = |dx| PointerOffset::new((dx, 3), (8, 16)).unwrap();
    let motion = |event, dx| PixelMotion::Cell {
        event,
        offset: offset(dx),
    };
    let (x, y) = {
        let pane = tab(&mut screen).get_pane_with_id(terminal(1)).unwrap();
        (pane.get_content_x(), pane.get_content_y())
    };
    let report = |dx: usize| {
        let (x, y) = ((5 - x) * 8 + dx + 1, (5 - y) * 16 + 3 + 1);
        vec![(crate::TerminalId::new(1), format!("\x1b[<35;{x};{y}M"))]
    };
    mouse_reports(&writes);
    screen.expect_pointer_offset(NATIVE, event, offset(1));
    screen.handle_mouse_event(event, NATIVE);
    assert_eq!(screen.pointer_offset(NATIVE), Some((None, offset(1))));
    assert_eq!(mouse_reports(&writes), report(1));
    screen.render_to_clients().unwrap();
    plugins.try_iter().for_each(drop);
    rx.try_iter().for_each(drop);

    for dx in 2..6 {
        screen.pixel_motion(NATIVE, motion(event, dx));
        assert_eq!(screen.pointer_offset(NATIVE), Some((None, offset(dx))));
        assert_eq!(mouse_reports(&writes), report(dx.into()));
    }
    // Only motion can stay inside a cell.
    let press = MouseEvent::new_left_press_event(event.position);
    screen.pixel_motion(NATIVE, motion(press, 7));
    assert!(mouse_reports(&writes).is_empty());
    assert!(plugins.try_iter().next().is_none());
    assert!(rx.try_iter().next().is_none());

    // The request ends, and motion that was already on its way is not reported.
    print(&mut screen, 1, "\x1b[?1006h");
    screen.pixel_motion(NATIVE, motion(event, 2));
    assert!(mouse_reports(&writes).is_empty());
    assert_eq!(pixel_motion_requests(&rx), [WantedMotion::PerCell]);
    // An event without an offset does not keep the one of an earlier cell.
    let next = MouseEvent::new_buttonless_motion(Position::new(5, 6));
    screen.handle_mouse_event(next, NATIVE);
    assert_eq!(screen.pointer_offset(NATIVE), None);
}

#[test]
fn a_pixel_mouse_drag_in_the_left_gutter_stays_at_the_left_edge() {
    use yinz_types::pointer::{PixelMotion, PointerOffset};
    use yinz_types::position::Position;
    let (mut screen, _rx, writes, _plugins) = pixel_mouse_screen();
    let large = Size {
        cols: 100,
        rows: 26,
    };
    screen.set_client_size(NATIVE, large).unwrap();
    screen.add_client(ANSI).unwrap();
    screen.set_client_size(ANSI, SIZE).unwrap();
    screen.resize_to_clients().unwrap();
    screen.render_to_clients().unwrap();
    let (x, y) = screen.core.client_presentations[&NATIVE].1.offset();
    assert_eq!((x, y), (10, 3));
    let pane = tab(&mut screen).get_pane_with_id(terminal(1)).unwrap();
    assert_eq!(pane.get_content_x(), 0);
    let row = y + pane.get_content_y() + 2;
    let at = |column: usize| Position::new(row as i32, column as u16);
    let offset = |dx| PointerOffset::new((dx, 3), (8, 16)).unwrap();
    let mut send = |event, dx| {
        screen.expect_pointer_offset(NATIVE, event, offset(dx));
        screen.handle_mouse_event(event, NATIVE);
    };
    mouse_reports(&writes);
    send(MouseEvent::new_left_press_event(at(x)), 5);
    let report = |button: u8, x: usize, end| {
        vec![(
            crate::TerminalId::new(1),
            format!("\x1b[<{button};{x};36{end}"),
        )]
    };
    assert_eq!(mouse_reports(&writes), report(0, 6, 'M'));
    for column in [x - 1, x - 2] {
        let held = MouseEvent::new_left_motion_event(at(column));
        send(held, 5);
        assert_eq!(mouse_reports(&writes), report(32, 1, 'M'));
    }
    send(MouseEvent::new_left_release_event(at(x - 2)), 5);
    assert_eq!(mouse_reports(&writes), report(0, 1, 'm'));

    // The same holds for motion inside a cell of the gutter.
    send(MouseEvent::new_left_press_event(at(x)), 5);
    let held = MouseEvent::new_left_motion_event(at(x - 1));
    send(held, 5);
    mouse_reports(&writes);
    screen.pixel_motion(
        NATIVE,
        PixelMotion::Cell {
            event: held,
            offset: offset(6),
        },
    );
    assert_eq!(mouse_reports(&writes), report(32, 1, 'M'));
}

#[test]
fn pixel_mouse_motion_stops_at_an_overlay() {
    use yinz_types::pointer::{PixelMotion, PointerOffset};
    use yinz_types::position::Position;
    for popup in [Popup::ContextMenu, Popup::Palette] {
        let (mut screen, rx, writes, _plugins) = pixel_mouse_screen();
        let event = MouseEvent::new_buttonless_motion(Position::new(5, 5));
        let motion = PixelMotion::Cell {
            event,
            offset: PointerOffset::new((1, 3), (8, 16)).unwrap(),
        };
        screen.handle_mouse_event(event, NATIVE);
        mouse_reports(&writes);
        pixel_motion_requests(&rx);
        screen.pixel_motion(NATIVE, motion);
        assert_eq!(mouse_reports(&writes).len(), 1);
        open_popup(&mut screen, popup, Instant::now());
        screen.pixel_motion(NATIVE, motion);
        assert!(mouse_reports(&writes).is_empty());
        assert_eq!(pixel_motion_requests(&rx), [WantedMotion::PerCell]);
    }
}

#[test]
fn mouse_drags_past_the_grid_repeat_only_for_a_text_selection() {
    use yinz_types::pointer::{PixelMotion, PointerOffset};
    use yinz_types::position::Position;
    let mut screen = create_non_mirrored_screen(SIZE);
    let rx = screen_wired_to_server(&mut screen);
    let (tx, writes) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    apply_test_layout(&mut screen, side_by_side(), 2);
    screen.set_client_size(NATIVE, SIZE).unwrap();
    // The frame leaves rows beside the pane, where a drag scrolls its selection.
    tab(&mut screen).set_pane_frames(yinz_types::input::options::PaneFrameStyle::Full);
    tab(&mut screen)
        .focus_pane_with_id(terminal(1), false, false, NATIVE)
        .unwrap();
    let inside = Position::new(5, 5);
    let edge = Position::new(SIZE.rows as i32 - 1, 5);
    let press = MouseEvent::new_left_press_event(inside);
    let held = MouseEvent::new_left_motion_event(edge);
    let release = MouseEvent::new_left_release_event(edge);
    let offset = PointerOffset::new((1, 3), (8, 16)).unwrap();
    let reports = || {
        let written = writes.try_iter();
        written
            .filter(|(message, _)| matches!(message, PtyWriteInstruction::Write(..)))
            .count()
    };
    pixel_motion_requests(&rx);

    // The selection asks for repeats at the edge row, and each of them scrolls it.
    print(&mut screen, 1, &"line\r\n".repeat(SIZE.rows * 3));
    screen.handle_mouse_event(press, NATIVE);
    assert!(pixel_motion_requests(&rx).is_empty());
    let top = Position::new(0, 5);
    let scrolling = MouseEvent::new_left_motion_event(top);
    screen.handle_mouse_event(scrolling, NATIVE);
    assert_eq!(pixel_motion_requests(&rx), [WantedMotion::PastGrid]);
    let scrolled = |screen: &mut Screen| {
        let pane = tab(screen).get_pane_with_id(terminal(1)).unwrap();
        pane.terminal().unwrap().scroll_position()
    };
    let before = scrolled(&mut screen);
    // Scrolling is limited to one step per interval.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while scrolled(&mut screen) == before {
        assert!(std::time::Instant::now() < deadline, "no repeat scrolls");
        screen.handle_mouse_event(scrolling, NATIVE);
        std::thread::yield_now();
    }
    screen.handle_mouse_event(MouseEvent::new_left_release_event(top), NATIVE);
    assert_eq!(pixel_motion_requests(&rx), [WantedMotion::PerCell]);

    // Output waits while the pane is scrolled.
    tab(&mut screen)
        .scroll_active_terminal_to_bottom(NATIVE)
        .unwrap();
    // No report goes out from a frame.
    tab(&mut screen).set_pane_frames(yinz_types::input::options::PaneFrameStyle::None);
    // A program gets the one report that a cell host would cause, with or without mode 1016.
    for (modes, wanted) in [("1002;1006", vec![]), ("1016", vec![WantedMotion::Pixels])] {
        print(&mut screen, 1, &format!("\x1b[?{modes}h"));
        screen.handle_mouse_event(press, NATIVE);
        assert_eq!(pixel_motion_requests(&rx), wanted);
        reports();
        screen.expect_pointer_offset(NATIVE, held, offset);
        screen.handle_mouse_event(held, NATIVE);
        assert_eq!(screen.pointer_offset(NATIVE), Some((None, offset)));
        assert_eq!(reports(), 1);
        if wanted.is_empty() {
            screen.handle_mouse_event(release, NATIVE);
            continue;
        }
        screen.pixel_motion(
            NATIVE,
            PixelMotion::Cell {
                event: held,
                offset,
            },
        );
        assert_eq!(reports(), 1, "motion inside the cell");
        for _ in 0..3 {
            screen.handle_mouse_event(held, NATIVE);
            assert_eq!(screen.pointer_offset(NATIVE), None, "it is in no cell");
        }
        assert_eq!(reports(), 0);
        screen.handle_mouse_event(release, NATIVE);
        assert_eq!(reports(), 1);
    }
}

#[test]
fn a_departed_clients_mouse_is_forgotten() {
    use yinz_types::position::Position;
    let (mut screen, _rx) = screen_with_layout(SIZE, side_by_side(), 2);
    let event = MouseEvent::new_buttonless_motion(Position::new(5, 5));
    screen.handle_mouse_event(event, NATIVE);
    assert!(screen.core.pointers.contains_key(&NATIVE));
    screen.remove_client(NATIVE).unwrap();
    screen.handle_mouse_event(event, NATIVE);
    assert!(screen.core.pointers.is_empty());
}
