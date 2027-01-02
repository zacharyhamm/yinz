//! Forms, confirmations and documents: their size, keys, clicks and messages.

use super::table_tests::settings_table;
use super::tests::{entry, footer, key, rendered_lines, SURFACE};
use super::*;
use yinz_types::command_palette::InputOptions;

const QUESTION: &str =
    "Delete the saved sessions first, second and third? Their layouts and scrollback go too.";

pub(super) fn surface(cols: usize, rows: usize) -> Viewport {
    Viewport {
        cols,
        rows,
        ..Default::default()
    }
}

fn input(kind: &str, label: &str, value: &str, help: &str) -> Field {
    Field::input(
        label,
        value,
        InputOptions {
            kind: kind.into(),
            help: help.into(),
            ..Default::default()
        },
    )
}

fn action(id: &str, label: &str, description: &str) -> FormAction {
    FormAction {
        id: id.into(),
        label: label.into(),
        description: description.into(),
    }
}

fn numbered(count: usize) -> Vec<String> {
    (1..=count).map(|i| format!("option {i:02}")).collect()
}

/// A page like the ones of the configuration palette, over a list.
fn setting_page(fields: Vec<Field>) -> CommandPalette {
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Mouse".into());
    palette.push_view(2, "Pane frames".into());
    palette.set_description("Draw a border around every pane.\n\nDefault: Enabled".into());
    let mut form = Form::new(
        "apply".into(),
        "Pane frames".into(),
        fields,
        "Apply to this session",
        false,
    );
    form.actions = vec![
        action("save", "Save permanently", "Also for later sessions"),
        action("undo", "Undo session change", ""),
    ];
    palette.open_form(form);
    palette
}

fn confirmation(description: &str) -> CommandPalette {
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Delete saved sessions".into());
    palette.set_description(description.into());
    palette.open_form(Form::new(
        "delete".into(),
        QUESTION.into(),
        vec![],
        "Delete sessions",
        true,
    ));
    palette
}

fn document(lines: usize) -> CommandPalette {
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Notes".into());
    palette.open_text((1..=lines).map(|i| format!("Line {i}  \n")).collect());
    palette
}

pub(super) fn text(palette: &mut CommandPalette, surface: Viewport) -> String {
    let layout = palette.layout(surface);
    rendered_lines(palette, &layout).join("\n")
}

fn focused(palette: &CommandPalette) -> usize {
    palette.frame.form().unwrap().selected
}

fn values(palette: &CommandPalette) -> Vec<String> {
    palette.form_values().unwrap().1
}

fn press(palette: &mut CommandPalette, bare_key: BareKey) -> Outcome {
    palette.handle_key(KeyWithModifier::new(bare_key))
}

pub(super) fn click_on(palette: &mut CommandPalette, surface: Viewport, needle: &str) -> Outcome {
    let layout = palette.layout(surface);
    let (row, column) = rendered_lines(palette, &layout)
        .iter()
        .enumerate()
        .find_map(|(row, line)| {
            let byte = line.find(needle)?;
            Some((row, terminal_width(&line[..byte])))
        })
        .unwrap_or_else(|| panic!("missing {needle:?}"));
    palette.click(
        &layout,
        Position::new(
            (layout.rect.y + row) as i32,
            (layout.rect.x + column) as u16,
        ),
    )
}

#[test]
fn forms_fit_every_small_surface() {
    assert_fits_every_small_surface(setting_page(vec![Field::choice("Value", &numbered(13))]));
    assert_fits_every_small_surface(setting_page(vec![
        input("text", "Name", "界e\u{301} value", "A short name."),
        input("key", "Key", "", &"Long help. ".repeat(20)),
        input("multiline", "Lines", "one\ntwo", ""),
    ]));
}

#[test]
fn confirmations_fit_every_small_surface() {
    assert_fits_every_small_surface(confirmation(""));
    assert_fits_every_small_surface(confirmation(&"Detail  \n".repeat(12)));
}

#[test]
fn documents_fit_every_small_surface() {
    assert_fits_every_small_surface(document(80));
    assert_fits_every_small_surface(document(1));
}

fn assert_fits_every_small_surface(mut palette: CommandPalette) {
    for cols in 1..=120 {
        for rows in 0..=45 {
            let surface = Viewport {
                x: 2,
                y: 3,
                cols,
                rows,
            };
            let layout = palette.layout(surface);
            let rect = layout.rect;
            let at = format!("{cols}x{rows}");
            assert!(
                rect.x >= surface.x && rect.x + rect.cols <= surface.x + cols,
                "{at}"
            );
            assert!(
                rect.y >= surface.y && rect.y + rect.rows <= surface.y + rows,
                "{at}"
            );
            assert!(rect.rows <= 36 && rect.rows >= rows.min(6), "{at}");
            // The parts of the page lie in order and inside the border.
            let end = layout
                .footer_y
                .unwrap_or(rect.y + rect.rows - layout.border);
            for (first, count) in [
                (layout.description_y, layout.description_lines.len()),
                (layout.help_y, layout.help_lines.len()),
                (layout.options_y, layout.options_rows),
            ] {
                assert!(count == 0 || first + count <= end, "{at}");
            }
            assert!(rows < 2 || layout.options_rows > 0, "{at}");
            let chunks = palette.chunks(&layout, &Style::default());
            assert_eq!(chunks.len(), rect.rows, "{at}");
            assert!(
                chunks.iter().all(|chunk| chunk.width() == rect.cols),
                "{at}"
            );
            if let Some((x, y)) = palette.cursor(&layout) {
                assert!(rect.contains(x, y), "{at}");
            }
            if let Some(form) = palette.frame.form()
                && layout.options_rows > 0
            {
                let shown = (layout.options_y..layout.options_y + layout.options_rows)
                    .any(|y| layout.form_row_at(form, y) == Some(form.selected));
                assert!(shown, "{at}: the focused row is on screen");
            }
            if let Some(footer_y) = layout.footer_y
                && cols >= 5
            {
                let footer = &rendered_lines(&palette, &layout)[footer_y - rect.y];
                assert!(footer.contains("Esc"), "{at}: {footer}");
            }
        }
    }
}

