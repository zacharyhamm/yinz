//! Input that arrives before the page it is meant for, and pages that are returned to.

use super::tests::{entry, key, rendered_lines, SURFACE};
use super::*;

fn press(palette: &mut CommandPalette, bare_key: BareKey) -> Outcome {
    palette.handle_key(KeyWithModifier::new(bare_key))
}

fn typed(palette: &mut CommandPalette) -> Vec<TypedAhead> {
    std::iter::from_fn(|| palette.next_typed_ahead()).collect()
}

fn paint(palette: &mut CommandPalette) -> String {
    let layout = palette.layout(SURFACE);
    palette.mark_drawn(&layout);
    rendered_lines(palette, &layout).join("\n")
}

/// Rows that a provider sends for `query`.
fn answer(palette: &mut CommandPalette, ids: &[&str], query: &str) {
    palette.set_source_section(
        PluginSection {
            title: "Fruit".into(),
            entries: ids
                .iter()
                .map(|id| entry(id, id, EntryKind::Plugin))
                .collect(),
            semantic: true,
            status: ids.is_empty().then(|| no_matches(query)),
        },
        Default::default(),
        Some(query.into()),
    );
}

fn loading_page() -> CommandPalette {
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Fruit".into());
    palette.set_pending(true);
    palette.set_sections(vec![PluginSection {
        title: "Fruit".into(),
        entries: vec![],
        semantic: true,
        status: Some("Loading…".into()),
    }]);
    palette
}

#[test]
fn input_during_an_action_waits_for_the_page_it_opens() {
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Fruit".into());
    palette.set_busy(true);
    assert_eq!(press(&mut palette, BareKey::Char('a')), Outcome::None);
    palette.insert_text("pple");
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    assert_eq!(palette.query(), "");
    palette.push_view(2, "Next".into());
    assert_eq!(
        typed(&mut palette),
        [
            TypedAhead::Key(KeyWithModifier::new(BareKey::Char('a'))),
            TypedAhead::Text("pple".into()),
            TypedAhead::Key(KeyWithModifier::new(BareKey::Enter)),
        ]
    );
    assert!(typed(&mut palette).is_empty());
}

#[test]
fn input_during_an_action_is_bounded() {
    let mut palette = CommandPalette::default();
    palette.set_busy(true);
    palette.insert_text(&"x".repeat(TYPED_AHEAD_BYTES));
    palette.insert_text("too much");
    for _ in 0..TYPED_AHEAD_ITEMS * 2 {
        key(&mut palette, BareKey::Down);
    }
    assert!(typed(&mut palette).is_empty(), "the action still runs");
    palette.set_busy(false);
    let typed = typed(&mut palette);
    assert_eq!(typed.len(), TYPED_AHEAD_ITEMS);
    assert!(!typed.contains(&TypedAhead::Text("too much".into())));
}

#[test]
fn an_error_a_confirmation_or_escape_drops_the_waiting_input() {
    for end in ["error", "confirmation", "escape"] {
        let mut palette = CommandPalette::default();
        palette.push_view(1, "Fruit".into());
        palette.set_busy(true);
        key(&mut palette, BareKey::Enter);
        match end {
            "error" => palette.set_error("Disk full".into()),
            "confirmation" => {
                palette.push_view(2, "Delete?".into());
                palette.open_form(Form::new(
                    "delete".into(),
                    "Delete?".into(),
                    vec![],
                    "Delete",
                    true,
                ));
            },
            _ => assert_eq!(press(&mut palette, BareKey::Esc), Outcome::Cancel),
        }
        palette.set_busy(false);
        assert!(typed(&mut palette).is_empty(), "{end}");
    }
}

