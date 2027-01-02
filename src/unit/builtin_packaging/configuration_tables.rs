//! The palette has its own tables of what actions and themes hold. The parser has to agree, because
//! it skips a name that it does not know and the value of the user is lost.

use super::{
    pages::{initial, Pages, SESSION},
    values::NO_BINDINGS,
    *,
};
use std::collections::BTreeSet;
use yinz_plugin_sdk::palette::{Field, Values};

const ACTION_PARTS: usize = 8;

/// Press the button for the session. The host has to hold what the form wrote.
fn write(pages: &mut Pages, theme: Option<&str>, values: Values) -> Patch {
    let case = format!("{} {values:?}", pages.form().title);
    pages.press(SESSION, values);
    let edits = pages.edits();
    let [edit] = &edits[..] else {
        panic!("{case}: {edits:?}");
    };
    let [patch] = &edit.patches[..] else {
        panic!("{case}: {edit:?}");
    };
    let state = pages.host.borrow().inspect_theme(theme);
    let held = editor::find_node(&state.clients["1"], &patch.path);
    let same = match (held, &patch.node) {
        (Some(held), Some(wrote)) => covers(held, wrote),
        (held, wrote) => held.is_none() && wrote.is_none(),
    };
    assert!(same, "{case}: wrote {:?}, not {held:?}", patch.node);
    patch.clone()
}

/// The host can add defaults and has its own order.
fn covers(held: &Node, wrote: &Node) -> bool {
    let mut children = wrote.children.iter();
    held.name == wrote.name
        && held.arguments == wrote.arguments
        && held.properties == wrote.properties
        && children.all(|child| held.children.iter().any(|other| covers(other, child)))
}

/// A value for one field of an action.
fn sample(field: &Field, round: usize) -> String {
    match field {
        Field::Choice { options, .. } => {
            let mut options = options.clone();
            options.retain(|option| option != "Choose…");
            options[round % options.len()].clone()
        },
        // It has to exist.
        Field::Input { label, .. } if label == "Layout" => "compact".into(),
        Field::Input { options, .. } => match options.kind.as_str() {
            "multiline" => "one\ntwo",
            _ if options.help.contains("whole number") => "3",
            _ if options.help.contains("Numbers from") => "27 91",
            _ => "/tmp/one",
        }
        .into(),
        field => panic!("{field:?}"),
    }
}

macro_rules! actions {
    ($($name:ident $index:literal)*) => {
        const TESTED: &[usize] = &[$($index),*];
        $(
            #[test]
            fn $name() {
                check_actions($index);
            }
        )*
    };
}
actions!(
    configuration_action_forms_write_what_the_parser_reads_1 0
    configuration_action_forms_write_what_the_parser_reads_2 1
    configuration_action_forms_write_what_the_parser_reads_3 2
    configuration_action_forms_write_what_the_parser_reads_4 3
    configuration_action_forms_write_what_the_parser_reads_5 4
    configuration_action_forms_write_what_the_parser_reads_6 5
    configuration_action_forms_write_what_the_parser_reads_7 6
    configuration_action_forms_write_what_the_parser_reads_8 7
);

/// Each option of the fields of some actions. This is split to run in parallel.
fn check_actions(part: usize) {
    assert_eq!(TESTED.len(), ACTION_PARTS);
    let mut pages = Pages::new(Host::new(NO_BINDINGS, ""));
    pages.find("keybinds", "keybinds");
    for id in ["normal", "add"] {
        let rows = pages.search("");
        pages.choose(rows.iter().find(|row| row.id == id).unwrap());
    }
    let list = pages.open.clone();
    let templates = pages.host.borrow().inspect().actions;
    let mut names: BTreeSet<_> = templates.into_iter().map(|node| node.name).collect();
    // The list leaves out those that do nothing, and those that no form can give their values:
    // a whole layout, or the name and arguments of a macro.
    for name in [
        "Confirm",
        "Deny",
        "ToggleMother",
        "OverrideLayout",
        "RunMacro",
    ] {
        assert!(names.remove(name), "{name}");
    }
    for name in names.iter().skip(part).step_by(ACTION_PARTS) {
        pages.open.clone_from(&list);
        let rows = pages.search(name);
        let action = rows.iter().find(|row| row.id == format!("action:{name}"));
        pages.choose(action.unwrap_or_else(|| panic!("{name} is not in the list")));
        let page = pages.open.clone();
        let fields = pages.form().fields;
        let own = |field: &&Field| field.id().starts_with("value:");
        let rounds = fields.iter().filter(own).map(|field| match field {
            Field::Choice { options, .. } => options.len(),
            _ => 1,
        });
        for round in 0..rounds.max().unwrap_or(1) {
            let values = fields.iter().map(|field| {
                let value = match field {
                    field if own(&field) => sample(field, round),
                    field if field.id() == "key" => "Alt x".into(),
                    field => initial(field),
                };
                (field.id().to_owned(), value)
            });
            let values = values.collect();
            pages.open.clone_from(&page);
            let patch = write(&mut pages, None, values);
            assert_eq!(patch.node.unwrap().children[0].name, *name);
            pages.host.borrow_mut().overrides.clear();
        }
    }
}

#[test]
fn configuration_theme_forms_write_what_the_parser_reads() {
    let theme = "dracula";
    let mut pages = Pages::new(Host::new(NO_BINDINGS, ""));
    pages.find("themes", "themes");
    let rows = pages.search(theme);
    let row = rows.iter().find(|row| row.id == format!("theme:{theme}"));
    pages.choose(row.unwrap());
    let list = pages.open.clone();
    let mut parts = BTreeSet::new();
    // A part that a theme can leave out is set, taken out and set again.
    for round in 0..3 {
        pages.open.clone_from(&list);
        for part in pages.search("") {
            if part.cells.is_none() {
                continue;
            }
            pages.open.clone_from(&list);
            pages.choose(&part);
            let form = pages.form();
            parts.insert(part.id.clone());
            let optional = form.description.contains("should not set it.");
            if round > 0 && !optional {
                continue;
            }
            let fields = form.fields.iter().enumerate();
            let values = fields.map(|(index, field)| {
                let color = format!("#0{round}{:02x}ff", index + 1);
                let color = if round == 1 { String::new() } else { color };
                (field.id().to_owned(), color)
            });
            let patch = write(&mut pages, Some(theme), values.collect());
            assert_eq!(patch.node.is_none(), round == 1);
        }
    }
    let state = pages.host.borrow().inspect_theme(Some(theme));
    let path = ["themes".to_owned(), theme.to_owned()];
    let stored = editor::find_node(&state.clients["1"], &path).unwrap();
    for part in &stored.children {
        assert!(parts.contains(&part.name), "{} has no page", part.name);
    }
}