#[test]
fn messages_fit_every_small_surface() {
    let pages: [fn() -> CommandPalette; 6] = [
        || setting_page(vec![Field::choice("Value", &numbered(13))]),
        || confirmation("They cannot be restored."),
        || document(80),
        || settings_table(1),
        || settings_table(60),
        || {
            let mut palette = CommandPalette::default();
            palette.set_entries(vec![entry("a", "Apple", EntryKind::Command)]);
            palette.set_query("a".into());
            palette
        },
    ];
    for page in pages {
        for read in [false, true] {
            let mut palette = page();
            palette.set_error("Apple 界: The disk is full. ".repeat(6));
            palette.frame.message_unread = !read;
            for cols in (1..=12).chain([24, 40, 74, 76, 110, 120]) {
                for rows in (0..=24).chain([45]) {
                    let layout = palette.layout(surface(cols, rows));
                    let rect = layout.rect;
                    let at = format!("{cols}x{rows}");
                    assert!(rect.y + rect.rows <= rows, "{at}");
                    let chunks = palette.chunks(&layout, &Style::default());
                    assert_eq!(chunks.len(), rect.rows, "{at}");
                    assert!(
                        chunks.iter().all(|chunk| chunk.width() == rect.cols),
                        "{at}"
                    );
                    let Some(footer_y) = layout.footer_y else {
                        assert!(layout.message_lines.is_empty(), "{at}");
                        continue;
                    };
                    assert!(footer_y < rect.y + rect.rows - layout.border, "{at}");
                    assert!(
                        footer_y + 1 >= layout.input_y + 1 + layout.message_lines.len(),
                        "{at}: the title or the search stays"
                    );
                    let count = layout.message_lines.len();
                    assert!(count > 0 && (count == 1 || !read), "{at}");
                    if cols >= 9 {
                        let first =
                            &rendered_lines(&palette, &layout)[footer_y + 1 - count - rect.y];
                        assert!(first.contains("Apple"), "{at}: {first}");
                    }
                }
            }
        }
    }
}

#[test]
fn pages_are_as_large_as_their_content() {
    for (cols, rows) in [(80, 24), (120, 40), (160, 40)] {
        let surface = surface(cols, rows);
        let mut form = setting_page(vec![input("text", "Value", "", "Leave blank for 60.")]);
        let layout = form.layout(surface);
        // Border 2, title 2, description 2 and 1, field 1 and 1, buttons 3 and 1, help 1, keys 1.
        assert_eq!(
            (layout.rect.cols, layout.rect.rows),
            (74, 15),
            "{cols}x{rows}"
        );
        let mut confirmation = confirmation("");
        let layout = confirmation.layout(surface);
        // The question takes two lines.
        assert_eq!(
            (layout.rect.cols, layout.rect.rows),
            (74, 10),
            "{cols}x{rows}"
        );
        let mut short = document(3);
        let layout = short.layout(surface);
        assert_eq!((layout.rect.cols, layout.rect.rows), (cols.min(110), 8));
        let mut long = document(80);
        assert_eq!(long.layout(surface).rect.rows, rows.min(36));
    }
}

#[test]
fn a_page_keeps_its_size_while_its_values_and_messages_change() {
    for (cols, rows) in [(80, 24), (40, 12), (120, 40)] {
        let surface = surface(cols, rows);
        let mut palette = setting_page(vec![
            input("text", "Name", "", "One line."),
            input("key", "Key", "", &"Several lines of help. ".repeat(8)),
        ]);
        let size = palette.layout(surface).rect;
        let areas = |palette: &mut CommandPalette| {
            let layout = palette.layout(surface);
            assert_eq!(layout.rect, size);
            (layout.options_y, layout.help_y, layout.options_rows)
        };
        let first = areas(&mut palette);
        palette.insert_text(&"long value ".repeat(40));
        assert_eq!(areas(&mut palette), first);
        for _ in 0..5 {
            key(&mut palette, BareKey::Down);
            assert_eq!(areas(&mut palette), first);
        }
        palette.set_error("A long error. ".repeat(20));
        assert_eq!(areas(&mut palette), first);
        key(&mut palette, BareKey::Down);
        assert_eq!(areas(&mut palette), first);
        palette.set_notice("Saved".into());
        assert_eq!(areas(&mut palette), first);
    }
}

#[test]
fn a_page_is_never_narrower_than_the_page_under_it() {
    let surface = surface(140, 40);
    let mut palette = CommandPalette::default();
    palette.set_query("anything".into());
    assert_eq!(palette.layout(surface).rect.cols, 74);
    palette.push_view(1, "Mouse".into());
    palette.set_table(
        vec![Column {
            header: "Setting".into(),
            width: None,
            max_lines: 1,
            ..Default::default()
        }],
        Default::default(),
    );
    assert_eq!(palette.layout(surface).rect.cols, 110);
    palette.push_view(2, "Pane frames".into());
    palette.open_form(Form::new("a".into(), "A".into(), vec![], "Go", false));
    assert_eq!(palette.layout(surface).rect.cols, 110);
    palette.back();
    palette.back();
    palette.push_view(3, "Other".into());
    palette.open_form(Form::new("a".into(), "A".into(), vec![], "Go", false));
    assert_eq!(palette.layout(surface).rect.cols, 74);
}

