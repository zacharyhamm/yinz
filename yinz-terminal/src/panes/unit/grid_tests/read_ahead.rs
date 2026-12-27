//! A dump of a pane can include output that the pane holds back while somebody reads further up.
use super::*;
use crate::panes::grid::{FullDump, LinesAbove};
use crate::panes::kitty_graphics::KittyApcInterceptor;
use crate::panes::kitty_test_support;
use crate::panes::kitty_test_support::{apc_b64, apc_raw, marked_temp_file, rgb_block};

const HEIGHT: usize = 12;
const WIDTH: usize = 80;

/// A grid with the parsers that a pane feeds it through.
struct Feed {
    grid: Grid,
    parser: vte::Parser,
    interceptor: KittyApcInterceptor,
}

impl Feed {
    fn new(output: &[u8]) -> Self {
        let mut feed = Feed {
            grid: create_grid_with_size_and_raw(HEIGHT, WIDTH, b""),
            parser: vte::Parser::new(),
            interceptor: KittyApcInterceptor::new(),
        };
        *feed.grid.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 10,
            height: 20,
        });
        feed.print(output);
        feed
    }

    fn print(&mut self, output: &[u8]) {
        kitty_test_support::feed_bytes(
            &mut self.grid,
            &mut self.parser,
            &mut self.interceptor,
            output,
        );
    }

    fn dump_after(&self, output: &[&[u8]], ansi: bool) -> FullDump {
        self.grid.full_dump_after(
            self.parser.clone(),
            self.interceptor.clone(),
            Default::default(),
            output.iter().copied(),
            ansi,
        )
    }
}

/// Asserts for a split of `output` at every `step` bytes that a dump of a pane that has the first
/// part, with the second part waiting, is the one it gives once it is at the bottom and has both.
/// The dump leaves the pane as it was: up to then it shows the same rows.
fn assert_dumps_read_ahead(name: &str, output: &[u8], step: usize) {
    let dumps = |grid: &Grid| [false, true].map(|ansi| grid.full_dump(ansi).text);
    let printed_at_once = dumps(&Feed::new(output).grid);
    for split in (0..output.len()).step_by(step) {
        let (parsed, waiting) = output.split_at(split);
        let (one, other) = waiting.split_at(waiting.len() / 2);
        for up in [0, 3] {
            let context = format!("{name}: byte {split}, {up} up");
            let mut pane = Feed::new(parsed);
            pane.grid.move_viewport_up(up);
            let shown = pane.grid.dump_screen_with_ansi(false);
            let ahead = [false, true].map(|ansi| pane.dump_after(&[one, other], ansi).text);
            assert_eq!(pane.grid.dump_screen_with_ansi(false), shown, "{context}");

            pane.grid.reset_viewport();
            pane.print(waiting);
            assert_eq!(ahead, dumps(&pane.grid), "{context}");
            if up == 0 {
                assert_eq!(ahead, printed_at_once, "{context}");
            }
        }
    }
}

#[test]
fn a_dump_reads_as_it_will_once_recorded_output_is_parsed() {
    for name in [
        "clear_scroll_region",
        "emacs_longbuf_tutorial",
        "fish_and_bandwhich",
        "git_diff_scrollup",
        "top_and_quit",
        "vim_ctrl_u",
        "vttest1-5",
        "vttest2-13",
        "wide_characters_full",
    ] {
        let output = read_fixture(name);
        assert_dumps_read_ahead(name, &output, output.len() / 23);
    }
}

#[test]
fn a_dump_goes_on_from_the_middle_of_a_sequence() {
    let lines: String = (0..20).map(|line| format!("line {line}\r\n")).collect();
    let long = "a line that wraps at a space ".repeat(8);
    let text = [
        // Styles, characters of several bytes and of two cells, combining marks and a link.
        "\x1b[1;38;2;10;20;30mbold\x1b[0m 日本 e\u{301} \x1b]8;;https://example.com\x07link\x1b]8;;\x07",
        &long,
        // Tab stops, a character set, repetition, saved cursor, insertion and an erased line.
        "\x1b[3g\x1b[9G\x1bH\r\tx\x1b(0lqk\x1b(B=\x1b[5b\x1b7\x1b[4habc\x1b[4l\x1b8d\r\x1b[2Kstatus",
        // Margins, a scroll within them, and a cursor counted from them.
        "\x1b[3;8r\x1b[?6h\x1b[2;1Hin the margins\r\n\n\n\n\n\n\nx\x1b[?6l\x1b[r\x1b[12;1H",
        // A full-screen program that quits, and a synchronized frame.
        "\x1b[?1049hfull screen\x1b[2;2H\x1b[?1049l\x1b[?2026hframe\x1b[?2026l",
        &format!("{UI_COMPONENT_DCS_PREFIX}text;/2/20/1;65,66,67\x1b\\"),
        // Queries that a pane waits for the answer of.
        "\r\n\x1b[14t\x1b]52;c;?\x07\x1b[6nafter the queries\r\n",
    ];
    let output = format!("{lines}{}", text.join("\r\n"));
    assert_dumps_read_ahead("text", output.as_bytes(), 1);
}

