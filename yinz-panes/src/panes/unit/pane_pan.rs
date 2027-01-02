//! What each client sees of one shared grid that is larger than its pane, drawn by the same code
//! that draws a tab's panes and read back from each client's own screen.
use super::render_pipeline_tests::{cells, geom, Surface};
use super::*;
use crate::output::PanePass;
use crate::ui::pane_contents_and_ui::{PaneContentsAndUi, PaneHover};
use std::collections::BTreeMap;
use yinz_types::geometry::Direction::{self, Down, Left, Right, Up};
use yinz_types::multiplayer::AttachedClients;
use yinz_types::structured_render::CellDensity;

const A: ClientId = ClientId::new(1);
const B: ClientId = ClientId::new(2);
const COLS: usize = 6;
const ROWS: usize = 4;
/// Twice as many cells each way: the grid has 12 columns and 8 rows.
const DENSITY: CellDensity = CellDensity {
    normal: (8, 16),
    cell: (4, 8),
};

struct Session {
    surface: Surface,
    pane: Box<dyn Pane>,
    /// Each client's screen, which has exactly the pane's content.
    screens: BTreeMap<ClientId, TerminalPane>,
    /// The clients focused on the pane, whose cursors the others see.
    focused: Vec<ClientId>,
}

impl Session {
    fn new() -> Self {
        let mut surface = Surface::new(&[
            geom(0, 0, COLS, ROWS),
            geom(0, 0, COLS, ROWS),
            geom(0, 0, COLS, ROWS),
        ]);
        let mut screens = BTreeMap::new();
        for client in [A, B] {
            screens.insert(client, surface.panes.pop().unwrap());
        }
        let mut pane: Box<dyn Pane> = Box::new(surface.panes.pop().unwrap());
        pane.set_density(Some(DENSITY));
        assert_eq!(pane.logical_size(), (COLS * 2, ROWS * 2));
        let mut session = Session {
            surface,
            pane,
            screens,
            focused: vec![],
        };
        // Row y holds its number and then the letters b to l.
        session.feed(
            &(0..8)
                .map(|y| format!("\x1b[{};1H{y}bcdefghijkl", y + 1))
                .collect::<String>(),
        );
        session.feed("\x1b[H");
        session
    }

    fn feed(&mut self, bytes: &str) {
        self.pane
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(bytes.as_bytes().to_vec());
    }

    /// One pass for every client. Returns what each was sent.
    fn draw(&mut self) -> BTreeMap<ClientId, String> {
        self.draw_as(PanePass::Everyone, &[A, B])
    }

    fn draw_as(&mut self, pass: PanePass, clients: &[ClientId]) -> BTreeMap<ClientId, String> {
        let mut output = self.surface.output(&[A, B], false);
        output.pane_pass = pass;
        for client in clients {
            if pass != PanePass::Replay {
                self.pane.refresh_client_view(*client);
            }
        }
        let active = self
            .focused
            .iter()
            .map(|client| (*client, self.pane.pid()))
            .collect();
        PaneContentsAndUi::new(
            &mut self.pane,
            &mut output,
            Style::default(),
            &active,
            [A, B].into_iter().collect::<AttachedClients>().snapshot(),
            None,
            false,
            false,
            false,
            PaneHover {
                panes: &HashMap::new(),
                effects: yinz_types::input::options::Options::default()
                    .resolved_mouse_hover_effects(),
            },
            HashMap::new(),
            false,
            false,
            false,
            HashSet::new(),
        )
        .render_pane_contents_to_multiple_clients(clients.iter().copied())
        .unwrap();
        let sent: BTreeMap<_, _> = output.serialize().unwrap().into_iter().collect();
        for (client, bytes) in &sent {
            let screen = self.screens.get_mut(client).unwrap();
            screen.handle_pty_bytes(bytes.clone().into_bytes());
        }
        sent
    }

    fn shown(&mut self, client: ClientId) -> Vec<String> {
        cells(self.screens.get_mut(&client).unwrap())
            .iter()
            .map(|row| row.iter().map(|c| c.character).collect())
            .collect()
    }

    /// The four rows from `y`, cut to six columns from `x`, of the letters `new` wrote.
    #[track_caller]
    fn assert_shows(&mut self, client: ClientId, (x, y): (usize, usize)) {
        let expected: Vec<String> = (y..y + ROWS)
            .map(|y| format!("{y}bcdefghijkl")[x..x + COLS].to_owned())
            .collect();
        assert_eq!(self.shown(client), expected, "{client:?}");
        assert_eq!(self.frame(client), (x, y));
    }

    fn frame(&self, client: ClientId) -> (usize, usize) {
        self.pane.client_view(client).unwrap().frame
    }

