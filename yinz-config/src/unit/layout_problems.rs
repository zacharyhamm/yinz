use super::*;
use crate::config::{session_layout_dir, ConfigWatchDirs};
use crate::editor;
use yinz_runtime::ConfigSearch;
use yinz_types::configuration::Patch;
use yinz_types::data::InputMode;
use yinz_types::keys::KeyWithModifier;

const TAB_LAYOUT: &str = "layout { tab name=\"from-dev\" { pane; }; }\n";
const BROKEN: &str = "layout {\n    pane {\n";
const NAMED: [&str; 2] = [
    r#"NewTab { layout "dev"; name "n"; cwd "/tmp"; }"#,
    r#"OverrideLayout { layout "dev"; name "n"; cwd "/tmp"; retain_existing_terminal_panes true; }"#,
];

/// A config dir with an empty `layouts` folder and an `other` folder for `layout_dir`.
struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        let dir = Self(tempfile::tempdir().unwrap());
        for folder in ["layouts", "other", "config.d"] {
            std::fs::create_dir(dir.0.path().join(folder)).unwrap();
        }
        dir
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }
    fn remove(&self, name: &str) {
        std::fs::remove_file(self.path(name)).unwrap();
    }
    fn layouts(&self) -> PathBuf {
        self.path("layouts")
    }
    fn parse(&self, text: &str) -> Config {
        Config::from_kdl_in(text, None, Some(&self.layouts())).unwrap()
    }
    fn load(&self) -> Config {
        Config::load(
            Some(&self.path("config.kdl")),
            Some(self.0.path()),
            false,
            &ConfigSearch::empty(),
        )
        .unwrap()
    }
    /// `layout_dir "<other>"`, which the text of a transferred configuration holds too.
    fn configured(&self) -> String {
        format!("layout_dir {:?}\n", self.path("other"))
    }
}

/// Alt d and a menu item run `action`, beside a binding and an option that must survive.
fn bound_to(action: &str) -> String {
    format!(
        "pane_frames false\n\
         keybinds {{ normal {{ bind \"Alt d\" {{ {action}; }}; bind \"Alt e\" {{ Copy; }}; }}; }}\n\
         context_menu {{ \"Dev\" {{ {action}; }}; \"Copy\" {{ Copy; }}; }}\n"
    )
}

fn alt(key: char) -> KeyWithModifier {
    format!("Alt {key}").parse().unwrap()
}

fn key(config: &Config, key: char) -> Option<Vec<Action>> {
    config.keybinds.0[&InputMode::Normal]
        .get(&alt(key))
        .cloned()
}

fn item(config: &Config) -> Vec<Action> {
    let mut items = config.context_menu.items().iter();
    items
        .find(|item| item.label == "Dev")
        .unwrap()
        .actions
        .clone()
}

fn is_unresolved(actions: &[Action]) -> bool {
    matches!(actions, [action] if action.unresolved_layout() == Some(Path::new("dev")))
}

/// Whether the one action holds the layout of `TAB_LAYOUT`.
fn is_loaded(actions: &[Action]) -> bool {
    match actions {
        [Action::NewTab { tiled_layout, .. }] => tiled_layout.is_some(),
        [Action::OverrideLayout { tabs, .. }] => {
            tabs.len() == 1 && tabs[0].tab_name.as_deref() == Some("from-dev")
        },
        _ => false,
    }
}

fn no_marker(config: &Config) {
    assert!(!format!("{config:?}").contains("yinz-parked"));
}

fn patches(fragment: &str) -> Vec<Patch> {
    let document: kdl::KdlDocument = fragment.parse().unwrap();
    editor::patches_from_kdl(&document.nodes()[0]).unwrap()
}