#[test]
fn a_confirmation_asks_its_question_once() {
    let mut palette = confirmation("Three clients use them.");
    let shown = text(&mut palette, SURFACE);
    assert_eq!(
        shown.matches("Delete the saved sessions").count(),
        1,
        "{shown}"
    );
    assert!(shown.contains("scrollback go too."), "{shown}");
    assert!(shown.contains("│Confirm "), "{shown}");
    let place = |needle: &str| shown.find(needle).unwrap();
    assert!(place("Delete the saved") < place("Three clients"));
    assert!(place("Three clients") < place("[ Cancel ]"));
    assert!(place("[ Cancel ]") < place("[ Delete sessions ]"));
    assert!(shown.contains("Enter Cancel  ↑↓ Move  Esc Back"), "{shown}");
    key(&mut palette, BareKey::Down);
    assert!(text(&mut palette, SURFACE).contains("Enter Delete sessions  "));
    // One row has no room for the title and the question. The question matters more.
    assert!(text(&mut palette, surface(80, 1)).starts_with("Delete the saved sessions"));
}

#[test]
fn field_help_has_no_label_and_follows_the_focus() {
    let mut palette = setting_page(vec![input("text", "Value", "", "Leave blank for 60.")]);
    for _ in 0..4 {
        let shown = text(&mut palette, SURFACE);
        assert_eq!(shown.matches("Leave blank for 60.").count(), 1, "{shown}");
        assert!(shown.contains("│Leave blank for 60."), "{shown}");
        key(&mut palette, BareKey::Down);
    }
    let mut palette = setting_page(vec![
        input("text", "Name", "", "Shown in the tab bar."),
        input("text", "Directory", "", "Must exist."),
    ]);
    let shown = text(&mut palette, SURFACE);
    assert!(shown.contains("Shown in the tab bar.") && !shown.contains("Must exist."));
    key(&mut palette, BareKey::Down);
    let shown = text(&mut palette, SURFACE);
    assert!(!shown.contains("Shown in the tab bar.") && shown.contains("Must exist."));
    key(&mut palette, BareKey::Down);
    let shown = text(&mut palette, SURFACE);
    assert!(!shown.contains("Shown in the tab bar.") && !shown.contains("Must exist."));
}

#[test]
fn page_keys_scroll_the_help_or_the_description_of_any_form() {
    let help = (1..=30)
        .map(|i| format!("Help {i}  \n"))
        .collect::<String>();
    let mut palette = setting_page(vec![input("text", "Value", "kept", &help)]);
    let small = surface(80, 16);
    let shown = text(&mut palette, small);
    assert!(
        shown.contains("Help 1 ") && shown.contains("PgUp/PgDn Scroll"),
        "{shown}"
    );
    for _ in 0..30 {
        press(&mut palette, BareKey::PageDown);
    }
    let shown = text(&mut palette, small);
    assert!(
        shown.contains("Help 30 ") && !shown.contains("Help 1 "),
        "{shown}"
    );
    press(&mut palette, BareKey::PageUp);
    assert!(!text(&mut palette, small).contains("Help 30 "));
    assert_eq!(
        (focused(&palette), values(&palette)),
        (0, vec!["kept".into()])
    );

    let mut palette = setting_page(vec![Field::text("Value", "")]);
    palette.set_description((1..=30).map(|i| format!("Fact {i}  \n")).collect());
    let shown = text(&mut palette, small);
    assert!(shown.contains("PgUp/PgDn Description 1–7/30"), "{shown}");
    press(&mut palette, BareKey::PageDown);
    assert!(text(&mut palette, small).contains("Description 8–14/30"));
    // Nothing to scroll, nothing to say.
    let mut palette = setting_page(vec![Field::text("Value", "")]);
    assert!(!text(&mut palette, SURFACE).contains("PgUp"));
}

#[test]
fn the_footer_names_what_the_focused_row_does() {
    let mut palette = setting_page(vec![
        Field::choice("Mode", &["On", "Off"]),
        Field::choice("Size", &numbered(13)),
        input("key", "Key", "", ""),
        input("multiline", "Lines", "", ""),
        Field::text("Name", ""),
    ]);
    for hints in [
        "Enter Next  ←→ Change  ↑↓ Move  Esc Back",
        "Enter Next  ←→ Change  Type to find  ↑↓ Move  Esc Back",
        "Enter/F2 Record key  ↑↓ Move  Esc Back",
        "Enter Next  Shift+Enter New line  ↑↓ Move  Esc Back",
        "Enter Next  ↑↓ Move  Esc Back",
        "Enter Apply to this session  ↑↓ Move  Esc Back",
        "Enter Save permanently  ↑↓ Move  Esc Back",
    ] {
        let layout = palette.layout(SURFACE);
        assert_eq!(
            footer(&palette, &layout).trim_matches('│').trim_end(),
            hints
        );
        key(&mut palette, BareKey::Down);
    }
    // The least important hints leave first, and Esc stays.
    let mut palette = setting_page(vec![Field::choice("Size", &numbered(13))]);
    for (cols, hints) in [
        (52, "Enter Next  ←→ Change  Type to find  ↑↓ Move  Esc Back"),
        (45, "Enter Next  ←→ Change  Type to find  Esc Back"),
        (31, "Enter Next  ←→ Change  Esc Back"),
        (20, "Enter Next  Esc Back"),
        (19, "Esc Back"),
        (7, "Esc"),
    ] {
        let cols = cols.max(terminal_width(hints));
        let layout = palette.layout(surface(cols + 2, 24));
        assert_eq!(
            footer(&palette, &layout).trim_matches('│').trim_end(),
            hints
        );
    }
}

