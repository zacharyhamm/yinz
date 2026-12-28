use super::{create_grid_with_size_and_raw, feed_bytes, Grid};
use crate::output::{CharacterChunk, NativeRenderState, Output};
use crate::panes::terminal_character::{AnsiCode, LinkAnchor, NamedColor, TerminalCharacter};
use crate::ClientId;

#[derive(Default)]
struct LinkedText {
    uri: String,
    glyphs: Vec<(char, String)>,
}

impl vte::Perform for LinkedText {
    fn print(&mut self, character: char) {
        if !self.uri.is_empty() {
            self.glyphs.push((character, self.uri.clone()));
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if params.first() == Some(&b"8".as_slice()) {
            self.uri = String::from_utf8(params[2].to_vec()).unwrap();
        }
    }
}

fn assert_serialized_link(grid: &Grid, chunks: Vec<CharacterChunk>, text: &str, uri: &str) {
    let mut output = Output::new(
        Default::default(),
        Default::default(),
        true,
        true,
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
    );
    let client = ClientId::new(1);
    output.add_clients(&[client].into(), grid.link_handler.clone(), None);
    output
        .add_character_chunks_to_client(client, chunks, None)
        .unwrap();
    let bytes = output.serialize().unwrap().remove(&client).unwrap();
    let mut linked = LinkedText::default();
    vte::Parser::new().advance(&mut linked, bytes.as_bytes());
    assert_eq!(
        linked.glyphs,
        text.chars()
            .map(|c| (c, uri.to_owned()))
            .collect::<Vec<_>>()
    );
}

fn assert_stored_link(grid: &Grid, text: &str, uri: &str) {
    let rows = grid
        .lines_above
        .iter()
        .chain(&grid.viewport)
        .chain(&grid.lines_below);
    let linked: Vec<_> = rows
        .clone()
        .flat_map(|row| &row.columns)
        .filter_map(|c| match c.styles.link_anchor {
            Some(LinkAnchor::Start(id)) => Some((c.character, id)),
            _ => None,
        })
        .collect();
    assert_eq!(linked, text.chars().map(|c| (c, 0)).collect::<Vec<_>>());
    let chunks = rows
        .enumerate()
        .map(|(y, row)| CharacterChunk::new(row.columns.iter().cloned().collect(), 0, y))
        .collect();
    assert_serialized_link(grid, chunks, text, uri);
}

#[test]
fn automatic_hyperlinks_keep_the_ascii_final_glyph_and_exclude_punctuation() {
    let url = "https://example.com/a";
    for suffix in [" ", ".,!?; next", "\r\nnext"] {
        let mut grid =
            create_grid_with_size_and_raw(4, 80, format!("note: {url}{suffix}").as_bytes());
        let chunks = grid.read_changes(0, 0).0;
        assert_serialized_link(&grid, chunks, url, url);
        assert_stored_link(&grid, url, url);
    }
}

#[test]
fn automatic_hyperlinks_keep_the_double_width_final_glyph() {
    let url = "https://example.com/界";
    for suffix in [" ", ".,!?; next", "\r\nnext"] {
        let mut grid =
            create_grid_with_size_and_raw(4, 80, format!("note: {url}{suffix}").as_bytes());
        let chunks = grid.read_changes(0, 0).0;
        assert_serialized_link(&grid, chunks, url, url);
        assert_stored_link(&grid, url, url);
    }
}

#[test]
fn automatic_hyperlinks_end_at_row_boundaries_and_span_viewport_rows() {
    for url in ["https://example.com/a", "https://example.com/界"] {
        for width in [11, 21] {
            for suffix in [" ", ". next", "\r\nnext"] {
                let mut grid =
                    create_grid_with_size_and_raw(5, width, format!("{url}{suffix}").as_bytes());
                let chunks = grid.read_changes(0, 0).0;
                assert_serialized_link(&grid, chunks, url, url);
                assert_stored_link(&grid, url, url);
            }
        }
    }
}

/// The linked text on screen after a render, one entry for each run of cells in a row.
fn shown_links(grid: &mut Grid) -> Vec<(String, String)> {
    grid.read_changes(0, 0);
    let rows: Vec<Vec<_>> = grid
        .viewport
        .iter()
        .map(|row| {
            let shown = row.cells_within(grid.width).0;
            row.columns.range(..shown).cloned().collect()
        })
        .collect();
    links_in_rows(grid, &rows).into_iter().flatten().collect()
}

fn links_in_rows(grid: &Grid, rows: &[Vec<TerminalCharacter>]) -> Vec<Vec<(String, String)>> {
    let handler = grid.link_handler.borrow();
    rows.iter()
        .map(|row| {
            let mut links: Vec<(String, String)> = Vec::new();
            let mut previous = None;
            for cell in row {
                let uri = handler.uri(cell.styles.link_anchor);
                match uri {
                    Some(uri) if previous == Some(uri) => {
                        links.last_mut().unwrap().0.push(cell.character)
                    },
                    Some(uri) => links.push((cell.character.into(), uri.to_owned())),
                    None => {},
                }
                previous = uri;
            }
            links
        })
        .collect()
}

fn link(text: &str, uri: &str) -> (String, String) {
    (text.to_owned(), uri.to_owned())
}

/// Every step is rendered before the next one, as an application's repaints are.
fn links_after(rows: usize, cols: usize, steps: &[&str]) -> Vec<(String, String)> {
    let mut grid = create_grid_with_size_and_raw(rows, cols, b"");
    let mut links = Vec::new();
    for step in steps {
        feed_bytes(&mut grid, step.as_bytes());
        links = shown_links(&mut grid);
    }
    links
}

#[test]
fn a_partly_repainted_url_opens_the_url_it_now_shows() {
    for screen in ["", "\x1b[?1049h"] {
        for (steps, url) in [
            // Only the cells that differ are written, as diffing renderers do.
            (["https://a.com/foo", "\x1b[1;15Hbar"], "https://a.com/bar"),
            (
                ["https://a.com/pull/1", "\x1b[1;20H22"],
                "https://a.com/pull/22",
            ),
            (["https://a.com/foo", "\x1b[1;9Hb"], "https://b.com/foo"),
            (
                ["https://a.com/foobar", "\x1b[1;18H\x1b[K"],
                "https://a.com/foo",
            ),
            (
                ["https://a.com/foo", "\x1b[1;9H\x1b[2@xy"],
                "https://xya.com/foo",
            ),
            (["xttps://a.com/foo", "\x1b[1;1Hh"], "https://a.com/foo"),
        ] {
            assert_eq!(
                links_after(4, 40, &[screen, steps[0], steps[1]]),
                [link(url, url)],
                "{steps:?} on {screen:?}"
            );
        }
    }
}

#[test]
fn a_link_leaves_with_its_url() {
    let url = "\x1b[2;1Hhttps://a.com/foo";
    for change in [
        "\x1b[2J",
        "\x1b[2K",
        "\x1b[2;1H                 ",
        "\x1b[2;1Hx",
        "\x1b[2;5H ",
        "\x1b[2;1H\x1b[M",
    ] {
        assert_eq!(links_after(4, 40, &[url, change]), [], "{change:?}");
        assert_eq!(
            links_after(4, 40, &[&format!("{url}{change}")]),
            [],
            "{change:?}"
        );
    }
}

#[test]
fn a_link_moves_with_its_url() {
    let url = "https://a.com/foo";
    let printed = format!("\x1b[2;1H{url}");
    for change in [
        "\x1b[S",
        "\x1b[T",
        "\x1b[2;1H\x1b[L",
        "\x1b[1;3r\x1b[1;1H\x1bM",
        "\x1b[4;1H\n",
    ] {
        for steps in [
            vec![printed.clone(), change.into()],
            vec![format!("{printed}{change}")],
        ] {
            let steps: Vec<_> = steps.iter().map(String::as_str).collect();
            assert_eq!(links_after(4, 40, &steps), [link(url, url)], "{steps:?}");
        }
    }
}

#[test]
fn a_url_is_linked_as_soon_as_it_is_shown() {
    let url = "https://a.com/foo";
    assert_eq!(links_after(4, 40, &[url]), [link(url, url)]);
}

#[test]
fn rows_placed_with_the_cursor_do_not_join_an_unfinished_row() {
    let url = "https://a.com/foo";
    for screen in ["", "\x1b[?1049h"] {
        let text = format!("\x1b[1;1H{url}\x1b[2;1Hnext line");
        assert_eq!(links_after(4, 40, &[screen, &text]), [link(url, url)]);
    }
}

#[test]
fn wrapped_urls_are_one_link() {
    let url = "https://a.com/foobar";
    let wrapped = [link("https://a.", url), link("com/foobar", url)];
    // The terminal wraps the text, also while the last row scrolls the alternate screen.
    assert_eq!(links_after(4, 10, &[url]), wrapped);
    for steps in [
        vec!["\x1b[?1049h\x1b[4;1H".to_owned(), url.to_owned()],
        vec![format!("\x1b[?1049h\x1b[4;1H{url}")],
        // A full-screen application wraps it.
        vec!["\x1b[?1049h\x1b[1;1Hhttps://a.\x1b[2;1Hcom/foobar".to_owned()],
    ] {
        let steps: Vec<_> = steps.iter().map(String::as_str).collect();
        assert_eq!(links_after(4, 10, &steps), wrapped, "{steps:?}");
    }
    // Neither of these goes on in the next row.
    let first = "https://a.b";
    let second = "https://c.d";
    for text in [
        format!("{first}\r\n{second}"),
        format!("\x1b[?1049h\x1b[1;1H{first}\x1b[2;1H{second}"),
    ] {
        assert_eq!(
            links_after(4, first.len(), &[&text]),
            [link(first, first), link(second, second)]
        );
    }
}

#[test]
fn a_url_is_one_link_if_a_wide_character_wraps_on_an_erased_row() {
    let first = "https://a.com/56789";
    let url = format!("{first}界/more");
    let wrapped = [link(first, &url), link("界/more", &url)];
    let cols = first.len() + 1;
    for screen in ["", "\x1b[?1049h"] {
        for erase in [
            "",
            "\x1b[H\x1b[2J\x1b[3J",
            "\x1b[H\x1b[J",
            "\x1b[2K",
            "\x1b[K",
            "\x1b[44m\x1b[H\x1b[2J\x1b[0m",
        ] {
            let erase = format!("{screen}{erase}");
            assert_eq!(links_after(4, cols, &[&erase, &url]), wrapped, "{erase:?}");
            // The first row is rendered before the character that wraps.
            assert_eq!(
                links_after(4, cols, &[&erase, first, "界/more"]),
                wrapped,
                "{erase:?}"
            );
        }
    }
    // Neither does the column that was left out break the URL after a resize.
    let mut grid = create_grid_with_size_and_raw(4, cols, b"\x1b[H\x1b[2J");
    feed_bytes(&mut grid, url.as_bytes());
    grid.change_size(4, cols * 2);
    assert_eq!(shown_links(&mut grid), [link(&url, &url)]);
}

#[test]
fn a_wide_character_that_wraps_leaves_the_last_column_as_it_was() {
    for (before, character, is_colored) in [
        ("\x1b[H\x1b[2J", ' ', false),
        ("\x1b[44m\x1b[H\x1b[2J\x1b[0m", ' ', true),
        // An inserted row has blanks of another color than its padding.
        ("\x1b[44m\x1b[H\x1b[L\x1b[0m", ' ', true),
        ("abcdef\r", 'f', false),
    ] {
        let mut grid = create_grid_with_size_and_raw(3, 6, before.as_bytes());
        feed_bytes(&mut grid, "12345界".as_bytes());
        let chunks = grid.read_changes(0, 0).0;
        let last = &chunks[0].terminal_characters[5];
        assert_eq!(last.character, character, "{before:?}");
        let is_blue = last.styles.background == Some(AnsiCode::NamedColor(NamedColor::Blue));
        assert_eq!(is_blue, is_colored, "{before:?}");
        assert_eq!(chunks[1].terminal_characters[0].character, '界');
    }
}

#[test]
fn a_line_feed_at_the_edge_of_the_alternate_screen_ends_the_line() {
    let url = "https://a.com/end";
    let width = url.len();
    for text in [
        // As less and nvim write a line that just fits, and the one below it.
        format!("{url}\r\nNext line"),
        format!("{url}\r\r\nNext line"),
        format!("{url}\x1b[m\r\nNext line"),
        format!("{url}\x1bENext line"),
        // The rows can be painted again, in part and in any order.
        format!("{url}\r\nNext line\x1b[2;1HNext\x1b[1;{width}Hd"),
        format!("\x1b[4;1H{url}\r\nNext line"),
        // An earlier wrap at the same place was erased.
        format!("{url}/more\x1b[1;1H\x1b[K{url}\r\nNext line"),
    ] {
        let text = format!("\x1b[?1049h{text}");
        assert_eq!(
            links_after(4, width, &[&text]),
            [link(url, url)],
            "{text:?}"
        );
    }
    // Older text below does not belong to it, before the line feed either.
    let steps = ["\x1b[?1049h\x1b[2;1HNext\x1b[1;1H", url, "\r\n"];
    assert_eq!(links_after(4, width, &steps[..2]), [link(url, url)]);
    assert_eq!(links_after(4, width, &steps), [link(url, url)]);
    // Erasing the edge forgets the line feed.
    let steps = [
        "\x1b[?1049h",
        &format!("{url}\r\nNext line"),
        &format!("\x1b[2J\x1b[1;1H{url}\x1b[2;1H/more"),
    ];
    let whole = format!("{url}/more");
    assert_eq!(
        links_after(4, width, &steps),
        [link(url, &whole), link("/more", &whole)]
    );
}

#[test]
fn a_wrap_by_the_terminal_joins_rows_on_the_alternate_screen() {
    let url = "https://a.com/foobar";
    let wrapped = [link("https://a.", url), link("com/foobar", url)];
    for text in [
        // less makes the terminal wrap with a space it takes back.
        "https://a. \x08com/foobar\r\nNext",
        // nvim wraps once and then repaints the same rows with line feeds.
        "https://a.com/foobar\r\nNext\x1b[1;1Hhttps://a.\r\ncom/foobar\r\nNext",
    ] {
        let text = format!("\x1b[?1049h{text}");
        // The last row is full as well, but Next is on a line of its own.
        assert_eq!(links_after(4, 10, &[&text]), wrapped, "{text:?}");
    }
}

#[test]
fn text_that_replaces_a_wrapped_row_does_not_continue_the_url_above() {
    let url = "https://a.com/end";
    let width = url.len();
    let wrapped = format!("{url}/more\r\nlast");
    for screen in ["", "\x1b[?1049h"] {
        for repaint in [
            format!("\x1b[1;1H{url}\r\nNext line"),
            format!("\x1b[1;1H{url}\r\r\nNext line"),
            // The rows can begin with the same character.
            format!("\x1b[1;1H{url}\r\n/usr/bin"),
            "\x1b[2;1HNext line".to_owned(),
            format!("\x1b[2;1HNext line\x1b[1;1H{url}"),
        ] {
            assert_eq!(
                links_after(4, width, &[screen, &wrapped, &repaint]),
                [link(url, url)],
                "{repaint:?} on {screen:?}"
            );
        }
    }
    // nvim after `:set nowrap`. It does not print the row above, which stays the same.
    let steps = ["\x1b[?1049h", &wrapped, "\x1b[4;1H\x1b[2ANext line"];
    assert_eq!(links_after(4, width, &steps), [link(url, url)]);
}

#[test]
fn a_url_that_replaces_other_lines_is_joined_again() {
    let url = "https://a.com/end";
    let whole = format!("{url}/more");
    let joined = [link(url, &whole), link("/more", &whole)];
    for older in ["Next", "/usr"] {
        let lines = format!("\x1b[?1049h{url}\r\n{older}");
        for next in ["\x1b[2;1H", "\r\x1b[B", "\x1b[E", ""] {
            let repaint = format!("\x1b[1;1H{url}{next}/more");
            assert_eq!(
                links_after(4, url.len(), &[&lines, &repaint]),
                joined,
                "{next:?} over {older:?}"
            );
        }
    }
}

#[test]
fn rows_printed_one_at_a_time_on_the_alternate_screen_are_not_joined() {
    // As nvim scrolls: it deletes the top line of the text and prints the new last one.
    let url = "https://a.com/end";
    let width = url.len();
    let scroll = "\x1b[1;3r\x1b[H\x1b[M\x1b[r\x1b[3;1H";
    let status = "\x1b[4;1Hd.txt\x1b[4;12H1,1\x1b[H";
    let steps = [
        format!("\x1b[?1049h{status}"),
        format!("{scroll}{url}\x1b[4;12H2\x1b[H"),
        format!("{scroll}After\x1b[K\x1b[4;12H3\x1b[H"),
        format!("{scroll}x\x1b[K\x1b[4;12H4\x1b[H"),
    ];
    for shown in 2..=steps.len() {
        let steps: Vec<_> = steps[..shown].iter().map(String::as_str).collect();
        assert_eq!(links_after(4, width, &steps), [link(url, url)], "{shown}");
    }
    // The rows moved between the two prints, or the cursor rested elsewhere.
    for between in ["\x1b[S\x1b[2;1H", "\x1b[1;1H\x1b[2;1H", "\r\x1b[2;1H"] {
        let text = format!("\x1b[?1049h\x1b[1;1H{url}{between}Next");
        let links = links_after(4, width, &[&text]);
        assert!(
            links.iter().all(|link| link.0 == url && link.1 == url),
            "{between:?}: {links:?}"
        );
    }
}

/// What less sends to scroll back by one row. A line feed follows the last row of a line only.
fn less_row_above(text: &str, ends_line: bool) -> String {
    let end = if ends_line { "\r\n" } else { "" };
    format!("\r\x1b[K\x1b[H\x1bM{text}{end}\x1b[4;1H\r\x1b[K:\x1b[K")
}

/// What less sends to scroll on by one row. It makes the terminal wrap a line that goes on.
fn less_row_below(text: &str, ends_line: bool) -> String {
    let end = if ends_line { "\r\n" } else { " \x08" };
    format!("\r\x1b[K{text}{end}:\x1b[K")
}

#[test]
fn a_wrapped_url_stays_one_link_when_less_searches() {
    let first = "https://a.com/end";
    let width = first.len();
    let whole = format!("{first}/more");
    let joined = [link(first, &whole), link("/more", &whole)];
    let page = format!("\x1b[?1049h{first} \x08/more\r\nNext\r\n:\x1b[K");
    // less prints the rows of the page over themselves, with the matches highlighted.
    let repaint = format!(
        "\r\x1b[K\x1b[1;1H{first} \x08\x1b[2;1H/more\r\n\x1b[3;1H\x1b[7mNext\x1b[27m\r\n\x1b[4;1H\r\x1b[K:\x1b[K"
    );
    let steps = [page.as_str(), &repaint, &repaint];
    for shown in 1..=steps.len() {
        assert_eq!(links_after(4, width, &steps[..shown]), joined, "{shown}");
    }
    // A match in the second row changes how it is printed, not where it belongs.
    let repaint =
        format!("\r\x1b[K\x1b[1;1H{first} \x08\x1b[2;1H/\x1b[7mmore\x1b[27m\r\n\x1b[4;1H:");
    assert_eq!(links_after(4, width, &[&page, &repaint]), joined);
    // The next row is still a line of its own if the program did not make the terminal wrap.
    let repaint = format!("\x1b[1;1H{first}\r\n\x1b[2;1HNext\x1b[K");
    assert_eq!(
        links_after(4, width, &[&page, &repaint]),
        [link(first, first)]
    );
}

#[test]
fn a_prompt_below_a_wrapped_row_is_not_part_of_its_url() {
    let first = "https://a.com/end";
    let width = first.len();
    let whole = format!("{first}/more");
    let prompt = "\x1b[7ma.txt 16%\x1b[27m\x1b[K";
    let more = less_row_below("/more", true);
    let next = less_row_below("Next", true);
    for screen in ["", "\x1b[?1049h"] {
        let open = format!("{screen}1\r\n2\r\n{first} \x08{prompt}");
        let page = format!("{screen}1\r\n2\r\n3\r\n{prompt}");
        let scroll = format!("\r\x1b[K{first} \x08{prompt}");
        for steps in [vec![open.as_str()], vec![page.as_str(), &scroll]] {
            let after = |keys: &[&str]| {
                let steps: Vec<_> = steps.iter().chain(keys).copied().collect();
                links_after(4, width, &steps)
            };
            assert_eq!(after(&[]), [link(first, first)], "{steps:?}");
            // The rest of the URL takes the place of the prompt and scrolls up.
            let joined = [link(first, &whole), link("/more", &whole)];
            assert_eq!(after(&[&more]), joined, "{steps:?}");
            assert_eq!(after(&[&more, &next]), joined, "{steps:?}");
            // The row in the middle fills the pane and has the prompt below it as well.
            let middle = "/a/b/c/d/e/f/g/hi";
            let part = format!("{first}{middle}");
            let row = format!("\r\x1b[K{middle} \x08{prompt}");
            assert_eq!(
                after(&[&row]),
                [link(first, &part), link(middle, &part)],
                "{steps:?}"
            );
            let whole = format!("{part}/more");
            assert_eq!(
                after(&[&row, &more]),
                [
                    link(first, &whole),
                    link(middle, &whole),
                    link("/more", &whole)
                ],
                "{steps:?}"
            );
        }
        // Several rows printed for one key scroll up before the prompt comes.
        let page = format!("{page}\r\x1b[K{first} \x08/more\r\n{prompt}");
        assert_eq!(
            links_after(4, width, &[&page]),
            [link(first, &whole), link("/more", &whole)]
        );
    }
    // less draws its prompt again after it repainted the row above for a search.
    let page = format!("\x1b[?1049h1\r\n2\r\n{first} \x08{prompt}");
    let search = format!("\r\x1b[K\x1b[3;1H{first} \x08\x1b[4;1H{prompt}");
    assert_eq!(
        links_after(4, width, &[&page, &search]),
        [link(first, first)]
    );
    assert_eq!(
        links_after(4, width, &[&page, &search, &more]),
        [link(first, &whole), link("/more", &whole)]
    );
}

#[test]
fn a_shell_prompt_after_a_pager_exits_is_not_part_of_the_url_above() {
    let first = "https://a.com/end";
    let width = first.len();
    let visible = [link(first, first)];
    let page = format!("1\r\n2\r\n3\r\n:\x1b[K\r\x1b[K{first} \x08:\x1b[K");
    let bash = "\x1b[?2004huser@h:~$ ".to_owned();
    let zsh = format!(
        "\x1b[7m%\x1b[27m{}\r \r\r\x1b[0m\x1b[Juser@h% \x1b[K\x1b[?2004h",
        " ".repeat(width - 1)
    );
    // The shell can also draw its prompt again in the way less takes its own away.
    let redrawn = "user@h:~$ l\r\x1b[Kuser@h:~$ ".to_owned();
    let command = "ls\x1b[?2004l\r\r\nfile\r\n";
    for prompt in [&bash, &zsh, &redrawn] {
        for keypad in ["\x1b[?1l\x1b>", "\x1b[?1l", "\x1b>"] {
            let exit = format!("\r\x1b[K{keypad}");
            let steps = [page.as_str(), &exit, prompt, command];
            for shown in 1..=steps.len() {
                let steps = &steps[..shown];
                assert_eq!(links_after(4, width, steps), visible, "{steps:?}");
            }
            // The prompt is a line of its own, so another width does not join it either.
            for cols in [width - 2, width + 3, width * 3] {
                let mut grid = create_grid_with_size_and_raw(4, width, b"");
                for step in &steps[..3] {
                    feed_bytes(&mut grid, step.as_bytes());
                    shown_links(&mut grid);
                }
                grid.change_size(4, cols);
                let links = shown_links(&mut grid);
                let text: String = links.iter().map(|(text, _)| text.as_str()).collect();
                assert_eq!(text, first, "{steps:?} at {cols}");
                assert!(links.iter().all(|(_, uri)| uri == first), "{links:?}");
            }
        }
    }
    // The rest of the URL is still joined if it was printed before the program left the mode.
    let whole = format!("{first}/more");
    assert_eq!(
        links_after(4, width, &[&page, "\r\x1b[K/more\x1b[?1l\x1b>\r\n"]),
        [link(first, &whole), link("/more", &whole)]
    );
}

#[test]
fn a_wrapped_url_stays_one_link_when_less_scrolls_on_to_its_next_row() {
    let first = "https://a.com/end";
    let width = first.len();
    let page = "\x1b[?1049h1\r\n2\r\n3\r\n:\x1b[K";
    let whole = format!("{first}/more");
    let joined = [link(first, &whole), link("/more", &whole)];

    // The first row is above the prompt after scrolling back until the others left the screen.
    let back = [
        less_row_above("/more", true),
        less_row_above(first, false),
        less_row_above("b", true),
        less_row_above("a", true),
    ];
    let mut steps = vec![page];
    steps.extend(back.iter().map(String::as_str));
    assert_eq!(links_after(4, width, &steps), [link(first, first)]);
    let more = less_row_below("/more", true);
    steps.push(&more);
    assert_eq!(links_after(4, width, &steps), joined);
    let next = less_row_below("Next", true);
    steps.push(&next);
    assert_eq!(links_after(4, width, &steps), joined);
    // One key scrolled back all of it.
    let together = back.concat();
    assert_eq!(links_after(4, width, &[page, &together, &more]), joined);

    // The first row is above the prompt after scrolling on.
    let start = less_row_below(first, false);
    assert_eq!(links_after(4, width, &[page, &start, &more]), joined);
    assert_eq!(links_after(4, width, &[page, &start, &more, &next]), joined);
    // A long prompt takes the place of the next row in the meantime.
    let prompt = "\r\x1b[K/a.txt 50%\x1b[K";
    let steps = [page, &together, prompt];
    assert_eq!(links_after(4, width, &steps), [link(first, first)]);
    assert_eq!(
        links_after(4, width, &[page, &together, prompt, &more]),
        joined
    );

    // A row in the middle fills the pane as well.
    let middle = "/a/b/c/d/e/f/g/hi";
    assert_eq!(middle.len(), width);
    let whole = format!("{first}{middle}/more");
    for first_row in [&together, &start] {
        assert_eq!(
            links_after(
                4,
                width,
                &[page, first_row, &less_row_below(middle, false), &more]
            ),
            [
                link(first, &whole),
                link(middle, &whole),
                link("/more", &whole)
            ]
        );
    }
}

#[test]
fn scrolling_on_does_not_join_a_url_with_another_line() {
    let url = "https://a.com/end";
    let width = url.len();
    let page = "\x1b[?1049h1\r\n2\r\n3\r\n:\x1b[K";
    let next = less_row_below("Next", true);
    // less ends a line that just fits, in both directions.
    let below = less_row_below(url, true);
    assert_eq!(
        links_after(4, width, &[page, &below, &next]),
        [link(url, url)]
    );
    let back = less_row_above(url, true) + &less_row_above("b", true) + &less_row_above("a", true);
    assert_eq!(
        links_after(4, width, &[page, &back, &next]),
        [link(url, url)]
    );
    // less leaves out the rest of the line when it jumps.
    let back = less_row_above(url, false) + &less_row_above("b", true) + &less_row_above("a", true);
    let start = less_row_below(url, false);
    for first_row in [&back, &start] {
        let jump = "\r\x1b[K...skipping...\r\n7\r\n:\x1b[K";
        assert_eq!(
            links_after(4, width, &[page, first_row, jump]),
            [link(url, url)]
        );
    }
    // The row that went on was replaced by a line that just fits.
    let repaint = format!("\x1b[3;1H{url}\x1b[H\x1b[4;1H");
    assert_eq!(
        links_after(4, width, &[page, &back, &repaint, &next]),
        [link(url, url)]
    );
    // curses scrolls on with a line feed and leaves the row with a cursor position.
    let row = format!("\x1b[4;1H\n{url}\x1b[4;1H");
    assert_eq!(
        links_after(4, width, &["\x1b[?1049h", &row, "\nNext\r"]),
        [link(url, url)]
    );
}

#[test]
fn a_wrapped_url_stays_one_link_when_less_scrolls_back_to_it() {
    let first = "https://a.com/end";
    let width = first.len();
    let screen = "\x1b[?1049h";
    let above = less_row_above;

    // Both rows are printed again, by one key or by one each.
    let whole = format!("{first}/more");
    let joined = [link(first, &whole), link("/more", &whole)];
    let rows = [above("/more", true), above(first, false)];
    let together = rows.concat();
    assert_eq!(links_after(4, width, &[screen, &together]), joined);
    assert_eq!(links_after(4, width, &[screen, &rows[0], &rows[1]]), joined);
    // They stay joined below the next line.
    let steps = [screen, &together, &above("Next", true)];
    assert_eq!(links_after(4, width, &steps), joined);

    // Only the first row had left the screen. The terminal wrapped the second one.
    let page = format!("{screen}{first} \x08/more\r\nNext\r\n:\x1b[K");
    let down = "\r\x1b[KLast\r\n:\x1b[K";
    let steps = [page.as_str(), down, &above(first, false)];
    assert_eq!(links_after(4, width, &steps[..2]), []);
    assert_eq!(links_after(4, width, &steps), joined);

    // A row in the middle fills the pane as well.
    let middle = "/a/b/c/d/e/f/g/hi";
    assert_eq!(middle.len(), width);
    let whole = format!("{first}{middle}/more");
    let rows = [
        above("/more", true),
        above(middle, false),
        above(first, false),
    ];
    assert_eq!(
        links_after(4, width, &[screen, &rows[0], &rows[1], &rows[2]]),
        [
            link(first, &whole),
            link(middle, &whole),
            link("/more", &whole)
        ]
    );
}

#[test]
fn scrolling_back_does_not_join_a_url_with_another_line() {
    let url = "https://a.com/end";
    let width = url.len();
    let screen = "\x1b[?1049h";
    let next = less_row_above("Next", true);
    // less ends a line that just fits, also when a render comes before the line feed.
    let steps = [screen, &next, &less_row_above(url, true)];
    assert_eq!(links_after(4, width, &steps), [link(url, url)]);
    let steps = [screen, &next, "\x1b[H\x1bM", url, "\r\n", "\x1b[4;1H"];
    for shown in 4..=steps.len() {
        assert_eq!(links_after(4, width, &steps[..shown]), [link(url, url)]);
    }
    for scroll in [
        // Editors insert a line, or move only the rows of their text.
        "\x1b[1;3r\x1b[H\x1b[L\x1b[r\x1b[H",
        "\x1b[H\x1b[L",
        "\x1b[1;3r\x1b[H\x1bM\x1b[r\x1b[H",
        "\x1b[1;3r\x1b[H\x1bM",
        "\x1b[H\x1b[T",
        // The cursor went elsewhere before the row was printed.
        "\x1b[H\x1bM\x1b[4;1H\x1b[H",
    ] {
        let row = format!("{scroll}{url}\x1b[r\x1b[4;1H");
        assert_eq!(
            links_after(4, width, &[screen, &next, &row]),
            [link(url, url)],
            "{scroll:?}"
        );
    }
    // curses programs that use the whole screen, such as nano --zero, leave a line that just fits
    // without a line feed.
    let page = "\x1b[?1049hNext\x1b[2;1Hx";
    for leave in [
        "\x1b[1;1H",
        "\x1b[2;1H",
        "\x1b[4;1H",
        "\x1b[4;7H",
        "\x1b[2d\r",
    ] {
        for home in ["\x1b[H", "\r"] {
            let row = format!("{home}\x1bM{url}{leave}");
            for steps in [
                vec![page, &row],
                vec![page, &row, "\x1b[H\x1bMline1\r"],
                vec![page, &row, "\x1b[4;1H\x1b[K\x1b[1;1H"],
                vec![page, &row, "\x1b[4;1Hstatus\r\x1b[K"],
            ] {
                assert_eq!(links_after(4, width, &steps), [link(url, url)], "{steps:?}");
            }
        }
    }
    // Text that replaces the second row begins a new line.
    let wrapped = less_row_above("/more", true) + &less_row_above(url, false);
    let steps = [screen, &wrapped, "\x1b[2;1HNext\x1b[K"];
    assert_eq!(links_after(4, width, &steps), [link(url, url)]);
}

#[test]
fn a_wrapped_row_does_not_continue_a_url_that_came_to_be_above_it() {
    let url = "https://a.com/end";
    let width = url.len();
    let long = "z".repeat(width);
    for screen in ["", "\x1b[?1049h"] {
        // The first row of the line below is deleted.
        let text = format!("{screen}{url}\r\n{long}/more");
        let steps = [text.as_str(), "\x1b[2;1H\x1b[M"];
        assert_eq!(links_after(4, width, &steps), [link(url, url)]);
        // A line is inserted above what is left of another.
        let text = format!("{screen}one\r\n{long}/more");
        let insert = format!("\x1b[2;1H\x1b[M\x1b[L{url}");
        assert_eq!(links_after(4, width, &[&text, &insert]), [link(url, url)]);
        // The rows above the end of a scroll region move, and those below it do not.
        let text = format!("{screen}\x1b[2;1H{long}/more\x1b[1;1H{url}");
        let steps = [text.as_str(), "\x1b[1;2r\x1b[1;1H\x1bM"];
        assert_eq!(links_after(4, width, &steps), [link(url, url)]);
    }
}

#[test]
fn an_edited_wrapped_url_stays_one_link() {
    let first = "https://a.com/end";
    let joined = |rest: &str| {
        let url = format!("{first}{rest}");
        [link(first, &url), link(rest, &url)]
    };
    let wrapped = format!("\x1b[?1049h{first}/more/url");
    for (edit, rest) in [
        // nvim prints a changed second row from its start.
        ("\x1b[4;1H\x1b[2A/moreurl ", "/moreurl"),
        ("\x1b[2;1H/more/url/x", "/more/url/x"),
        ("\x1b[2;6H-", "/more-url"),
    ] {
        let steps = [wrapped.as_str(), edit];
        assert_eq!(
            links_after(4, first.len(), &steps),
            joined(rest),
            "{edit:?}"
        );
    }
    // vim wraps with the character at the edge and then prints the row over it.
    let text = format!("\x1b[?1049h{first}d\x1b[2;1H/more\r\nNext");
    assert_eq!(links_after(4, first.len(), &[&text]), joined("/more"));
}

#[test]
fn a_shell_that_edits_a_wrapped_line_keeps_it_one_line() {
    let first = "https://a.com/end";
    let mut grid = create_grid_with_size_and_raw(4, first.len(), first.as_bytes());
    // readline inserts a character at the start of the second row.
    feed_bytes(&mut grid, b"/more\r\x1b[A\n\rx/more\x08\x08\x08\x08\x08");
    assert!(!grid.viewport[1].is_canonical);
    let url = format!("{first}x/more");
    assert_eq!(
        shown_links(&mut grid),
        [link(first, &url), link("x/more", &url)]
    );
}

/// less prints a page over itself, and the row after a wrapped one is then the last on the screen.
#[test]
fn a_url_that_wraps_into_the_last_row_stays_one_link_when_less_searches() {
    let first = "https://a.com/end";
    let width = first.len();
    let whole = format!("{first}/more");
    let joined = [link(first, &whole), link("/more", &whole)];
    for screen in ["", "\x1b[?1049h"] {
        let page = format!("{screen}1\r\n2\r\n{first} \x08:\x1b[K");
        let repaint =
            format!("\r\x1b[K/x\r\x1b[K\x1b[1;1H1\r\n\x1b[2;1H2\r\n\x1b[3;1H{first} \x08\x1b[4;1H");
        // The page scrolls on to the match.
        let search = format!("{repaint}/more\r\nnext\r\n:\x1b[K");
        assert_eq!(links_after(4, width, &[&page, &search]), joined);
        // Without a match there, the prompt comes next.
        let search = format!("{repaint}\r\x1b[K:\x1b[K");
        assert_eq!(
            links_after(4, width, &[&page, &search]),
            [link(first, first)]
        );
        // A row in the middle fills the last one and makes it scroll as well.
        let middle = "/a/b/c/d/e/f/g/hi";
        let whole = format!("{first}{middle}/more");
        let search = format!("{repaint}{middle} \x08/more\r\n:\x1b[K");
        assert_eq!(
            links_after(4, width, &[&page, &search]),
            [
                link(first, &whole),
                link(middle, &whole),
                link("/more", &whole)
            ]
        );
    }
}

#[test]
fn a_wrapped_message_in_place_of_a_prompt_is_not_part_of_the_url_above() {
    let first = "https://a.com/end";
    let width = first.len();
    let message = "\r\x1b[K\x1b[7mPattern not found  (press RETURN)\x1b[27m";
    for screen in ["", "\x1b[?1049h"] {
        let page = format!("{screen}1\r\n2\r\n{first} \x08:\x1b[K");
        assert_eq!(
            links_after(4, width, &[&page, message]),
            [link(first, first)],
            "{screen:?}"
        );
        // Nor in the scrollback, which keeps the rows of a line together.
        let mut grid = create_grid_with_size_and_raw(4, width, page.as_bytes());
        for step in [message, "\r\n1\r\n2\r\n3\r\n4"] {
            feed_bytes(&mut grid, step.as_bytes());
            shown_links(&mut grid);
        }
        let above = grid.lines_above.iter();
        assert!(above
            .map(|row| row.columns.iter().map(|c| c.character).collect::<String>())
            .all(|row| !row.contains("endPattern")),);
    }
}

#[test]
fn a_status_line_does_not_continue_the_url_it_replaces() {
    let first = "https://a.com/end";
    let width = first.len();
    let status = format!("{first}/more");
    let visible = [link(first, first)];
    for screen in ["", "\x1b[?1049h"] {
        // The status line can be in the last row, which pagers use for a prompt.
        for above in ["", "1\r\n2\r\n3\r\n4\r\n"] {
            let shown = format!("{screen}{above}{status}");
            for replace in [
                "\r\x1b[KDone",
                "\r\x1b[2KDone",
                "\x1b[2K\rDone",
                "\r\x1b[JDone",
                "\rDone      ",
            ] {
                let rows = if above.is_empty() { 4 } else { 3 };
                let steps = [shown.as_str(), replace, "\r\n"];
                for steps in [&steps[..2], &steps[..]] {
                    assert_eq!(links_after(rows, width, steps), visible, "{steps:?}");
                }
            }
        }
    }
    for replace in [
        "\x1b[2K\x1b[GDone",
        "\x1b[1G\x1b[KDone",
        // The two texts can begin with the same characters.
        "\r/usr/bin",
    ] {
        assert_eq!(
            links_after(4, width, &[&status, replace, "\r\n"]),
            visible,
            "{replace:?}"
        );
    }
    // The URL is only one character wider than the pane.
    let steps = [format!("{first}x"), "\r\x1b[KDone\r\n".to_owned()];
    assert_eq!(links_after(4, width, &[&steps[0], &steps[1]]), visible);
    // The program goes up to erase every row but the first.
    let middle = "/a/b/c/d/e/f/g/hi";
    let status = format!("{first}{middle}/more");
    let up = "\x1b[2K\x1b[1A\x1b[2K\x1b[GDone\r\n";
    assert_eq!(links_after(4, width, &[&status, up]), visible);
    // The rows stay apart in the scrollback and at another width.
    let steps = [
        format!("{first}/more"),
        "\r\x1b[KDone\r\n1\r\n2\r\n3\r\n4\r\n5".to_owned(),
    ];
    for cols in [width, width - 2, width * 3] {
        let mut grid = create_grid_with_size_and_raw(4, width, b"");
        for step in &steps {
            feed_bytes(&mut grid, step.as_bytes());
            shown_links(&mut grid);
        }
        grid.change_size(4, cols);
        for _ in 0..8 {
            grid.scroll_up_one_line();
        }
        let links = shown_links(&mut grid);
        let text: String = links.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(text, first, "{cols}");
        assert!(links.iter().all(|(_, uri)| uri == first), "{links:?}");
    }
    // A URL that takes the place of another is one link again.
    let next = format!("\r\x1b[K{first}/other");
    let other = format!("{first}/other");
    assert_eq!(
        links_after(5, width, &[&format!("{first}/more"), &next]),
        [
            link(first, first),
            link(first, &other),
            link("/other", &other)
        ]
    );
}

#[test]
fn a_shell_that_erases_a_wrapped_row_keeps_it_one_line() {
    // Shells take away the last word and wait for the next key in the same way as a status line is
    // replaced. They ask for bracketed paste while they edit.
    let first = "https://a.com/end";
    let command = format!("\x1b[?2004h{first}more");
    let joined = |rest: &str| {
        let url = format!("{first}{rest}");
        [link(first, &url), link(rest, &url)]
    };
    let steps = [command.as_str(), "\r\x1b[K", "x", "y"];
    assert_eq!(links_after(4, first.len(), &steps[..3]), joined("x"));
    assert_eq!(links_after(4, first.len(), &steps), joined("xy"));
    // The command it then runs shows a status line.
    let steps = [
        "\x1b[?2004h$ \x1b[?2004l\r\r\n",
        &format!("{first}/more"),
        "\r\x1b[KDone\r\n",
    ];
    assert_eq!(links_after(4, first.len(), &steps), [link(first, first)]);
}

#[test]
fn a_render_for_one_client_leaves_changed_links_for_the_others() {
    let mut grid = create_grid_with_size_and_raw(4, 10, b"https://a.com/foobar\r\nlast");
    grid.read_changes(0, 0);
    feed_bytes(&mut grid, b"\x1b[2;8HXYZ");
    let owed = grid.unrendered_changes();
    grid.render_full_viewport();
    assert_eq!(grid.read_changes(0, 0).0.len(), 4);
    grid.restore_unrendered_changes(owed);

    let chunks = grid.read_changes(0, 0).0;
    let rows: Vec<_> = chunks.iter().map(|chunk| chunk.y).collect();
    assert_eq!(rows, [0, 1]);
    let url = "https://a.com/fooXYZ";
    assert_serialized_link(&grid, chunks, url, url);

    // Links that did not change are not owed again.
    let owed = grid.unrendered_changes();
    grid.render_full_viewport();
    grid.read_changes(0, 0);
    grid.restore_unrendered_changes(owed);
    assert!(grid.read_changes(0, 0).0.is_empty());
}

#[test]
fn a_url_whose_start_scrolled_away_is_not_linked() {
    let url = "https://a.b/cdefghijklmnop";
    let rest = "\x1b[?1049h\x1b[1;1Hhttps://a.b/cdefghijklmnop\x1b[4;1Hz";
    assert_eq!(links_after(4, 12, &[rest]).len(), 3);
    assert_eq!(links_after(4, 12, &[rest, "\n"]), []);
    // What is left can be a URL of its own.
    let (outer, inner) = ("https://a.b/", "https://c.d/");
    let nested = format!("\x1b[?1049h{outer}{inner}\x1b[4;1H");
    assert_eq!(links_after(4, 12, &[&nested, "\n"]), [link(inner, inner)]);

    // On the primary screen the scrollback keeps the start until it is erased.
    let scrolled = format!("\r\n\r\n{url}\r\n");
    let shown = links_after(4, 12, &[&scrolled, "\n"]);
    assert_eq!(shown, [link("cdefghijklmn", url), link("op", url)]);
    assert_eq!(links_after(4, 12, &[&scrolled, "\n", "\x1b[3J"]), []);
}

#[test]
fn text_beyond_the_edge_of_a_narrower_pane_is_not_linked() {
    let letters = "abcdefghijklmnopqrstuvwxyzabcdefghijklmn";
    let narrowed = |cols: usize, text: &str| {
        let full = format!("\x1b[?1049h{letters}\x1b[2;2H{}", &letters[1..]);
        let mut grid = create_grid_with_size_and_raw(4, 40, full.as_bytes());
        shown_links(&mut grid);
        grid.change_size(4, cols);
        feed_bytes(&mut grid, text.as_bytes());
        shown_links(&mut grid)
    };
    let url = "https://a.com/foobar";
    assert_eq!(narrowed(20, &format!("\x1b[1;1H{url}")), [link(url, url)]);
    // The program wraps the URL at the new edge.
    let wrapped = [link("https://a.", url), link("com/foobar", url)];
    for next in ["\x1b[2;1H", ""] {
        let text = format!("\x1b[1;1Hhttps://a.{next}com/foobar");
        assert_eq!(narrowed(10, &text), wrapped);
    }
    // A wide character that crosses the edge is not shown either.
    let short = "https://a.com/fooba";
    let mut grid = create_grid_with_size_and_raw(4, 40, b"\x1b[?1049h");
    feed_bytes(&mut grid, format!("{short}界\x1b[2;1Hnext").as_bytes());
    grid.change_size(4, 20);
    assert_eq!(shown_links(&mut grid), [link(short, short)]);
}

#[test]
fn a_row_cut_by_a_narrower_pane_does_not_go_on_in_the_next_one() {
    let url = "https://a.com/foobar";
    let whole = format!("{url}/next");
    let joined = vec![link(url, &whole), link("/next", &whole)];
    let cut = &url[..17];
    for (cols, text, shown) in [
        (40, format!("{url}\x1b[2;1Hnext line"), vec![link(url, url)]),
        // A wrap at the old edge, by the terminal or by the program.
        (20, whole.clone(), joined.clone()),
        (20, format!("{url}\x1b[2;1H/next"), joined.clone()),
        (20, format!("{url} \x08/next"), joined),
    ] {
        let text = format!("\x1b[?1049h{text}");
        let mut grid = create_grid_with_size_and_raw(4, cols, text.as_bytes());
        assert_eq!(shown_links(&mut grid), shown, "{text:?}");
        grid.change_size(4, 17);
        assert_eq!(shown_links(&mut grid), [link(cut, cut)], "{text:?}");
        // The rows show their whole text again, and the program printed nothing.
        for wider in [cols, cols + 4] {
            grid.change_size(4, wider);
            assert_eq!(shown_links(&mut grid), shown, "{text:?} at {wider}");
        }
    }
}

#[test]
fn a_size_set_again_does_not_cut_rows_printed_at_the_edge() {
    let url = "https://a.com/foobar";
    let whole = format!("{url}/next");
    let joined = [link(url, &whole), link("/next", &whole)];
    let letters = "abcdefghijklmnopqrstuvwxyzabcdefghijklmn";
    for next in ["", "\x1b[2;1H", " \x08"] {
        let full = format!("\x1b[?1049h{letters}\x1b[2;1H{letters}");
        let mut grid = create_grid_with_size_and_raw(4, 40, full.as_bytes());
        grid.change_size(4, 20);
        feed_bytes(&mut grid, format!("\x1b[1;1H{url}{next}/next ").as_bytes());
        let shown = shown_links(&mut grid);
        assert_eq!(shown, joined, "{next:?}");
        // The layout applies the size of every pane when a neighbor is split.
        grid.force_change_size(4, 20);
        assert_eq!(shown_links(&mut grid), joined, "{next:?}");
        // The cells that the narrower pane hid are not what the program printed there.
        grid.change_size(4, 40);
        assert!(
            shown_links(&mut grid)
                .iter()
                .all(|(_, uri)| !uri.contains("/next")),
            "{next:?}"
        );
    }
}

#[test]
fn urls_that_grow_do_not_fill_the_link_table() {
    // Printed at the end, or painted again as a whole line as shells and agents do.
    for repaints in [false, true] {
        for screen in ["", "\x1b[?1049h"] {
            let mut grid = create_grid_with_size_and_raw(6, 20, screen.as_bytes());
            for number in 0..40 {
                let url = format!("https://a.com/{number}/{}", "abcd".repeat(20));
                for end in (4..=url.len()).step_by(4).chain([url.len()]) {
                    let text = if repaints {
                        format!("\x1b[1;1H\x1b[J{}", &url[..end])
                    } else {
                        url[end.saturating_sub(4)..end].to_owned()
                    };
                    if repaints || end % 4 == 0 {
                        feed_bytes(&mut grid, text.as_bytes());
                    }
                    grid.read_changes(0, 0);
                }
                let shown = shown_links(&mut grid);
                assert!(!shown.is_empty());
                feed_bytes(&mut grid, b"\r\n");
            }
            let entries = grid.link_handler.borrow().links().len();
            assert!(entries <= 8, "{entries} entries, repaints: {repaints}");
        }
    }
}

#[test]
fn a_url_in_the_scrollback_is_linked_after_its_entry_was_reused() {
    let mut grid = create_grid_with_size_and_raw(3, 40, b"");
    let url = |number: usize| format!("https://a.com/{number}");
    for number in 0..30 {
        feed_bytes(&mut grid, format!("{}\r\n", url(number)).as_bytes());
        shown_links(&mut grid);
    }
    assert!(grid.link_handler.borrow().links().len() < 10);
    for top in (0..=28).rev() {
        let expected: Vec<_> = (top..top + 3)
            .filter(|number| *number < 30)
            .map(|number| link(&url(number), &url(number)))
            .collect();
        assert_eq!(shown_links(&mut grid), expected);
        grid.scroll_up_rows(1, false);
    }
}

#[test]
fn a_url_shown_in_two_panes_keeps_its_target_in_both() {
    let url = "https://a.com/foo";
    for changes_first in [false, true] {
        let mut panes = [(); 2].map(|()| create_grid_with_size_and_raw(2, 40, url.as_bytes()));
        panes[1].link_handler = panes[0].link_handler.clone();
        for pane in &mut panes {
            assert_eq!(shown_links(pane), [link(url, url)]);
        }
        let changed = usize::from(changes_first);
        for number in 0..5 {
            let other = format!("https://a.com/bar{number}");
            feed_bytes(&mut panes[changed], format!("\x1b[1;1H{other}").as_bytes());
            assert_eq!(shown_links(&mut panes[changed]), [link(&other, &other)]);
            // Nothing changed in this pane, so its cells keep the index they had.
            assert_eq!(shown_links(&mut panes[1 - changed]), [link(url, url)]);
        }
    }
}

#[test]
fn a_change_in_one_row_updates_the_whole_wrapped_link() {
    for (screen, wrap) in [("", ""), ("\x1b[?1049h", "\x1b[2;1H")] {
        let text = format!("{screen}\x1b[1;1Hhttps://a.{wrap}com/foobar");
        let url = "https://a.com/fooXYZ";
        assert_eq!(
            links_after(4, 10, &[&text, "\x1b[2;8HXYZ"]),
            [link("https://a.", url), link("com/fooXYZ", url)]
        );
        assert_eq!(links_after(4, 10, &[&text, "\x1b[1;1Hx"]), []);
    }
}

#[test]
fn automatic_hyperlinks_span_the_edges_of_the_viewport() {
    let url = format!("https://example.com/{}", "abcd".repeat(20));
    // The wide prefix wraps with one unused column, so division by width is insufficient.
    let content = format!("older\r\n12345678901界: {url} next\r\nlast");
    let mut grid = create_grid_with_size_and_raw(3, 12, content.as_bytes());
    let mut positions = 0;
    loop {
        let links = shown_links(&mut grid);
        let shown: String = links.iter().map(|(text, _)| text.as_str()).collect();
        assert!(url.contains(&shown), "{shown}");
        assert!(links.iter().all(|(_, uri)| *uri == url), "{links:?}");
        positions += usize::from(!links.is_empty());
        if grid.scroll_up_rows(1, false).steps == 0 {
            break;
        }
    }
    // The URL is on ten rows, seen through three.
    assert!(positions >= 10, "{positions}");
    grid.reset_viewport();
    for (rows, cols) in [(30, 12), (3, 7), (3, 23), (30, 12)] {
        grid.change_size(rows, cols);
        let links = shown_links(&mut grid);
        assert!(!links.is_empty());
        assert!(links.iter().all(|(_, uri)| *uri == url), "{links:?}");
    }
    let text: String = shown_links(&mut grid)
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    assert_eq!(text, url);
}

#[test]
fn text_around_an_explicit_link_is_linked_on_its_own() {
    let set = "\x1b]8;;https://real.example\x1b\\https://shown.example\x1b]8;;\x1b\\";
    assert_eq!(
        links_after(4, 80, &[&format!("{set} https://a.com")]),
        [
            link("https://shown.example", "https://real.example"),
            link("https://a.com", "https://a.com")
        ]
    );
}

#[test]
fn a_changed_link_resends_every_row_it_is_in() {
    let mut grid =
        create_grid_with_size_and_raw(6, 12, b"unrelated\r\nhttps://example.com/abcdefghijk");
    grid.read_changes(0, 0);
    assert!(grid.read_changes(0, 0).0.is_empty());
    feed_bytes(&mut grid, b"l");
    let chunks = grid.read_changes(0, 0).0;
    assert_eq!(
        chunks.iter().map(|chunk| chunk.y).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    let url = "https://example.com/abcdefghijkl";
    assert_serialized_link(&grid, chunks, url, url);
    assert!(grid.read_changes(0, 0).0.is_empty());
}

#[test]
fn a_pane_drawn_in_another_tab_keeps_its_links() {
    let (own, other) = ("https://own.example", "https://other.example");
    for text in [
        own.to_owned(),
        format!("\x1b]8;;{own}\x1b\\{own}\x1b]8;;\x1b\\"),
    ] {
        let mut grid = create_grid_with_size_and_raw(1, 40, text.as_bytes());
        // The table of the tab that draws the pane has another link at the same index.
        let tab = create_grid_with_size_and_raw(1, 40, b"");
        tab.link_handler
            .borrow_mut()
            .link_to_detected_url(other.into());
        let chunks = grid.read_changes(0, 0).0;
        assert_serialized_link(&tab, chunks.clone(), own, own);

        let client = ClientId::new(1);
        let mut output = Output::default();
        output.add_clients(&[client].into(), tab.link_handler.clone(), None);
        output
            .add_character_chunks_to_client(client, chunks, None)
            .unwrap();
        let mut states = [(client, NativeRenderState::default())].into();
        let frames = output.serialize_native(&mut states, &Default::default(), &Default::default());
        let frame = yinz_types::structured_render::decode(&frames[&client]).unwrap();
        let entries = frame.links().entries;
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.uri.as_str())
                .collect::<Vec<_>>(),
            [own]
        );
    }
}