#[test]
fn a_layout_that_does_not_load_leaves_only_its_actions_without_one() {
    for action in NAMED {
        for (text, reason) in [
            (None, "layouts/dev.kdl: The layout was not found"),
            (Some(BROKEN), "layouts/dev.kdl:"),
            (
                Some("layout {\n  tab { pane; }\n  tab { pane; }\n}\n"),
                "Tab layout cannot itself have tabs",
            ),
        ] {
            let dir = Dir::new();
            if let Some(text) = text {
                dir.write("layouts/dev.kdl", text);
            }
            let config = dir.parse(&bound_to(action));
            assert_eq!(config.options.pane_frames, Some(false));
            assert_eq!(key(&config, 'e'), Some(vec![Action::Copy]));
            assert!(is_unresolved(&key(&config, 'd').unwrap()), "{action}");
            assert!(is_unresolved(&item(&config)), "{action}");

            let problems = config.layout_problems(Some(&dir.layouts()));
            let places: Vec<_> = problems.iter().map(|p| p.binding.as_str()).collect();
            assert_eq!(
                places,
                ["Alt d in normal mode", "context menu item \"Dev\""]
            );
            for problem in &problems {
                let text = problem.to_string();
                assert!(text.contains(reason), "{text}");
                assert!(text.contains(dir.layouts().to_str().unwrap()), "{text}");
            }

            let written = config.to_string(false).unwrap();
            let again = dir.parse(&written);
            assert_eq!(again.keybinds, config.keybinds, "{written}");
            assert_eq!(again.context_menu, config.context_menu, "{written}");
        }
    }
}

#[test]
fn an_error_in_the_action_itself_is_still_refused() {
    let text = r#"keybinds { normal { bind "Alt d" { NewTab { layout "dev"; }; Nonsense; }; }; }"#;
    assert!(Config::from_kdl(text, None).is_err());
}

