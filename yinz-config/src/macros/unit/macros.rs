use super::commands::{Placement, Positional, COMMANDS};
use super::*;
use crate::config::Config;

fn config(text: &str) -> Config {
    Config::from_kdl(text, None).unwrap()
}

fn refusal(text: &str) -> String {
    let error = Config::from_kdl(&format!("macros {{\n\"Test\" {{\n{text}\n}}\n}}"), None);
    editor::validation_error(error.expect_err(text))
}

fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn steps(text: &str, filled: &[(&str, &str)]) -> Result<Vec<Step>, String> {
    Macro::from_text("", text, &Options::default())?
        .instantiate(&values(filled), &Options::default())
}

fn action(action: Action) -> Step {
    Step::Action(Box::new(action))
}

fn chars(text: &str) -> Step {
    action(Action::WriteChars { chars: text.into() })
}

const REVIEW: &str = r#"
macros {
    "Review branch" {
        description "Check out a branch beside its log"
        aliases "pr" "checkout"
        arg "branch" default="main" label="Branch"
        arg "side" {
            choices "right" "down"
        }
        arg "lines" type="number" default=20
        new-tab name="{branch}"
        WriteChars "git switch {branch}\n"
        new-pane "git" "log" "-n" "{lines}" "{branch}" placement="{side}"
    }
}
"#;

#[test]
fn a_macro_keeps_its_arguments_and_steps() {
    let config = config(REVIEW);
    let review = &config.macros["Review branch"];
    assert_eq!(review.description, "Check out a branch beside its log");
    assert_eq!(review.aliases, ["pr", "checkout"]);
    assert_eq!(review.args[0].label(), "Branch");
    assert_eq!(review.args[1].choices, ["right", "down"]);
    assert_eq!(review.args[2].default.as_deref(), Some("20"));
    assert_eq!(review.steps.len(), 3);

    let run = review
        .instantiate(
            &values(&[("branch", "topic"), ("side", "down")]),
            &Options::default(),
        )
        .unwrap();
    assert_eq!(
        run,
        [
            Step::Palette(PaletteCommand::NewTab {
                name: Some("topic".into()),
                cwd: None,
            }),
            chars("git switch topic\n"),
            Step::Palette(PaletteCommand::NewPane {
                placement: Placement::Down,
                name: None,
                cwd: None,
                program: ["git", "log", "-n", "20", "topic"].map(String::from).into(),
            }),
        ]
    );
}

#[test]
fn a_written_configuration_reads_back_the_same_macros() {
    let mut config = config(REVIEW);
    // The KDL writer drops the quotes that these names need.
    for name in ["true", "12", "quote \" and \\"] {
        let copy = config.macros["Review branch"].clone();
        config.macros.insert(name.into(), copy);
    }
    let written = config.to_string(false).unwrap();
    let read = Config::from_kdl(&written, None).unwrap();
    assert_eq!(read.macros, config.macros);
}

#[test]
fn a_later_file_replaces_a_macro_by_name_and_keeps_the_others() {
    let base = config("macros {\n\"One\" { detach; }\n\"Two\" { detach; }\n}");
    let config = Config::from_kdl("macros { \"One\" { new-tab; }; }", Some(base)).unwrap();
    assert_eq!(config.macros.len(), 2);
    assert_eq!(config.macros["One"].steps[0].name, "new-tab");
}

#[test]
fn every_command_reads_without_surprises() {
    let mut ids = HashSet::new();
    for spec in COMMANDS {
        assert!(ids.insert(spec.id), "{} is listed twice", spec.id);
        assert!(is_palette_command(spec.id), "{}", spec.id);
        assert!(
            spec.positional != Positional::First || !spec.args.is_empty(),
            "{}",
            spec.id
        );
        let required: &[&str] = match spec.id {
            "spawn-agent" => &["kind"],
            "plugin-action" => &["provider", "action"],
            _ => &[],
        };
        let mut node = line(spec.id, []);
        for name in required {
            node.properties.insert((*name).into(), "x".into());
        }
        let command =
            PaletteCommand::from_node(&node).unwrap_or_else(|error| panic!("{}: {error}", spec.id));
        if let PaletteCommand::Open(row) = command
            && !spec.id.ends_with("-agent")
        {
            assert_eq!(row, spec.id);
        }
        node.properties.insert("unknown".into(), "x".into());
        assert!(PaletteCommand::from_node(&node).is_err(), "{}", spec.id);
    }
}

