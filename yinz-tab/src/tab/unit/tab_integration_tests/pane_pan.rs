//! Input to a shell whose grid is larger than its pane, at the cells the client sees.
use super::*;
use crate::output::{native_clip, PaneGridInputs};
use yinz_types::geometry::Direction;
use yinz_types::structured_render::{CellDensity, PaneMetrics, ScaledCells, TextScale};

const CLIENT: ClientId = TEST_TAB_CLIENT;
const SHELL: PaneId = PaneId::Terminal(TerminalId::new(1));
const SIZE: Size = Size { cols: 41, rows: 12 };
/// The shell fills the tab. Its content starts below and beside a frame of one cell.
const VIEW: (usize, usize) = (39, 10);
const GRID: (usize, usize) = (78, 20);
const DENSITY: CellDensity = CellDensity {
    normal: (8, 16),
    cell: (4, 8),
};

type Writes = Receiver<(PtyWriteInstruction, ErrorContext)>;
type NewEvent = fn(Position) -> MouseEvent;

/// A shell twice the size of its pane each way, showing `lines` from its first row, and what is
/// written to its process.
fn shell(lines: &[&str]) -> (Tab, Writes) {
    let (sender, writes) = channels::unbounded();
    let mut tab = create_new_tab_with_mock_pty_writer(
        SIZE,
        ModeInfo::default(),
        SenderWithContext::new(sender),
    );
    tab.set_pane_density(SHELL, Some(DENSITY)).unwrap();
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    assert_eq!((pane.get_content_columns(), pane.get_content_rows()), VIEW);
    assert_eq!(pane.logical_size(), GRID);
    print(&mut tab, &format!("\x1b[?7l{}\x1b[H", lines.join("\r\n")));
    pass(&mut tab, None);
    (tab, writes)
}

fn print(tab: &mut Tab, bytes: &str) {
    tab.handle_pty_bytes(TerminalId::new(1), bytes.as_bytes().to_vec())
        .unwrap();
}

/// One whole render for `CLIENT`, with compact text in the shell if it measured a compact cell.
/// Returns the rows of the shell's content in the frame.
fn pass(tab: &mut Tab, compact: Option<(u16, u16)>) -> Vec<String> {
    let mut output = Output::default();
    if let Some(compact) = compact {
        let inputs = PaneGridInputs {
            metrics: PaneMetrics {
                epoch: 1,
                revision: 1,
                normal: DENSITY.normal,
                scaled: ScaledCells::compact(compact),
            },
            clip: native_clip(SIZE, None),
            scales: HashMap::from([(SHELL, TextScale::COMPACT)]),
            bars: HashSet::new(),
            title_scale: None,
        };
        output.set_pane_grid_inputs(HashMap::from([(CLIENT, inputs)]), true);
    }
    tab.set_force_render();
    tab.render(&mut output, None).unwrap();
    let frames = output.serialize().unwrap();
    // Each line starts with its number, and the frame takes the first row and column.
    take_snapshot(&frames[&CLIENT], SIZE.rows, SIZE.cols, Palette::default())
        .lines()
        .skip(1)
        .take(VIEW.1)
        .map(|line| {
            let (_, row) = line.split_once("): ").unwrap();
            row.chars().skip(1).take(VIEW.0).collect()
        })
        .collect()
}

fn pan(tab: &mut Tab, directions: &[Direction]) {
    for direction in directions {
        assert!(tab.pan_active_pane(*direction, CLIENT));
    }
}

/// The outer position of a cell of the shell's content rect.
fn outer((x, y): (usize, usize)) -> Position {
    Position::new(y as i32 + 1, x as u16 + 1)
}

fn drag(tab: &mut Tab, from: (usize, usize), to: (usize, usize)) -> Option<String> {
    for event in [
        MouseEvent::new_left_press_event(outer(from)),
        MouseEvent::new_left_motion_event(outer(to)),
        MouseEvent::new_left_release_event(outer(to)),
    ] {
        tab.handle_mouse_event(&event, CLIENT).unwrap();
    }
    tab.get_pane_with_id(SHELL)
        .unwrap()
        .get_selected_text(CLIENT)
}