#[test]
fn a_default_layout_that_does_not_load_leaves_a_bare_new_tab() {
    let config = Config::from_kdl(
        &format!(
            "default_layout \"gone\"\n{}",
            bound_to(r#"NewTab { name "n"; }"#)
        ),
        None,
    )
    .unwrap();
    assert!(matches!(
        key(&config, 'd').unwrap().as_slice(),
        [Action::NewTab { tiled_layout: None, layout_source: None, tab_name: Some(name), .. }]
            if name == "n"
    ));
    assert_eq!(config.layout_problems(None), []);
}

/// The text of an override is written without a check that it reads back: such a check looks in
/// no folder, and would find the builtin `compact` or a file that has returned.
#[test]
fn an_unresolved_override_is_written_with_every_field() {
    let dir = Dir::new();
    dir.write("layouts/compact.kdl", BROKEN);
    let absolute = dir.path("absolute.kdl");
    for layout in ["compact", absolute.to_str().unwrap()] {
        let config = dir.parse(&bound_to(&format!(
            "OverrideLayout {{ layout {layout:?}; name \"n\"; cwd \"/tmp\"; \
             retain_existing_terminal_panes true; retain_existing_plugin_panes true; \
             apply_only_to_active_tab true; }}"
        )));
        let bound = key(&config, 'd').unwrap();
        let [Action::OverrideLayout {
            tabs,
            retain_existing_terminal_panes: true,
            retain_existing_plugin_panes: true,
            apply_only_to_active_tab: true,
            unresolved_layout: Some(unresolved),
            layout_source: None,
        }] = bound.as_slice()
        else {
            panic!("{bound:?}");
        };
        assert!(tabs.is_empty());
        assert_eq!(unresolved.layout, Path::new(layout));
        assert_eq!(unresolved.name.as_deref(), Some("n"));
        assert_eq!(unresolved.cwd.as_deref(), Some(Path::new("/tmp")));

        std::fs::write(&absolute, TAB_LAYOUT).unwrap();
        let written = config.to_string(false).unwrap();
        std::fs::remove_file(&absolute).unwrap();
        assert_eq!(dir.parse(&written).keybinds, config.keybinds, "{written}");
        // A live update and a client resume keep it unresolved even while the file is there.
        std::fs::write(&absolute, TAB_LAYOUT).unwrap();
        let sent = config.to_transfer_string(Some(&dir.layouts())).unwrap();
        std::fs::write(dir.path("layouts/compact.kdl"), TAB_LAYOUT).unwrap();
        assert_eq!(dir.parse(&sent).keybinds, config.keybinds, "{sent}");
        dir.write("layouts/compact.kdl", BROKEN);
        std::fs::remove_file(&absolute).unwrap();
    }
}

/// A loaded override is written as the line that it was read from. Its tabs do not say which
/// layout they came from, nor that the layout's own tab name hides one given with the action.
#[test]
fn a_loaded_override_is_written_as_its_line() {
    let dir = Dir::new();
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    dir.write("layouts/default.kdl", TAB_LAYOUT);
    let absolute = dir.path("absolute.kdl");
    std::fs::write(&absolute, TAB_LAYOUT).unwrap();
    let every_field = |layout: &str| {
        format!(
            "layout {layout:?}; name \"n\"; cwd \"/tmp\"; retain_existing_terminal_panes true; \
             retain_existing_plugin_panes true; apply_only_to_active_tab true"
        )
    };
    for (line, default_layout) in [
        (every_field("dev"), None),
        (every_field(absolute.to_str().unwrap()), None),
        ("layout \"dev\"".to_owned(), None),
        // No `layout`: the default one, which the line keeps following.
        ("name \"n\"; cwd \"/tmp\"".to_owned(), None),
        ("name \"n\"".to_owned(), Some("dev")),
        // Without a child this would be the bare override, which opens nothing.
        ("apply_only_to_active_tab false".to_owned(), Some("dev")),
    ] {
        let mut text = bound_to(&format!("OverrideLayout {{ {line}; }}"));
        if let Some(name) = default_layout {
            text.insert_str(0, &format!("default_layout {name:?}\n"));
        }
        let config = dir.parse(&text);
        assert!(is_loaded(&key(&config, 'd').unwrap()), "{line}");
        let written = config.to_string(false).unwrap();
        for part in line.split("; ") {
            assert_eq!(written.matches(part).count(), 2, "{part}: {written}");
        }
        let named = written.matches(" layout \"").count();
        assert_eq!(named, if line.contains("layout \"") { 2 } else { 0 });
        for text in [
            written,
            config.to_transfer_string(Some(&dir.layouts())).unwrap(),
        ] {
            let again = dir.parse(&text);
            assert_eq!(again.keybinds, config.keybinds, "{text}");
            assert_eq!(again.context_menu, config.context_menu, "{text}");
        }
        editor::document(&config).unwrap();
    }
}

/// The edits that leave Alt d and the menu item alone.
const UNRELATED: [&str; 5] = [
    r#"configuration_edits { set "mouse_mode" { mouse_mode false; }; }"#,
    r#"configuration_edits { set "keybinds" "normal" "bind:[\"Alt e\"]" { bind "Alt e" { Quit; }; }; }"#,
    r#"configuration_edits { remove "keybinds" "normal" "bind:[\"Alt e\"]"; }"#,
    r#"configuration_edits { reset "keybinds" "normal" "bind:[\"Alt d\"]"; }"#,
    r#"configuration_edits { set "context_menu" "Copy" { "Copy" { Quit; }; }; }"#,
];

#[test]
fn an_edit_keeps_every_other_layout_as_it_is() {
    for action in NAMED {
        // Loaded, with the file removed afterwards or not.
        for removed in [false, true] {
            let dir = Dir::new();
            dir.write("layouts/dev.kdl", TAB_LAYOUT);
            let config = dir.parse(&bound_to(action));
            assert!(is_loaded(&key(&config, 'd').unwrap()), "{action}");
            if removed {
                dir.remove("layouts/dev.kdl");
            }
            for edit in UNRELATED {
                let edited =
                    editor::apply_in(&config, &patches(edit), Some(&dir.layouts())).unwrap();
                assert_eq!(key(&edited, 'd'), key(&config, 'd'), "{action} {edit}");
                assert_eq!(item(&edited), item(&config), "{action} {edit}");
                no_marker(&edited);
            }
        }
        // Not loaded, with the file restored afterwards, or present only in the config dir.
        for configured in [false, true] {
            let dir = Dir::new();
            let mut text = bound_to(action);
            if configured {
                dir.write("layouts/dev.kdl", TAB_LAYOUT);
                text.insert_str(0, &dir.configured());
            }
            let config = dir.parse(&text);
            assert!(is_unresolved(&key(&config, 'd').unwrap()), "{action}");
            dir.write("layouts/dev.kdl", TAB_LAYOUT);
            for edit in UNRELATED {
                let edited =
                    editor::apply_in(&config, &patches(edit), Some(&dir.layouts())).unwrap();
                assert_eq!(key(&edited, 'd'), key(&config, 'd'), "{action} {edit}");
                assert_eq!(item(&edited), item(&config), "{action} {edit}");
                no_marker(&edited);
                edited.to_string(false).unwrap();
            }
        }
    }
}

#[test]
fn an_edit_of_the_layout_binding_itself_counts() {
    let dir = Dir::new();
    // A tab name in the layout would win over the one in the binding.
    dir.write("layouts/dev.kdl", "layout { pane; }");
    let layouts = dir.layouts();
    let edit = |config: &Config, text: &str| {
        let edited = editor::apply_in(config, &patches(text), Some(&layouts)).unwrap();
        no_marker(&edited);
        edited
    };
    for action in NAMED {
        let config = dir.parse(&bound_to(action));
        let bind = r#""keybinds" "normal" "bind:[\"Alt d\"]""#;
        let set = format!(
            r#"configuration_edits {{ set {bind} {{ bind "Alt d" {{ NewTab {{ layout "dev"; name "x"; }}; }}; }}; }}"#
        );
        let edited = edit(&config, &set);
        assert!(matches!(
            key(&edited, 'd').unwrap().as_slice(),
            [Action::NewTab { tab_name: Some(name), tiled_layout: Some(_), .. }] if name == "x"
        ));
        let removed = edit(
            &config,
            &format!("configuration_edits {{ remove {bind}; }}"),
        );
        assert_eq!(key(&removed, 'd'), None);
        let mode = r#"configuration_edits { set "keybinds" "normal" { normal { bind "Alt d" { Quit; }; }; }; }"#;
        assert_eq!(key(&edit(&config, mode), 'd'), Some(vec![Action::Quit]));
    }
    // A patch that goes inside the binding reads the rest of it as text.
    let config = dir.parse(&bound_to(r#"NewTab { layout "dev"; }"#));
    let inside = r#"configuration_edits { set "keybinds" "normal" "bind:[\"Alt d\"]" "NewTab" "name" { name "x"; }; }"#;
    assert!(matches!(
        key(&edit(&config, inside), 'd').unwrap().as_slice(),
        [Action::NewTab { tab_name: Some(name), tiled_layout: Some(_), .. }] if name == "x"
    ));
}

/// What an earlier read found is carried along, also where the folder of the client differs.
#[test]
fn an_edit_that_was_read_once_is_not_read_again() {
    let dir = Dir::new();
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    for action in NAMED {
        let edit = patches(&format!(
            r#"configuration_edits {{
                set "keybinds" "normal" "bind:[\"Alt d\"]" {{ bind "Alt d" {{ {action}; }}; }}
                set "context_menu" "Dev" {{ "Dev" {{ {action}; }}; }}
            }}"#
        ));
        let base = dir.parse(&bound_to("Copy"));
        let source = editor::apply_in(&base, &edit, Some(&dir.layouts())).unwrap();
        assert!(is_loaded(&key(&source, 'd').unwrap()), "{action}");
        let elsewhere = dir.parse(&format!("{}{}", dir.configured(), bound_to("Quit")));
        let layouts = dir.layouts();
        let read = editor::apply_in(&elsewhere, &edit, Some(&layouts)).unwrap();
        assert!(is_unresolved(&key(&read, 'd').unwrap()));
        let carried = editor::apply_from(&elsewhere, &edit, Some(&layouts), &source).unwrap();
        assert_eq!(key(&carried, 'd'), key(&source, 'd'), "{action}");
        assert_eq!(item(&carried), item(&source), "{action}");
    }
}

#[test]
fn a_drop_in_with_edits_loads_beside_a_layout_action() {
    let edit = r#"configuration_edits {
        set "keybinds" "normal" "bind:[\"Alt e\"]" { bind "Alt e" { Quit; }; }
        set "context_menu" "Copy" { "Copy" { Quit; }; }
    }
    pane_frames false
"#;
    for action in NAMED {
        for later_dir in [false, true] {
            let dir = Dir::new();
            dir.write(
                "config.kdl",
                &bound_to(action).replace("pane_frames false", ""),
            );
            dir.write("config.d/yinz-managed.kdl", edit);
            if later_dir {
                dir.write("config.d/zz.kdl", &dir.configured());
            }
            for (text, loaded) in [(TAB_LAYOUT, true), (BROKEN, false)] {
                dir.write("layouts/dev.kdl", text);
                let config = dir.load();
                assert_eq!(config.options.pane_frames, Some(false), "{action}");
                assert_eq!(key(&config, 'e'), Some(vec![Action::Quit]), "{action}");
                for actions in [key(&config, 'd').unwrap(), item(&config)] {
                    assert_eq!(is_loaded(&actions), loaded, "{action} {actions:?}");
                    assert_eq!(is_unresolved(&actions), !loaded, "{action} {actions:?}");
                }
                no_marker(&config);
            }
        }
    }
}