#[test]
fn replayed_input_keeps_the_result_that_the_page_reports() {
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Fruit".into());
    palette.push_view(2, "Apple".into());
    palette.set_busy(true);
    for bare_key in [BareKey::Enter, BareKey::Enter, BareKey::Char('p')] {
        key(&mut palette, bare_key);
    }
    assert!(palette.return_to(1));
    palette.set_notice("Apple: Saved".into());
    let input = palette.next_typed_ahead().unwrap();
    assert_eq!(
        input,
        TypedAhead::Key(KeyWithModifier::new(BareKey::Char('p'))),
        "a repeated Enter was meant for the form"
    );
    assert_eq!(palette.replay(input), Outcome::None);
    assert_eq!(palette.query(), "p");
    assert!(paint(&mut palette).contains("Apple: Saved"));
    key(&mut palette, BareKey::Char('l'));
    assert!(!paint(&mut palette).contains("Apple: Saved"));
}

#[test]
fn enter_runs_when_the_rows_for_the_query_arrive() {
    // On a page without rows yet.
    let mut palette = loading_page();
    palette.insert_text("app");
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    assert_eq!(palette.take_waiting_enter(), Outcome::None);
    answer(&mut palette, &["apple"], "app");
    assert_eq!(
        palette.take_waiting_enter(),
        Outcome::Activate("apple".into())
    );
    assert_eq!(palette.take_waiting_enter(), Outcome::None, "only once");

    // On rows that answer an earlier query.
    palette.set_query(String::new());
    answer(&mut palette, &["apple", "pear"], "");
    paint(&mut palette);
    palette.insert_text("pe");
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    answer(&mut palette, &["apple", "pear"], "p");
    assert_eq!(palette.take_waiting_enter(), Outcome::None);
    answer(&mut palette, &["pear"], "pe");
    assert_eq!(
        palette.take_waiting_enter(),
        Outcome::Activate("pear".into())
    );
}

#[test]
fn enter_pressed_twice_does_not_choose_on_the_page_that_opens() {
    // Before the page opened.
    let mut palette = CommandPalette::default();
    palette.push_view(1, "Fruit".into());
    palette.set_busy(true);
    for bare_key in [
        BareKey::Enter,
        BareKey::Enter,
        BareKey::Down,
        BareKey::Enter,
    ] {
        key(&mut palette, bare_key);
    }
    palette.push_view(2, "Apple".into());
    assert_eq!(
        typed(&mut palette),
        [BareKey::Down, BareKey::Enter].map(|key| TypedAhead::Key(KeyWithModifier::new(key))),
        "after another key, Enter was meant for the new page"
    );

    // While the page loads, or while it shows rows of another query.
    let mut palette = loading_page();
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    answer(&mut palette, &["apple", "pear"], "old");
    assert_eq!(palette.take_waiting_enter(), Outcome::None);
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    answer(&mut palette, &["apple", "pear"], "");
    assert_eq!(palette.take_waiting_enter(), Outcome::None);
    assert_eq!(
        press(&mut palette, BareKey::Enter),
        Outcome::Activate("apple".into())
    );
}

#[test]
fn a_waiting_enter_ends_with_the_next_input_or_without_a_row() {
    for next in ["key", "text", "wheel", "error", "nothing", "status"] {
        let mut palette = loading_page();
        palette.insert_text("app");
        assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
        let mut query = "app";
        match next {
            "key" => key(&mut palette, BareKey::Down),
            "text" => {
                palette.insert_text("l");
                query = "appl";
            },
            "wheel" => palette.scroll(true),
            "error" => palette.set_error("Disk full".into()),
            _ => {},
        }
        if next == "nothing" {
            answer(&mut palette, &[], query);
            assert_eq!(palette.take_waiting_enter(), Outcome::None);
            // Rows of a later refresh are not what the user asked for.
            answer(&mut palette, &["apple"], query);
        } else if next == "status" {
            palette.set_source_section(
                PluginSection {
                    title: "Fruit".into(),
                    entries: vec![entry("offline", "Offline", EntryKind::Plugin)],
                    semantic: true,
                    status: None,
                },
                std::collections::BTreeSet::from(["offline".to_owned()]),
                Some(query.into()),
            );
        } else {
            answer(&mut palette, &["apple"], query);
        }
        palette.set_pending(false);
        assert_eq!(palette.take_waiting_enter(), Outcome::None, "{next}");
    }
}

