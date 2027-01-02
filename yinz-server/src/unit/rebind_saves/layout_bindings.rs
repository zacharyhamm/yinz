//! What becomes of a layout action when something else in the configuration changes. One that was
//! loaded stays loaded, and one that was not stays so until the configuration is read again.
use super::*;
use yinz_bus::route::validate_action_layout;
use yinz_config::editor::{keybinding_patches, KeybindingChange};
use yinz_types::configuration::{ConfigurationSnapshot, Destination, Edit, Node};

const DEV: &str = "layout { tab name=\"from-dev\" { pane; }; }";
const ACTIONS: [&str; 2] = [
    r#"NewTab { layout "dev"; }"#,
    r#"OverrideLayout { layout "dev"; retain_existing_terminal_panes true; }"#,
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Layout {
    /// In the config dir, which nothing overrides.
    Loaded,
    /// In the config dir, while the configuration names a folder without it.
    Elsewhere,
    /// Missing when the configuration was read, and there again before the edit.
    Returned,
}

const LAYOUTS: [Layout; 3] = [Layout::Loaded, Layout::Elsewhere, Layout::Returned];

impl Fixture {
    fn folder(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn write_dev(&self) {
        std::fs::write(self.folder("layouts/dev.kdl"), DEV).unwrap();
    }
    fn remove_dev(&self) {
        std::fs::remove_file(self.folder("layouts/dev.kdl")).unwrap();
    }
    /// A session of `clients` whose Alt d runs `action`.
    fn binding(
        clients: &[ClientId],
        action: &str,
        layout: Layout,
    ) -> (Self, DiskConfigObservation) {
        let f = Fixture::new(clients);
        for name in ["layouts", "other", "changed", "config.d"] {
            std::fs::create_dir(f.folder(name)).unwrap();
        }
        let mut text = format!(
            r#"keybinds {{ normal {{ bind "Alt d" {{ {action}; }}; bind "Alt e" {{ Copy; }}; }}; }}"#
        );
        if layout == Layout::Elsewhere {
            text = format!("layout_dir {:?}\n{text}", f.folder("other"));
        }
        if layout != Layout::Returned {
            f.write_dev();
        }
        let seed = f.seed(&text);
        f.write_dev();
        let (screen, plugin) = (f.screen.len(), f.plugin.len());
        assert_eq!((screen, plugin), (0, 0));
        (f, seed)
    }
    fn action(&self, client: ClientId, chord: &str) -> Action {
        let actions = bound(
            &self.client_config(client).keybinds,
            InputMode::Normal,
            chord,
        );
        actions.unwrap()[0].clone()
    }
    fn edit(&self, destination: Destination, patches: Vec<Patch>) -> ConfigurationSnapshot {
        reporting_new_layout_problems(&self.session, || {
            self.with(|s| {
                let revision = s.configuration_editor(None).unwrap().revision;
                s.configuration_editor(Some(Edit {
                    revision,
                    destination,
                    patches,
                    reset: vec![],
                    preview: false,
                }))
            })
        })
        .unwrap()
    }
    fn notices(&self) -> Vec<String> {
        let notice = |(instruction, _)| match instruction {
            ScreenInstruction::Notify(text, ..) => Some(text),
            _ => None,
        };
        self.screen.try_iter().filter_map(notice).collect()
    }
    /// What the replacement server of a live update reads for the first client.
    fn transferred(&self) -> Config {
        use yinz_types::session_update::{Command, Inventory, Request};
        self.state.write().unwrap().update_startup_assets = Some(CliAssets {
            config_dir: Some(self.dir.path().into()),
            ..Default::default()
        });
        let request = Request {
            token: "test".into(),
            operation: uuid::Uuid::new_v4().to_string(),
            command: Command::Inventory,
        };
        let result = crate::update::handle(request, CLIENT, &self.state, &self.session).result;
        let inventory: Inventory = serde_json::from_value(result.unwrap()).unwrap();
        let layouts = self.folder("layouts");
        let read = |text: &str| Config::from_kdl_in(text, None, Some(&layouts)).unwrap();
        read(inventory.configuration.as_str().unwrap());
        read(&inventory.clients[0].configuration)
    }
}

fn set(path: &[&str], value: serde_json::Value) -> Vec<Patch> {
    vec![Patch {
        reset: false,
        path: path.iter().map(|part| part.to_string()).collect(),
        node: Some(Node {
            name: path.last().unwrap().to_string(),
            arguments: vec![value],
            properties: Default::default(),
            children: vec![],
        }),
    }]
}

fn mouse_off() -> Vec<Patch> {
    set(&["mouse_mode"], serde_json::json!(false))
}

fn bind(chord: &str, action: Action) -> Vec<Patch> {
    keybinding_patches(&[KeybindingChange {
        mode: InputMode::Normal,
        key: key(chord),
        actions: Some(vec![action]),
    }])
    .unwrap()
}

/// `action` as it is read where its layout is found.
fn loaded(f: &Fixture, action: &str) -> Action {
    let text = format!(r#"keybinds {{ normal {{ bind "Alt d" {{ {action}; }}; }}; }}"#);
    let config = Config::from_kdl_in(&text, None, Some(&f.folder("layouts"))).unwrap();
    let action = bound(&config.keybinds, InputMode::Normal, "Alt d").unwrap()[0].clone();
    assert!(is_loaded(&action));
    action
}

fn is_loaded(action: &Action) -> bool {
    match action {
        Action::NewTab { tiled_layout, .. } => tiled_layout.is_some(),
        Action::OverrideLayout { tabs, .. } => tabs.len() == 1,
        _ => false,
    }
}

const CHANGES: [&str; 9] = [
    "permanent option",
    "session option",
    // The editor checks a folder before it takes it. This one has no layouts.
    "permanent folder",
    "session folder",
    // Runners are saved into every copy of the configuration on a path of their own.
    "permanent runner",
    "permanent binding",
    "session binding",
    "saved rebind",
    "guarded rebind",
];

/// Make one of `CHANGES`, none of which concerns Alt d.
fn change(f: &Fixture, name: &str) {
    let rebind = vec![(InputMode::Normal, key("Alt e"), vec![Action::Quit])];
    let folder = || set(&["layout_dir"], serde_json::json!(f.folder("changed")));
    match name {
        "permanent option" => drop(f.edit(Destination::Permanent, mouse_off())),
        "session option" => drop(f.edit(Destination::Session, mouse_off())),
        "permanent folder" => drop(f.edit(Destination::Permanent, folder())),
        "session folder" => drop(f.edit(Destination::Session, folder())),
        "permanent runner" => {
            let runner = set(&["plugin_runners", "demo"], serde_json::json!("program"));
            drop(f.edit(Destination::Permanent, runner));
        },
        "permanent binding" => {
            drop(f.edit(Destination::Permanent, bind("Alt e", Action::Quit)));
        },
        "session binding" => drop(f.edit(Destination::Session, bind("Alt e", Action::Quit))),
        "saved rebind" => f.rebind(CLIENT, rebind, vec![], true).unwrap(),
        "guarded rebind" => {
            let expected = f.expected(CLIENT);
            let outcome = f.guarded(CLIENT, (rebind, vec![]), true, expected);
            assert!(matches!(outcome, RebindOutcome::Saved), "{outcome:?}");
        },
        _ => unreachable!(),
    }
    assert!(has_change(f, name, &f.client_config(CLIENT)), "{name}");
}

fn has_change(f: &Fixture, name: &str, config: &Config) -> bool {
    match name {
        "permanent option" | "session option" => config.options.mouse_mode == Some(false),
        "permanent folder" | "session folder" => {
            config.options.layout_dir == Some(f.folder("changed"))
        },
        "permanent runner" => config
            .plugin_runners
            .get("demo")
            .is_some_and(|runner| runner.program == "program"),
        _ => bound(&config.keybinds, InputMode::Normal, "Alt e") == Some(vec![Action::Quit]),
    }
}

fn check_changes(action: &str, layout: Layout) {
    for name in CHANGES {
        let context = format!("{action} {layout:?} {name}");
        let (f, seed) = Fixture::binding(&[CLIENT], action, layout);
        let before = f.action(CLIENT, "Alt d");
        assert_eq!(is_loaded(&before), layout == Layout::Loaded, "{context}");
        let snapshot = || f.with(|s| s.configuration_editor(None)).unwrap();
        snapshot();
        change(&f, name);
        assert_eq!(f.action(CLIENT, "Alt d"), before, "{context}");
        assert_eq!(f.notices(), Vec::<String>::new(), "{context}");
        let runs = validate_action_layout(&before);
        assert_eq!(
            runs.is_ok(),
            layout == Layout::Loaded,
            "{context}: {runs:?}"
        );

        let transferred = f.transferred();
        let sent = bound(&transferred.keybinds, InputMode::Normal, "Alt d").unwrap();
        assert_eq!(sent, std::slice::from_ref(&before), "{context}");

        if !name.starts_with("session") {
            let echo = f.observe_change(seed, |config| has_change(&f, name, config));
            f.drain();
            handle_disk_change(&f.session, echo).unwrap();
            let echoes = f.with(|s| s.session_configuration.matched_echoes);
            // A layout that has returned is news, and not the echo of the change.
            assert_eq!(echoes, usize::from(layout != Layout::Returned), "{context}");
            let after = f.action(CLIENT, "Alt d");
            assert_eq!(is_loaded(&after), layout != Layout::Elsewhere, "{context}");
            if layout != Layout::Returned {
                assert_eq!(after, before, "{context}");
            }
        }
        snapshot();
        let rebind = vec![(InputMode::Normal, key("Alt x"), vec![Action::Quit])];
        f.rebind(CLIENT, rebind, vec![], true).unwrap();
        assert_eq!(f.action(CLIENT, "Alt x"), Action::Quit, "{context}");
    }
}

#[test]
fn a_change_keeps_a_loaded_new_tab() {
    check_changes(ACTIONS[0], LAYOUTS[0]);
}
#[test]
fn a_change_keeps_a_new_tab_unresolved_in_the_configured_folder() {
    check_changes(ACTIONS[0], LAYOUTS[1]);
}
#[test]
fn a_change_leaves_a_returned_new_tab_to_the_reload() {
    check_changes(ACTIONS[0], LAYOUTS[2]);
}
#[test]
fn a_change_keeps_a_loaded_override() {
    check_changes(ACTIONS[1], LAYOUTS[0]);
}
#[test]
fn a_change_keeps_an_override_unresolved_in_the_configured_folder() {
    check_changes(ACTIONS[1], LAYOUTS[1]);
}
#[test]
fn a_change_leaves_a_returned_override_to_the_reload() {
    check_changes(ACTIONS[1], LAYOUTS[2]);
}

/// The new binding is the one that the configuration on disk gives, also for a client that looks
/// elsewhere and with a later drop-in that names another folder.
#[test]
fn an_edited_layout_binding_is_loaded_in_every_copy() {
    let peer = ClientId::new(2);
    let cases = ACTIONS.map(|text| [(text, false), (text, true)]);
    for (text, later_dir) in cases.into_iter().flatten() {
        for rebind in [false, true] {
            let context = format!("{text}, later_dir {later_dir}, rebind {rebind}");
            let (f, _) = Fixture::binding(&[CLIENT, peer], "Quit", Layout::Loaded);
            let drop_in = format!("layout_dir {:?}", f.folder("other"));
            if later_dir {
                std::fs::write(f.folder("config.d/zz.kdl"), &drop_in).unwrap();
            }
            let main = std::fs::read_to_string(f.folder("config.kdl")).unwrap();
            let seed = f.seed(&main);
            let unsaved = format!("{drop_in}\npane_frames false");
            f.apply(peer, &unsaved, false, false).unwrap();
            f.drain();
            let action = loaded(&f, text);
            let chord = if rebind { "Alt e" } else { "Alt d" };
            if rebind {
                let keys = vec![(InputMode::Normal, key(chord), vec![action.clone()])];
                f.rebind(CLIENT, keys, vec![], true).unwrap();
            } else {
                f.edit(Destination::Permanent, bind(chord, action.clone()));
            }
            assert_eq!(f.action(CLIENT, chord), action, "{context}");
            assert_eq!(f.action(peer, chord), action, "{context}");
            f.with(|s| {
                let state = &s.session_configuration;
                for config in [&state.saved_config, state.disk_view.as_ref().unwrap()] {
                    let copy = bound(&config.keybinds, InputMode::Normal, chord);
                    assert_eq!(copy, Some(vec![action.clone()]), "{context}");
                }
            });
            let echo = f.observe_change(seed, |config| {
                bound(&config.keybinds, InputMode::Normal, chord) == Some(vec![action.clone()])
            });
            f.drain();
            handle_disk_change(&f.session, echo).unwrap();
            let echoes = f.with(|s| s.session_configuration.matched_echoes);
            assert_eq!(echoes, 1, "{context}");
            assert!(f.screen_reconfigures().is_empty(), "{context}");
            let unsaved = f.client_config(peer).options.pane_frames;
            assert_eq!(unsaved, Some(false), "{context}");
        }
    }
}

/// A line without a layout follows the default one, also while that cannot be loaded.
#[test]
fn a_save_takes_the_loaded_copy_of_an_override_of_the_default_layout() {
    let (f, _) = Fixture::binding(&[CLIENT], "Quit", Layout::Loaded);
    let read = |line: &str, folder: &str| {
        let text = format!(
            r#"default_layout "dev"; keybinds {{ normal {{ bind "Alt d" {{ {line}; }}; }}; }}"#
        );
        Config::from_kdl_in(&text, None, Some(&f.folder(folder))).unwrap()
    };
    let alt_d =
        |config: &Config| bound(&config.keybinds, InputMode::Normal, "Alt d").unwrap()[0].clone();
    let default = "OverrideLayout { apply_only_to_active_tab true; }";
    let other = r#"OverrideLayout { layout "other"; apply_only_to_active_tab true; }"#;
    std::fs::write(f.folder("layouts/other.kdl"), DEV).unwrap();
    for (line, is_same) in [(default, true), (other, false)] {
        let mut saved = read(default, "other");
        let unresolved = alt_d(&saved);
        assert!(!is_loaded(&unresolved));
        let disk = read(line, "layouts");
        let change = KeybindingChange {
            mode: InputMode::Normal,
            key: key("Alt d"),
            actions: Some(vec![unresolved.clone()]),
        };
        take_loaded_layouts(&mut saved.keybinds, &[change], &disk.keybinds);
        let expected = if is_same { alt_d(&disk) } else { unresolved };
        assert_eq!(alt_d(&saved), expected, "{line}");
    }
}

/// A session-only binding is read when it is submitted and at a reload, and not in between.
#[test]
fn a_session_override_keeps_the_layout_that_it_was_read_with() {
    let later = ClientId::new(2);
    for present in [false, true] {
        let (f, _) = Fixture::binding(&[CLIENT], "Quit", Layout::Loaded);
        let action = loaded(&f, ACTIONS[0]);
        if !present {
            f.remove_dev();
        }
        f.edit(Destination::Session, bind("Alt d", action.clone()));
        let read = f.action(CLIENT, "Alt d");
        assert_eq!(is_loaded(&read), present);
        assert_eq!(f.notices().len(), usize::from(!present));
        if present {
            f.remove_dev();
        } else {
            f.write_dev();
        }
        f.edit(Destination::Session, bind("Alt e", Action::Quit));
        f.edit(Destination::Permanent, mouse_off());
        assert_eq!(f.action(CLIENT, "Alt d"), read);
        assert_eq!(f.action(CLIENT, "Alt e"), Action::Quit);
        f.with(|s| {
            let state = &mut s.session_configuration;
            state.set_client_runtime_configuration(later, state.saved_config.clone());
        });
        assert_eq!(f.action(later, "Alt d"), read);
        f.write_dev();
        let main = f.folder("config.kdl");
        let text = std::fs::read_to_string(&main).unwrap();
        std::fs::write(&main, format!("{text}\npane_frames false")).unwrap();
        handle_disk_change(&f.session, disk(f.reload())).unwrap();
        for client in [CLIENT, later] {
            assert_eq!(f.action(client, "Alt d"), action);
            assert_eq!(f.action(client, "Alt e"), Action::Quit);
        }
    }
}

#[test]
fn a_mistyped_layout_is_saved_and_reported_once() {
    for edited in [false, true] {
        let (f, _) = Fixture::binding(&[CLIENT, ClientId::new(2)], ACTIONS[0], Layout::Loaded);
        let fragment = r#"keybinds { normal { bind "Alt m" { NewTab { layout "dve"; }; }; }; }"#;
        if edited {
            let config = Config::from_kdl(fragment, None).unwrap();
            let action = bound(&config.keybinds, InputMode::Normal, "Alt m").unwrap()[0].clone();
            f.edit(Destination::Permanent, bind("Alt m", action));
        } else {
            f.apply(CLIENT, fragment, true, false).unwrap();
        }
        let notices = f.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        for part in ["Alt m in normal mode", "layouts/dve.kdl", "not found"] {
            assert!(notices[0].contains(part), "{notices:?}");
        }
        change(&f, "permanent option");
        assert_eq!(f.notices(), Vec::<String>::new());
        assert_eq!(f.reload().unresolved_layouts().len(), 1);
    }
}

/// `yinz action reconfigure` answers its caller, who may be a script without any client attached.
/// The change is applied, so a repeated command gets the same answer.
#[test]
fn a_reconfigure_with_a_mistyped_layout_fails_for_its_caller() {
    let bind = |key: &str, layout: &str| {
        format!(
            r#"keybinds {{ normal {{ bind "{key}" {{ NewTab {{ layout "{layout}"; }}; }}; }}; }}"#
        )
    };
    for clients in [&[][..], &[CLIENT], &[CLIENT, ClientId::new(2)]] {
        for save in [false, true] {
            let context = format!("{clients:?} {save}");
            let (f, _) = Fixture::binding(clients, ACTIONS[0], Layout::Loaded);
            let target = clients.first().copied().unwrap_or(ClientId::NONE);
            for repeated in [false, true] {
                let error = f
                    .apply(target, &bind("Alt m", "dve"), save, true)
                    .unwrap_err()
                    .to_string();
                let line = format!(
                    "Alt m in normal mode: {}: The layout was not found",
                    f.folder("layouts/dve.kdl").display()
                );
                assert_eq!(
                    error,
                    format!("The change was applied, but a layout could not be loaded:\n{line}"),
                    "{context}"
                );
                let notices = f.notices();
                assert_eq!(
                    notices.len(),
                    usize::from(!repeated),
                    "{context} {notices:?}"
                );
                assert_eq!(
                    f.action(target, "Alt m").unresolved_layout(),
                    Some(Path::new("dve")),
                    "{context}"
                );
            }
            // Neither a good layout nor another setting is blamed for the broken binding.
            f.apply(target, &bind("Alt n", "dev"), save, true).unwrap();
            assert!(is_loaded(&f.action(target, "Alt n")), "{context}");
            f.apply(target, "mouse_mode false", save, true).unwrap();
            assert_eq!(f.notices(), Vec::<String>::new(), "{context}");
        }
    }
}

#[test]
fn a_reconfigure_reports_the_original_folder_on_repeat_with_a_session_override() {
    let (f, _) = Fixture::binding(&[CLIENT], "Quit", Layout::Loaded);
    f.remove_dev();
    change(&f, "session folder");
    let fragment = r#"keybinds { normal { bind "Alt d" { NewTab { layout "dev"; }; }; }; }"#;
    for attempt in 0..3 {
        if attempt == 2 {
            std::fs::write(f.folder("changed/dev.kdl"), DEV).unwrap();
        }
        let error = f
            .apply(CLIENT, fragment, false, true)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("layouts/dev.kdl: The layout was not found"),
            "{error}"
        );
        assert_eq!(f.notices().len(), usize::from(attempt == 0));
    }
}

/// A key of a `shared` block is bound in many modes, and must not push the next layout out of
/// the notification.
#[test]
fn a_notice_of_shared_keys_names_every_layout() {
    let (f, _) = Fixture::binding(&[CLIENT], ACTIONS[0], Layout::Loaded);
    let fragment = r#"keybinds { shared_except "locked" {
        bind "Alt y" { NewTab { layout "one"; }; }
        bind "Alt z" { NewTab { layout "two"; }; }
    }; }"#;
    let error = f.apply(CLIENT, fragment, false, true).unwrap_err();
    assert_eq!(error.to_string().lines().count(), 3, "{error}");
    let notices = f.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let rows: Vec<_> = notices[0].lines().collect();
    assert_eq!(rows.len(), 4, "{notices:?}");
    assert!(rows[1].starts_with("one: Alt y in "), "{notices:?}");
    assert!(rows[2].starts_with("two: Alt z in "), "{notices:?}");
}

