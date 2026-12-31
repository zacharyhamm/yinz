use crate::panes::cluster_table;
use crate::panes::terminal_character::{
    RcCharacterStyles, TerminalCharacter, DEFAULT_STYLES, EMPTY_TERMINAL_CHARACTER, RESET_STYLES,
};
use crate::panes::AnsiCode;

fn table_cell(width_two: bool) -> TerminalCharacter {
    let mut cell = TerminalCharacter::new(if width_two { '\u{1F468}' } else { 'e' });
    assert!(cell.attach('\u{0301}'));
    assert!(cell.attach('\u{0302}'));
    cell
}

#[test]
fn consecutive_color_changes_reuse_only_unshared_styles() {
    let mut pen = RcCharacterStyles::from(DEFAULT_STYLES);
    let first = std::ptr::from_ref(&*pen);
    pen.update(|s| s.foreground = Some(AnsiCode::ColorIndex(7)));
    assert_eq!(first, std::ptr::from_ref(&*pen));
    let printed = pen.clone();
    pen.update(|s| s.background = Some(AnsiCode::ColorIndex(2)));
    assert!(!pen.ptr_eq(&printed));
    assert_eq!(printed.background, DEFAULT_STYLES.background);
    assert_eq!(pen.foreground, printed.foreground);
    pen.set(RESET_STYLES);
    assert!(matches!(pen, RcCharacterStyles::Reset));
}

#[test]
fn packed_fields_read_back_unchanged() {
    let mut cell = table_cell(true);
    assert_eq!(cell.width(), 2);
    assert!(!cell.is_implicit_blank());
    assert_eq!(cell.text(), "\u{1F468}\u{0301}\u{0302}");

    let mut blank = EMPTY_TERMINAL_CHARACTER;
    assert!(blank.is_implicit_blank());
    assert_eq!(blank.width(), 1);
    assert!(!blank.has_attached());
    assert!(blank.attach('\u{0301}'));
    assert!(blank.attach('\u{0302}'));
    assert!(blank.is_implicit_blank());
    assert_eq!(blank.width(), 1);
    assert_eq!(blank.text(), " \u{0301}\u{0302}");

    cell.mark_implicit_blank();
    assert!(!cell.is_implicit_blank(), "only blanks become implicit");
    assert_eq!(cell.width(), 2);
}

#[test]
fn the_largest_id_keeps_width_and_flag() {
    let mut cell = TerminalCharacter::new('\u{1F468}');
    cell.mark_implicit_blank();
    let mut blank = EMPTY_TERMINAL_CHARACTER;
    blank.styles = cell.styles.clone();
    for (mut cell, explicit) in [(cell, true), (blank, false)] {
        let width = cell.width();
        // No such entry exists, so retain and release on clone and drop are no-ops.
        cell.set_table_id_for_tests(cluster_table::MAX_ID);
        assert_eq!(cell.table_id_for_tests(), Some(cluster_table::MAX_ID));
        assert_eq!(cell.width(), width);
        assert_eq!(cell.is_implicit_blank(), !explicit);
        assert!(cell.has_attached());
    }
    let mut wide = TerminalCharacter::new('\u{4F60}');
    wide.set_table_id_for_tests(cluster_table::MAX_ID);
    assert_eq!(wide.width(), 2);
    assert!(!wide.is_implicit_blank());
}

#[test]
fn display_and_debug_print_the_whole_cell() {
    let cell = table_cell(false);
    assert_eq!(format!("{cell}"), "e\u{0301}\u{0302}");
    assert_eq!(format!("{cell:?}"), "e\u{0301}\u{0302}");
}

#[test]
fn serde_round_trips_attached_text_and_restores_old_snapshots() {
    let styles: RcCharacterStyles = DEFAULT_STYLES
        .foreground(Some(AnsiCode::ColorIndex(3)))
        .into();
    let mut cell = TerminalCharacter::new_styled('a', styles);
    assert!(cell.attach('\u{0301}'));
    let json = serde_json::to_string(&cell).unwrap();
    let restored: TerminalCharacter = serde_json::from_str(&json).unwrap();
    assert!(restored == cell);
    assert_eq!(restored.text(), "a\u{0301}");

    let plain = TerminalCharacter::new('b');
    let json = serde_json::to_value(&plain).unwrap();
    assert!(
        json.get("attached").is_none(),
        "plain cells keep the old format"
    );

    // A format-2 snapshot from before attached text restores unchanged.
    let old = serde_json::json!({
        "character": 'c',
        "styles": serde_json::to_value(RcCharacterStyles::default()).unwrap(),
        "width": 1,
        "is_explicit": false,
    });
    let restored: TerminalCharacter = serde_json::from_value(old).unwrap();
    assert_eq!(restored.text(), "c");
    assert_eq!(restored.width(), 1);

    // Out-of-range widths are clamped instead of spilling into the flag bit.
    let wide = serde_json::json!({
        "character": 'd',
        "styles": serde_json::to_value(RcCharacterStyles::default()).unwrap(),
        "width": 200,
        "is_explicit": true,
        "attached": "\u{0301}",
    });
    let restored: TerminalCharacter = serde_json::from_value(wide).unwrap();
    assert_eq!(restored.width(), 127);
    assert_eq!(restored.text(), "d\u{0301}");
}

#[test]
fn restoring_at_the_table_limit_keeps_the_cell() {
    let json = serde_json::to_value(table_cell(false)).unwrap();
    cluster_table::set_limit_for_tests(0);
    let restored: TerminalCharacter = serde_json::from_value(json).unwrap();
    // The inline mark fits without the table; the second needs it and is dropped.
    assert_eq!(restored.text(), "e\u{0301}");
    cluster_table::set_limit_for_tests(cluster_table::DEFAULT_BYTE_LIMIT);
}

#[test]
fn first_run_banner_centers_the_message_and_controls_independently() {
    use super::{render_first_run_banner, RunCommand, Style};

    let command = RunCommand {
        command: "界界".into(),
        ..Default::default()
    };
    let style = Style::default();
    let waiting = render_first_run_banner(80, 24, &style, None);
    let ready = render_first_run_banner(80, 24, &style, Some(&command));
    assert!(waiting.contains("\x1b[12;31H"));
    assert!(ready.contains("\x1b[12;30H"));
    let (_, controls) = ready.split_once("\x1b[14;17H").unwrap();
    assert_eq!(waiting.split_once("\x1b[14;17H").unwrap().1, controls);
    for key in ["ENTER", "ESC", "Ctrl-c"] {
        assert!(controls.contains(key));
    }
}
