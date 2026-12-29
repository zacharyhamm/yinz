//! Native windows and an ANSI terminal on one tab, which has a real shell beside two panes of
//! the plugin. Each client has its own text sizes, and all of them share the shell's pty.
use super::*;
use base64::Engine;
use std::{fs::File, os::fd::AsRawFd};
use yinz_types::{
    input::actions::Action,
    keys::{BareKey, KeyWithModifier},
};

/// The panes as `Native::rects` orders them.
const SHELL: usize = 0;
const UPPER: usize = 1;
const LOWER: usize = 2;

/// A pane's position and insets, without the flags that follow the focus.
type Place = (u16, u16, u16, u16, [u8; 4]);

/// The kernel's side of the shell's terminal.
struct Tty(File);

impl Tty {
    /// Columns, rows and both pixel sizes.
    fn window(&self) -> (u16, u16, u16, u16) {
        let mut size = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the descriptor is an open terminal and the ioctl writes one winsize.
        assert_eq!(
            unsafe { libc::ioctl(self.0.as_raw_fd(), libc::TIOCGWINSZ, &mut size) },
            0
        );
        (size.ws_col, size.ws_row, size.ws_xpixel, size.ws_ypixel)
    }

    /// Wait for a size, which the kernel has once a resize call has returned.
    #[track_caller]
    fn wait(&self, session: &Session, expected: (u16, u16, u16, u16)) {
        session.resizes.wait_until_described(
            "the shell's kernel window size",
            WAIT,
            |_| (self.window() == expected).then_some(()),
            |count| format!("{:?}, wanted {expected:?}, {count} resizes", self.window()),
        );
    }
}

fn in_cells((cols, rows): (u16, u16), cell: (u16, u16)) -> (u16, u16, u16, u16) {
    (cols, rows, cols * cell.0, rows * cell.1)
}