/// An older plugin does not know the field that names the layout, and sends the bare action back.
#[test]
fn a_binding_sent_back_by_an_older_plugin_keeps_its_layout() {
    let (f, _) = Fixture::binding(&[CLIENT], ACTIONS[1], Layout::Returned);
    let before = f.action(CLIENT, "Alt d");
    let received = before.without_unresolved_layout().unwrap();
    assert_eq!(received.unresolved_layout(), None);
    let mut expected = f.expected(CLIENT);
    let replace = |actions: &mut Vec<Action>| {
        for action in actions {
            if *action == before {
                action.clone_from(&received);
            }
        }
    };
    for (_, keys) in &mut expected.keybinds {
        keys.iter_mut().for_each(|(_, actions)| replace(actions));
    }
    let rebind = vec![
        (InputMode::Normal, key("Alt d"), vec![received.clone()]),
        (InputMode::Normal, key("Alt e"), vec![Action::Quit]),
    ];
    let outcome = f.guarded(CLIENT, (rebind, vec![]), true, expected);
    assert!(matches!(outcome, RebindOutcome::Saved), "{outcome:?}");
    assert_eq!(f.action(CLIENT, "Alt d"), before);
    assert_eq!(f.action(CLIENT, "Alt e"), Action::Quit);
}

/// An event never says where a loaded override came from, and another layout can have the same
/// contents. Each binding must be saved with the one that it names.
#[test]
fn a_loaded_override_sent_back_by_a_plugin_keeps_the_layout_that_it_names() {
    let bind = |chord: &str, action: &Action| {
        let wire = serde_json::to_value(action.for_plugin_event()).unwrap();
        let received: Action = serde_json::from_value(wire).unwrap();
        (InputMode::Normal, key(chord), vec![received])
    };
    for guarded in [false, true] {
        for moved in [false, true] {
            let context = format!("guarded {guarded}, moved {moved}");
            let (f, _) = Fixture::binding(&[CLIENT], "Quit", Layout::Loaded);
            std::fs::write(f.folder("layouts/twin.kdl"), DEV).unwrap();
            f.seed(
                r#"keybinds { normal {
                    bind "Alt a" { OverrideLayout { layout "dev"; }; }
                    bind "Alt b" { OverrideLayout { layout "twin"; }; }
                }; }"#,
            );
            let (dev, twin) = (f.action(CLIENT, "Alt a"), f.action(CLIENT, "Alt b"));
            assert!(is_loaded(&dev) && is_loaded(&twin));
            assert_ne!(dev, twin);
            // The plugin sends its whole set of bindings, or moves one of them.
            let (bindings, unbind, expected) = if moved {
                let unbind = vec![(InputMode::Normal, key("Alt b"))];
                (
                    vec![bind("Alt c", &twin)],
                    unbind,
                    [Some(dev), None, Some(twin)],
                )
            } else {
                let mut bindings = vec![bind("Alt a", &dev), bind("Alt b", &twin)];
                bindings.push((InputMode::Normal, key("Alt c"), vec![Action::Quit]));
                (
                    bindings,
                    vec![],
                    [Some(dev), Some(twin), Some(Action::Quit)],
                )
            };
            if guarded {
                let outcome = f.guarded(CLIENT, (bindings, unbind), true, f.expected(CLIENT));
                assert_eq!(outcome, RebindOutcome::Saved, "{context}");
            } else {
                f.rebind(CLIENT, bindings, unbind, true).unwrap();
            }
            for keybinds in [f.client_config(CLIENT).keybinds, f.reload().keybinds] {
                for (chord, expected) in ["Alt a", "Alt b", "Alt c"].iter().zip(&expected) {
                    let now = bound(&keybinds, InputMode::Normal, chord);
                    let expected = expected.clone().map(|action| vec![action]);
                    assert_eq!(now, expected, "{context} {chord}");
                }
            }
        }
    }
}