/// The binding is in the managed drop-in itself. It stays, and later saves still work.
#[test]
fn a_managed_binding_whose_layout_is_missing_keeps_the_drop_in() {
    for action in NAMED {
        let dir = Dir::new();
        dir.write("config.kdl", "");
        let drop_ins = dir.path("config.d");
        let edit = format!(
            r#"configuration_edits {{ set "keybinds" "normal" "bind:[\"Alt d\"]" {{ bind "Alt d" {{ {action}; }}; }}; }}
pane_frames false"#
        );
        dir.write("config.d/yinz-managed.kdl", &edit);
        let config = dir.load();
        assert!(is_unresolved(&key(&config, 'd').unwrap()), "{action}");
        assert_eq!(config.options.pane_frames, Some(false));
        Config::write_managed_fragment(&drop_ins, "mouse_mode false").unwrap();
        let config = dir.load();
        assert!(is_unresolved(&key(&config, 'd').unwrap()), "{action}");
        assert_eq!(config.options.mouse_mode, Some(false));
        dir.write("layouts/dev.kdl", TAB_LAYOUT);
        assert!(is_loaded(&key(&dir.load(), 'd').unwrap()), "{action}");
    }
}

#[test]
fn a_transfer_keeps_what_was_loaded_and_what_was_not() {
    for action in NAMED {
        // Unresolved in the configured folder, although both folders have the file by then.
        let dir = Dir::new();
        let config = dir.parse(&format!("{}{}", dir.configured(), bound_to(action)));
        dir.write("layouts/dev.kdl", TAB_LAYOUT);
        dir.write("other/dev.kdl", TAB_LAYOUT);
        let sent = config.to_transfer_string(Some(&dir.layouts())).unwrap();
        let received = dir.parse(&sent);
        assert_eq!(received.keybinds, config.keybinds, "{sent}");
        assert_eq!(received.context_menu, config.context_menu, "{sent}");
        assert_eq!(
            received.to_transfer_string(Some(&dir.layouts())).unwrap(),
            sent
        );
    }
    // Loaded from the session's folder before an option named another one. `compact` must not
    // become the builtin layout.
    for (action, name) in ["NewTab", "OverrideLayout"]
        .into_iter()
        .flat_map(|action| [(action, "dev"), (action, "compact")])
    {
        let dir = Dir::new();
        dir.write(&format!("layouts/{name}.kdl"), TAB_LAYOUT);
        let action = format!("{action} {{ layout {name:?}; }}");
        let mut config = dir.parse(&bound_to(&action));
        config.options.layout_dir = Some(dir.path("other"));
        assert!(is_loaded(&key(&config, 'd').unwrap()));
        let sent = config.to_transfer_string(Some(&dir.layouts())).unwrap();
        let received = dir.parse(&sent);
        assert_eq!(received.keybinds, config.keybinds, "{sent}");
        assert_eq!(received.context_menu, config.context_menu, "{sent}");
    }
}