    /// The cells of a client's screen that show another client's cursor.
    fn cursors(&mut self, client: ClientId) -> Vec<(usize, usize)> {
        cells(self.screens.get_mut(&client).unwrap())
            .iter()
            .enumerate()
            .flat_map(|(y, row)| {
                row.iter()
                    .enumerate()
                    .filter(|(_, c)| {
                        c.styles.background.is_some_and(|b| {
                            b != yinz_terminal::panes::terminal_character::AnsiCode::Reset
                        })
                    })
                    .map(move |(x, _)| (x, y))
            })
            .collect()
    }
}

#[test]
fn a_view_follows_the_cursor_by_the_smallest_distance() {
    let mut session = Session::new();
    session.draw();
    session.assert_shows(A, (0, 0));
    for (position, offset) in [
        ("4;6", (0, 0)),
        ("4;7", (1, 0)),
        ("5;7", (1, 1)),
        // The far corner, and then back only as far as needed.
        ("8;12", (6, 4)),
        ("5;9", (6, 4)),
        ("4;6", (5, 3)),
        ("1;1", (0, 0)),
    ] {
        session.feed(&format!("\x1b[{position}H"));
        session.draw();
        session.assert_shows(A, offset);
        session.assert_shows(B, offset);
        assert!(session.pane.cursor_coordinates(Some(A)).is_some());
    }
    // It follows a hidden cursor too, and the shared cell is reported without a client.
    session.feed("\x1b[?25l\x1b[8;12H");
    session.draw();
    session.assert_shows(A, (6, 4));
    assert_eq!(session.pane.cursor_coordinates(None), Some((11, 7, false)));
    assert_eq!(
        session.pane.cursor_coordinates(Some(A)),
        Some((5, 3, false))
    );
}

#[test]
fn a_view_shows_both_columns_of_a_wide_glyph_under_the_cursor() {
    let mut session = Session::new();
    session.feed("\x1b[1;6H界\x1b[1;6H");
    session.draw();
    assert_eq!(session.frame(A), (1, 0));
    assert_eq!(session.shown(A)[0], "bcde界");
    // Panned so that an edge cuts it, neither half is drawn.
    assert!(session.pane.pan_client_view(A, Right));
    session.pane.pan_client_view(A, Left);
    session.draw();
    assert_eq!(session.frame(A), (1, 0));
    session.feed("\x1b[1;1H");
    session.pane.follow_cursor_for_client(A);
    session.draw();
    assert_eq!(session.shown(A)[0], "0bcde ");
}

#[test]
fn a_pan_reaches_every_edge_and_holds() {
    let mut session = Session::new();
    session.draw();
    let steps: [(Direction, (usize, usize)); 8] = [
        (Right, (3, 0)),
        (Right, (6, 0)),
        (Down, (6, 2)),
        (Down, (6, 4)),
        (Left, (3, 4)),
        (Left, (0, 4)),
        (Up, (0, 2)),
        (Up, (0, 0)),
    ];
    for (direction, offset) in steps {
        assert!(session.pane.pan_client_view(A, direction));
        let sent = session.draw();
        assert!(!sent.contains_key(&B) || sent[&B].is_empty(), "{sent:?}");
        session.assert_shows(A, offset);
        session.assert_shows(B, (0, 0));
    }
    // At the edge nothing moves, and the view is still held.
    assert!(!session.pane.pan_client_view(A, Left));
    session.feed("\x1b[8;12H");
    session.draw();
    session.assert_shows(A, (0, 0));
    session.assert_shows(B, (6, 4));
    assert_eq!(session.pane.cursor_coordinates(Some(A)), None);
    assert!(session.pane.follow_cursor_for_client(A));
    session.draw();
    session.assert_shows(A, (6, 4));
}

#[test]
fn a_pan_does_nothing_when_the_whole_grid_is_shown() {
    let mut session = Session::new();
    session.pane.set_density(None);
    session.draw();
    for direction in [Left, Right, Up, Down] {
        assert!(!session.pane.pan_client_view(A, direction));
    }
    assert_eq!(session.pane.client_view(A), None);
    // The refused pan did not hold the view.
    session.pane.set_density(Some(DENSITY));
    session.feed("\x1b[8;12H");
    session.draw();
    assert_eq!(session.frame(A), (6, 4));
}

#[test]
fn a_held_view_is_clamped_when_the_grid_shrinks_and_not_when_it_grows_back() {
    let mut session = Session::new();
    session.pane.pan_client_view(A, Right);
    session.pane.pan_client_view(A, Right);
    session.draw();
    session.assert_shows(A, (6, 0));
    // Eight columns by five rows.
    session.pane.set_density(Some(CellDensity {
        normal: (8, 16),
        cell: (6, 12),
    }));
    session.draw();
    assert_eq!(session.pane.logical_size(), (8, 5));
    assert_eq!(session.frame(A), (2, 0));
    session.pane.set_density(Some(DENSITY));
    session.draw();
    assert_eq!(session.frame(A), (2, 0));
}