/// Two overrides with the same contents look identical to a plugin. Yinz restores the layout that
/// a moved one names when only one is possible, and otherwise refuses to save a guess.
#[test]
fn moved_overrides_that_look_the_same_are_never_saved_with_each_others_layout() {
    const QUIT: &str = "Quit";
    // The layouts of Alt a and Alt b, the edits, and the layouts of Alt a to Alt d after a save.
    // "=" sends the form that the plugin received.
    type Case = (
        &'static str,
        [&'static str; 2],
        &'static [(&'static str, &'static str)],
        &'static [&'static str],
        Option<[Option<&'static str>; 4]>,
    );
    let cases: [Case; 9] = [
        (
            "both moved",
            ["dev", "twin"],
            &[("Alt c", "="), ("Alt d", "=")],
            &["Alt a", "Alt b"],
            None,
        ),
        (
            "one moved and the other removed",
            ["dev", "twin"],
            &[("Alt c", "=")],
            &["Alt a", "Alt b"],
            None,
        ),
        (
            "one moved and the other replaced",
            ["dev", "twin"],
            &[("Alt b", QUIT), ("Alt c", "=")],
            &["Alt a"],
            None,
        ),
        ("copied", ["dev", "twin"], &[("Alt c", "=")], &[], None),
        (
            "both moved, with one layout",
            ["twin", "twin"],
            &[("Alt c", "="), ("Alt d", "=")],
            &["Alt a", "Alt b"],
            Some([None, None, Some("twin"), Some("twin")]),
        ),
        (
            "one moved to two keys",
            ["dev", "twin"],
            &[("Alt c", "="), ("Alt d", "=")],
            &["Alt b"],
            Some([Some("dev"), None, Some("twin"), Some("twin")]),
        ),
        (
            "one moved and the other sent back",
            ["dev", "twin"],
            &[("Alt c", "="), ("Alt a", "=")],
            &["Alt b"],
            Some([Some("dev"), None, Some("twin"), None]),
        ),
        (
            "every key removed and the new set bound",
            ["dev", "twin"],
            &[("Alt c", "="), ("Alt a", "=")],
            &["Alt a", "Alt b"],
            Some([Some("dev"), None, Some("twin"), None]),
        ),
        (
            "one moved over the other",
            ["dev", "twin"],
            &[("Alt b", QUIT), ("Alt c", "=")],
            &[],
            Some([Some("dev"), Some(QUIT), Some("twin"), None]),
        ),
    ];
    for (name, before, rebind, unbind, after) in cases {
        for guarded in [false, true] {
            let context = format!("{name}, guarded {guarded}");
            let (f, _) = Fixture::binding(&[CLIENT], QUIT, Layout::Loaded);
            std::fs::write(f.folder("layouts/twin.kdl"), DEV).unwrap();
            let line = |layout: &str| match layout {
                QUIT => QUIT.to_owned(),
                layout => format!(r#"OverrideLayout {{ layout "{layout}"; }}"#),
            };
            f.seed(&format!(
                r#"keybinds {{ normal {{
                    bind "Alt a" {{ {}; }}
                    bind "Alt b" {{ {}; }}
                }}; }}"#,
                line(before[0]),
                line(before[1]),
            ));
            let wire = serde_json::to_value(f.action(CLIENT, "Alt a").for_plugin_event()).unwrap();
            let received: Action = serde_json::from_value(wire).unwrap();
            let slot = |chord: &str| (InputMode::Normal, key(chord));
            let rebind = rebind.iter().map(|(chord, action)| {
                let action = match *action {
                    QUIT => Action::Quit,
                    _ => received.clone(),
                };
                (InputMode::Normal, key(chord), vec![action])
            });
            let edit = (
                rebind.collect::<Vec<_>>(),
                unbind.iter().map(|chord| slot(chord)).collect::<Vec<_>>(),
            );
            let untouched = f.client_config(CLIENT).keybinds;
            let error = if guarded {
                match f.guarded(CLIENT, edit, true, f.expected(CLIENT)) {
                    RebindOutcome::Saved => None,
                    outcome => Some(format!("{outcome:?}")),
                }
            } else {
                f.rebind(CLIENT, edit.0, edit.1, true)
                    .err()
                    .map(|error| error.to_string())
            };
            let Some(after) = after else {
                let error = error.expect(&context);
                assert!(
                    error.contains("no reference to the layout"),
                    "{context}: {error}"
                );
                for keybinds in [f.client_config(CLIENT).keybinds, f.reload().keybinds] {
                    assert_eq!(keybinds, untouched, "{context}");
                }
                continue;
            };
            assert_eq!(error, None, "{context}");
            for keybinds in [f.client_config(CLIENT).keybinds, f.reload().keybinds] {
                for (chord, layout) in ["Alt a", "Alt b", "Alt c", "Alt d"].iter().zip(after) {
                    let expected = layout.map(|layout| match layout {
                        QUIT => vec![Action::Quit],
                        layout => vec![loaded(&f, &line(layout))],
                    });
                    let now = bound(&keybinds, InputMode::Normal, chord);
                    assert_eq!(now, expected, "{context} {chord}");
                }
            }
        }
    }
}