#[test]
fn a_dump_leaves_room_for_images() {
    let mut output = b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n9\r\n10\r\n11\r\n12\r\n".to_vec();
    let raster = rgb_block(30, 50);
    let encoded = BASE64_ENCODER.encode(&raster);
    let (start, end) = encoded.split_at(400);
    for part in [
        // Two columns and three rows of Sixel.
        b"\x1bPq#1;2;100;0;0#1!20~-!20~-!20~-!20~-!20~-!20~-!20~\x1b\\sixel\r\n".to_vec(),
        // Sent in two chunks, and shown later by its ID and by its number.
        apc_raw("a=t,f=24,s=30,v=50,i=7,q=2,m=1", start.as_bytes()),
        apc_raw("m=0", end.as_bytes()),
        b"sent".to_vec(),
        apc_b64("a=t,f=24,s=30,v=50,I=3,q=2", &raster),
        apc_raw("a=p,i=7,q=2", b""),
        b"shown\r\n".to_vec(),
        apc_raw("a=p,I=3,c=4,q=2", b""),
        b"scaled\r\n".to_vec(),
        // Not shown any more.
        apc_raw("a=d,d=I,i=7,q=2", b""),
        apc_raw("a=p,i=7,q=2", b""),
        b"gone\r\n".to_vec(),
        apc_b64("a=T,f=24,s=30,v=50,q=2", &raster),
        b"without an ID".to_vec(),
    ] {
        output.extend(part);
    }
    assert_dumps_read_ahead("images", &output, 41);
}

#[test]
fn a_dump_has_no_effect_but_its_text() {
    let lines: String = (0..30).map(|line| format!("line {line}\r\n")).collect();
    let mut pane = Feed::new(lines.as_bytes());
    let images = pane.grid.kitty.grid.kitty_image_store.clone();
    let sixels = pane.grid.sixel_grid.sixel_image_store.clone();
    let links = pane.grid.link_handler.clone();
    pane.grid.move_viewport_up(5);

    let raster = rgb_block(30, 50);
    let file = marked_temp_file(&raster);
    let mut waiting = b"\x1b]0;title\x07\x07\x1b]52;c;Y29weQ==\x07\x1b]9;note\x07\x1b[6n\x1b[14t\
        \x1b]7;file:///tmp\x07\x1b]8;;https://example.com\x07link\x1b]8;;\x07\x1bPq!20~\x1b\\"
        .to_vec();
    waiting.extend(apc_b64("a=T,f=24,s=30,v=50,i=1,t=t", &file.payload()));
    waiting.extend(b"last");
    for ansi in [false, true] {
        let dump = pane.dump_after(&[&waiting], ansi);
        assert!(dump.text.contains("last"), "{}", dump.text);
    }

    let grid = &pane.grid;
    assert!(file.exists(), "the pane still has to read the image");
    assert_eq!(images.borrow().image_count(), 0);
    assert_eq!(sixels.borrow().image_count(), 0);
    assert!(links.borrow().links().is_empty());
    assert!(grid.pending_messages_to_pty.is_empty());
    assert!(grid.pending_forwarded_queries.is_empty());
    assert!(grid.pending_clipboard_updates.is_empty());
    assert!(grid.pending_desktop_notifications.is_empty());
    assert!(grid.pending_osc7_cwd.is_none() && grid.title.is_none() && !grid.ring_bell);

    // All of it happens when the pane parses the output.
    pane.grid.reset_viewport();
    pane.print(&waiting);
    let grid = &pane.grid;
    assert!(!file.exists());
    assert_eq!(images.borrow().image_count(), 1);
    assert_eq!(sixels.borrow().image_count(), 1);
    assert_eq!(links.borrow().links().len(), 1);
    assert!(!grid.pending_messages_to_pty.is_empty());
    assert!(!grid.pending_forwarded_queries.is_empty());
    assert!(!grid.pending_clipboard_updates.is_empty());
    assert!(!grid.pending_desktop_notifications.is_empty());
    assert!(grid.pending_osc7_cwd.is_some() && grid.title.is_some() && grid.ring_bell);
}

/// The scrollback editor opens at the line somebody looks at, also when the output that waited
/// pushed older lines out of the scrollback.
#[test]
fn a_dump_tells_the_line_that_is_shown() {
    const LIMIT: usize = 40;
    let numbered = |name: &str, count: usize| -> String {
        (0..count)
            .map(|line| format!("{name} {line}\r\n"))
            .collect()
    };
    let line = |dump: &FullDump| {
        let line = dump.text.lines().nth(dump.line - 1);
        line.unwrap_or_default().to_owned()
    };
    let mut pane = Feed::new(b"");
    pane.grid.lines_above = LinesAbove::new(LIMIT);
    pane.print(numbered("before", 100).as_bytes());
    let bottom = pane.dump_after(&[b"next\r\nlast"], false);
    assert_eq!(line(&bottom), "last", "at the bottom");

    pane.grid.move_viewport_up(20);
    assert_eq!(line(&pane.grid.full_dump(false)), "before 80");
    for (waiting, expected) in [
        (String::new(), "before 80"),
        (numbered("after", 3), "before 80"),
        (numbered("after", 25), "before 80"),
        // The line is gone.
        (numbered("after", 60), "after 9"),
        ("\x1b[3Jend".to_owned(), "before 89"),
        ("\x1bcend".to_owned(), "end"),
        ("\x1b[?1049happlication\x1b[?1049l".to_owned(), "before 80"),
        // An application that fills the screen has no scrollback.
        ("\x1b[?1049happlication".to_owned(), "application"),
    ] {
        for ansi in [false, true] {
            let mut dump = pane.dump_after(&[waiting.as_bytes()], ansi);
            dump.text = dump.text.replace("\x1b[m", "");
            assert_eq!(line(&dump), expected, "{waiting:?}");
        }
    }
}