#[test]
fn a_removed_client_leaves_no_view() {
    let mut session = Session::new();
    session.pane.pan_client_view(A, Right);
    session.draw();
    session.pane.remove_client(A);
    session.draw();
    session.assert_shows(A, (0, 0));
    session.pane.pan_client_view(A, Right);
    session.pane.forget_client_view(A);
    session.draw();
    session.assert_shows(A, (0, 0));
}

#[test]
fn an_unmoved_viewer_gets_only_the_damage() {
    let mut session = Session::new();
    session.draw();
    session.pane.pan_client_view(A, Down);
    session.feed("\x1b[1;2HX\x1b[H");
    let sent = session.draw();
    assert!(sent[&A].contains("bcde"), "{:?}", sent[&A]);
    assert!(sent[&B].contains('X'), "{:?}", sent[&B]);
    assert!(!sent[&B].contains("2bcdef"), "{:?}", sent[&B]);
    assert_eq!(session.shown(A)[0], "2bcdef");
    assert_eq!(session.shown(B)[0], "0Xcdef");
    // The cells A has no view of were still consumed: nothing is left to send.
    let sent = session.draw();
    assert!(sent.values().all(String::is_empty), "{sent:?}");
}

#[test]
fn rows_that_scroll_reach_a_panned_view() {
    let mut session = Session::new();
    session.pane.pan_client_view(A, Right);
    session.pane.pan_client_view(A, Down);
    session.draw();
    session.feed("\x1b[8;1H\n\nlast row");
    session.draw();
    assert_eq!(
        session.shown(A),
        ["efghi", "efghi", "efghi", "efghi"].map(|r| format!("d{r}"))
    );
    session.pane.pan_client_view(A, Down);
    session.draw();
    assert_eq!(session.shown(A)[2..], ["      ", "t row "]);
    assert_eq!(session.shown(B)[3], "t row ");
}

#[test]
fn a_pan_during_synchronized_output_shows_the_finished_frame() {
    let mut session = Session::new();
    session.draw();
    session.feed("\x1b[?2026h\x1b[8;12H\x1b[2J");
    session.pane.pan_client_view(A, Right);
    session.draw();
    session.assert_shows(A, (3, 0));
    session.assert_shows(B, (0, 0));
    session.feed("\x1b[1;4Hdone\x1b[?2026l");
    session.draw();
    assert_eq!(session.shown(A)[0], "done  ");
}

/// A types in the pane, so B sees A's cursor in it.
#[test]
fn a_pan_leaves_another_viewers_fake_cursor_until_the_next_output() {
    let mut session = Session::new();
    session.focused = vec![A];
    session.feed("\x1b[2;3H");
    session.draw();
    assert_eq!(session.cursors(B), [(2, 1)]);
    session.pane.pan_client_view(A, Down);
    let sent = session.draw();
    assert!(!sent.contains_key(&B) || sent[&B].is_empty(), "{sent:?}");
    assert_eq!(session.cursors(B), [(2, 1)]);
    // The next output clears the cells it was on and draws it once more. A's own view does not
    // reach the cursor, which does not matter to B.
    session.feed("\x1b[1;5H");
    session.draw();
    assert_eq!(session.pane.cursor_coordinates(Some(A)), None);
    assert_eq!(session.cursors(B), [(4, 0)]);
    assert_eq!(session.cursors(A), []);
}

/// B starts typing in the pane too, so A's cursor no longer shows there. Nothing renders the shell
/// for that, so the row the cursor was on is still to be sent when A pans.
#[test]
fn a_pan_keeps_the_row_of_a_fake_cursor_that_is_still_to_be_cleared() {
    let mut session = Session::new();
    session.focused = vec![A];
    session.feed("\x1b[2;3H");
    session.draw();
    assert_eq!(session.cursors(B), [(2, 1)]);
    session.focused = vec![A, B];
    session.draw();
    for (direction, replayed) in [(Down, false), (Right, true)] {
        session.pane.pan_client_view(A, direction);
        let sent = session.draw();
        assert!(!sent.contains_key(&B) || sent[&B].is_empty(), "{sent:?}");
        if replayed {
            session.pane.prepare_content_replay(A);
            session.draw_as(PanePass::Replay, &[A]);
        }
        // A pass without output, which drains the row again.
        session.draw();
        assert_eq!(session.cursors(B), [(2, 1)]);
    }
    session.pane.pan_client_view(A, Up);
    session.draw();
    session.feed("\x1b[4;1HX");
    session.draw();
    assert_eq!(session.cursors(B), []);
    assert_eq!(session.shown(B)[1], "1bcdef");
}