#[test]
fn a_command_without_its_value_opens_its_page() {
    assert_eq!(
        steps("rename-tab", &[]).unwrap(),
        [Step::Palette(PaletteCommand::Open("rename-tab".into()))]
    );
    assert_eq!(
        steps("rename-tab \"logs\"", &[]).unwrap(),
        [Step::Palette(PaletteCommand::RenameTab("logs".into()))]
    );
    assert_eq!(
        steps("spawn-agent \"claude\" in=\"worktree\"", &[]).unwrap(),
        [Step::Palette(PaletteCommand::Open(
            "agent:claude:worktree".into()
        ))]
    );
}

#[test]
fn braces_that_name_no_argument_stay() {
    let text = "arg \"file\" default=\"a\"\nRun \"awk\" \"{print $1}\" \"{file}\"\nWriteChars \"{{file}} ${HOME} {other} {\"";
    let run = steps(text, &[("file", "{file}")]).unwrap();
    let Step::Action(launch) = &run[0] else {
        panic!("{run:?}")
    };
    assert!(format!("{launch:?}").contains("{print $1}"));
    assert_eq!(run[1], chars("{{file}} ${HOME} {other} {"));
}

#[test]
fn a_number_is_a_number_only_where_it_stands_alone() {
    let text = "arg \"tab\" type=\"number\"\nGoToTab \"{tab}\"\nrename-tab \"{tab}\"\nWriteChars \"{tab}!\"";
    let run = steps(text, &[("tab", "3")]).unwrap();
    assert!(format!("{:?}", run[0]).contains("GoToTab"));
    assert_eq!(run[1], Step::Palette(PaletteCommand::RenameTab("3".into())));
    assert_eq!(run[2], chars("3!"));
    let error = steps(text, &[("tab", "x")]).unwrap_err();
    assert_eq!(error, "tab must be a whole number");
}

#[test]
fn a_number_is_text_where_an_action_reads_text() {
    let arg = "arg \"n\" type=\"number\" default=3\n";
    for (step, expected) in [
        ("WriteChars \"{n}\"", "WriteChars \"3\""),
        (
            "Run \"tail\" \"-n\" \"{n}\" \"log\"",
            "Run \"tail\" \"-n\" \"3\" \"log\"",
        ),
        ("Notify \"{n}\"", "Notify \"3\""),
        (
            "Run \"top\" { direction \"down\"; name \"{n}\"; }",
            "Run \"top\" { direction \"down\"; name \"3\"; }",
        ),
        (
            "MessagePlugin \"p\" { name \"{n}\"; payload \"{n}\"; }",
            "MessagePlugin \"p\" { name \"3\"; payload \"3\"; }",
        ),
        ("RenameTabGroup \"{n}\" \"{n}\"", "RenameTabGroup 3 \"3\""),
        ("Write \"{n}\" \"{n}\"", "Write 3 3"),
        ("ShowFloatingPanes \"{n}\"", "ShowFloatingPanes 3"),
        (
            "SwitchSession name=\"{n}\" tab_position=\"{n}\"",
            "SwitchSession name=\"3\" tab_position=3",
        ),
        (
            "SwitchSession { name \"{n}\"; pane_id \"{n}\"; }",
            "SwitchSession { name \"3\"; pane_id 3; }",
        ),
    ] {
        // The configuration must load too.
        config(&format!("macros {{\n\"Test\" {{\n{arg}{step}\n}}\n}}"));
        let filled = steps(&format!("{arg}{step}"), &[]).unwrap_or_else(|e| panic!("{step}: {e}"));
        assert_eq!(filled, steps(expected, &[]).unwrap(), "{step}");
    }
}