fn written(writes: &Writes) -> String {
    writes
        .try_iter()
        .filter_map(|(write, _)| match write {
            PtyWriteInstruction::Write(bytes, ..) => Some(String::from_utf8(bytes).unwrap()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_client_reaches_both_far_edges_and_returns_to_the_cursor() {
    let (mut tab, _writes) = shell(&[]);
    print(&mut tab, "\x1b[1;1HFIRST\x1b[20;75HLAST\x1b[H");
    assert!(pass(&mut tab, None)[0].starts_with("FIRST"));
    pan(
        &mut tab,
        &[
            Direction::Right,
            Direction::Right,
            Direction::Right,
            Direction::Down,
            Direction::Down,
        ],
    );
    let shown = pass(&mut tab, None);
    assert!(shown[9].ends_with("LAST"), "{shown:?}");
    assert_eq!(tab.get_active_terminal_cursor_position(CLIENT), None);
    assert!(!tab.pan_active_pane(Direction::Down, CLIENT));
    assert!(tab.follow_cursor_in_active_pane(CLIENT));
    assert!(pass(&mut tab, None)[0].starts_with("FIRST"));
    assert!(tab.get_active_terminal_cursor_position(CLIENT).is_some());
}

#[test]
fn a_drag_in_a_panned_view_selects_what_is_under_it() {
    let filler = "x".repeat(18);
    // The wide glyph is on columns 18 and 19, so the edge at 19 cuts it.
    let line = format!("{filler}界word and more");
    let (mut tab, _writes) = shell(&["above", &line]);
    pan(&mut tab, &[Direction::Right]);
    let shown = pass(&mut tab, None);
    assert!(shown[1].starts_with(" word and more"), "{shown:?}");
    assert_eq!(drag(&mut tab, (1, 1), (5, 1)).as_deref(), Some("word"));
    // A selection that goes on from the row above takes the cut glyph whole.
    let expected = format!("\n{filler}界word");
    assert_eq!(drag(&mut tab, (0, 0), (5, 1)), Some(expected.clone()));
    // A pan changes what is shown, not what is selected.
    pan(&mut tab, &[Direction::Left]);
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    assert_eq!(pane.get_selected_text(CLIENT), Some(expected));
}

#[test]
fn a_drag_over_a_glyph_cut_by_the_right_edge_copies_it_whole() {
    // On columns 38 and 39, and the view ends after 38.
    let line = format!("{}abcd界", "x".repeat(34));
    let (mut tab, _writes) = shell(&[&line]);
    let shown = pass(&mut tab, None);
    assert!(shown[0].ends_with("abcd "), "{shown:?}");
    assert_eq!(drag(&mut tab, (34, 0), (39, 0)).as_deref(), Some("abcd界"));
}

#[test]
fn a_click_and_a_wheel_step_report_the_cell_in_the_shared_grid() {
    let (mut tab, writes) = shell(&[]);
    print(&mut tab, "\x1b[?1003h\x1b[?1006h");
    pan(&mut tab, &[Direction::Right, Direction::Down]);
    let at = outer((4, 2));
    for (event, reported) in [
        (MouseEvent::new_left_press_event(at), "\x1b[<0;24;8M"),
        (MouseEvent::new_left_release_event(at), "\x1b[<0;24;8m"),
        (MouseEvent::new_buttonless_motion(at), "\x1b[<35;24;8M"),
        (MouseEvent::new_scroll_up_event(at), "\x1b[<64;24;8M"),
    ] {
        written(&writes);
        tab.handle_mouse_event(&event, CLIENT).unwrap();
        assert_eq!(written(&writes), reported, "{event:?}");
    }
}

#[test]
fn a_context_menu_names_the_cell_in_the_shared_grid() {
    let (mut tab, _writes) = shell(&[]);
    tab.update_context_menu_on_right_click(true);
    pan(&mut tab, &[Direction::Right, Direction::Down]);
    let press = MouseEvent::new_right_press_event(outer((3, 2)));
    let menu = tab.handle_mouse_event(&press, CLIENT).unwrap();
    let menu = menu.open_context_menu.unwrap();
    assert_eq!(menu.click_in_pane, (22, 7));
    // The menu itself opens where the pointer is.
    assert_eq!(menu.click, (4, 3));
}

/// A viewer whose compact cell is smaller than the shell's has room beside the shared grid.
#[test]
fn a_press_on_the_padding_is_not_the_programs() {
    let (mut tab, writes) = shell(&["text"]);
    let quarter = Some((2, 4));
    pass(&mut tab, quarter);
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    assert_eq!(
        pane.client_grid_size(CLIENT),
        Some((VIEW.0 * 4, VIEW.1 * 4))
    );
    let send = |tab: &mut Tab, event: NewEvent, (x, y): (i32, i32)| {
        let local = Some((SHELL, Position::new(y, x as u16)));
        let at = outer(((x / 4) as usize, (y / 4) as usize));
        tab.handle_grid_mouse(&event(at), CLIENT, None, local, None)
            .unwrap();
        written(&writes)
    };
    let outside = (GRID.0 as i32 + 9, GRID.1 as i32 + 5);
    let press = MouseEvent::new_left_press_event;
    let motion = MouseEvent::new_left_motion_event;
    let release = MouseEvent::new_left_release_event;
    // Without mouse reporting it starts no selection.
    send(&mut tab, press, outside);
    assert!(tab.selecting_with_mouse_in_pane.is_empty());
    send(&mut tab, release, outside);

    print(&mut tab, "\x1b[?1003h\x1b[?1006h");
    assert_eq!(send(&mut tab, press, outside), "");
    assert_eq!(send(&mut tab, release, outside), "");
    assert_eq!(
        send(&mut tab, MouseEvent::new_buttonless_motion, outside),
        ""
    );
    // A drag that began on a cell ends on the last one.
    assert_eq!(send(&mut tab, press, (77, 3)), "\x1b[<0;78;4M");
    assert_eq!(send(&mut tab, motion, outside), "\x1b[<32;78;20M");
    assert_eq!(send(&mut tab, release, outside), "\x1b[<0;78;20m");
}

/// The pixels past the last whole cell of an own grid. The shared grid goes on there, out of
/// sight, and no input may reach the cells the client does not see.
#[test]
fn input_past_the_last_whole_cell_scrolls_but_reports_nothing() {
    let (mut tab, writes) = shell(&[]);
    // Three cells of 6x12 fit where four of the shell's go, so this client sees part of it.
    pass(&mut tab, Some((6, 12)));
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    let (cols, rows) = pane.client_grid_size(CLIENT).unwrap();
    assert!(cols < GRID.0 && rows < GRID.1);
    let send = |tab: &mut Tab, event: NewEvent, (x, y): (usize, usize)| {
        let local = Some((SHELL, Position::new(y as i32, x as u16)));
        let at = outer((x * 6 / 8, (y * 12 / 16).min(VIEW.1 - 1)));
        tab.handle_grid_mouse(&event(at), CLIENT, None, local, None)
            .unwrap();
        written(&writes)
    };
    let press = MouseEvent::new_left_press_event;
    let release = MouseEvent::new_left_release_event;
    let below = (3, rows);
    send(&mut tab, press, below);
    assert!(tab.selecting_with_mouse_in_pane.is_empty());
    send(&mut tab, release, below);

    // The wheel scrolls the shell itself.
    let lines: Vec<_> = (0..60).map(|line| line.to_string()).collect();
    print(&mut tab, &lines.join("\r\n"));
    let scrolled = |tab: &Tab| {
        let pane = tab.get_pane_with_id(SHELL).unwrap();
        pane.terminal().unwrap().is_scrolled()
    };
    assert_eq!(send(&mut tab, MouseEvent::new_scroll_up_event, below), "");
    assert!(scrolled(&tab));
    assert_eq!(send(&mut tab, MouseEvent::new_scroll_down_event, below), "");
    assert!(!scrolled(&tab));

    // A program that tracks the mouse hears nothing, until a gesture that began on a cell.
    print(&mut tab, "\x1b[?1003h\x1b[?1006h");
    written(&writes);
    for event in [
        press,
        release,
        MouseEvent::new_right_press_event,
        MouseEvent::new_buttonless_motion,
        MouseEvent::new_scroll_up_event,
        MouseEvent::new_scroll_down_event,
    ] {
        assert_eq!(
            send(&mut tab, event, below),
            "",
            "{:?}",
            event(outer((0, 0)))
        );
    }
    assert_ne!(send(&mut tab, press, (3, rows - 1)), "");
    assert_ne!(send(&mut tab, release, below), "");
}

/// A drag released past the last whole cell of an own grid ends with what the client sees, also
/// when the shared grid has more columns and rows there.
#[test]
fn a_drag_released_past_the_last_whole_cell_ends_on_a_visible_one() {
    let lines: Vec<_> = (0..GRID.1)
        .map(|line| format!("{line:02}{}", "x".repeat(GRID.0 - 2)))
        .collect();
    let lines: Vec<_> = lines.iter().map(String::as_str).collect();
    let (mut tab, writes) = shell(&lines);
    pass(&mut tab, Some((6, 12)));
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    let (cols, rows) = pane.client_grid_size(CLIENT).unwrap();
    assert!(cols < GRID.0 && rows < GRID.1);
    let send = |tab: &mut Tab, event: NewEvent, (x, y): (usize, usize)| {
        let local = Some((SHELL, Position::new(y as i32, x as u16)));
        let at = outer(((x * 6 / 8).min(VIEW.0 - 1), (y * 12 / 16).min(VIEW.1 - 1)));
        tab.handle_grid_mouse(&event(at), CLIENT, None, local, None)
            .unwrap();
        written(&writes)
    };
    let press = MouseEvent::new_left_press_event;
    let motion = MouseEvent::new_left_motion_event;
    let release = MouseEvent::new_left_release_event;
    // Each press is on another cell, so that no two are a double click.
    for (from, to) in [(0, (3, rows)), (1, (cols, rows - 1)), (2, (cols, rows))] {
        send(&mut tab, press, (from, rows - 1));
        send(&mut tab, motion, to);
        send(&mut tab, release, to);
        let pane = tab.get_pane_with_id(SHELL).unwrap();
        let expected = &lines[rows - 1][from..cols];
        assert_eq!(
            pane.get_selected_text(CLIENT).as_deref(),
            Some(expected),
            "{to:?}"
        );
    }

    print(&mut tab, "\x1b[?1003h\x1b[?1006h");
    let last = format!("4;{rows}");
    assert_eq!(
        send(&mut tab, press, (3, rows - 1)),
        format!("\x1b[<0;{last}M")
    );
    assert_eq!(
        send(&mut tab, motion, (3, rows)),
        format!("\x1b[<32;{last}M")
    );
    assert_eq!(
        send(&mut tab, release, (3, rows)),
        format!("\x1b[<0;{last}m")
    );
}

/// A press past the last whole cell is withheld from a program that tracks the mouse, so the drag
/// and the release that follow it onto a cell are too. The next press on a cell is reported.
#[test]
fn a_drag_onto_a_cell_from_past_the_last_whole_one_is_not_the_programs() {
    let (mut tab, writes) = shell(&[]);
    pass(&mut tab, Some((6, 12)));
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    let (cols, rows) = pane.client_grid_size(CLIENT).unwrap();
    assert!(cols < GRID.0 && rows < GRID.1);
    print(&mut tab, "\x1b[?1003h\x1b[?1006h");
    written(&writes);
    let send = |tab: &mut Tab, event: NewEvent, (x, y): (usize, usize)| {
        let local = Some((SHELL, Position::new(y as i32, x as u16)));
        let at = outer(((x * 6 / 8).min(VIEW.0 - 1), (y * 12 / 16).min(VIEW.1 - 1)));
        tab.handle_grid_mouse(&event(at), CLIENT, None, local, None)
            .unwrap();
        written(&writes)
    };
    let buttons: [(u8, [NewEvent; 3]); 3] = [
        (
            0,
            [
                MouseEvent::new_left_press_event,
                MouseEvent::new_left_motion_event,
                MouseEvent::new_left_release_event,
            ],
        ),
        (
            1,
            [
                MouseEvent::new_middle_press_event,
                MouseEvent::new_middle_motion_event,
                MouseEvent::new_middle_release_event,
            ],
        ),
        (
            2,
            [
                MouseEvent::new_right_press_event,
                MouseEvent::new_right_motion_event,
                MouseEvent::new_right_release_event,
            ],
        ),
    ];
    let cell = (3, rows - 1);
    for (button, [press, motion, release]) in buttons {
        for outside in [(3, rows), (cols, rows - 1), (cols, rows)] {
            let case = format!("button {button} from {outside:?}");
            assert_eq!(send(&mut tab, press, outside), "", "press, {case}");
            assert_eq!(send(&mut tab, motion, cell), "", "motion, {case}");
            assert_eq!(send(&mut tab, release, cell), "", "release, {case}");

            let at = format!("4;{rows}");
            assert_eq!(
                send(&mut tab, press, cell),
                format!("\x1b[<{button};{at}M"),
                "press on a cell after {case}"
            );
            assert_eq!(
                send(&mut tab, motion, cell),
                format!("\x1b[<{};{at}M", button + 32),
                "motion on a cell after {case}"
            );
            assert_eq!(
                send(&mut tab, release, cell),
                format!("\x1b[<{button};{at}m"),
                "release on a cell after {case}"
            );
        }
    }
}

/// Beside the cells of a program that tracks the mouse, Alt with the wheel does as little as the
/// wheel alone.
#[test]
fn a_prompt_jump_past_the_last_whole_cell_leaves_a_mouse_program_alone() {
    let (mut tab, writes) = shell(&[]);
    pass(&mut tab, Some((6, 12)));
    let (_, rows) = tab
        .get_pane_with_id(SHELL)
        .unwrap()
        .client_grid_size(CLIENT)
        .unwrap();
    for _ in 0..GRID.1 {
        print(
            &mut tab,
            "\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\r\nout\x1b]133;D;0\x07\r\n",
        );
    }
    let jump = |tab: &mut Tab| {
        let mut wheel = MouseEvent::new_scroll_up_event(outer((2, VIEW.1 - 1)));
        wheel.alt = true;
        let local = Some((SHELL, Position::new(rows as i32, 3)));
        written(&writes);
        tab.handle_grid_mouse(&wheel, CLIENT, None, local, None)
            .unwrap();
        let pane = tab.get_pane_with_id(SHELL).unwrap();
        (written(&writes), pane.terminal().unwrap().is_scrolled())
    };
    print(&mut tab, "\x1b[?1003h\x1b[?1006h");
    assert_eq!(jump(&mut tab), (String::new(), false));
    print(&mut tab, "\x1b[?1003l\x1b[?1006l");
    assert_eq!(jump(&mut tab), (String::new(), true));
}

/// A pane tab that is still loading shows its message in the frame, so the shell's own grid, which
/// would hide it, goes until the shell is back.
#[test]
fn a_loading_pane_tab_withdraws_the_own_grid() {
    use yinz_types::pane_tabs::*;
    let (mut tab, _writes) = shell(&["text"]);
    let layout = PaneTabsLayout {
        active: 0,
        tabs: ["Conversation", "Overview"]
            .map(|label| PaneTabDescriptor {
                metadata: Default::default(),
                label: label.into(),
                location: "yinz:fixture-plugin-for-tests".into(),
                initial_cwd: None,
                configuration: BTreeMap::new(),
            })
            .to_vec(),
    };
    let info = tab.mount_pane_tabs(SHELL, layout, 0, CLIENT).unwrap();
    // One row of the content went to the tab bar.
    let own = Some((VIEW.0 * 4 / 3, (VIEW.1 - 1) * 4 / 3));
    let compact = Some((6, 12));
    let grid_size = |tab: &Tab| {
        let pane = tab.get_pane_with_id(SHELL).unwrap();
        pane.client_grid_size(CLIENT)
    };
    pass(&mut tab, compact);
    assert_eq!(grid_size(&tab), own);
    pan(&mut tab, &[Direction::Right]);
    pass(&mut tab, compact);
    let held = tab.get_pane_with_id(SHELL).unwrap().client_view(CLIENT);

    tab.select_pane_tab(info.id, 1, CLIENT).unwrap();
    let shown = pass(&mut tab, compact).join("\n");
    assert!(shown.contains("Loading Overview"), "{shown}");
    assert_eq!(grid_size(&tab), None);
    assert!(!tab.pan_active_pane(Direction::Left, CLIENT));

    tab.select_pane_tab(info.id, 0, CLIENT).unwrap();
    let shown = pass(&mut tab, compact).join("\n");
    assert!(!shown.contains("Loading"), "{shown}");
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    assert_eq!(pane.client_view(CLIENT), held);
}

#[test]
fn a_loading_pane_tab_message_takes_the_terminal_theme() {
    use yinz_terminal::panes::terminal_character::AnsiCode;
    use yinz_types::pane_tabs::*;
    let (mut tab, _writes) = shell(&["text"]);
    let layout = PaneTabsLayout {
        active: 0,
        tabs: ["Conversation", "Overview"]
            .map(|label| PaneTabDescriptor {
                metadata: Default::default(),
                label: label.into(),
                location: "yinz:fixture-plugin-for-tests".into(),
                initial_cwd: None,
                configuration: BTreeMap::new(),
            })
            .to_vec(),
    };
    let info = tab.mount_pane_tabs(SHELL, layout, 0, CLIENT).unwrap();
    tab.select_pane_tab(info.id, 1, CLIENT).unwrap();
    let theme = yinz_types::style::TerminalTheme {
        foreground: (1, 2, 3),
        background: (4, 5, 6),
        ansi: [(7, 8, 9); 16],
    };
    for theme in [Some(theme), None] {
        tab.update_terminal_theme(theme, theme);
        let pane = tab.get_pane_with_id_mut(SHELL).unwrap();
        pane.set_should_render(true);
        let (chunks, ..) = pane.render(Some(CLIENT)).unwrap().unwrap();
        assert_eq!(chunks.len(), pane.get_content_rows());
        for chunk in chunks {
            assert_eq!(
                (chunk.pane_default_fg, chunk.pane_default_bg),
                (
                    theme.map(|theme| AnsiCode::RgbCode(theme.foreground)),
                    theme.map(|theme| AnsiCode::RgbCode(theme.background)),
                )
            );
            assert_eq!(chunk.theme_background, theme.is_some());
        }
    }
}

/// Text twice the normal size: the shell ends inside its pane.
const ENLARGED: CellDensity = CellDensity {
    normal: (8, 16),
    cell: (16, 32),
};

#[test]
fn an_enlarged_shell_leaves_a_pane_tab_message_whole() {
    use yinz_types::pane_tabs::*;
    let (mut tab, _writes) = shell(&["text"]);
    let layout = PaneTabsLayout {
        active: 0,
        tabs: ["Conversation", "Overview"]
            .map(|label| PaneTabDescriptor {
                metadata: Default::default(),
                label: label.into(),
                location: "yinz:fixture-plugin-for-tests".into(),
                initial_cwd: None,
                configuration: BTreeMap::new(),
            })
            .to_vec(),
    };
    let info = tab.mount_pane_tabs(SHELL, layout, 0, CLIENT).unwrap();
    tab.set_pane_density(SHELL, Some(ENLARGED)).unwrap();
    tab.select_pane_tab(info.id, 1, CLIENT).unwrap();
    let shown = pass(&mut tab, None);
    let message: String = "Loading Overview… Select Conversation to return."
        .chars()
        .take(VIEW.0)
        .collect();
    // The first row has the tab bar.
    assert_eq!(shown[1], message);
}

#[test]
fn a_selection_released_below_an_enlarged_shell_ends_with_its_last_row() {
    let (mut tab, _writes) = shell(&[]);
    tab.set_pane_density(SHELL, Some(ENLARGED)).unwrap();
    let (columns, rows) = (VIEW.0 / 2, VIEW.1 / 2);
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    assert_eq!(pane.logical_size(), (columns, rows));
    let lines: Vec<_> = (0..20).map(|line| format!("line {line}")).collect();
    print(&mut tab, &lines.join("\r\n"));
    let pane = tab.get_pane_with_id_mut(SHELL).unwrap();
    pane.terminal_mut().unwrap().scroll_up(8);
    let shown = pass(&mut tab, None);
    let visible: Vec<_> = shown[..rows].iter().map(|row| row.trim_end()).collect();
    assert_eq!(visible, lines[7..12]);
    // Without a motion, which would scroll.
    let mut select = |from, to| {
        for event in [
            MouseEvent::new_left_press_event(outer(from)),
            MouseEvent::new_left_release_event(outer(to)),
        ] {
            tab.handle_mouse_event(&event, CLIENT).unwrap();
        }
        let pane = tab.get_pane_with_id(SHELL).unwrap();
        pane.get_selected_text(CLIENT)
    };
    // Each press is on another cell, so that no two are a double click.
    let from = |column: usize, end: usize| {
        let text = lines[7..end].join("\n");
        Some(text[column..].to_owned())
    };
    assert_eq!(select((0, 0), (columns + 3, rows + 2)), from(0, 12));
    assert_eq!(select((1, 0), (0, rows)), from(1, 12));
    // Beside the grid the row is the pointer's, and all of it is selected.
    assert_eq!(select((2, 0), (columns + 3, 1)), from(2, 9));
}

/// A page is what the enlarged shell shows, not what its pane has room for.
#[test]
fn a_page_of_an_enlarged_shell_passes_over_no_row() {
    let (mut tab, _writes) = shell(&[]);
    tab.set_pane_density(SHELL, Some(ENLARGED)).unwrap();
    let rows = VIEW.1 / 2;
    let lines: Vec<_> = (0..40).map(|line| format!("line {line}")).collect();
    print(&mut tab, &lines.join("\r\n"));
    let mut shown_after = |scroll: &dyn Fn(&mut Tab)| {
        scroll(&mut tab);
        let shown = pass(&mut tab, None);
        shown[..rows]
            .iter()
            .map(|row| row.trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(shown_after(&|_| ()), lines[35..]);
    let up = |tab: &mut Tab| tab.scroll_active_terminal_up_page(CLIENT);
    assert_eq!(shown_after(&up), lines[30..35]);
    let up = |tab: &mut Tab| tab.page_scroll_up_by_pane_id(SHELL).unwrap();
    assert_eq!(shown_after(&up), lines[25..30]);
    let up = |tab: &mut Tab| tab.scroll_active_terminal_up_half_page(CLIENT);
    assert_eq!(shown_after(&up), lines[23..28]);
    let down = |tab: &mut Tab| tab.scroll_active_terminal_down_page(CLIENT).unwrap();
    assert_eq!(shown_after(&down), lines[28..33]);
    let down = |tab: &mut Tab| tab.half_page_scroll_down_by_pane_id(SHELL).unwrap();
    assert_eq!(shown_after(&down), lines[30..35]);
}

/// Nor is it the height of the pane, whose frame has two of these rows.
#[test]
fn a_page_of_a_framed_shell_passes_over_no_row() {
    let (mut tab, _writes) = shell(&[]);
    tab.set_pane_density(SHELL, None).unwrap();
    let lines: Vec<_> = (0..60).map(|line| format!("line {line}")).collect();
    print(&mut tab, &lines.join("\r\n"));
    let mut shown_after = |scroll: &dyn Fn(&mut Tab)| {
        scroll(&mut tab);
        pass(&mut tab, None)
            .iter()
            .map(|row| row.trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(shown_after(&|_| ()), lines[50..]);
    let up = |tab: &mut Tab| tab.scroll_active_terminal_up_page(CLIENT);
    assert_eq!(shown_after(&up), lines[40..50]);
    let up = |tab: &mut Tab| tab.page_scroll_up_by_pane_id(SHELL).unwrap();
    assert_eq!(shown_after(&up), lines[30..40]);
    let up = |tab: &mut Tab| tab.scroll_terminal_page_up(TerminalId::new(1));
    assert_eq!(shown_after(&up), lines[20..30]);
    let down = |tab: &mut Tab| tab.scroll_active_terminal_down_page(CLIENT).unwrap();
    assert_eq!(shown_after(&down), lines[30..40]);
}

/// Half of a page that is one row is still a row.
#[test]
fn half_a_page_scrolls_a_shell_enlarged_to_one_row() {
    let (mut tab, _writes) = shell(&[]);
    let density = CellDensity {
        normal: (8, 16),
        cell: (48, 96),
    };
    tab.set_pane_density(SHELL, Some(density)).unwrap();
    let pane = tab.get_pane_with_id(SHELL).unwrap();
    assert_eq!(pane.logical_size().1, 1);
    let lines: Vec<_> = (0..9).map(|line| line.to_string()).collect();
    print(&mut tab, &lines.join("\r\n"));
    let mut shown_after = |scroll: &dyn Fn(&mut Tab)| {
        scroll(&mut tab);
        pass(&mut tab, None)[0].trim_end().to_owned()
    };
    assert_eq!(shown_after(&|_| ()), "8");
    let up = |tab: &mut Tab| tab.scroll_active_terminal_up_half_page(CLIENT);
    assert_eq!(shown_after(&up), "7");
    let up = |tab: &mut Tab| tab.half_page_scroll_up_by_pane_id(SHELL).unwrap();
    assert_eq!(shown_after(&up), "6");
    let down = |tab: &mut Tab| tab.scroll_active_terminal_down_half_page(CLIENT).unwrap();
    assert_eq!(shown_after(&down), "7");
    let down = |tab: &mut Tab| tab.half_page_scroll_down_by_pane_id(SHELL).unwrap();
    assert_eq!(shown_after(&down), "8");
}

/// The panes of all tabs share the room for images scaled to the frame's cells. What is out of
/// sight must not keep it from what is on screen.
#[test]
fn images_out_of_sight_leave_the_room_for_scaled_ones() {
    const NEIGHBOR: PaneId = PaneId::Terminal(TerminalId::new(2));
    // Room for one image of 20 by 20 pixels at twice its size.
    let store = Rc::new(RefCell::new(KittyImageStore::with_quota(2 * 40 * 40 * 4)));
    let image = format!(
        "\x1b[H\x1b_Ga=T,f=24,s=20,v=20,q=2;{}\x1b\\",
        "/".repeat(1600)
    );
    let open = |shells: &[PaneId]| {
        let mut test_tab = TestTab::new(
            SIZE,
            ModeInfo::default(),
            Box::new(FakeInputOutput::default()),
            test_tab_senders(),
        );
        test_tab.shared.kitty_image_store = store.clone();
        test_tab.shared.character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
            width: 8,
            height: 16,
        })));
        let mut tab = test_tab.build();
        let layout = TiledPaneLayout {
            children: shells.iter().map(|_| TiledPaneLayout::default()).collect(),
            ..Default::default()
        };
        let terminals = shells
            .iter()
            .filter_map(|shell| match shell {
                PaneId::Terminal(id) => Some((*id, None)),
                PaneId::Plugin(_) => None,
            })
            .collect();
        tab.apply_layout(
            layout,
            vec![],
            terminals,
            vec![],
            HashMap::new(),
            CLIENT,
            None,
        )
        .unwrap();
        for shell in shells {
            tab.set_pane_density(*shell, Some(DENSITY)).unwrap();
        }
        tab
    };
    let show = |tab: &mut Tab, shell: PaneId, bytes: &str| {
        if let PaneId::Terminal(id) = shell {
            tab.handle_pty_bytes(id, bytes.as_bytes().to_vec()).unwrap();
        }
    };
    let scaled = |tab: &mut Tab, shell: PaneId| {
        tab.set_force_render();
        tab.render(&mut Output::default(), None).unwrap();
        let pane = tab.get_pane_with_id_mut(shell).unwrap();
        pane.set_should_render(true);
        let (.., images) = pane.render(Some(CLIENT)).unwrap().unwrap();
        assert_eq!(images.len(), 1);
        images[0].scaled_px.is_some()
    };

    let mut hidden = open(&[SHELL]);
    show(&mut hidden, SHELL, &image);
    assert!(scaled(&mut hidden, SHELL));
    let mut tab = open(&[SHELL, NEIGHBOR]);
    show(&mut tab, SHELL, &image);
    assert!(!scaled(&mut tab, SHELL), "the other tab is on screen too");
    hidden.visible(false).unwrap();
    assert!(scaled(&mut tab, SHELL));

    // The program's other screen.
    show(&mut tab, SHELL, &format!("\x1b[?1049h{image}"));
    assert!(scaled(&mut tab, SHELL));

    show(&mut tab, NEIGHBOR, &image);
    assert!(!scaled(&mut tab, NEIGHBOR), "both panes are on screen");
    tab.toggle_pane_fullscreen(NEIGHBOR);
    assert!(scaled(&mut tab, NEIGHBOR));
}