#[test]
fn a_fake_cursor_is_placed_by_the_viewers_own_offset() {
    let mut session = Session::new();
    session.focused = vec![A];
    session.feed("\x1b[3;5H");
    session.draw();
    session.pane.pan_client_view(B, Right);
    session.draw();
    assert_eq!(session.cursors(B), [(1, 2)]);
    session.pane.pan_client_view(B, Right);
    session.draw();
    assert_eq!(session.cursors(B), []);
    // A wide glyph under it is blank where the view's edge cuts it.
    session.pane.pan_client_view(B, Left);
    session.feed("\x1b[3;9H界\x1b[3;9H");
    session.draw();
    assert_eq!(session.cursors(B), [(5, 2)]);
    assert_eq!(session.shown(B)[2], "defgh ");
    // A client that has the guest modal has no cursor in the shell.
    session.pane.terminal_mut().unwrap().set_guest_modal(&[A]);
    session.draw_as(PanePass::Everyone, &[B]);
    assert_eq!(session.cursors(B), []);
}

/// B keeps seeing A's cursor where the last complete frame had it.
#[test]
fn a_fake_cursor_is_not_painted_from_an_unfinished_frame() {
    let mut session = Session::new();
    session.focused = vec![A];
    session.feed("\x1b[2;3H");
    session.draw();
    session.feed("\x1b[?2026h\x1b[4;5HZ\x1b[1;1H");
    session.draw();
    assert_eq!(session.cursors(B), [(2, 1)]);
    session.feed("\x1b[3;2H\x1b[?2026l");
    session.draw();
    assert_eq!(session.cursors(B), [(1, 2)]);
}

#[test]
fn a_completed_frame_moves_followers_and_paints_the_finished_cursor() {
    let mut session = Session::new();
    session.focused = vec![A];
    session.draw();
    session.feed("\x1b[?2026h");
    session.draw();
    session.feed("\x1b[8;11HX\x1b[6 q\x1b[?2026l\x1b[?2026h\x1b[8;12HZ\x1b[H\x1b[2 q\x1b[?25l");
    session.draw();
    assert_eq!(session.frame(B), (6, 4));
    assert_eq!(session.shown(B)[3], "ghijXl");
    assert_eq!(session.cursors(B), [(5, 3)]);
    assert_eq!(session.pane.cursor_coordinates(Some(A)), Some((5, 3, true)));
    assert_eq!(session.pane.cursor_shape_csi(), "\x1b[6 q");

    assert!(session.pane.pan_client_view(B, Left));
    session.draw();
    assert_eq!(session.frame(B), (3, 4));
    assert_eq!(session.cursors(B), []);
    assert!(session.pane.follow_cursor_for_client(B));
    session.draw();
    assert_eq!(session.cursors(B), [(5, 3)]);

    session.feed("\x1b[?2026l\x1b[?2026h\x1b[?25h\x1b[8;12H");
    session.draw();
    session.assert_shows(B, (0, 0));
    assert_eq!(session.cursors(B), []);
    assert_eq!(
        session.pane.cursor_coordinates(Some(A)),
        Some((0, 0, false))
    );
}

#[test]
fn a_completed_frame_clips_the_peer_cursor_at_the_glyph_start() {
    let mut session = Session::new();
    session.focused = vec![A];
    session.feed("\x1b[1;3H界Z\x1b[H");
    session.draw();
    assert!(session.pane.pan_client_view(B, Right));
    session.draw();
    assert_eq!(session.shown(B)[0], " Zfghi");
    session.feed("\x1b[?2026h");
    session.draw();
    session.feed("\x1b[1;4H\x1b[?2026l\x1b[?2026h\x1b[H");
    session.draw();
    assert_eq!(session.shown(B)[0], " Zfghi");
    assert_eq!(session.cursors(B), [(0, 0)]);

    assert!(session.pane.follow_cursor_for_client(B));
    session.draw();
    assert_eq!(session.shown(B)[0], "界Zfgh");
    assert_eq!(session.cursors(B), [(0, 0)]);
}

#[test]
fn a_completed_frame_follows_the_whole_glyph_and_replaces_an_in_view_cursor() {
    let mut session = Session::new();
    session.focused = vec![A];
    session.draw();
    session.feed("\x1b[?2026h");
    session.draw();
    session.feed("\x1b[3;2H\x1b[?2026l\x1b[?2026h\x1b[3;2HZ\x1b[H");
    session.draw();
    session.assert_shows(B, (0, 0));
    assert_eq!(session.cursors(B), [(1, 2)]);
    session.feed("\x1b[1;6H界\x1b[1;6H\x1b[?2026l\x1b[?2026h\x1b[2J\x1b[H");
    session.draw();
    assert_eq!(session.frame(B), (1, 0));
    assert_eq!(session.shown(B)[0], "bcde界");
    assert_eq!(session.cursors(B), [(4, 0)]);
}

#[test]
fn a_watchers_replay_moves_no_view_and_clears_no_fake_cursor() {
    let mut session = Session::new();
    session.focused = vec![A];
    session.feed("\x1b[2;3H");
    session.draw();
    session.feed("\x1b[8;12H");
    let before = session.pane.client_view(A);
    session.draw_as(PanePass::Replay, &[A]);
    assert_eq!(session.pane.client_view(A), before);
    session.draw();
    session.assert_shows(A, (6, 4));
    session.assert_shows(B, (6, 4));
    assert_eq!(session.cursors(B), [(5, 3)]);
}