/// The receiver knows only the options that came out of every layer. An override read in an
/// earlier one names the default layout or the folder of that layer.
#[test]
fn a_transfer_keeps_an_override_loaded_before_a_later_layer() {
    for (line, before, after) in [
        (r#"name "n""#, r#"default_layout "dev""#, "default_layout"),
        (r#"layout "dev""#, "layout_dir", "layout_dir"),
    ] {
        let dir = Dir::new();
        dir.write("other/dev.kdl", TAB_LAYOUT);
        dir.write("layouts/dev.kdl", "layout { pane; pane; }");
        dir.write("layouts/work.kdl", "layout { pane; pane; }");
        std::fs::create_dir(dir.path("empty")).unwrap();
        let before = if before == "layout_dir" {
            dir.configured()
        } else {
            dir.write("layouts/dev.kdl", TAB_LAYOUT);
            format!("{before}\n")
        };
        let action = format!("OverrideLayout {{ {line}; }}");
        let config = dir.parse(&format!("{before}{}", bound_to(&action)));
        let later = match after {
            "layout_dir" => format!("layout_dir {:?}", dir.path("empty")),
            _ => "default_layout \"work\"".to_owned(),
        };
        let config = Config::from_kdl_in(&later, Some(config), Some(&dir.layouts())).unwrap();
        assert!(is_loaded(&key(&config, 'd').unwrap()), "{line}");
        let sent = config.to_transfer_string(Some(&dir.layouts())).unwrap();
        let received = dir.parse(&sent);
        for actions in [key(&received, 'd').unwrap(), item(&received)] {
            assert!(is_loaded(&actions), "{sent}");
        }
        assert_eq!(received.options, config.options, "{sent}");
    }
}

#[test]
fn a_transfer_keeps_the_source_when_the_optional_swap_is_a_directory() {
    let dir = Dir::new();
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    std::fs::create_dir(dir.path("layouts/dev.swap.kdl")).unwrap();
    dir.write("other/dev.kdl", "layout { pane; pane; }");
    let mut config = dir.parse(&bound_to(NAMED[0]));
    assert!(is_loaded(&key(&config, 'd').unwrap()));
    config.options.layout_dir = Some(dir.path("other"));
    let sent = config.to_transfer_string(Some(&dir.layouts())).unwrap();
    let received = dir.parse(&sent);
    assert_eq!(received.keybinds, config.keybinds, "{sent}");
    assert_eq!(received.context_menu, config.context_menu, "{sent}");
}

#[test]
fn a_transfer_does_not_take_another_layout_of_the_same_name() {
    for action in NAMED {
        let dir = Dir::new();
        dir.write(
            "layouts/dev.kdl",
            "layout { tab name=\"wrong\" { pane; }; }",
        );
        dir.write("other/dev.kdl", TAB_LAYOUT);
        let config = dir.parse(&format!("{}{}", dir.configured(), bound_to(action)));
        assert!(is_loaded(&key(&config, 'd').unwrap()));
        dir.remove("other/dev.kdl");
        let sent = config.to_transfer_string(Some(&dir.layouts())).unwrap();
        assert!(
            is_unresolved(&key(&dir.parse(&sent), 'd').unwrap()),
            "{sent}"
        );
    }
}

#[test]
fn only_a_transfer_notes_how_a_layout_was_read() {
    let dir = Dir::new();
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    let layouts = dir.layouts();
    for action in NAMED {
        let loaded = dir.parse(&bound_to(action));
        // No option names another folder, so the reader finds the layout by itself.
        assert_eq!(
            loaded.to_transfer_string(Some(&layouts)).unwrap(),
            loaded.to_string(false).unwrap()
        );
    }
    let unresolved = dir.parse(&bound_to(r#"NewTab { layout "gone"; }"#));
    assert!(unresolved
        .to_transfer_string(Some(&layouts))
        .unwrap()
        .contains("layout_unresolved true"));
    let written = unresolved.to_string(false).unwrap();
    assert!(!written.contains("layout_unresolved"), "{written}");
    let document = format!("{:?}", editor::document(&unresolved).unwrap());
    assert!(!document.contains("layout_unresolved"), "{document}");
}

/// A layout given as text looks only in a configured folder, and a file can return between the
/// read and the report. The binding is refused either way, so the report names it.
#[test]
fn a_layout_that_loads_now_is_still_reported() {
    let dir = Dir::new();
    let config = Config::from_kdl(&bound_to(NAMED[0]), None).unwrap();
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    let problems = config.layout_problems(Some(&dir.layouts()));
    let text = problems[0].to_string();
    for part in [
        "Alt d in normal mode",
        dir.path("layouts/dev.kdl").to_str().unwrap(),
        "loads now",
        "absolute path",
    ] {
        assert!(text.contains(part), "{text}");
    }
}

/// A `shared` block binds a key in nearly every mode, and one report of it is enough.
#[test]
fn a_key_of_many_modes_is_one_problem() {
    let dir = Dir::new();
    let config = dir.parse(
        r#"keybinds {
            shared_except "locked" {
                bind "Alt y" { NewTab { layout "one"; }; }
                bind "Alt z" { NewTab { layout "two"; }; }
            }
            locked { bind "Alt z" { NewTab { layout "three"; }; }; }
        }"#,
    );
    let count = config.unresolved_layouts().len();
    let modes = (count - 1) / 2;
    assert!(modes > 10, "{count}");
    let problems = config.layout_problems(Some(&dir.layouts()));
    let lines: Vec<_> = problems.iter().map(ToString::to_string).collect();
    let missing = |layout: &str| {
        let path = dir.layouts().join(layout);
        format!("{}.kdl: The layout was not found", path.display())
    };
    assert_eq!(
        lines,
        [
            format!("Alt y in {modes} modes: {}", missing("one")),
            format!("Alt z in locked mode: {}", missing("three")),
            format!("Alt z in {modes} modes: {}", missing("two")),
        ]
    );
}

/// A notification has six rows of 46 columns.
#[test]
fn a_notice_names_every_layout_in_the_rows_that_it_has() {
    let problem = |binding: &str, layout: &str| LayoutProblem {
        binding: binding.into(),
        layout: layout.into(),
        layout_dir: None,
        message: format!("/a/long/path/to/the/folder/of/{layout}.kdl: The layout was not found"),
    };
    assert_eq!(notice(&[]), None);
    let one = problem("Alt a in normal mode", "one");
    let text = notice(std::slice::from_ref(&one)).unwrap();
    assert_eq!(text, format!("A layout could not be loaded. {one}"));

    let two = [
        one.clone(),
        problem("Alt b in 16 modes", "one"),
        problem("Alt c in 16 modes", "two"),
    ];
    assert_eq!(
        notice(&two).unwrap(),
        "Layouts that could not be loaded:\n\
         one: Alt a in normal mode and 1 more\n\
         two: Alt c in 16 modes\n\
         The session log has the reasons."
    );
    for count in 2..8 {
        let many: Vec<_> = (0..count)
            .map(|n| problem("Alt a in 16 modes", &format!("layout-{n}")))
            .collect();
        let text = notice(&many).unwrap();
        assert!(text.lines().count() <= 6, "{text}");
        assert!(text.lines().all(|line| line.len() <= 46), "{text}");
        let named = text.matches("layout-").count();
        assert_eq!(named, if count > 4 { 3 } else { count }, "{text}");
        assert_eq!(
            text.contains(&format!("and {} more", count - named)),
            count > 4,
            "{text}"
        );
    }
}

#[test]
fn a_refusal_gives_the_reason_and_then_the_way_out() {
    let dir = Dir::new();
    let refusal = || refusal(Path::new("dev"), Some(&dir.layouts()));
    let file = dir.path("layouts/dev.kdl").display().to_string();
    assert_eq!(
        refusal(),
        format!("The layout \"dev\" could not be loaded. {file}: The layout was not found")
    );
    dir.write("layouts/dev.kdl", BROKEN);
    let text = refusal();
    assert!(text.contains(&format!("{file}:")), "{text}");
    assert!(!text.contains("not found"), "{text}");
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    let text = refusal();
    for part in ["loads now", "Set the binding again", "restart the session"] {
        assert!(text.contains(part), "{text}");
    }
}

#[test]
fn a_saved_fragment_applies_where_its_layout_is_missing() {
    let dir = Dir::new();
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    let dirs = ConfigWatchDirs::Session {
        config_dir: Some(dir.0.path().into()),
        search: ConfigSearch::empty(),
    };
    assert_eq!(
        dirs.layout_dir(),
        session_layout_dir(Some(dir.0.path()), &ConfigSearch::empty())
    );
    let peer = dir.parse(&dir.configured());
    let replayed = dirs
        .replay_saved_settings(None, &peer, &bound_to(NAMED[0]))
        .unwrap();
    assert!(is_unresolved(&key(&replayed, 'd').unwrap()));
    assert_eq!(key(&replayed, 'e'), Some(vec![Action::Copy]));
}

#[test]
fn awaited_layouts_heal_once_and_then_only_after_a_change() {
    let dir = Dir::new();
    let config = dir.parse(&bound_to(NAMED[0]));
    let layouts = Some(dir.layouts());
    let mut awaited = AwaitedLayouts::of(&config, layouts.clone());
    assert!(!awaited.can_heal());
    dir.write("layouts/dev.kdl", BROKEN);
    assert!(!awaited.can_heal(), "a broken layout does not reload");
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    assert!(awaited.can_heal());
    // Repaired between the parse and the record: one read, and no more without a change.
    let mut awaited = AwaitedLayouts::of(&config, layouts.clone());
    assert!(awaited.can_heal());
    assert!(!awaited.can_heal());
    let mut again = AwaitedLayouts::of(&dir.parse(&bound_to(NAMED[0])), layouts);
    assert!(!again.can_heal());
}

#[test]
fn a_failed_settled_read_rearms_the_next_layout_repair() {
    for missing in [true, false] {
        let dir = Dir::new();
        let binding = bound_to(NAMED[0]);
        let mut awaited = AwaitedLayouts::of(&dir.parse(&binding), Some(dir.layouts()));
        dir.write("layouts/dev.kdl", TAB_LAYOUT);
        assert!(awaited.can_heal());
        // A second save starts before the settled read and finishes before the next tick.
        if missing {
            dir.remove("layouts/dev.kdl");
        } else {
            dir.write("layouts/dev.kdl", BROKEN);
        }
        let settled = dir.parse(&binding);
        assert!(is_unresolved(&key(&settled, 'd').unwrap()));
        let mut again = AwaitedLayouts::of(&settled, Some(dir.layouts()));
        dir.write("layouts/dev.kdl", TAB_LAYOUT);
        assert!(again.can_heal(), "missing={missing}");
        assert!(!again.can_heal());
    }
}

#[test]
fn diagnostics_and_transfer_keep_the_directory_of_the_failed_layer() {
    for action in NAMED {
        let dir = Dir::new();
        dir.write("layouts/dev.kdl", TAB_LAYOUT);
        let text = format!(
            "{}{}configuration_edits {{ set \"layout_dir\" {{ layout_dir {:?}; }}; }}",
            dir.configured(),
            bound_to(action),
            dir.layouts()
        );
        let config = dir.parse(&text);
        assert_eq!(config.options.layout_dir, Some(dir.layouts()));
        let sent = config.to_transfer_string(Some(&dir.layouts())).unwrap();
        for config in [config, dir.parse(&sent)] {
            let problems = config.layout_problems(Some(&dir.layouts()));
            assert_eq!(problems.len(), 2);
            for problem in problems {
                assert!(
                    problem
                        .message
                        .contains("other/dev.kdl: The layout was not found"),
                    "{problem}"
                );
            }
            assert!(!config.to_string(false).unwrap().contains("other"));
        }
    }
}

#[cfg(unix)]
#[test]
fn a_transfer_skips_a_fifo_in_the_unused_session_folder() {
    for path in ["layouts/dev.kdl", "layouts/dev.swap.kdl"] {
        let dir = Dir::new();
        dir.write("other/dev.kdl", TAB_LAYOUT);
        if path.ends_with(".swap.kdl") {
            dir.write("layouts/dev.kdl", TAB_LAYOUT);
        }
        let config = dir.parse(&format!("{}{}", dir.configured(), bound_to(NAMED[0])));
        nix::unistd::mkfifo(
            &dir.path(path),
            nix::sys::stat::Mode::from_bits_truncate(0o600),
        )
        .unwrap();
        let sent = config.to_transfer_string(Some(&dir.layouts())).unwrap();
        // Directing the ordinary reader to the FIFO would block the receiver.
        assert_eq!(sent, config.to_string(false).unwrap());
        assert_eq!(dir.parse(&sent).keybinds, config.keybinds);
    }
}

#[cfg(unix)]
#[test]
fn restored_read_permission_heals_without_rewriting_the_layout() {
    use std::os::unix::fs::PermissionsExt;

    let dir = Dir::new();
    let path = dir.path("layouts/dev.kdl");
    dir.write("layouts/dev.kdl", TAB_LAYOUT);
    let chmod =
        |mode| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    chmod(0);
    if std::fs::File::open(&path).is_ok() {
        return; // A privileged test process can still read this file.
    }
    let config = dir.parse(&bound_to(NAMED[0]));
    let mut awaited = AwaitedLayouts::of(&config, Some(dir.layouts()));
    assert!(!awaited.can_heal());
    chmod(0o600);
    assert!(awaited.can_heal());
    assert!(!awaited.can_heal());
}