#[test]
fn choices_cycle_find_and_count() {
    let mut palette = setting_page(vec![Field::choice(
        "Size",
        &["Default (Medium)", "Small", "Medium", "Large"],
    )]);
    assert!(text(&mut palette, SURFACE).contains("Size: ‹ Default (Medium) ›  1 of 4"));
    // Space and Backspace never search with nothing typed.
    press(&mut palette, BareKey::Char(' '));
    assert_eq!(values(&palette), ["Small"]);
    press(&mut palette, BareKey::Backspace);
    assert_eq!(values(&palette), ["Small"]);
    for c in "med".chars() {
        press(&mut palette, BareKey::Char(c));
    }
    assert_eq!(values(&palette), ["Medium"]);
    let shown = text(&mut palette, SURFACE);
    assert!(shown.contains("‹ Medium ›  3 of 4  search: med"), "{shown}");
    press(&mut palette, BareKey::Char('z'));
    let shown = text(&mut palette, SURFACE);
    assert!(
        shown.contains("‹ Medium ›  3 of 4  no match: medz"),
        "{shown}"
    );
    for _ in 0..5 {
        press(&mut palette, BareKey::Backspace);
    }
    assert_eq!(
        values(&palette),
        ["Medium"],
        "clearing the search stays put"
    );
    // The arrows leave the search behind.
    press(&mut palette, BareKey::Char('l'));
    press(&mut palette, BareKey::Right);
    let shown = text(&mut palette, SURFACE);
    assert!(!shown.contains("search:"), "{shown}");
    // A whole name wins over a longer one that contains it, and so does its start.
    let modes = [
        "Normal",
        "Every mode except Locked",
        "Locked",
        "Enter search",
        "Search",
    ];
    for (typed, found) in [
        ("locked", "Locked"),
        ("sea", "Search"),
        ("except", modes[1]),
    ] {
        let mut palette = setting_page(vec![Field::choice("Mode", &modes)]);
        for c in typed.chars() {
            press(&mut palette, BareKey::Char(c));
        }
        assert_eq!(values(&palette), [found], "{typed}");
    }
    let few = setting_page(vec![Field::choice("Mode", &["On", "Off", "Auto"])]).layout(SURFACE);
    let palette = setting_page(vec![Field::choice("Mode", &["On", "Off", "Auto"])]);
    assert!(!rendered_lines(&palette, &few).join("\n").contains(" of 3"));
}

#[test]
fn only_the_submit_button_checks_numbers() {
    let number = Field::input(
        "Delay",
        "many",
        InputOptions {
            kind: "number".into(),
            minimum: Some(1),
            ..Default::default()
        },
    );
    let mut palette = setting_page(vec![number]);
    key(&mut palette, BareKey::Down);
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    assert_eq!(focused(&palette), 0);
    assert!(text(&mut palette, SURFACE).contains("At least 1 · whole number · Delay"));
    for id in ["save", "undo"] {
        while focused(&palette) != if id == "save" { 2 } else { 3 } {
            key(&mut palette, BareKey::Down);
        }
        assert_eq!(
            press(&mut palette, BareKey::Enter),
            Outcome::Submit {
                id: id.into(),
                values: vec!["many".into()]
            }
        );
    }
}

#[test]
fn enter_in_a_field_moves_on_and_buttons_stand_apart() {
    let mut palette = setting_page(vec![Field::text("Name", "n"), Field::text("Path", "p")]);
    for row in [1, 2] {
        assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
        assert_eq!(focused(&palette), row);
    }
    let layout = palette.layout(SURFACE);
    let lines = rendered_lines(&palette, &layout);
    let row = |needle: &str| lines.iter().position(|line| line.contains(needle)).unwrap();
    assert_eq!(row("[ Apply to this session ]"), row("Path: p") + 2);
    assert_eq!(
        lines[row("[ Save permanently ]")]
            .trim_matches('│')
            .trim_end(),
        "[ Save permanently ]  Also for later sessions"
    );
    let chunks = palette.chunks(&layout, &Style::default());
    let line = &chunks[row("[ Save permanently ]")].terminal_characters;
    let dimmed = |column: usize| line[column].styles.dim == Some(AnsiCode::On);
    assert!(!dimmed(3) && dimmed(1 + "[ Save permanently ]  ".len()));
    // Narrow rows say where they are cut, and keep the button's end.
    let shown = text(&mut palette, surface(30, 24));
    assert!(shown.contains("│[ Save permanently ]  Also …│"), "{shown}");
    let shown = text(&mut palette, surface(14, 24));
    assert!(shown.contains("│[ Save pe… ]│"), "{shown}");
}

#[test]
fn a_click_runs_buttons_and_the_highlighted_row() {
    let mut palette = setting_page(vec![Field::text("Name", "value")]);
    assert_eq!(
        click_on(&mut palette, SURFACE, "Save permanently"),
        Outcome::Submit {
            id: "save".into(),
            values: vec!["value".into()]
        }
    );
    // The blank line between the fields and the buttons is neither.
    let layout = palette.layout(SURFACE);
    let gap = Position::new((layout.options_y + 1) as i32, (layout.rect.x + 3) as u16);
    assert_eq!(palette.click(&layout, gap), Outcome::None);
    assert_eq!(focused(&palette), 2);

    let mut palette = confirmation("");
    assert_eq!(click_on(&mut palette, SURFACE, "[ Cancel ]"), Outcome::None);
    assert!(palette.is_root());

    let mut palette = CommandPalette::default();
    palette.push_view(1, "Fruit".into());
    palette.set_sections(vec![PluginSection {
        title: "Fruit".into(),
        entries: vec![
            entry("a", "Apple", EntryKind::Plugin),
            entry("b", "Banana", EntryKind::Plugin),
        ],
        semantic: true,
        status: None,
    }]);
    assert_eq!(click_on(&mut palette, SURFACE, "Banana"), Outcome::None);
    assert_eq!(palette.selected_entry().unwrap().id, "b");
    assert_eq!(
        click_on(&mut palette, SURFACE, "Banana"),
        Outcome::Activate("b".into())
    );
}