/// The frame under a viewer's own grid is all a watcher of that viewer sees.
#[test]
fn the_frame_under_an_own_grid_keeps_the_cursor_in_sight() {
    let mut session = Session::new();
    // A's own grid shows the whole shared grid.
    session.pane.set_client_grid_size(A, Some((12, 8)));
    for (position, offset) in [
        ("8;12", (6, 4)),
        ("8;1", (0, 4)),
        ("1;12", (6, 0)),
        ("1;1", (0, 0)),
    ] {
        session.feed(&format!("\x1b[{position}H"));
        session.draw();
        session.assert_shows(A, offset);
        let own = session.pane.client_view(A).unwrap().own.unwrap();
        assert_eq!(own.offset, (0, 0));
        assert!(session.pane.cursor_coordinates(Some(A)).is_some());
        assert!(session.pane.client_grid_cursor(A).is_some());
    }
    // A smaller one, panned away from the cursor: the frame stays inside what A sees.
    session.pane.set_client_grid_size(A, Some((8, 6)));
    session.draw();
    session.pane.pan_client_view(A, Right);
    session.pane.pan_client_view(A, Down);
    session.draw();
    let own = session.pane.client_view(A).unwrap().own.unwrap();
    assert_eq!(own.offset, (4, 2));
    session.assert_shows(A, (4, 2));
    assert_eq!(session.pane.client_grid_cursor(A), None);
    // The cursor enters the held view at its far corner, and the frame goes to it.
    session.feed("\x1b[8;12H");
    session.draw();
    session.assert_shows(A, (6, 4));
    assert_eq!(session.pane.client_grid_cursor(A), Some((7, 5)));
}

#[test]
fn the_guest_modal_holds_a_view_and_gives_the_shell_back_whole() {
    let mut session = Session::new();
    session.pane.pan_client_view(A, Right);
    session.draw();
    session.pane.terminal_mut().unwrap().set_guest_modal(&[A]);
    assert!(session.pane.client_sees_frame_only(A));
    assert!(!session.pane.pan_client_view(A, Right));
    assert!(!session.pane.follow_cursor_for_client(A));
    session.feed("\x1b[8;12H");
    session.pane.refresh_client_view(A);
    session.pane.terminal_mut().unwrap().clear_guest_modal(A);
    session.draw();
    session.assert_shows(A, (3, 0));
}

impl Session {
    /// Fills the scrollback and the grid with numbered lines and leaves the cursor in the last
    /// row. The third line is a prompt and holds the only `needle`, past the view's right edge.
    fn with_history() -> Self {
        Session::with_history_and_prompt(None)
    }

    /// The same with one more prompt.
    fn with_history_and_prompt(prompt: Option<usize>) -> Self {
        let mut session = Session::new();
        let lines: Vec<String> = (0..30)
            .map(|line| match line {
                2 => "\x1b]133;A\x07$ 2   needle".into(),
                line if prompt == Some(line) => "\x1b]133;A\x07$ last".into(),
                line => format!("{line}"),
            })
            .collect();
        session.feed(&format!("\x1b[2J\x1b[H{}", lines.join("\r\n")));
        session.draw();
        assert_eq!(session.frame(A), (0, 4));
        session
    }

    fn search(&mut self, needle: &str) {
        self.pane.terminal_mut().unwrap().update_search_term(needle);
    }

    fn term(&mut self) -> &mut dyn TerminalPaneOps {
        self.pane.terminal_mut().unwrap()
    }
}

#[test]
fn a_view_follows_a_backward_search_to_its_match() {
    let mut session = Session::with_history();
    // Found while the term is typed, before any match is active.
    session.search("needle");
    session.draw();
    assert_eq!(session.frame(A), (6, 0));
    assert_eq!(session.shown(A)[0], "needle");
    assert_eq!(session.shown(B)[0], "needle");
    session.term().search_up();
    session.draw();
    assert_eq!(session.shown(A)[0], "needle");
    // Scrolling on moves the text under a view that holds still.
    session.term().scroll_up(1);
    session.draw();
    assert_eq!(session.frame(A), (6, 0));
    assert_eq!(session.shown(A)[1], "needle");
    // Leaving the search does not lose the place, and returning to the live screen does.
    session.term().clear_search();
    session.draw();
    assert_eq!(session.frame(A), (6, 0));
    session.term().clear_scroll();
    session.draw();
    // Only as far as the cursor needs, which is behind the last line's two digits.
    assert_eq!(session.frame(A), (2, 4));
}