#[test]
fn values_are_checked_before_anything_runs() {
    let text = "arg \"name\"\narg \"side\" { choices \"right\" \"down\"; }\nnew-pane name=\"{name}\" placement=\"{side}\"";
    let error = |filled: &[(&str, &str)]| steps(text, filled).unwrap_err();
    assert_eq!(error(&[("side", "right")]), "name needs a value");
    assert_eq!(
        error(&[("side", "right"), ("name", "")]),
        "name needs a value"
    );
    assert_eq!(
        error(&[("side", "up"), ("name", "x")]),
        "side must be one of right, down"
    );
    assert_eq!(error(&[("nme", "x")]), "There is no argument \"nme\"");
    // An empty default makes an argument optional.
    let run = steps("arg \"name\" default=\"\"\nnew-tab \"{name}\"", &[]).unwrap();
    assert_eq!(
        run,
        [Step::Palette(PaletteCommand::NewTab {
            name: None,
            cwd: None
        })]
    );
}

#[test]
fn mistakes_name_the_macro_and_what_is_wrong() {
    for (text, expected) in [
        ("", "macro \"Test\" has no commands"),
        ("description \"x\"", "macro \"Test\" has no commands"),
        (
            "split-rigth",
            "Unknown command \"split-rigth\". Did you mean \"split-right\"?",
        ),
        ("Fly", "Unknown action \"Fly\""),
        ("RunMacro \"Test\"", "A macro cannot run another macro"),
        (
            "new-tab nme=\"x\"",
            "new-tab has no argument \"nme\". It takes name, cwd",
        ),
        ("close-pane name=\"x\"", "close-pane takes no arguments"),
        (
            "new-tab { name \"x\"; }",
            "new-tab takes its arguments on one line",
        ),
        (
            "new-pane placement=\"up\"",
            "new-pane placement must be one of automatic, tiled, right, down, floating, not \"up\"",
        ),
        (
            "new-tab \"{branch}\"",
            "{branch} has no argument. Add arg \"branch\" to the macro",
        ),
        ("agents\nnew-tab", "must be the last one"),
        ("OpenSessions\nnew-tab", "must be the last one"),
        ("arg \"a b\"\nnew-tab", "must start with a letter"),
        ("arg \"a\"\narg \"a\"\nnew-tab", "arg \"a\" is there twice"),
        (
            "arg \"a\" default=\"c\" { choices \"b\"; }\nnew-tab",
            "a must be one of b",
        ),
        (
            "arg \"a\" type=\"number\" default=\"c\"\nnew-tab",
            "a must be a whole number",
        ),
        ("arg \"a\" size=1\nnew-tab", "has no property \"size\""),
        ("MoveFocus \"sideways\"", "MoveFocus: "),
    ] {
        let error = refusal(text);
        assert!(error.contains(expected), "{text}: {error}");
    }
}

#[test]
fn a_missing_layout_does_not_refuse_the_configuration() {
    let config = config("macros { \"Work\" { NewTab { layout \"/not/there.kdl\"; }; }; }");
    assert!(config.macros.contains_key("Work"));
}

#[test]
fn body_text_reads_back() {
    let review = &config(REVIEW).macros["Review branch"];
    let text = review.body_text().unwrap();
    let read = Macro::from_text(&review.description, &text, &Options::default()).unwrap();
    assert_eq!(&read, review);
}

#[test]
fn a_mistake_in_the_editor_names_its_line() {
    for (text, expected) in [
        ("new-tab \"", "Line 1: The commands are not valid KDL: "),
        (
            "new-tab\n\nsplit-right \"top\nclose-pane",
            "Line 3: The commands are not valid KDL: ",
        ),
        (
            "detach\nsplit-right \"top\nnew-tab \"logs\"",
            "Line 2: The commands are not valid KDL: ",
        ),
        ("detach\n  // why\n  detahc", "Line 3: Unknown command "),
        ("arg \"ü\"\ndetach", "Line 1: arg \"ü\" must start with "),
        ("detach; detach\nFly", "Line 2: Unknown action \"Fly\""),
        // The line that has to move, not the one after it.
        (
            "new-tab\nagents\nnew-tab\nnew-tab",
            "Line 2: A command that opens a palette page must be the last one",
        ),
    ] {
        let error = Macro::from_text("", text, &Options::default()).unwrap_err();
        assert!(error.starts_with(expected), "{text}: {error}");
    }
}