#[test]
fn a_link_at_the_end_of_a_chunk_does_not_reach_the_next_one() {
    let url = "https://a.com/foo";
    let mut grid = create_grid_with_size_and_raw(1, url.len(), url.as_bytes());
    let mut chunks = grid.read_changes(0, 0).0;
    // Frames and bars draw cells that say nothing about links.
    let plain = TerminalCharacter::new_styled('x', Default::default());
    chunks.push(CharacterChunk::new(vec![plain], 0, 1));
    assert_serialized_link(&grid, chunks, url, url);
}

/// Whatever an application writes, moves and erases between renders, what a client has been sent
/// carries the links of a grid that is read as a whole.
#[hegel::test]
fn incremental_renders_link_the_text_on_screen(tc: hegel::TestCase) {
    use hegel::generators;
    let (mut rows, mut cols) = (4, 12);
    let mut grid = create_grid_with_size_and_raw(rows, cols, b"");
    if tc.draw(generators::booleans()) {
        feed_bytes(&mut grid, b"\x1b[?1049h");
    }
    // A client resolves the links when it is sent them.
    let mut client: Vec<Vec<(String, String)>> = vec![vec![]; rows];
    let render = |grid: &mut Grid, client: &mut Vec<Vec<(String, String)>>| {
        for chunk in grid.read_changes(0, 0).0 {
            client[chunk.y] = links_in_rows(grid, &[chunk.terminal_characters]).remove(0);
        }
    };
    for _ in 0..tc.draw(generators::integers::<usize>().min_value(1).max_value(25)) {
        let row = tc.draw(generators::integers::<usize>().min_value(1).max_value(rows));
        let col = tc.draw(generators::integers::<usize>().min_value(1).max_value(cols));
        let change = tc.draw(generators::sampled_from(vec![
            "https://a.b/c",
            "http://a.b",
            "://",
            ".b/",
            "x",
            " ",
            "界",
            "https://a.b/cdefghijklmnop",
            "\r\n",
            "\n",
            "\r",
            "\x1b[A",
            "\x1b[B",
            "\x1b[K",
            "\x1b[1K",
            "\x1b[J",
            "\x1b[2J",
            "\x1b[3J",
            "\x1b[?1049h",
            "\x1b[?1049l",
            "\x1b[L",
            "\x1b[M",
            "\x1b[S",
            "\x1b[T",
            "\x1b[P",
            "\x1b[2@",
            "\x1b[X",
            "\x1bM",
            " \x08",
            "\r\x1b[K",
            "\x1b[?1l",
            "\x1b[2;3r",
            "\x1b[r",
            "\x1b]8;;https://set.example\x1b\\set\x1b]8;;\x1b\\",
        ]));
        if tc.draw(generators::booleans()) {
            feed_bytes(&mut grid, format!("\x1b[{row};{col}H").as_bytes());
        }
        feed_bytes(&mut grid, change.as_bytes());
        if tc.draw(generators::integers::<usize>().max_value(9)) == 0 {
            rows = tc.draw(generators::integers::<usize>().min_value(2).max_value(5));
            cols = tc.draw(generators::integers::<usize>().min_value(6).max_value(16));
            grid.change_size(rows, cols);
            client.resize(rows, vec![]);
        }
        if tc.draw(generators::integers::<usize>().max_value(4)) == 0 {
            // Another client is sent everything, and this one is still owed its changes.
            let owed = grid.unrendered_changes();
            grid.render_full_viewport();
            grid.read_changes(0, 0);
            grid.restore_unrendered_changes(owed);
        }
        if tc.draw(generators::booleans()) {
            render(&mut grid, &mut client);
        }
    }
    render(&mut grid, &mut client);
    for row in &mut grid.viewport {
        for cell in &mut row.columns {
            if let Some(LinkAnchor::Start(index)) = cell.styles.link_anchor
                && grid.link_handler.borrow().is_detected(index)
            {
                cell.styles
                    .update(|styles| styles.link_anchor = Some(LinkAnchor::End));
            }
        }
    }
    grid.output_buffer.update_all_lines();
    let whole: Vec<_> = grid
        .read_changes(0, 0)
        .0
        .into_iter()
        .map(|chunk| chunk.terminal_characters)
        .collect();
    assert_eq!(client, links_in_rows(&grid, &whole));
}