#[test]
fn a_view_follows_matches_on_the_live_screen_until_the_shell_prints() {
    let mut session = Session::with_history();
    session.feed("\x1b[1;1Hword\x1b[8;1Hword\x1b[8;1H");
    session.draw();
    session.search("word");
    session.draw();
    assert_eq!(session.frame(A), (0, 4));
    session.term().search_up();
    session.term().search_up();
    session.draw();
    assert_eq!(session.frame(A), (0, 0));
    session.term().search_down();
    session.draw();
    assert_eq!(session.frame(A), (0, 4));
    session.term().search_up();
    session.term().clear_scroll();
    session.feed("x");
    session.draw();
    assert_eq!(session.frame(A), (0, 4));
}

#[test]
fn a_view_follows_prompt_jumps_and_each_client_can_leave_them() {
    let mut session = Session::with_history();
    session.term().scroll_to_previous_prompt(A);
    session.draw();
    for client in [A, B] {
        assert_eq!(session.frame(client), (0, 0));
        assert_eq!(session.shown(client)[0], "$ 2   ");
    }
    // One client returns to the cursor, and the next jump moves it again.
    assert!(session.pane.follow_cursor_for_client(A));
    session.draw();
    assert_eq!(session.frame(A), (0, 4));
    assert_eq!(session.frame(B), (0, 0));
    session.term().clear_scroll();
    session.term().scroll_to_previous_prompt(B);
    session.draw();
    assert_eq!(session.frame(A), (0, 0));
}

#[test]
fn a_jump_to_a_prompt_on_the_live_screen_shows_it() {
    // The live screen starts at line 22, so this prompt is in its third row.
    let mut session = Session::with_history_and_prompt(Some(24));
    session.term().scroll_to_previous_prompt(A);
    session.draw();
    session.term().scroll_to_next_prompt(A);
    assert!(!session.term().is_scrolled());
    session.draw();
    // The view was at the top and need not move, though the cursor is in the last row.
    assert_eq!(session.frame(A), (0, 0));
    assert_eq!(session.shown(A)[2], "$ last");
    session.feed("x");
    session.draw();
    assert_eq!(session.frame(A), (0, 4));
}

#[test]
fn a_held_view_ignores_jumps_until_follow_resumes() {
    let mut session = Session::with_history();
    session.pane.pan_client_view(A, Up);
    session.pane.pan_client_view(A, Down);
    session.term().scroll_to_previous_prompt(A);
    session.draw();
    assert_eq!(session.frame(A), (0, 4));
    assert_eq!(session.frame(B), (0, 0));
}

#[test]
fn a_keyboard_selection_is_followed_after_a_jump() {
    let mut session = Session::with_history();
    session.term().scroll_to_previous_prompt(A);
    session.draw();
    session.pane.start_text_selection(A);
    session.draw();
    assert_eq!(session.frame(A), (0, 4));
}

#[test]
fn a_jump_moves_with_the_text_when_the_grid_gets_taller() {
    let mut session = Session::with_history();
    session.term().scroll_to_previous_prompt(A);
    session.draw();
    let taller = CellDensity {
        normal: (8, 16),
        cell: (4, 4),
    };
    session.pane.set_density(Some(taller));
    assert_eq!(session.pane.logical_size(), (COLS * 2, ROWS * 4));
    session.draw();
    assert!(
        session.shown(A).contains(&"$ 2   ".to_owned()),
        "{:?}",
        session.shown(A)
    );
}

#[test]
fn a_match_on_the_alternate_screen_stays_followed_through_a_resize() {
    let mut session = Session::new();
    session.feed("\x1b[?1049h\x1b[2;1Hneedle\x1b[8;1H");
    session.search("needle");
    session.term().search_up();
    session.draw();
    let frame = session.frame(A);
    assert!(session.shown(A).contains(&"needle".to_owned()));
    // The cursor must fit the smaller grid, but the text stays in its rows.
    for density in [None, Some(DENSITY)] {
        session.pane.set_density(density);
        session.draw();
        assert!(
            session.shown(A).contains(&"needle".to_owned()),
            "{:?}",
            session.shown(A)
        );
    }
    assert_eq!(session.frame(A), frame);
}

impl Session {
    /// Commands of three rows each, `$ cN`, `oN` and `pN`, and a last prompt with the cursor in
    /// the last row. The grid starts at `p7`.
    fn with_commands() -> Self {
        let mut session = Session::new();
        let commands: String = (0..10)
            .map(|n| {
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07c{n}\x1b]133;C\x07\r\no{n}\r\np{n}\x1b]133;D;0\x07\r\n"
                )
            })
            .collect();
        session.feed(&format!("\x1b[2J\x1b[H{commands}\x1b]133;A\x07$ "));
        session.draw();
        session
    }

    /// What `client` has selected after asking for the command at its scroll position.
    fn select_command(&mut self, client: ClientId) -> Option<String> {
        self.pane.reset_selection(Some(client));
        self.term().select_command_at_scroll_position(client);
        self.pane.get_selected_text(client)
    }
}