#[test]
fn a_click_changes_choices_and_places_the_cursor() {
    let mut palette = setting_page(vec![
        Field::choice("Mode", &["On", "Off", "Auto"]),
        Field::text("Name", "some words"),
    ]);
    click_on(&mut palette, SURFACE, "›");
    assert_eq!(values(&palette)[0], "Off");
    click_on(&mut palette, SURFACE, "‹");
    click_on(&mut palette, SURFACE, "‹");
    assert_eq!(values(&palette)[0], "Auto");
    click_on(&mut palette, SURFACE, "Auto");
    assert_eq!(
        values(&palette)[0],
        "Auto",
        "the value itself is not an arrow"
    );
    click_on(&mut palette, SURFACE, "words");
    assert_eq!(focused(&palette), 1);
    palette.insert_text("more ");
    assert_eq!(values(&palette)[1], "some more words");

    let mut palette = CommandPalette::default();
    palette.set_query("tab pane".into());
    click_on(&mut palette, SURFACE, "pane");
    palette.insert_text("new ");
    assert_eq!(palette.query(), "tab new pane");
}

#[test]
fn multiline_form_pastes_preserve_terminal_breaks_and_undo_history() {
    for kind in ["multiline", "text"] {
        let mut palette = setting_page(vec![input(kind, "Value", "", "")]);
        press(&mut palette, BareKey::Char('a'));
        palette.insert_text("\rb\r\n界\t\u{1b}");
        assert_eq!(values(&palette), ["a\nb\n界\t"]);
        let undo = KeyWithModifier::new(BareKey::Char('z')).with_ctrl_modifier();
        if kind == "multiline" {
            palette.handle_key(KeyWithModifier::new(BareKey::Enter).with_shift_modifier());
            assert_eq!(values(&palette), ["a\nb\n界\t\n"]);
            palette.handle_key(undo.clone());
            assert_eq!(values(&palette), ["a\nb\n界\t"]);
        }
        palette.handle_key(undo.clone());
        assert_eq!(values(&palette), ["a"]);
        palette.handle_key(undo);
        assert!(!palette.holds_edits());
    }
}

#[test]
fn undo_after_a_mouse_edit_keeps_the_word_typed_before_the_click() {
    let mut palette = CommandPalette::default();
    for form in [false, true] {
        if form {
            palette = setting_page(vec![Field::text("Name", "")]);
        }
        for c in "abc".chars() {
            key(&mut palette, BareKey::Char(c));
        }
        click_on(&mut palette, SURFACE, "bc");
        key(&mut palette, BareKey::Char('界'));
        let value = |p: &CommandPalette| {
            if form {
                values(p).remove(0)
            } else {
                p.query().to_owned()
            }
        };
        assert_eq!(value(&palette), "a界bc");
        palette.handle_key(KeyWithModifier::new(BareKey::Char('z')).with_ctrl_modifier());
        assert_eq!(value(&palette), "abc");
    }
}

#[test]
fn short_labels_stay_visible_when_the_field_fits_a_narrow_form() {
    let mut palette = setting_page(vec![
        Field::text("A", "x"),
        Field::choice("B", &["On", "Off"]),
    ]);
    let shown = text(&mut palette, surface(12, 20));
    assert!(shown.contains("B: ‹ On ›"), "{shown}");
    let shown = text(&mut palette, surface(8, 20));
    assert!(shown.contains("A: x"), "{shown}");
}

#[test]
fn a_long_field_label_leaves_the_value_and_both_arrows_clickable() {
    let narrow = surface(24, 20);
    let label = "**Long field label with wide characters 界界**";
    let mut palette = setting_page(vec![
        Field::text(label, "abc"),
        Field::choice(label, &["On", "Off"]),
    ]);
    let shown = text(&mut palette, narrow);
    assert!(shown.contains("…: abc"), "{shown}");
    assert!(shown.contains("…: ‹ On ›"), "{shown}");
    click_on(&mut palette, narrow, "bc");
    key(&mut palette, BareKey::Char('!'));
    assert_eq!(values(&palette)[0], "a!bc");
    click_on(&mut palette, narrow, "›");
    assert_eq!(values(&palette)[1], "Off");
    click_on(&mut palette, narrow, "‹");
    assert_eq!(values(&palette)[1], "On");
}

#[test]
fn narrow_layout_choices_show_and_submit_the_selected_name() {
    let narrow = surface(30, 20);
    let mut palette = setting_page(vec![Field::choice(
        "Layout (type to search)",
        &["Default", "work-a (custom)", "work-b (custom)"],
    )]);
    let show = |palette: &mut CommandPalette, value: &str| {
        let shown = text(palette, narrow);
        assert!(shown.contains(&format!("‹ {value} ›")), "{shown}");
    };
    press(&mut palette, BareKey::Right);
    show(&mut palette, "work-a (custom)");
    click_on(&mut palette, narrow, "›");
    show(&mut palette, "work-b (custom)");
    click_on(&mut palette, narrow, "‹");
    show(&mut palette, "work-a (custom)");
    press(&mut palette, BareKey::Right);
    show(&mut palette, "work-b (custom)");
    press(&mut palette, BareKey::Enter);
    assert_eq!(
        press(&mut palette, BareKey::Enter),
        Outcome::Submit {
            id: "apply".into(),
            values: vec!["work-b (custom)".into()],
        }
    );
}