#[test]
fn explicit_osc8_hyperlinks_preserve_their_target_and_final_glyph() {
    // OSC payloads can exceed the fixed 1024-byte buffer of a no-std VTE parser.
    for url in [
        "https://explicit.example".to_owned(),
        format!("https://explicit.example/{}end", "a".repeat(2048)),
    ] {
        let text = "click 界";
        let mut grid = create_grid_with_size_and_raw(
            4,
            12,
            format!("before \x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\ after").as_bytes(),
        );
        let chunks = grid.read_changes(0, 0).0;
        assert_serialized_link(&grid, chunks, text, &url);
        assert_stored_link(&grid, text, &url);
    }
}

#[test]
fn a_position_names_the_link_of_the_cell_that_covers_it() {
    let link_at = |grid: &Grid, line, column| {
        grid.link_at(&yinz_types::position::Position::new(line, column))
    };
    let detected = Some("https://a.com/bcdefg".to_owned());
    let set = Some("https://set.example".to_owned());
    let mut grid = create_grid_with_size_and_raw(
        4,
        12,
        b"\xe7\x95\x8c https://a.com/bcdefg x\r\n\x1b]8;;https://set.example\x1b\\\xe7\x95\x8cz\x1b]8;;\x1b\\ y",
    );
    grid.read_changes(0, 0);
    // The wide character before the URL covers columns 0 and 1.
    for (line, column, expected) in [
        (0, 1, None),
        (0, 2, None),
        (0, 3, detected.clone()),
        (0, 11, detected.clone()),
        (1, 0, detected.clone()),
        (1, 10, detected.clone()),
        (1, 11, None),
        (3, 0, set.clone()),
        (3, 1, set.clone()),
        (3, 2, set),
        (3, 3, None),
        (3, 9, None),
        (9, 0, None),
        (-1, 0, None),
    ] {
        assert_eq!(link_at(&grid, line, column), expected, "{line}:{column}");
    }

    feed_bytes(&mut grid, b"\r\n1\r\n2\r\n3\r\n4");
    grid.read_changes(0, 0);
    assert_eq!(link_at(&grid, 0, 3), None);
    for _ in 0..4 {
        grid.scroll_up_one_line();
    }
    grid.read_changes(0, 0);
    assert_eq!(link_at(&grid, 1, 0), detected);
}