/// What a plugin may have meant does not matter until a save has to name the layout.
#[test]
fn moved_overrides_that_look_the_same_run_unsaved_and_keep_their_order_on_one_key() {
    let (f, _) = Fixture::binding(&[CLIENT], "Quit", Layout::Loaded);
    std::fs::write(f.folder("layouts/twin.kdl"), DEV).unwrap();
    f.seed(
        r#"keybinds { normal {
            bind "Alt a" {
                OverrideLayout { layout "dev"; }
                OverrideLayout { layout "twin"; }
            }
            bind "Alt b" { OverrideLayout { layout "twin"; }; }
        }; }"#,
    );
    let slot = |chord| (InputMode::Normal, key(chord));
    let on = |chord| bound(&f.client_config(CLIENT).keybinds, InputMode::Normal, chord);
    let both = on("Alt a").unwrap();
    assert_ne!(both[0], both[1]);
    let wire = serde_json::to_value(both[0].for_plugin_event()).unwrap();
    let received: Action = serde_json::from_value(wire).unwrap();
    let bind = |chord, count| (InputMode::Normal, key(chord), vec![received.clone(); count]);

    f.rebind(CLIENT, vec![bind("Alt a", 2)], vec![], true)
        .unwrap();
    assert_eq!(on("Alt a"), Some(both.clone()));
    f.rebind(CLIENT, vec![bind("Alt c", 2)], vec![slot("Alt a")], true)
        .unwrap();
    assert_eq!(on("Alt c"), Some(both.clone()));
    assert_eq!(
        bound(&f.reload().keybinds, InputMode::Normal, "Alt c"),
        Some(both)
    );

    let unbind = vec![slot("Alt b"), slot("Alt c")];
    f.rebind(CLIENT, vec![bind("Alt d", 1)], unbind, false)
        .unwrap();
    assert_eq!(on("Alt d"), Some(vec![received.clone()]));
    assert!(validate_action_layout(&received).is_ok());
    // It still names no layout when the plugin sends it back to be saved.
    let error = f
        .rebind(CLIENT, vec![bind("Alt d", 1)], vec![], true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no reference to the layout"), "{error}");
}