#[test]
fn the_wheel_moves_through_form_rows_and_scrolls_a_long_question() {
    let mut palette = setting_page(vec![Field::choice("Mode", &["On", "Off"])]);
    for row in [1, 2, 3, 3] {
        palette.scroll(true);
        assert_eq!(focused(&palette), row);
    }
    for row in [2, 1, 0, 0] {
        palette.scroll(false);
        assert_eq!(focused(&palette), row);
    }
    for (down, lines, row) in [(true, 2, 2), (true, 20, 3), (false, 1, 2), (false, 20, 0)] {
        palette.scroll_lines(down, lines);
        assert_eq!(focused(&palette), row);
    }
    assert_eq!(values(&palette), ["On"]);

    let mut palette = confirmation(&"Detail  \n".repeat(40));
    let small = surface(24, 12);
    let first = text(&mut palette, small);
    palette.scroll(true);
    assert_ne!(text(&mut palette, small), first);
    assert_eq!(focused(&palette), 0, "the focus stays on Cancel");
}

#[test]
fn edits_are_noticed_until_they_are_undone() {
    let mut palette = setting_page(vec![
        Field::choice("Mode", &["On", "Off"]),
        Field::text("Name", "n"),
    ]);
    assert!(!palette.holds_edits());
    press(&mut palette, BareKey::Right);
    assert!(palette.holds_edits());
    press(&mut palette, BareKey::Left);
    assert!(!palette.holds_edits());
    palette.update_form_values(&["Off".into(), "n".into()]);
    assert_eq!(values(&palette), ["Off", "n"]);
    palette.push_view(9, "On top".into());
    assert!(palette.holds_edits(), "the form waits under the page");
    palette.back();
    palette.back();
    assert!(!palette.holds_edits());
}

#[test]
fn line_breaks_in_a_field_are_visible_and_keep_the_cursor_in_place() {
    let mut palette = setting_page(vec![
        input(
            "multiline",
            "Value",
            "ss01\nss02",
            "One entry on each line.",
        ),
        Field::text("Name", ""),
    ]);
    for _ in 0..2 {
        let layout = palette.layout(SURFACE);
        let lines = rendered_lines(&palette, &layout);
        let row = lines
            .iter()
            .position(|line| line.contains("Value: ss01↵ss02 "))
            .unwrap_or_else(|| panic!("{lines:#?}"));
        let cells = &palette.chunks(&layout, &Style::default())[row].terminal_characters;
        let mark = cells.iter().position(|cell| cell.character == '↵').unwrap();
        assert_eq!(cells[mark].styles.dim, Some(AnsiCode::On));
        assert_ne!(cells[mark - 1].styles.dim, Some(AnsiCode::On));
        key(&mut palette, BareKey::Down);
    }
    // A click finds the character that it looks like, and the cursor shows there.
    click_on(&mut palette, SURFACE, "ss02");
    let layout = palette.layout(SURFACE);
    let start = layout.rect.x + layout.border;
    let expected = start + "Value: ss01 ".len();
    assert_eq!(palette.cursor(&layout).unwrap().0, expected);
    palette.insert_text("x");
    assert_eq!(values(&palette)[0], "ss01\nxss02");
}

#[test]
fn an_error_about_a_value_goes_when_a_value_changes() {
    type Edit = fn(&mut CommandPalette);
    let mut palette = setting_page(vec![
        Field::text("Value", "99"),
        Field::choice("Mode", &["On", "Off"]),
        input("key", "Key", "", ""),
    ]);
    let error = "Enter a number from 0.5 to 3";
    let stays = |palette: &mut CommandPalette| text(palette, SURFACE).contains(error);
    let edits: [(&str, Edit); 6] = [
        ("typed", |palette| key(palette, BareKey::Char('9'))),
        ("deleted", |palette| key(palette, BareKey::Backspace)),
        ("pasted", |palette| palette.insert_text("1.5")),
        ("clicked", |palette| {
            click_on(palette, SURFACE, "›");
        }),
        ("recorded", |palette| {
            click_on(palette, SURFACE, "Key: ");
            key(palette, BareKey::F(2));
            key(palette, BareKey::F(5));
        }),
        ("browsed", |palette| {
            palette.update_form_values(&["2".into(), "On".into(), String::new()]);
        }),
    ];
    for (name, edit) in edits {
        palette.set_error(error.into());
        key(&mut palette, BareKey::Down);
        key(&mut palette, BareKey::Up);
        assert!(stays(&mut palette), "{name}: nothing changed yet");
        edit(&mut palette);
        assert!(!stays(&mut palette), "{name}");
        while focused(&palette) != 0 {
            key(&mut palette, BareKey::Up);
        }
    }
}