#[test]
fn enter_at_the_root_waits_for_every_provider() {
    let mut palette = CommandPalette::default();
    palette.set_query("app".into());
    palette.set_pending(true);
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    let section = |id: &str| PluginSection {
        title: "Fruit".into(),
        entries: vec![entry(id, id, EntryKind::Plugin)],
        semantic: false,
        status: None,
    };
    palette.set_sections(vec![section("a pretty pear")]);
    assert_eq!(palette.take_waiting_enter(), Outcome::None);
    palette.set_sections(vec![section("a pretty pear"), section("apple")]);
    palette.set_pending(false);
    assert_eq!(
        palette.take_waiting_enter(),
        Outcome::Activate("apple".into())
    );
}

#[test]
fn a_page_returned_to_keeps_its_place_when_the_row_is_gone() {
    let mut palette = loading_page();
    palette.insert_text("p");
    answer(&mut palette, &["apple", "pear", "plum"], "p");
    paint(&mut palette);
    key(&mut palette, BareKey::Down);
    paint(&mut palette);
    palette.push_view(2, "Pear".into());
    palette.push_view(3, "Remove?".into());
    assert!(!palette.return_to(9));
    assert!(palette.return_to(1));
    assert_eq!(palette.view(), 1);
    assert_eq!(palette.query(), "p");
    assert_eq!(palette.selected_entry().unwrap().id, "pear");

    // The action removed the row. The one beside it is highlighted, but not run unseen.
    answer(&mut palette, &["apple", "plum"], "p");
    assert_eq!(palette.selected_entry().unwrap().id, "plum");
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    let shown = paint(&mut palette);
    assert!(shown.contains("› plum"), "{shown}");
    assert!(!shown.contains("Selection is gone"), "{shown}");
    assert_eq!(
        press(&mut palette, BareKey::Enter),
        Outcome::Activate("plum".into())
    );

    // A row that goes later is gone by itself, so the user selects again.
    palette.set_current();
    answer(&mut palette, &["apple"], "p");
    assert!(paint(&mut palette).contains("Selection is gone · Select again"));
}

#[test]
fn an_action_can_take_away_the_row_that_a_search_highlighted() {
    let after_action = |ids: &[&str]| {
        let mut palette = loading_page();
        palette.insert_text("p");
        answer(&mut palette, ids, "p");
        paint(&mut palette);
        palette.push_view(2, "Remove?".into());
        assert!(palette.return_to(1));
        assert!(palette.outdated());
        // Any key ends the return, but the rows are still the old ones.
        key(&mut palette, BareKey::Left);
        palette
    };
    let mut palette = after_action(&["apple", "pear", "plum"]);
    answer(&mut palette, &["pear", "plum"], "p");
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    let shown = paint(&mut palette);
    assert!(shown.contains("› pear"), "{shown}");
    assert!(!shown.contains("Selection is gone"), "{shown}");
    assert_eq!(
        press(&mut palette, BareKey::Enter),
        Outcome::Activate("pear".into())
    );
    // The same change in current rows is a surprise.
    palette.set_current();
    answer(&mut palette, &["plum"], "p");
    assert!(paint(&mut palette).contains("Selection is gone"));

    // So is the end of a row that the user chose.
    let mut palette = after_action(&["apple", "pear", "plum"]);
    key(&mut palette, BareKey::Down);
    answer(&mut palette, &["apple", "plum"], "p");
    assert!(paint(&mut palette).contains("Selection is gone"));

    // A row that only reports something does not take the place.
    let mut palette = after_action(&["apple"]);
    let rows = ["Nothing in Fruit", "pear"];
    palette.set_source_section(
        PluginSection {
            title: "Fruit".into(),
            entries: rows.map(|id| entry(id, id, EntryKind::Plugin)).into(),
            semantic: true,
            status: None,
        },
        [rows[0].to_owned()].into(),
        Some("p".into()),
    );
    assert!(paint(&mut palette).contains("› pear"));
}