/// The saved configuration still binds the key that the client has cleared. The plugin never saw
/// that binding, so the one that it moves there is its own.
#[test]
fn a_moved_override_ignores_a_saved_binding_that_the_client_cleared() {
    let (f, _) = Fixture::binding(&[CLIENT], "Quit", Layout::Loaded);
    std::fs::write(f.folder("layouts/twin.kdl"), DEV).unwrap();
    f.seed(
        r#"keybinds { normal {
            bind "Alt a" { OverrideLayout { layout "dev"; }; }
            bind "Alt b" { OverrideLayout { layout "twin"; }; }
        }; }"#,
    );
    let dev = f.action(CLIENT, "Alt a");
    let slot = |chord| (InputMode::Normal, key(chord));
    f.rebind(CLIENT, vec![], vec![slot("Alt b")], false)
        .unwrap();
    let wire = serde_json::to_value(dev.for_plugin_event()).unwrap();
    let received = serde_json::from_value(wire).unwrap();
    let rebind = vec![(InputMode::Normal, key("Alt b"), vec![received])];
    f.rebind(CLIENT, rebind, vec![slot("Alt a")], true).unwrap();
    for keybinds in [f.client_config(CLIENT).keybinds, f.reload().keybinds] {
        assert_eq!(bound(&keybinds, InputMode::Normal, "Alt a"), None);
        assert_eq!(
            bound(&keybinds, InputMode::Normal, "Alt b"),
            Some(vec![dev.clone()])
        );
    }
}