#[test]
fn an_edit_fragment_creates_renames_and_removes_macros_of_any_file() {
    let base = config(REVIEW);
    let review = &base.macros["Review branch"];
    let apply = |fragment: String, base: &Config| {
        Config::from_kdl(&fragment, Some(base.clone()))
            .unwrap()
            .macros
            .into_keys()
            .collect::<Vec<_>>()
    };
    let created = edit_fragment(None, Some(("12", review))).unwrap();
    assert_eq!(apply(created, &base), ["12", "Review branch"]);
    let renamed = edit_fragment(Some("Review branch"), Some(("Check", review))).unwrap();
    assert_eq!(apply(renamed, &base), ["Check"]);
    let kept = edit_fragment(Some("Review branch"), Some(("Review branch", review))).unwrap();
    assert_eq!(apply(kept, &base), ["Review branch"]);
    let removed = edit_fragment(Some("Review branch"), None).unwrap();
    assert!(apply(removed, &base).is_empty());
}

#[test]
fn edited_macros_take_their_saved_value_and_others_keep_theirs() {
    let live = config(
        r#"macros { "Set" { detach; }; "Gone" { detach; }; "Block" { detach; }; "Own" { detach; }; }"#,
    )
    .macros;
    let saved = config(
        r#"macros { "Set" { new-tab; }; "Block" { new-tab; }; "Own" { new-tab; }; "New" { new-tab; }; }"#,
    )
    .macros;
    let after = |fragment: &str| {
        let mut macros = live.clone();
        EditedMacros::read(fragment)
            .unwrap()
            .take_from(&saved, &mut macros);
        macros
            .into_iter()
            .map(|(name, it)| format!("{name} {}", it.steps[0].name))
            .collect::<Vec<_>>()
    };
    let edit = edit_fragment(Some("Gone"), Some(("Set", &live["Set"]))).unwrap();
    assert_eq!(
        after(&format!("macros {{ \" Block \" {{ detach; }}; }}\n{edit}")),
        ["Block new-tab", "Own detach", "Set new-tab"]
    );
    assert_eq!(
        after("configuration_edits { remove \"macros\"; }"),
        ["Block new-tab", "New new-tab", "Own new-tab", "Set new-tab"]
    );
    assert_eq!(after("mouse_mode true").len(), live.len());
}

#[test]
fn saved_fragments_merge_by_macro_name() {
    let directory = tempfile::tempdir().unwrap();
    let save = |fragment: &str| {
        Config::write_managed_fragment_typed(directory.path(), fragment).unwrap();
        let path = directory
            .path()
            .join(crate::config::MANAGED_CONFIG_FILE_NAME);
        config(&std::fs::read_to_string(path).unwrap()).macros
    };
    save("macros { \"12\" { detach; }; }");
    let macros = save("macros { \"Two\" { new-tab; }; }");
    assert_eq!(macros.keys().collect::<Vec<_>>(), ["12", "Two"]);
    let removed = edit_fragment(Some("12"), None).unwrap();
    assert_eq!(save(&removed).keys().collect::<Vec<_>>(), ["Two"]);
}

#[test]
fn the_guide_lists_every_command_with_its_arguments() {
    let guide = include_str!("../../../../docs/features/configuration.md");
    let table = guide.split("### Palette commands").nth(1).unwrap();
    for spec in COMMANDS {
        let id = format!("`{}`", spec.id);
        let row = table
            .lines()
            .find(|line| line.starts_with('|') && line.contains(&id))
            .unwrap_or_else(|| panic!("no row for {id}"));
        for arg in spec.args {
            assert!(row.contains(&format!("`{arg}`")), "{id} {arg}: {row}");
        }
        assert_eq!(
            spec.positional == Positional::Program,
            row.contains("program"),
            "{id}"
        );
    }
}

#[test]
fn the_example_in_the_guide_loads() {
    let guide = include_str!("../../../../docs/features/configuration.md");
    let example = guide
        .split("```kdl\n")
        .find(|block| block.starts_with("macros {"))
        .and_then(|block| block.split("```").next())
        .unwrap();
    assert!(config(example).macros.contains_key("Review branch"));
}