/// A shell on the left, two panes of an unshared plugin on the right, and the window that
/// started them, which has the shell focused.
fn start(settings: &str) -> (Session, Native, Tty) {
    let dir = session_dir();
    let script = dir.path().canonicalize().unwrap().join("shell");
    yinz_test_support::write_warm_script(&script, include_str!("mixed_clients_shell.sh"));
    let report = script.with_extension("tty");
    nix::unistd::mkfifo(&report, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let started = Watched::new(None::<String>);
    {
        let started = started.clone();
        thread::spawn(move || *started.lock() = Some(fs::read_to_string(report).unwrap()));
    }
    let layout = format!(
        "layout {{
            pane split_direction=\"vertical\" {{
                pane command=\"{}\" focus=true
                pane {{
                    pane {{ plugin location=\"panel\"; }}
                    pane {{ plugin location=\"panel\"; }}
                }}
            }}
        }}",
        script.display()
    );
    // Without a supervisor the shell is this process's own child, on the same kernel pty calls.
    let settings = format!("detachable_panes false\n{settings}");
    let (session, native) = Session::start(dir, &layout, false, &settings);
    let tty = started.wait_until("the shell to name its terminal", WAIT, Clone::clone);
    (session, native, Tty(File::open(tty.trim()).unwrap()))
}

fn key(key: KeyWithModifier, raw_bytes: &[u8]) -> ClientToServerMsg {
    ClientToServerMsg::Key {
        key,
        raw_bytes: raw_bytes.to_vec(),
        is_kitty_keyboard_protocol: false,
    }
}

fn press(peer: &mut Peer, pressed: KeyWithModifier, raw_bytes: &[u8]) {
    peer.send(key(pressed, raw_bytes));
}

fn press_char(peer: &mut Peer, key: char) {
    let raw = key.to_string();
    press(
        peer,
        KeyWithModifier::new(BareKey::Char(key)),
        raw.as_bytes(),
    );
}

/// Enter Scroll mode, or leave it.
fn toggle_scroll_mode(peer: &mut Peer) {
    let key = KeyWithModifier::new(BareKey::Char('s')).with_ctrl_modifier();
    press(peer, key, b"\x13");
}

/// Type a word for the shell's script.
fn enter(peer: &mut Peer, word: &str) {
    word.chars().for_each(|key| press_char(peer, key));
    press(peer, KeyWithModifier::new(BareKey::Enter), b"\r");
}

/// What the script has drawn at `size`, with what a click added in later rows.
fn picture((cols, rows): (u16, u16), draws: usize, added: &[String]) -> Vec<String> {
    let (cols, rows) = (usize::from(cols), usize::from(rows));
    let mut picture = vec![" ".repeat(cols); rows];
    let mut put = |row: usize, col: usize, text: &str| {
        picture[row].replace_range(col..col + text.len(), text);
    };
    put(0, 0, &format!("SIZE {cols}x{rows} #{draws}"));
    put(1, cols - 5, "RIGHT");
    put(rows - 1, 20, "BOTTOM");
    put(rows - 1, cols - 4, "EDGE");
    for (row, text) in added.iter().enumerate() {
        put(row + 2, 0, text);
    }
    picture
}

/// The part of `rows` that a client with `size` cells sees from `offset`.
fn part(rows: &[String], offset: (u16, u16), size: (u16, u16)) -> Vec<String> {
    let (col, row) = (usize::from(offset.0), usize::from(offset.1));
    rows[row..row + usize::from(size.1)]
        .iter()
        .map(|row| row[col..col + usize::from(size.0)].to_owned())
        .collect()
}

/// The border between the shell and the plugin, without the title row.
fn divider(rows: &[String], shell: &PaneRect) -> String {
    let column = usize::from(shell.x + shell.cols - 1);
    let rows = rows[1..].iter();
    rows.map(|row| row.chars().nth(column).unwrap()).collect()
}

impl Native {
    fn places(&self) -> Vec<Place> {
        self.rects()
            .iter()
            .map(|(_, r)| (r.x, r.y, r.cols, r.rows, [r.top, r.bottom, r.left, r.right]))
            .collect()
    }

    fn frame(&self) -> Vec<String> {
        let rows = self.cells.chunks(self.cols);
        rows.map(|row| row.iter().map(WireCell::character).collect())
            .collect()
    }

    fn rect(&self, nth: usize) -> PaneRect {
        self.pane(nth).unwrap().0
    }
}

impl Terminal {
    /// What this terminal has where `rect` is.
    fn content(&self, rect: &PaneRect) -> Vec<String> {
        // A title can hold a wide character, which makes only its own row shorter.
        let rows = self.rows();
        let rows: Vec<Vec<char>> = rows.iter().map(|row| row.chars().collect()).collect();
        content(rect, SIZE.cols, |at| rows[at / SIZE.cols][at % SIZE.cols])
    }

    #[track_caller]
    fn wait_for(&mut self, rect: &PaneRect, wanted: &[String]) {
        self.wait(&format!("{wanted:#?}"), |terminal| {
            terminal.content(rect) == wanted
        });
    }

    fn mouse(&mut self, event: MouseEvent) {
        self.peer.send(ClientToServerMsg::Action {
            action: Action::MouseEvent { event },
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        });
    }

    /// The text that the server copied to this terminal, once there is some.
    #[track_caller]
    fn clipboard(&mut self) -> String {
        self.wait("a copy", |terminal| !terminal.copied.is_empty());
        let copied = self.copied.concat();
        let encoded = copied
            .strip_prefix("\x1b]52;c;")
            .and_then(|copied| copied.strip_suffix("\x1b\\"))
            .unwrap_or_else(|| panic!("not one OSC 52 copy: {copied:?}"));
        let text = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        String::from_utf8(text).unwrap()
    }
}

#[test]
fn native_and_ansi_viewers_share_a_tab_at_their_own_text_sizes() {
    let (session, mut native, tty) = start("plugin_text_sizes { panel \"compact\"; }");
    let client = native.client;
    native.wait("compact plugin panes", |window| {
        [UPPER, LOWER].into_iter().all(|pane| {
            window.compact(pane)
                && window.shown(pane) == drawn(window.compact_size(pane), client, "none")
        })
    });
    assert!(native.focuses(SHELL) && native.grid(SHELL).is_none());
    // Both clients have the same frame, so the rectangles hold for the terminal too.
    let places = native.places();
    let rects = [SHELL, UPPER, LOWER].map(|pane| native.rect(pane));
    let normal = rects.map(|rect| (rect.content_cols(), rect.content_rows()));
    let compact = [SHELL, UPPER, LOWER].map(|pane| native.compact_size(pane));
    let borders = divider(&native.frame(), &rects[SHELL]);
    assert_eq!(borders, "│".repeat(SIZE.rows - 1));

    let mut terminal = Terminal::attach(&session);
    let other = terminal.client;
    let plain = [UPPER, LOWER].map(|pane| drawn(normal[pane], other, "none"));
    // The terminal's plugin panes and the split never change.
    let undisturbed = |terminal: &Terminal| {
        for (pane, plain) in [UPPER, LOWER].into_iter().zip(&plain) {
            assert_eq!(&terminal.content(&rects[pane]), plain);
        }
        assert_eq!(divider(&terminal.rows(), &rects[SHELL]), borders);
    };
    terminal.wait_for(&rects[UPPER], &plain[0]);
    terminal.wait_for(&rects[LOWER], &plain[1]);
    undisturbed(&terminal);

    // One pane goes back to normal text, and the other keeps the cells only this window has.
    native.focus(UPPER);
    native
        .peer
        .send(ClientToServerMsg::PaneTextSize(PaneTextSize::Normal));
    native.wait("the pane with normal text", |window| {
        window.pane(UPPER).is_some()
            && window.grid(UPPER).is_none()
            && window.shown(UPPER) == drawn(normal[UPPER], client, "none")
    });
    native.focus(LOWER);
    let last = (compact[LOWER].0 - 1, compact[LOWER].1 - 1);
    assert!(last.0 >= normal[LOWER].0 && last.1 >= normal[LOWER].1);
    native.click(LOWER, last);
    let hit = format!("{},{}", last.0, last.1);
    native.wait("the click in the last cell", |window| {
        window.shown(LOWER) == drawn(compact[LOWER], client, &hit)
    });

    // The compact shell has the same size in the kernel, in its own words and in the window.
    native.focus(SHELL);
    tty.wait(&session, in_cells(normal[SHELL], NORMAL));
    native
        .peer
        .send(ClientToServerMsg::PaneTextSize(PaneTextSize::Compact));
    let window = in_cells(compact[SHELL], COMPACT);
    tty.wait(&session, window);
    enter(&mut native.peer, "draw");
    let whole = picture(compact[SHELL], 1, &[]);
    native.wait("the whole compact shell", |window| {
        window.compact(SHELL) && window.shown(SHELL) == whole
    });
    terminal.wait_for(&rects[SHELL], &part(&whole, (0, 0), normal[SHELL]));
    let resizes = *session.resizes.lock();

    // The markers past both edges are half a view away at most, so one key reaches each.
    let end = (
        compact[SHELL].0 - normal[SHELL].0,
        compact[SHELL].1 - normal[SHELL].1,
    );
    toggle_scroll_mode(&mut terminal.peer);
    press_char(&mut terminal.peer, '.');
    terminal.wait_for(&rects[SHELL], &part(&whole, (end.0, 0), normal[SHELL]));
    press_char(&mut terminal.peer, '\'');
    terminal.wait_for(&rects[SHELL], &part(&whole, end, normal[SHELL]));
    undisturbed(&terminal);

    // Nothing has read the window's socket since the terminal panned. The plugin's answer to a
    // new click comes after whatever the pans sent, and does not draw the shell again.
    let unchanged = |window: &Native| {
        assert_eq!(window.shown(SHELL), whole);
        assert_eq!(window.places(), places);
        assert_eq!(divider(&window.frame(), &rects[SHELL]), borders);
    };
    native.click(LOWER, (0, 0));
    native.wait_checking("the focus", unchanged, |window| window.focuses(LOWER));
    native.click(LOWER, (3, 2));
    native.wait_checking("a click after the pans", unchanged, |window| {
        window.shown(LOWER) == drawn(compact[LOWER], client, "3,2")
    });
    unchanged(&native);
    assert_eq!((tty.window(), *session.resizes.lock()), (window, resizes));
    native.focus(SHELL);

    // Both clients click the last cell of the shared grid, each where it sees it.
    let edge = (compact[SHELL].0 - 1, compact[SHELL].1 - 1);
    let on_terminal = |col: u16| {
        let line = rects[SHELL].content_y() + edge.1 - end.1;
        Position::new(line.into(), rects[SHELL].content_x() + col - end.0)
    };
    let report = format!("[<0;{0};{1}M[<0;{0};{1}m", edge.0 + 1, edge.1 + 1);
    let mut added = vec![];
    for clicks in 1..=2 {
        enter(&mut native.peer, "click");
        added.clear();
        added.push(format!("READY {clicks}"));
        if clicks == 2 {
            added.push(format!("CLICK 1 {report}"));
        }
        native.wait("the request for a click", |window| {
            window.shown(SHELL) == picture(compact[SHELL], 1, &added)
        });
        if clicks == 1 {
            terminal.mouse(MouseEvent::new_left_press_event(on_terminal(edge.0)));
            terminal.mouse(MouseEvent::new_left_release_event(on_terminal(edge.0)));
        } else {
            native.click(SHELL, edge);
        }
        added.truncate(1);
        added.push(format!("CLICK {clicks} {report}"));
        native.wait("the reported click", |window| {
            window.shown(SHELL) == picture(compact[SHELL], 1, &added)
        });
        // The report went through the queue that a resize by the pans would have used.
        assert_eq!((tty.window(), *session.resizes.lock()), (window, resizes));
    }

    // The program no longer takes the mouse, so a drag selects and copies. A selection ends
    // before the pointer, which is on the border here.
    let whole = picture(compact[SHELL], 1, &added);
    terminal.wait_for(&rects[SHELL], &part(&whole, end, normal[SHELL]));
    terminal.mouse(MouseEvent::new_left_press_event(on_terminal(edge.0 - 3)));
    terminal.mouse(MouseEvent::new_left_motion_event(on_terminal(edge.0 + 1)));
    terminal.mouse(MouseEvent::new_left_release_event(on_terminal(edge.0 + 1)));
    assert_eq!(terminal.clipboard(), "EDGE");
    press_char(&mut terminal.peer, 'v');
    terminal.wait_for(&rects[SHELL], &part(&whole, (0, 0), normal[SHELL]));
    toggle_scroll_mode(&mut terminal.peer);
    undisturbed(&terminal);

    native
        .peer
        .send(ClientToServerMsg::PaneTextSize(PaneTextSize::Reset));
    tty.wait(&session, in_cells(normal[SHELL], NORMAL));
    enter(&mut native.peer, "draw");
    let whole = picture(normal[SHELL], 2, &[]);
    native.wait("the ordinary shell", |window| {
        window.pane(SHELL).is_some() && window.grid(SHELL).is_none() && window.shown(SHELL) == whole
    });
    terminal.wait_for(&rects[SHELL], &whole);
    undisturbed(&terminal);
    assert_eq!(native.places(), places);
    assert_eq!(divider(&native.frame(), &rects[SHELL]), borders);
    session.finish();
}

#[test]
fn unconfigured_sessions_stay_normal_and_older_windows_can_pan() {
    let (session, mut native, tty) = start("");
    let mut older = Native::attach(&session, false);
    let mut terminal = Terminal::attach(&session);
    let rects = [SHELL, UPPER, LOWER].map(|pane| native.rect(pane));
    let normal = rects.map(|rect| (rect.content_cols(), rect.content_rows()));
    let compact = native.compact_size(SHELL);
    let ordinary = in_cells(normal[SHELL], NORMAL);
    tty.wait(&session, ordinary);

    for pane in [UPPER, LOWER] {
        let plain = drawn(normal[pane], terminal.client, "none");
        terminal.wait_for(&rects[pane], &plain);
    }
    older.wait("the focused shell", |window| window.focuses(SHELL));
    // The shell reads a word after every resize that was asked for before it was typed. So the
    // first one ends the resizes that attaching made, and the second would follow one for the
    // older window's choice, which does nothing.
    enter(&mut older.peer, "draw");
    older.wait("the first drawing", |window| {
        window.shown(SHELL) == picture(normal[SHELL], 1, &[])
    });
    let resizes = *session.resizes.lock();
    older
        .peer
        .send(ClientToServerMsg::PaneTextSize(PaneTextSize::Compact));
    enter(&mut older.peer, "draw");
    let whole = picture(normal[SHELL], 2, &[]);
    for window in [&mut native, &mut older] {
        let client = window.client;
        window.wait("ordinary panes", |window| {
            window.shown(SHELL) == whole
                && [UPPER, LOWER]
                    .into_iter()
                    .all(|pane| window.shown(pane) == drawn(normal[pane], client, "none"))
        });
        assert!([SHELL, UPPER, LOWER]
            .into_iter()
            .all(|pane| window.grid(pane).is_none()));
    }
    terminal.wait_for(&rects[SHELL], &whole);
    assert_eq!((tty.window(), *session.resizes.lock()), (ordinary, resizes));

    native
        .peer
        .send(ClientToServerMsg::PaneTextSize(PaneTextSize::Compact));
    let window = in_cells(compact, COMPACT);
    tty.wait(&session, window);
    enter(&mut native.peer, "draw");
    let whole = picture(compact, 3, &[]);
    native.wait("the whole compact shell", |window| {
        window.compact(SHELL) && window.shown(SHELL) == whole
    });
    older.wait("the part around the cursor", |window| {
        window.shown(SHELL) == part(&whole, (0, 0), normal[SHELL])
    });

    // Its choice neither resets the shell nor waits to take the size over.
    let resizes = *session.resizes.lock();
    for choice in [
        PaneTextSize::Normal,
        PaneTextSize::Reset,
        PaneTextSize::Compact,
    ] {
        older.peer.send(ClientToServerMsg::PaneTextSize(choice));
    }
    toggle_scroll_mode(&mut older.peer);
    press_char(&mut older.peer, '.');
    press_char(&mut older.peer, '\'');
    let end = (compact.0 - normal[SHELL].0, compact.1 - normal[SHELL].1);
    older.wait("the last cells", |window| {
        window.shown(SHELL) == part(&whole, end, normal[SHELL])
    });
    toggle_scroll_mode(&mut older.peer);
    enter(&mut older.peer, "draw");
    native.wait("the shell drawn for the older window", |window| {
        window.shown(SHELL) == picture(compact, 4, &[])
    });
    assert_eq!((tty.window(), *session.resizes.lock()), (window, resizes));

    session.detach(native);
    tty.wait(&session, ordinary);
    enter(&mut older.peer, "draw");
    let whole = picture(normal[SHELL], 5, &[]);
    older.wait("the ordinary shell", |window| window.shown(SHELL) == whole);
    terminal.wait_for(&rects[SHELL], &whole);
    session.finish();
}

impl Native {
    fn input_char(&mut self, typed: char) {
        let raw = typed.to_string();
        self.input(key(
            KeyWithModifier::new(BareKey::Char(typed)),
            raw.as_bytes(),
        ));
    }

    fn input_key(&mut self, pressed: BareKey, raw_bytes: &[u8]) {
        self.input(key(KeyWithModifier::new(pressed), raw_bytes));
    }

    /// Wait until the server has answered for everything typed here, and `ready`.
    #[track_caller]
    fn wait_acknowledged(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        self.wait(what, |window| {
            window.input_ack == window.inputs && ready(window)
        });
    }

    fn action(&mut self, action: Action) {
        self.peer.send(ClientToServerMsg::Action {
            action,
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        });
    }

    fn popups(&self) -> usize {
        self.geometry.panes.iter().filter(|r| r.popup()).count()
    }

    fn shows_text(&self, text: &str) -> bool {
        self.frame().iter().any(|row| row.contains(text))
    }
}

#[test]
fn handled_input_is_acknowledged_in_a_pane_the_palette_and_a_menu() {
    let (session, first, _tty) = start("");
    let mut window = Native::attach_acknowledged(&session);
    window.wait("the focused shell", |window| window.focuses(SHELL));
    let rect = window.rect(SHELL);
    let size = (rect.content_cols(), rect.content_rows());

    // The script's terminal echoes nothing, so the letter leaves no trace.
    window.input_char('d');
    let before = window.shown(SHELL);
    window.wait_acknowledged("a key that draws nothing", |_| true);
    assert_eq!(window.shown(SHELL), before);
    window.input(ClientToServerMsg::Text("ra".into()));
    window.input(ClientToServerMsg::Paste("w".into()));
    window.input_key(BareKey::Enter, b"\r");
    window.wait_acknowledged("a word that draws", |window| {
        window.shown(SHELL) == picture(size, 1, &[])
    });

    window.action(Action::ToggleCommandPalette);
    window.wait("the palette", |window| window.popups() > 0);
    assert!(!window.shows_text("zqzq"));
    "zqzq".chars().for_each(|typed| window.input_char(typed));
    window.wait_acknowledged("the palette's input", |window| window.shows_text("zqzq"));
    window.input_key(BareKey::Esc, b"\x1b");
    window.wait_acknowledged("the closed palette", |window| window.popups() == 0);

    window.pointer(SHELL, (4, 4), MouseEvent::new_right_press_event);
    window.wait("the context menu", |window| window.popups() > 0);
    window.input_key(BareKey::Down, b"\x1b[B");
    window.wait_acknowledged("a key in the menu", |window| window.popups() > 0);
    window.input_key(BareKey::Esc, b"\x1b");
    window.wait_acknowledged("the closed menu", |window| window.popups() == 0);
    drop(first);
    session.finish();
}

/// The window that started the session asks for nothing, and `apply` fails if it is sent a count.
#[test]
fn handled_input_counts_stay_with_the_window_that_typed() {
    let (session, mut plain, _tty) = start("");
    // Only wait drives a window's render handshake. Finish measuring each window
    // before another attachment can change the layout epoch of its report.
    let attach = || {
        let mut window = Native::attach_acknowledged(&session);
        window.wait("the focused shell", |window| window.focuses(SHELL));
        window
    };
    let mut left = attach();
    let mut right = attach();
    // More from one than from the other, so that a count that went astray is too large or late.
    for typed in "draw".chars() {
        left.input_char(typed);
        left.wait_acknowledged("its own key", |_| true);
    }
    for _ in 0..2 {
        right.input_key(BareKey::Enter, b"\r");
    }
    let rect = left.rect(SHELL);
    let whole = picture((rect.content_cols(), rect.content_rows()), 1, &[]);
    right.wait_acknowledged("its own keys", |window| window.shown(SHELL) == whole);
    left.wait("the other window's drawing", |window| {
        window.shown(SHELL) == whole
    });
    plain.wait("the drawing", |window| window.shown(SHELL) == whole);
    assert_eq!((left.input_ack, right.input_ack), (4, 2));
    session.finish();
}

/// A window keeps the sessions it has bookmarked attached while it shows another one. Nobody sees
/// this session there, so the window's size must not hold back a viewer who does look at it.
#[test]
fn a_window_that_shows_another_session_does_not_limit_a_visible_viewer() {
    let (session, mut native) = Session::with_plugin_pane(true);
    // The pane has its compact grid before the plugin has drawn in it.
    let client = native.client;
    native.wait("the plugin", |window| {
        window.compact(0) && window.shown(0) == drawn(window.compact_size(0), client, "none")
    });
    let small = native.normal_size(0);
    let own = native.shown(0);
    let mut terminal = Terminal::attach(&session);
    let other = terminal.client;
    terminal.wait_for_any(&[drawn(small, other, "none")]);
    terminal.resize(Size {
        cols: SIZE.cols + 30,
        rows: SIZE.rows + 10,
    });
    let shared = drawn(small, other, "none");
    terminal.wait_for_any(std::slice::from_ref(&shared));

    native.peer.send(ClientToServerMsg::HostTerminalParked);
    let whole = drawn((small.0 + 30, small.1 + 10), other, "none");
    terminal.wait("the pane at the terminal's own size", |terminal| {
        terminal.shows(&whole)
    });
    // The hidden window keeps up with the part of the larger tab that fits it.
    native.wait("the larger tab", |window| window.shown(0) != own);

    // As a window reports when it returns to the bookmark.
    for message in [
        ClientToServerMsg::HostTerminalFocusChanged { focused: true },
        ClientToServerMsg::HostTerminalShown { focused: true },
    ] {
        native.peer.send(message);
    }
    terminal.wait_for_any(&[shared]);
    native.wait("its own picture again", |window| window.shown(0) == own);
    session.finish();
}