#[test]
fn typing_after_a_refusal_goes_to_the_field_that_it_names() {
    let fields = || {
        vec![
            Field::text("Name", "A=B"),
            Field::text("Name of the group", ""),
            Field::text("Value", "secret"),
        ]
    };
    let mut palette = setting_page(fields());
    let submit = |palette: &mut CommandPalette, error: &str| {
        while focused(palette) != 3 {
            key(palette, BareKey::Down);
        }
        let request = Arc::new(AtomicBool::new(false));
        palette.set_execution_error("Save permanently", error.into(), request);
    };
    submit(&mut palette, "Name cannot have =");
    key(&mut palette, BareKey::Backspace);
    assert_eq!((focused(&palette), &values(&palette)[0]), (0, &"A=".into()));
    submit(&mut palette, "Value: secret is too short");
    palette.insert_text("s");
    assert_eq!(
        (focused(&palette), &values(&palette)[2]),
        (2, &"secrets".into())
    );
    submit(&mut palette, "Name of the group is empty");
    key(&mut palette, BareKey::Char('g'));
    assert_eq!((focused(&palette), &values(&palette)[1]), (1, &"g".into()));

    // A wrong field must not change, so without a name nothing does.
    let nothing_happens = |mut palette: CommandPalette| {
        let before = (focused(&palette), values(&palette));
        for bare_key in [BareKey::Char('x'), BareKey::Backspace, BareKey::Left] {
            key(&mut palette, bare_key);
        }
        palette.insert_text("x");
        assert_eq!((focused(&palette), values(&palette)), before);
    };
    for error in ["Names cannot have =", "The file is read-only"] {
        let mut palette = setting_page(fields());
        submit(&mut palette, error);
        nothing_happens(palette);
    }
    let mut palette = setting_page(vec![Field::choice("Mode", &["On", "Off"])]);
    key(&mut palette, BareKey::Down);
    nothing_happens(palette);
}

#[test]
fn typing_on_a_button_goes_on_in_the_only_text_field() {
    let fields = vec![
        Field::choice("Mode", &["On", "Off"]),
        Field::text("Value", "99"),
    ];
    let mut palette = setting_page(fields);
    key(&mut palette, BareKey::Up);
    assert_eq!(focused(&palette), 4);
    key(&mut palette, BareKey::Backspace);
    assert_eq!((focused(&palette), &values(&palette)[1]), (1, &"9".into()));
    key(&mut palette, BareKey::Down);
    palette.set_error("Enter a number from 0.5 to 3".into());
    palette.insert_text("5");
    assert_eq!((focused(&palette), &values(&palette)[1]), (1, &"95".into()));
    // Other keys stay on the button.
    key(&mut palette, BareKey::Down);
    key(&mut palette, BareKey::Left);
    assert_eq!(focused(&palette), 2);
}

#[test]
fn a_field_that_waits_for_a_key_says_only_that() {
    let mut palette = setting_page(vec![
        input(
            "key",
            "Key",
            "",
            "Press F2, then the key. You can also type it.",
        ),
        Field::text("Name", ""),
    ]);
    let before = palette.layout(SURFACE);
    key(&mut palette, BareKey::F(2));
    let after = palette.layout(SURFACE);
    let shown = rendered_lines(&palette, &after).join("\n");
    assert!(shown.contains("Key: Press the new key… "), "{shown}");
    assert!(!shown.contains("Press F2"), "{shown}");
    assert_eq!(shown.matches("Esc").count(), 1, "{shown}");
    assert_eq!(
        (after.rect, after.options_y, after.help_y),
        (before.rect, before.options_y, before.help_y)
    );
    key(&mut palette, BareKey::Esc);
    assert!(text(&mut palette, SURFACE).contains("Press F2"));
}

#[test]
fn a_form_that_does_not_fit_shows_the_place_of_the_focused_row() {
    let fields = (1..=9).map(|i| Field::text(&format!("Field {i}"), ""));
    let mut palette = setting_page(fields.collect());
    let small = surface(60, 15);
    for row in 1..=12 {
        let layout = palette.layout(small);
        let shown = footer(&palette, &layout);
        assert!(shown.contains(&format!("│{row}/12  Enter ")), "{shown}");
        key(&mut palette, BareKey::Down);
    }
    let layout = palette.layout(surface(60, 40));
    assert!(footer(&palette, &layout).contains("│Enter Next"));
}

#[test]
fn a_notice_stays_until_the_next_key_and_is_not_an_error() {
    let error = |palette: &CommandPalette, layout: &CommandPaletteLayout| {
        let row = layout.footer_y.unwrap() - layout.rect.y;
        let style = Style::default();
        let chunks = palette.chunks(layout, &style);
        let red = style.colors.exit_code_error.base.into();
        chunks[row].terminal_characters[1].styles.foreground == Some(red)
    };
    let mut palette = setting_page(vec![Field::text("Name", "")]);
    palette.set_notice("Pane frames: Disabled (saved)".into());
    let layout = palette.layout(SURFACE);
    assert!(footer(&palette, &layout).contains("Pane frames: Disabled (saved)"));
    assert!(!error(&palette, &layout));
    key(&mut palette, BareKey::Down);
    assert!(!text(&mut palette, SURFACE).contains("Disabled (saved)"));

    palette.set_notice("Saved".into());
    palette.set_error("Disk full".into());
    let layout = palette.layout(SURFACE);
    assert!(footer(&palette, &layout).contains("Disk full"));
    assert!(error(&palette, &layout));
    key(&mut palette, BareKey::Down);
    let shown = text(&mut palette, SURFACE);
    assert!(
        shown.contains("Disk full") && !shown.contains("Saved"),
        "{shown}"
    );

    // The root opens as one line. A message needs the footer.
    let mut palette = CommandPalette::default();
    palette.set_notice("Theme saved".into());
    assert!(text(&mut palette, SURFACE).contains("Theme saved"));
    key(&mut palette, BareKey::Left);
    assert_eq!(palette.layout(SURFACE).rect.rows, 3);
}