#[test]
fn session_bindings_use_the_current_folder_and_keep_earlier_actions() {
    let (f, _) = Fixture::binding(&[CLIENT], "Quit", Layout::Loaded);
    let action = loaded(&f, ACTIONS[0]);
    change(&f, "session option");
    f.edit(Destination::Session, bind("Alt d", action.clone()));
    change(&f, "permanent folder");
    f.remove_dev();
    std::fs::write(f.folder("changed/dev.kdl"), DEV).unwrap();
    f.edit(Destination::Session, bind("Alt e", action.clone()));
    assert_eq!(f.action(CLIENT, "Alt d"), action);
    assert_eq!(f.action(CLIENT, "Alt e"), action);
    assert_eq!(f.client_config(CLIENT).options.mouse_mode, Some(false));
}

#[test]
fn a_bare_override_inherits_a_missing_layout_only_when_moved_or_echoed() {
    for guarded in [false, true] {
        for moved in [false, true] {
            let (f, _) = Fixture::binding(
                &[CLIENT],
                r#"OverrideLayout { layout "gone"; }"#,
                Layout::Loaded,
            );
            let original = f.action(CLIENT, "Alt d");
            let bare = original.without_unresolved_layout().unwrap();
            let bind = vec![(InputMode::Normal, key("Alt e"), vec![bare.clone()])];
            let unbind = if moved {
                vec![(InputMode::Normal, key("Alt d"))]
            } else {
                vec![]
            };
            if guarded {
                assert_eq!(
                    f.guarded(CLIENT, (bind, unbind), true, f.expected(CLIENT)),
                    RebindOutcome::Saved
                );
            } else {
                f.rebind(CLIENT, bind, unbind, true).unwrap();
            }
            let expected = if moved { original } else { bare };
            assert_eq!(f.action(CLIENT, "Alt e"), expected);
            assert_eq!(
                bound(&f.reload().keybinds, InputMode::Normal, "Alt e"),
                Some(vec![expected])
            );
        }
    }
}