#[test]
fn a_command_is_selected_at_the_top_of_the_clients_own_view() {
    let mut session = Session::with_commands();
    for (scrolled, top, command) in [
        (0, "$ c9  ", 9),
        (1, "p8    ", 8),
        (2, "o8    ", 8),
        (3, "$ c8  ", 8),
        (4, "p7    ", 7),
    ] {
        session.term().clear_scroll();
        session.term().scroll_up(scrolled);
        session.draw();
        assert_eq!(session.frame(A), (0, 4));
        assert_eq!(session.shown(A)[0], top);
        assert_eq!(
            session.select_command(A),
            Some(format!("c{command}\no{command}\np{command}")),
            "scrolled up {scrolled}"
        );
        // The view stays where the client chose the command.
        session.draw();
        assert_eq!(session.frame(A), (0, 4));
    }
}

#[test]
fn each_client_selects_the_command_in_its_own_view() {
    let mut session = Session::with_commands();
    // Held at the grid's top, where the ends of an earlier command are.
    session.pane.pan_client_view(A, Up);
    session.pane.pan_client_view(A, Up);
    session.draw();
    assert_eq!(session.shown(A)[0], "p7    ");
    assert_eq!(session.shown(B)[0], "$ c9  ");
    assert_eq!(session.select_command(A).as_deref(), Some("c7\no7\np7"));
    assert_eq!(session.select_command(B).as_deref(), Some("c9\no9\np9"));
    // An own grid that shows more rows than the frame decides instead of the frame.
    session.pane.set_client_grid_size(B, Some((12, 8)));
    session.draw();
    assert_eq!(session.frame(B), (0, 4));
    assert_eq!(session.select_command(B).as_deref(), Some("c7\no7\np7"));
}

#[test]
fn a_command_is_selected_where_a_jump_lands_before_it_is_drawn() {
    let mut session = Session::with_commands();
    assert_eq!(session.frame(A), (0, 4));
    session.term().scroll_to_previous_prompt(A);
    assert_eq!(session.select_command(A).as_deref(), Some("c7\no7\np7"));
    session.draw();
    assert_eq!(session.shown(A)[0], "$ c7  ");
}

#[test]
fn a_pane_too_small_for_one_larger_cell_keeps_normal_cells() {
    let mut session = Session::new();
    let shared = Some(SizeInPixels {
        width: 8,
        height: 16,
    });
    // Six by four normal cells hold one by one of these, and none of the next.
    let larger = |cell| {
        Some(CellDensity {
            normal: (8, 16),
            cell,
        })
    };
    session.pane.set_density(larger((48, 64)));
    assert_eq!(session.pane.logical_size(), (1, 1));
    let own = session.pane.pty_cell(shared).unwrap();
    assert_eq!((own.width, own.height), (48, 64));
    session.pane.set_density(larger((49, 65)));
    assert_eq!(session.pane.logical_size(), (COLS, ROWS));
    assert_eq!(session.pane.pty_cell(shared), shared);
}

#[test]
fn a_text_size_that_still_does_not_fit_leaves_the_grid_alone() {
    let mut session = Session::new();
    let larger = |cell| {
        Some(CellDensity {
            normal: (8, 16),
            cell,
        })
    };
    session.pane.set_density(larger((49, 65)));
    assert_eq!(session.pane.logical_size(), (COLS, ROWS));
    // The only tab stop is in the fourth column.
    session.feed("\x1b[2J\x1b[H\x1b[3g\x1b[4G\x1bHword");
    session.pane.start_selection(&Position::new(0, 3), A);
    session.pane.end_selection(&Position::new(0, 6), A);
    assert_eq!(session.pane.get_selected_text(A).as_deref(), Some("wor"));

    let changed = session.pane.set_density(larger((50, 66)));
    let selected = session.pane.get_selected_text(A);
    session.feed("\x1b[H\t");
    let (x, y, _) = session.pane.cursor_coordinates(None).unwrap();
    assert_eq!((selected.as_deref(), (x, y)), (Some("wor"), (3, 0)));
    assert!(!changed);

    // The pane has the new size once there is room for it.
    let roomy = geom(0, 0, COLS * 2, ROWS * 3);
    session
        .pane
        .set_layout(roomy, None, true, Offset::default());
    assert_eq!(session.pane.logical_size(), (1, 2));
    let own = session.pane.pty_cell(None).unwrap();
    assert_eq!((own.width, own.height), (50, 66));
}

