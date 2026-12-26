//! Tables: which columns show, their widths, and the text of a column that is left out.

use super::page_tests::{click_on, surface, text};
use super::tests::{entry, footer, key, rendered_lines, SURFACE};
use super::*;
use yinz_types::configuration::CATEGORIES;

thread_local! {
    pub(super) static WRAPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A help text of the greatest length.
const LONGEST: &str =
    "Draw a border around each pane, even around the only pane of a tab, unless a layout hides it. Always";

/// Columns like the ones of the configuration pages.
fn columns() -> Vec<Column> {
    let column = |header: &str, width, max_lines| Column {
        header: header.into(),
        width,
        max_lines,
        explains: width.is_none(),
    };
    vec![
        column("Setting", Some(28), 2),
        column("Value", Some(20), 2),
        column("Set by", Some(8), 1),
        column("What it does", None, 3),
    ]
}

/// Show `rows` as the host does.
fn show(palette: &mut CommandPalette, columns: Vec<Column>, rows: &[[&str; 4]]) {
    let cells = rows.iter().map(|row| {
        let cells = row[..columns.len()].iter().map(|cell| (*cell).to_owned());
        (row[0].to_owned(), cells.collect())
    });
    palette.set_table(columns.clone(), cells.collect());
    palette.set_sections(vec![PluginSection {
        title: "Configuration".into(),
        entries: rows
            .iter()
            .map(|row| entry(row[0], row[0], EntryKind::Plugin))
            .collect(),
        semantic: true,
        status: None,
    }]);
}

fn table(rows: &[[&str; 4]]) -> CommandPalette {
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Configuration".into());
    show(&mut palette, columns(), rows);
    palette
}

pub(super) fn settings_table(rows: usize) -> CommandPalette {
    let rows: Vec<_> = (0..rows)
        .map(|i| {
            let help =
                format!("Explanation {i} says what the setting does in one or two sentences.");
            (format!("Setting {i}"), help)
        })
        .collect();
    let rows: Vec<_> = rows
        .iter()
        .map(|(name, help)| [name.as_str(), "Enabled", "Default", help.as_str()])
        .collect();
    table(&rows)
}

/// The cells before each header, or none for a column that is left out.
fn header_places(palette: &mut CommandPalette, surface: Viewport) -> [Option<usize>; 4] {
    let layout = palette.layout(surface);
    let header = &rendered_lines(palette, &layout)[layout.options_y - layout.rect.y];
    ["Setting", "Value", "Set by", "What it does"]
        .map(|name| Some(terminal_width(&header[..header.find(name)?])))
}

/// The home page of the configuration. Nothing on it says who set a value.
fn home() -> CommandPalette {
    let rows: Vec<_> = CATEGORIES[..14]
        .iter()
        .map(|(name, contains)| [*name, "2 changed", "", *contains])
        .collect();
    table(&rows)
}

#[test]
fn a_table_shows_its_title_and_explains_the_highlighted_row() {
    let mut palette = settings_table(4);
    let wide = text(&mut palette, surface(120, 40));
    assert!(wide.contains("Configuration"), "{wide}");
    assert!(wide.contains("What it does"), "{wide}");
    assert!(wide.contains("Explanation 3 says"), "{wide}");

    // Without room for the explanations, the highlighted row's text moves below the rows.
    let narrow = text(&mut palette, SURFACE);
    assert!(narrow.contains("Configuration"), "{narrow}");
    assert!(!narrow.contains("What it does"), "{narrow}");
    assert!(narrow.contains("Explanation 0 says"), "{narrow}");
    assert!(!narrow.contains("Explanation 1 says"), "{narrow}");
    let size = palette.layout(SURFACE).rect;
    key(&mut palette, BareKey::Down);
    let narrow = text(&mut palette, SURFACE);
    assert!(narrow.contains("Explanation 1 says"), "{narrow}");
    assert_eq!(palette.layout(SURFACE).rect, size);

    // Long lists keep the explanation too.
    let mut palette = settings_table(60);
    let layout = palette.layout(SURFACE);
    let shown = rendered_lines(&palette, &layout).join("\n");
    assert!(shown.contains("Explanation 0 says"), "{shown}");
    assert!(footer(&palette, &layout).contains("│1/60  "));
}

#[test]
fn wrapped_table_rows_on_a_short_surface_only_rewrap_the_visible_clip() {
    let names: Vec<_> = (0..60).map(|i| format!("Setting {i}")).collect();
    let rows: Vec<_> = names
        .iter()
        .map(|name| [name.as_str(), "Enabled", "Saved", LONGEST])
        .collect();
    let mut palette = table(&rows);
    let short = surface(120, 7);
    palette.layout(short);
    assert!(palette
        .frame
        .column_fit
        .lines
        .values()
        .all(|row| row.len() > 1));
    for i in 1..5 {
        WRAPS.set(0);
        key(&mut palette, BareKey::Down);
        let layout = palette.layout(short);
        assert_eq!(WRAPS.get(), 1, "only the header wraps during layout");
        let shown = rendered_lines(&palette, &layout).join("\n");
        assert!(
            shown.contains(&format!("Setting {i}")) && shown.contains('…'),
            "{shown}"
        );
    }
}

#[test]
fn wrapped_table_rows_are_reused_until_their_cells_change() {
    let wide = surface(120, 40);
    let mut palette = table(&[["Pane frames", "Enabled", "Saved", LONGEST]]);
    let layout = palette.layout(wide);
    let width = layout.rect.cols - 2 * layout.border;
    assert!(matches!(palette.entry_lines(0, width, 3), Cow::Borrowed(_)));
    // Cutting off a wrapped row changes the last visible line.
    assert!(palette.entry_lines(0, width, 1)[0].text.contains('…'));
    show(
        &mut palette,
        columns(),
        &[["Pane frames", "Disabled", "Saved", "New explanation"]],
    );
    let shown = text(&mut palette, wide);
    assert!(shown.contains("New explanation"), "{shown}");
    assert!(shown.contains("Disabled"), "{shown}");
    assert!(!shown.contains("Always"), "{shown}");
}

#[test]
fn a_table_covers_four_fifths_of_the_terminal_and_a_plain_list_three() {
    for (rows, table, list) in [(7, 7, 4), (24, 20, 14), (40, 32, 24), (60, 48, 36)] {
        let surface = surface(120, rows);
        assert_eq!(settings_table(60).layout(surface).rect.rows, table);
        let mut palette = settings_table(60);
        palette.set_table(vec![], Default::default());
        assert_eq!(palette.layout(surface).rect.rows, list);
    }
}

#[test]
fn every_explanation_is_readable_at_every_width() {
    for cols in 60..=130 {
        for rows in [24, 30, 40] {
            let mut palette = table(&[["Pane frames", "Enabled", "Saved", LONGEST]]);
            let shown = text(&mut palette, surface(cols, rows));
            assert!(!shown.contains('…'), "{cols}x{rows}: {shown}");
            assert!(shown.contains("Always"), "{cols}x{rows}: {shown}");
        }
    }
}

#[test]
fn the_home_page_shows_every_category_with_its_explanation() {
    let mut palette = home();
    let layout = palette.layout(surface(100, 30));
    let shown = rendered_lines(&palette, &layout);
    for (name, contains) in &CATEGORIES[..14] {
        assert!(
            shown
                .iter()
                .any(|line| line.contains(name) && line.contains(contains)),
            "{name}: {shown:#?}"
        );
    }
    assert!(layout.list_position.is_none(), "{shown:#?}");
}

#[test]
fn a_column_without_any_text_is_left_out_until_it_has_shown_one() {
    let mut palette = home();
    let wide = surface(120, 40);
    let [name, value, set_by, help] = header_places(&mut palette, wide);
    assert_eq!((name, value, set_by), (Some(3), Some(32), None));
    assert_eq!(help, Some(53), "it takes the place of the one before it");

    // A search finds settings, whose values someone set.
    let found = [["Pane frames", "Enabled", "Saved", LONGEST]];
    show(&mut palette, columns(), &found);
    let places = header_places(&mut palette, wide);
    assert_eq!(places, [Some(3), Some(32), Some(53), Some(62)]);
    // Neither rows without a text nor another size take it away again.
    show(
        &mut palette,
        columns(),
        &[["Mouse", "", "", "Clicks and hover"]],
    );
    assert_eq!(header_places(&mut palette, wide), places);
    assert!(header_places(&mut palette, surface(100, 40))[2].is_some());
    show(&mut palette, columns(), &[]);
    assert_eq!(header_places(&mut palette, wide), places);

    // Before the first rows arrive, nothing is known about the columns.
    let mut palette = table(&[]);
    assert!(header_places(&mut palette, wide)
        .iter()
        .all(Option::is_some));

    // Columns that do not explain the rows can be empty too.
    let mut columns = columns();
    columns.truncate(3);
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Theme colors".into());
    show(&mut palette, columns, &[["12-bit-rainbow", "", "", ""]]);
    assert_eq!(
        header_places(&mut palette, wide),
        [Some(3), None, None, None]
    );
}

#[test]
fn a_search_has_columns_of_its_own() {
    let categories = [["Mouse", "2 changed", "", "Clicks and hover"]];
    let found = [["Pane frames", "Enabled", "Saved", LONGEST]];
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Configuration".into());
    let mut places = |rows: &[[&str; 4]], query: &str| {
        // The rows arrive with the query that they answer.
        let section = PluginSection {
            title: "Configuration".into(),
            entries: rows
                .iter()
                .map(|row| entry(row[0], row[0], EntryKind::Plugin))
                .collect(),
            semantic: true,
            status: None,
        };
        let cells = rows
            .iter()
            .map(|row| (row[0].into(), row.map(str::to_owned).into()));
        palette.set_table(vec![], Default::default());
        palette.set_table(columns(), cells.collect());
        palette.set_source_section(section, Default::default(), Some(query.into()));
        header_places(&mut palette, SURFACE)
    };
    let home = places(&categories, "");
    assert!(home[2].is_none() && home[3].is_some(), "{home:?}");
    let results = places(&found, "p");
    assert!(results[2].is_some() && results[3].is_none(), "{results:?}");
    // They stay while the user types, and go with the search.
    assert_eq!(places(&categories, "pa"), results);
    assert_eq!(places(&[], "pan"), results);
    assert_eq!(places(&categories, " "), home);
}

#[test]
fn a_command_in_a_table_wraps_whole() {
    let description =
        "Others use the normal size, and this one keeps the size that you choose here.";
    let mut command = entry("add", "Add plugin text size…", EntryKind::Plugin);
    command.description = description.into();
    let rows = [["tab-bar", "110%", "Saved", "The bar with the tabs."]];
    for (cols, lines) in [(60, 2), (100, 2), (120, 1)] {
        let mut palette = table(&rows);
        let mut section = palette.frame.sections[0].clone();
        section.entries.insert(0, command.clone());
        palette.set_sections(vec![section]);
        let layout = palette.layout(surface(cols, 24));
        let shown = rendered_lines(&palette, &layout).join("\n");
        let words: Vec<_> = shown
            .split([' ', '│', '\n'])
            .filter(|w| !w.is_empty())
            .collect();
        let expected = format!("› Add plugin text size… — {description}");
        assert!(words.join(" ").contains(&expected), "{shown}");
        let rows = layout.result_rows.iter();
        let own = rows.filter(|row| matches!(row, ResultRow::Entry(0, _)));
        assert_eq!(own.count(), lines, "{cols}: {shown}");
    }
}

#[test]
fn columns_keep_their_places_while_the_rows_change() {
    let long = "Copy the selected text when the mouse button is released";
    let rows = [
        [long, "Enabled for the whole session", "Session", LONGEST],
        ["Focus follows mouse", "Disabled", "Default", "Short."],
        ["Pane frames", "", "", "Also short."],
    ];
    let mut palette = table(&rows);
    let first = header_places(&mut palette, SURFACE);
    assert!(first[..3].iter().all(Option::is_some) && first[3].is_none());
    for shown in [&rows[1..], &rows[2..], &[], &rows[..1], &rows[1..2]] {
        show(&mut palette, columns(), shown);
        assert_eq!(header_places(&mut palette, SURFACE), first);
    }
    // Everything moves in a window of another width, so only the rows on screen count.
    let narrow = surface(79, 24);
    let mut other = table(&rows[1..2]);
    assert_eq!(
        header_places(&mut palette, narrow),
        header_places(&mut other, narrow)
    );
}

#[test]
fn an_explanation_stays_in_the_table_where_it_fits_or_nothing_can_replace_it() {
    let short = [["Pane frames", "On", "Saved", "Short help."]];
    let mut palette = table(&short);
    let shown = text(&mut palette, SURFACE);
    assert!(shown.contains("What it does"), "{shown}");
    assert_eq!(shown.matches("Short help.").count(), 1, "{shown}");

    // It leaves with the first text that is cut, and does not come back for the others.
    show(
        &mut palette,
        columns(),
        &[["Mouse", "On", "Saved", LONGEST]],
    );
    assert!(!text(&mut palette, SURFACE).contains("What it does"));
    show(&mut palette, columns(), &short);
    let shown = text(&mut palette, SURFACE);
    assert!(!shown.contains("What it does"), "{shown}");
    assert_eq!(shown.matches("Short help.").count(), 1, "{shown}");

    // A terminal without room for the lines below the rows shows what fits in the table.
    let mut palette = settings_table(9);
    for rows in 7..=24 {
        let layout = palette.layout(surface(80, rows));
        let shown = rendered_lines(&palette, &layout).join("\n");
        assert!(shown.contains("Expl"), "{rows}: {shown}");
        assert!(layout.options_rows >= 2, "{rows}: {shown}");
        assert_eq!(
            layout.detail_lines.is_empty(),
            shown.contains("What it"),
            "{rows}: {shown}"
        );
    }
}

/// A plugin can name its rows with the last column.
#[test]
fn a_last_column_that_does_not_explain_shows_at_every_width() {
    let mut columns = columns();
    columns[3].explains = false;
    columns[3].header = "Title".into();
    let rows = [
        ["YZ-1", "open", "", LONGEST],
        ["YZ-2", "closed", "", "Another title"],
    ];
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Issues".into());
    show(&mut palette, columns, &rows);
    for (cols, rows) in [(120, 40), (80, 24), (66, 24), (66, 10)] {
        let layout = palette.layout(surface(cols, rows));
        let shown = rendered_lines(&palette, &layout).join("\n");
        assert!(
            shown.contains("Title") && shown.contains("Another title"),
            "{shown}"
        );
        assert!(
            !shown.contains("Set by"),
            "no row has a text for it: {shown}"
        );
        assert!(layout.detail_lines.is_empty(), "{shown}");
    }
    let styles = |palette: &CommandPalette| {
        let line = &palette.entry_lines(1, 108, 1)[0];
        line.styles.iter().any(|style| style.dim)
    };
    assert!(!styles(&palette), "the text that names a row is not dimmed");
    assert!(styles(&settings_table(3)));
}

#[test]
fn only_a_last_column_can_leave_the_table() {
    let mut rows = [["Pane frames", "Enabled", "Saved", LONGEST]];
    for place in 0..3 {
        let mut columns = columns();
        columns.swap(place, 3);
        rows[0].swap(place, 3);
        let mut palette = CommandPalette::default();
        palette.push_view(1, "Settings".into());
        show(&mut palette, columns, &rows);
        assert!(header_places(&mut palette, SURFACE)
            .iter()
            .all(Option::is_some));
        rows[0].swap(place, 3);
    }
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Settings".into());
    show(
        &mut palette,
        columns()[3..].to_vec(),
        &[[LONGEST, "", "", ""]],
    );
    assert!(text(&mut palette, SURFACE).contains("Draw a border"));
}

#[test]
fn a_click_on_a_visible_row_leaves_every_row_in_its_place() {
    let mut plain = CommandPalette::default();
    let themes = (0..60).map(|i| {
        let name = format!("theme-{i:02}");
        entry(&name, &name, EntryKind::Theme)
    });
    plain.set_entries(themes.collect());
    plain.open_picker(EntryKind::Theme);
    let mut grouped = CommandPalette::default();
    grouped.push_view(1, "Fruit".into());
    grouped.set_sections(vec![PluginSection {
        title: "Fruit".into(),
        entries: (0..60)
            .map(|i| entry(&format!("{i}"), &format!("Apple {i:02}"), EntryKind::Plugin))
            .collect(),
        semantic: true,
        status: None,
    }]);
    for mut palette in [plain, grouped, settings_table(60)] {
        palette.layout(SURFACE);
        for page in [BareKey::PageDown, BareKey::PageDown, BareKey::PageUp] {
            key(&mut palette, page);
            palette.layout(SURFACE);
        }
        let visible = |palette: &CommandPalette| -> Vec<String> {
            let ids = palette.visible_entry_ids();
            ids.into_iter().map(str::to_owned).collect()
        };
        let before = visible(&palette);
        for row in [before.len() - 1, 0, before.len() / 2] {
            let label = palette
                .frame
                .entries
                .iter()
                .find(|entry| entry.id == before[row])
                .map(|entry| entry.label.clone())
                .unwrap();
            assert_eq!(click_on(&mut palette, SURFACE, &label), Outcome::None);
            palette.layout(SURFACE);
            assert_eq!(visible(&palette), before);
            assert_eq!(
                click_on(&mut palette, SURFACE, &label),
                Outcome::Activate(before[row].clone())
            );
        }
        // A new search starts at its best match.
        palette.set_query("0".into());
        palette.layout(SURFACE);
        assert_eq!(palette.frame.selected, 0);
        assert!(palette
            .visible_entry_ids()
            .contains(&palette.selected_entry().unwrap().id.as_str()));
    }
}