#[test]
fn a_reconfigure_reports_distinct_failures_for_the_same_key_on_two_clients() {
    let peer = ClientId::new(2);
    let (f, _) = Fixture::binding(&[CLIENT, peer], "Quit", Layout::Loaded);
    f.remove_dev();
    std::fs::write(f.folder("other/dev.kdl"), "layout {\n pane {\n").unwrap();
    f.apply(
        peer,
        &format!("layout_dir {:?}", f.folder("other")),
        false,
        false,
    )
    .unwrap();
    f.drain();
    let fragment = r#"keybinds { normal { bind "Alt d" { NewTab { layout "dev"; }; }; }; }"#;
    for repeat in [false, true] {
        let error = f
            .apply(CLIENT, fragment, false, true)
            .unwrap_err()
            .to_string();
        assert_eq!(error.matches("Alt d in normal mode").count(), 2, "{error}");
        assert!(
            error.contains("layouts/dev.kdl: The layout was not found"),
            "{error}"
        );
        assert!(error.contains("other/dev.kdl:"), "{error}");
        let notices = f.notices();
        if repeat {
            assert!(notices.is_empty());
        } else {
            assert_eq!(notices.len(), 1);
            for folder in ["layouts", "other"] {
                assert!(notices[0].contains(&format!("{folder}/dev")), "{notices:?}");
            }
        }
    }
}
