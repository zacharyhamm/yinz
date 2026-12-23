use super::{create_grid_with_size_and_raw, feed_bytes, Grid};
use crate::output::{CharacterChunk, NativeRenderState, Output};
use crate::panes::terminal_character::{LinkAnchor, TerminalCharacter};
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
        .map(|row| row.columns.iter().cloned().collect())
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
    let (rows, cols) = (4, 12);
    let mut grid = create_grid_with_size_and_raw(rows, cols, b"");
    if tc.draw(generators::booleans()) {
        feed_bytes(&mut grid, b"\x1b[?1049h");
    }
    let mut client: Vec<Vec<TerminalCharacter>> = vec![vec![]; rows];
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
            "\x1b[K",
            "\x1b[1K",
            "\x1b[J",
            "\x1b[2J",
            "\x1b[L",
            "\x1b[M",
            "\x1b[S",
            "\x1b[T",
            "\x1b[P",
            "\x1b[2@",
            "\x1b[X",
            "\x1bM",
            "\x1b[2;3r",
            "\x1b[r",
            "\x1b]8;;https://set.example\x1b\\set\x1b]8;;\x1b\\",
        ]));
        if tc.draw(generators::booleans()) {
            feed_bytes(&mut grid, format!("\x1b[{row};{col}H").as_bytes());
        }
        feed_bytes(&mut grid, change.as_bytes());
        if tc.draw(generators::booleans()) {
            for chunk in grid.read_changes(0, 0).0 {
                client[chunk.y] = chunk.terminal_characters;
            }
        }
    }
    for chunk in grid.read_changes(0, 0).0 {
        client[chunk.y] = chunk.terminal_characters;
    }
    let sent = links_in_rows(&grid, &client);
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
    assert_eq!(sent, links_in_rows(&grid, &whole));
}

#[test]
fn explicit_osc8_hyperlinks_preserve_their_target_and_final_glyph() {
    let url = "https://explicit.example";
    let text = "click 界";
    let mut grid = create_grid_with_size_and_raw(
        4,
        12,
        format!("before \x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\ after").as_bytes(),
    );
    let chunks = grid.read_changes(0, 0).0;
    assert_serialized_link(&grid, chunks, text, url);
    assert_stored_link(&grid, text, url);
}