#[test]
fn a_long_error_shows_whole_until_the_next_key() {
    let message = (1..=40)
        .map(|i| format!("word{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut palette = setting_page(vec![Field::text("Name", "")]);
    let size = palette.layout(SURFACE).rect;
    palette.set_error(message.clone());
    let layout = palette.layout(SURFACE);
    assert_eq!(layout.rect, size);
    let words = |text: &str| {
        text.replace('│', " ")
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let shown = rendered_lines(&palette, &layout);
    assert!(words(&shown.join("\n")).contains(&message), "{shown:#?}");
    // The rows under the message cannot be clicked.
    let covered = Position::new(
        (layout.footer_y.unwrap() - 1) as i32,
        (layout.rect.x + 4) as u16,
    );
    assert_eq!(palette.click(&layout, covered), Outcome::None);
    assert_eq!(focused(&palette), 0);
    let layout = palette.layout(SURFACE);
    assert_eq!(layout.message_lines.len(), 1);
    assert!(footer(&palette, &layout)
        .trim_matches('│')
        .trim_end()
        .ends_with('…'));
    assert!(text(&mut palette, SURFACE).contains("[ Undo session change ]"));
}

#[test]
fn a_search_without_results_repeats_the_query() {
    let mut palette = CommandPalette::default();
    palette.set_entries(vec![entry("a", "Apple", EntryKind::Command)]);
    palette.set_query("font".into());
    assert!(text(&mut palette, SURFACE).contains("No matches for \"font\""));
    let shown = text(&mut palette, surface(20, 24));
    assert!(shown.contains("│No matches for \"f…│"), "{shown}");
}

#[test]
fn a_long_error_leaves_the_row_of_a_short_list_in_view() {
    let message = "The machine refused the connection because its key changed. ".repeat(4);
    for (surface, whole) in [(SURFACE, true), (surface(40, 6), false)] {
        let mut palette = CommandPalette::default();
        palette.push_view(1, "Switch session".into());
        palette.set_sections(vec![PluginSection {
            title: "Switch session".into(),
            entries: vec![entry("a", "box / work", EntryKind::Plugin)],
            semantic: true,
            status: None,
        }]);
        let before = palette.layout(surface);
        palette.set_error(message.clone());
        let after = palette.layout(surface);
        assert_eq!(
            (after.rect.y, after.options_y, after.options_rows),
            (before.rect.y, before.options_y, before.options_rows)
        );
        let shown = rendered_lines(&palette, &after).join("\n");
        assert_eq!(shown.contains("› box / work"), whole, "{shown}");
        assert_eq!(shown.contains("changed.  "), whole, "{shown}");
        assert!(shown.contains("The machine refused"), "{shown}");
        assert!(after.rect.y + after.rect.rows <= surface.rows);
        key(&mut palette, BareKey::Down);
        assert_eq!(palette.layout(surface).rect, before.rect);
    }
}

#[test]
fn a_failed_action_is_named_once_and_its_own_words_resolve_it() {
    let mut palette = CommandPalette::default();
    palette.set_entries(vec![
        entry("a", "**Restart** session…", EntryKind::Command),
        entry("b", &"host".repeat(20), EntryKind::Command),
    ]);
    assert_eq!(palette.action_label("a"), "Restart session");
    assert_eq!(
        palette.action_label("b"),
        format!("{}hos…", "host".repeat(9))
    );

    palette.push_view(1, "Sessions".into());
    let request = Arc::new(AtomicBool::new(false));
    palette.set_execution_error("Restart", "Save is still running".into(), request.clone());
    let shown = text(&mut palette, SURFACE);
    assert_eq!(
        shown.matches("Restart: Save is still running").count(),
        1,
        "{shown}"
    );
    palette.resolve_execution_error("Save is still running", &Arc::new(AtomicBool::new(false)));
    palette.resolve_error("Another error", None);
    assert!(text(&mut palette, SURFACE).contains("Restart: Save is still running"));
    palette.resolve_execution_error("Save is still running", &request);
    assert!(!text(&mut palette, SURFACE).contains("Save is"));

    palette.set_execution_error("Restart", "Save is still running".into(), request);
    palette.resolve_error("Save is still running", Some("Saved. Restart again".into()));
    let shown = text(&mut palette, SURFACE);
    assert!(shown.contains("Saved. Restart again"), "{shown}");
    assert!(!shown.contains("Restart:"), "{shown}");
}

#[test]
fn a_refused_form_does_not_repeat_its_title() {
    let request = || Arc::new(AtomicBool::new(false));
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Font size".into());
    let form = |confirmation| {
        let fields = vec![];
        Form::new(
            "submit".into(),
            "Font size".into(),
            fields,
            "Save",
            confirmation,
        )
    };
    palette.open_form(form(false));
    let label = palette.action_label("submit");
    palette.set_execution_error(&label, "Enter a number".into(), request());
    let shown = text(&mut palette, SURFACE);
    assert!(shown.contains("Enter a number"), "{shown}");
    assert_eq!(shown.matches("Font size").count(), 1, "{shown}");

    // A button is not on the page twice, so the message says which one failed.
    palette.open_form(form(true));
    let label = palette.action_label("submit");
    palette.set_execution_error(&label, "The file is read-only".into(), request());
    let shown = text(&mut palette, SURFACE);
    assert!(shown.contains("Save: The file is read-only"), "{shown}");
}

#[test]
fn a_joined_emoji_label_uses_the_drawn_columns_for_mouse_placement() {
    let mut palette = setting_page(vec![Field::text("👩‍💻 long label", "abcd")]);
    click_on(&mut palette, SURFACE, "abcd");
    key(&mut palette, BareKey::Char('!'));
    assert_eq!(values(&palette), ["!abcd"]);
}