#[test]
fn a_text_size_with_as_many_cells_keeps_the_selection_and_tab_stops() {
    let mut session = Session::new();
    let larger = |cell| {
        Some(CellDensity {
            normal: (8, 20),
            cell,
        })
    };
    session
        .pane
        .set_layout(geom(0, 0, 10, 6), None, true, Offset::default());
    // 175% and 200%: both leave room for five by three cells.
    assert!(session.pane.set_density(larger((14, 35))));
    assert_eq!(session.pane.logical_size(), (5, 3));
    // The only tab stop is in the third column.
    session.feed("\x1b[2J\x1b[H\x1b[3g\x1b[3G\x1bHab");
    session.pane.start_selection(&Position::new(0, 2), A);
    session.pane.end_selection(&Position::new(0, 4), A);
    assert_eq!(session.pane.get_selected_text(A).as_deref(), Some("ab"));

    assert!(session.pane.set_density(larger((16, 40))));
    assert_eq!(session.pane.logical_size(), (5, 3));
    let selected = session.pane.get_selected_text(A);
    session.feed("\x1b[H\t");
    let (x, y, _) = session.pane.cursor_coordinates(None).unwrap();
    assert_eq!((selected.as_deref(), (x, y)), (Some("ab"), (2, 0)));
    // The process still learns the pixels it has now.
    let size = session.pane.pty_size(None);
    assert_eq!((size.cols, size.rows), (5, 3));
    assert_eq!(
        (size.width_in_pixels, size.height_in_pixels),
        (Some(80), Some(120))
    );
}

/// The images a shell of `density` hands to its frame, after a program wrote `bytes`.
fn frame_images(
    density: CellDensity,
    (cols, rows): (usize, usize),
    bytes: &str,
) -> (Vec<SixelImageChunk>, Vec<KittyImageChunk>) {
    let mut surface = Surface::new(&[geom(0, 0, cols, rows)]);
    let mut pane = surface.panes.pop().unwrap();
    pane.set_density(Some(density));
    pane.handle_pty_bytes(bytes.as_bytes().to_vec());
    let (_, _, sixel, kitty) = pane.render(None).unwrap().unwrap();
    (sixel, kitty)
}

/// An image is drawn on the frame, in normal cells, and covers as many of them there as the
/// program gave it cells of the shell's own size.
#[test]
fn an_image_covers_the_same_cells_of_the_frame_at_every_text_size() {
    // The last has as many columns and rows as its frame, which then needs no cropping.
    for (cell, frame) in [
        ((16, 32), (20, 12)),
        ((12, 24), (20, 12)),
        ((9, 19), (20, 12)),
        ((4, 8), (20, 12)),
        ((9, 16), (5, 6)),
    ] {
        let density = CellDensity {
            normal: (8, 16),
            cell,
        };
        let (width, height) = (usize::from(cell.0) * 2, usize::from(cell.1));
        let pixels = "AAAA".repeat(width * height);
        for screen in ["", "\x1b[?1049h", "\x1bc"] {
            let at = format!("{screen}\x1b[2;2H");
            for (kitty, cells) in [
                ("\x1b_Ga=T,f=24,s=1,v=1,i=5,q=2,c=3,r=2;AAAA\x1b\\", (3, 2)),
                // Without `c` and `r` the pixels fill two of the shell's cells.
                (
                    &*format!("\x1b_Ga=T,f=24,s={width},v={height},i=5,q=2;{pixels}\x1b\\"),
                    (2, 1),
                ),
                (
                    "\x1b_GU=1,a=T,f=24,s=2,v=1,i=5,q=2,c=1,r=1;AAAAAAAA\x1b\\\
                     \x1b[38;5;5m\u{10eeee}\u{305}\u{305}\x1b[m",
                    (1, 1),
                ),
            ] {
                let (_, chunks) = frame_images(density, frame, &format!("{at}{kitty}"));
                let [chunk] = chunks[..] else {
                    panic!("{cell:?} {kitty:.40}: {chunks:?}");
                };
                let covered = (
                    chunk.source_px_width.div_ceil(8),
                    chunk.source_px_height.div_ceil(16),
                );
                assert_eq!((chunk.cell_x, chunk.cell_y), (1, 1), "{cell:?} {kitty:.40}");
                assert_eq!(covered, cells, "{cell:?} {screen:?} {kitty:.40}");
                if chunk.dest_cells == (3, 2) {
                    let size = (chunk.source_px_width, chunk.source_px_height);
                    assert_eq!(size, (24, 32), "{cell:?}");
                }
            }
            // Two columns wide and one six pixel band high.
            let sixel = format!("{at}\x1bPq#0;2;0;0;0#0!{width}~\x1b\\");
            let (chunks, _) = frame_images(density, frame, &sixel);
            let [chunk] = chunks[..] else {
                panic!("{cell:?}: {chunks:?}");
            };
            assert_eq!((chunk.cell_x, chunk.cell_y), (1, 1), "{cell:?}");
            assert_eq!(chunk.sixel_image_pixel_width, 16, "{cell:?} {screen:?}");
            let band = (6.0 * 16.0 / f64::from(cell.1)).round() as usize;
            assert_eq!(chunk.sixel_image_pixel_height, band, "{cell:?} {screen:?}");
        }
    }
}
