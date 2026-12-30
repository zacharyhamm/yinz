use super::*;
use std::str::FromStr;

fn with_client(id: ClientId) -> SessionState {
    let mut s = SessionState::new();
    s.clients.insert(id);
    s
}

#[test]
fn pick_forward_target_prefers_last_active_when_still_connected() {
    let mut s = SessionState::new();
    s.clients.insert(crate::ClientId::new(1));
    s.clients.insert(crate::ClientId::new(2));
    s.interactive_clients.extend(s.clients.iter().copied());
    s.set_last_active_client(crate::ClientId::new(2));
    assert_eq!(s.pick_forward_target(), Some(ClientId::new(2)));
}

#[test]
fn plugin_default_keybinds_fill_only_free_slots_and_return_after_unbind() {
    let key = KeyWithModifier::from_str("Ctrl g").unwrap();
    let mut base = Config::default();
    base.keybinds
        .0
        .entry(InputMode::Normal)
        .or_default()
        .insert(key.clone(), vec![Action::Quit]);
    let mut configuration = SessionConfiguration::default();
    configuration.set_saved_configuration(base.clone());
    configuration.set_client_runtime_configuration(crate::ClientId::new(1), base);
    assert!(std::ptr::eq(
        configuration.get_client_keybinds(&ClientId::new(1)),
        &configuration.editor_effective[&ClientId::new(1)].keybinds
    ));

    let mut defaults = Keybinds::default();
    defaults.0.entry(InputMode::Normal).or_default().insert(
        key.clone(),
        vec![Action::NewPane {
            direction: None,
            pane_name: None,
            start_suppressed: false,
        }],
    );
    configuration.register_plugin_default_keybinds(crate::PluginId::new(2), defaults);
    assert_eq!(
        configuration
            .get_client_keybinds(&ClientId::new(1))
            .get_actions_for_key_in_mode(&InputMode::Normal, &key),
        Some(&vec![Action::Quit])
    );

    let (_, changed) = configuration.rebind_keys(
        &ClientId::new(1),
        vec![],
        vec![(InputMode::Normal, key.clone())],
    );
    assert!(changed);
    assert_eq!(
        configuration
            .get_client_keybinds(&ClientId::new(1))
            .get_actions_for_key_in_mode(&InputMode::Normal, &key),
        Some(&vec![Action::NewPane {
            direction: None,
            pane_name: None,
            start_suppressed: false,
        }])
    );
}

#[test]
fn manifest_reload_resets_default_bindings_for_all_clients() {
    let mut configuration = SessionConfiguration::default();
    let clients = [ClientId::new(1), ClientId::new(2)];
    for client in clients {
        configuration.set_client_runtime_configuration(client, Config::default());
    }
    let key = KeyWithModifier::from_str("Alt x").unwrap();
    for action in [Some(Action::NoOp), None, Some(Action::Quit)] {
        let mut defaults = Keybinds::default();
        if let Some(action) = &action {
            defaults
                .0
                .entry(InputMode::Normal)
                .or_default()
                .insert(key.clone(), vec![action.clone()]);
        }
        configuration.register_plugin_default_keybinds(crate::PluginId::new(8), defaults);
        for client in clients {
            assert_eq!(
                configuration
                    .get_client_keybinds(&client)
                    .get_actions_for_key_in_mode(&InputMode::Normal, &key),
                action.clone().map(|action| vec![action]).as_ref()
            );
        }
    }
}

#[test]
fn lower_plugin_id_wins_default_keybind_conflicts_until_it_unloads() {
    let key = KeyWithModifier::from_str("Alt x").unwrap();
    let mut configuration = SessionConfiguration::default();
    configuration.set_client_runtime_configuration(crate::ClientId::new(1), Config::default());
    for (plugin_id, action) in [(9, Action::Quit), (3, Action::NoOp)] {
        let mut defaults = Keybinds::default();
        defaults
            .0
            .entry(InputMode::Normal)
            .or_default()
            .insert(key.clone(), vec![action]);
        configuration.register_plugin_default_keybinds(crate::PluginId::new(plugin_id), defaults);
    }
    assert_eq!(
        configuration
            .get_client_keybinds(&ClientId::new(1))
            .get_actions_for_key_in_mode(&InputMode::Normal, &key),
        Some(&vec![Action::NoOp])
    );

    configuration.register_plugin_default_keybinds(crate::PluginId::new(3), Keybinds::default());
    assert_eq!(
        configuration
            .get_client_keybinds(&ClientId::new(1))
            .get_actions_for_key_in_mode(&InputMode::Normal, &key),
        Some(&vec![Action::Quit])
    );
}

#[test]
fn a_late_reply_detects_that_its_requester_stopped_waiting() {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let completion = NotificationEnd::new(sender);
    assert!(!completion.is_cancelled());
    drop(receiver);
    assert!(completion.is_cancelled());
}

#[test]
fn interactive_clients_exclude_cli_connections_watchers_and_departed_clients() {
    let mut session = SessionState::new();
    let cli = session.new_client().unwrap();
    let interactive = session.new_client().unwrap();
    let watcher = session.new_client().unwrap();
    session.interactive_clients.insert(watcher);
    session.convert_client_to_watcher(watcher);
    session.interactive_clients.insert(interactive);
    assert_eq!(session.interactive_client_ids(), vec![interactive]);
    session.remove_client(interactive);
    assert!(session.interactive_client_ids().is_empty());
    let next = session.new_client().unwrap();
    assert!(
        next > interactive,
        "{next} reuses or precedes {interactive}"
    );
    assert!(session.interactive_client_ids().is_empty());
    assert!(session.client_ids().contains(&cli));
}

#[test]
fn client_ids_start_at_one_and_are_never_reused() {
    let mut session = SessionState::new();
    let first = session.new_client().unwrap();
    assert_eq!(first.get(), 1);
    let watcher = session.new_client().unwrap();
    session.convert_client_to_watcher(watcher);
    session.remove_client(first);
    session.remove_watcher(watcher);
    assert!(session.client_ids().is_empty());
    assert_eq!(session.new_client().map(ClientId::get), Some(3));
}

#[test]
fn a_session_that_has_used_every_client_id_refuses_more() {
    let mut session = SessionState::new();
    session.next_client_id = Some(u32::MAX - 1);
    assert_eq!(session.new_client().map(ClientId::get), Some(u32::MAX - 1));
    assert_eq!(session.new_client().map(ClientId::get), Some(u32::MAX));
    assert_eq!(session.new_client(), None);
    assert_eq!(session.new_client(), None);
    let mut client_ids = session.client_ids();
    client_ids.sort_unstable();
    assert_eq!(
        client_ids
            .into_iter()
            .map(ClientId::get)
            .collect::<Vec<_>>(),
        vec![u32::MAX - 1, u32::MAX]
    );
}

#[test]
fn a_cli_action_acts_for_an_attached_client_whenever_there_is_one() {
    let mut state = SessionState::new();
    let cli = state.new_client().unwrap();
    assert_eq!(
        state.cli_action_target(cli, None),
        cli,
        "nobody is attached"
    );
    let older = state.new_client().unwrap();
    let newer = state.new_client().unwrap();
    state.interactive_clients.extend([older, newer]);
    assert_eq!(
        state.cli_action_target(cli, None),
        older,
        "no key pressed yet: the longest-attached client"
    );
    assert_eq!(state.cli_action_target(cli, Some(newer)), newer);
    state.set_last_active_client(newer);
    assert_eq!(state.cli_action_target(cli, Some(older)), newer);
    state.interactive_clients.remove(&newer);
    assert_eq!(
        state.cli_action_target(cli, None),
        older,
        "a last-active client that is no longer attached does not count"
    );
}

#[test]
fn cli_switch_excludes_only_parked_clients_until_they_return() {
    let mut state = SessionState::new();
    let cli = state.new_client().unwrap();
    let older = state.new_client().unwrap();
    let newer = state.new_client().unwrap();
    state.attach_interactive(older, true);
    state.attach_interactive(newer, true);
    state.set_last_active_client(newer);
    state.set_parked(newer, true);
    assert_eq!(state.cli_switch_target(), Some(older));
    assert_eq!(state.cli_action_target(cli, None), newer);
    assert_eq!(state.pick_forward_target(), Some(newer));
    state.set_parked(older, true);
    assert_eq!(state.cli_switch_target(), None);
    state.set_parked(newer, false);
    assert_eq!(state.cli_switch_target(), Some(newer));
    state.set_parked(newer, true);
    state.convert_client_to_watcher(older);
    state.remove_client(newer);
    assert!(state.parked_clients.is_empty());
}

#[test]
fn cli_switch_deferral_only_filters_implicit_switches() {
    let mut state = SessionState::new();
    let cli = state.new_client().unwrap();
    let staged = state.new_client().unwrap();
    let viewer = state.new_client().unwrap();
    state.update_client_assets.insert(
        staged,
        CliAssets {
            defer_cli_switch: true,
            retains_source_on_switch: true,
            ..Default::default()
        },
    );
    state.attach_interactive(staged, true);
    state.attach_interactive(viewer, false);
    assert_eq!(state.cli_switch_target(), Some(viewer));
    assert_eq!(state.cli_action_target(cli, Some(staged)), staged);
    assert_eq!(state.pick_forward_target(), Some(staged));
    state.remove_client(viewer);
    assert_eq!(state.cli_switch_target(), None);
    assert!(state.supports_session_requests(&staged));
}

#[test]
fn a_change_for_no_client_leaves_no_client_configuration() {
    let mut configuration = SessionConfiguration::default();
    let (config, changed) = configuration
        .reconfigure_runtime_config(
            &ClientId::NONE,
            "mouse_mode false".to_owned(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    assert!(changed);
    assert_eq!(config.unwrap().options.mouse_mode, Some(false));
    let (_, rebound) = configuration.rebind_keys(
        &ClientId::NONE,
        vec![(
            InputMode::Normal,
            "Ctrl g".parse::<KeyWithModifier>().unwrap(),
            vec![Action::NoOp],
        )],
        vec![],
    );
    assert!(rebound);
    assert!(configuration.runtime_config.is_empty());
    assert!(configuration.editor_effective.is_empty());
    assert!(configuration.effective_keybinds.is_empty());

    let mut saved = Config::default();
    saved.options.mouse_mode = Some(false);
    let changes = configuration.change_saved_config(saved);
    assert_eq!(
        changes.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![ClientId::NONE]
    );
}

#[test]
fn pick_forward_target_falls_back_when_last_active_disconnected() {
    let mut s = SessionState::new();
    s.clients.insert(crate::ClientId::new(1));
    s.clients.insert(crate::ClientId::new(2));
    s.interactive_clients.extend(s.clients.iter().copied());
    // A stale last-active ID must fall back to the lowest interactive client ID.
    s.last_active_client = Some(crate::ClientId::new(3));
    assert_eq!(s.pick_forward_target(), Some(ClientId::new(1)));
}

#[test]
fn pick_forward_target_none_when_no_clients() {
    let s = SessionState::new();
    assert_eq!(s.pick_forward_target(), None);
}

#[test]
fn remove_client_returns_stuck_forward_tokens() {
    let mut s = with_client(crate::ClientId::new(1));
    s.mark_forward_in_flight(10, crate::ClientId::new(1));
    s.mark_forward_in_flight(11, crate::ClientId::new(1));
    // A forward dispatched to a *different* client — must not be
    // returned when we remove client 1.
    s.clients.insert(crate::ClientId::new(2));
    s.mark_forward_in_flight(12, crate::ClientId::new(2));

    let mut stuck = s.remove_client(crate::ClientId::new(1));
    stuck.sort_unstable();
    assert_eq!(stuck, vec![10, 11]);
    assert_eq!(s.forwards_in_flight.get(&12), Some(&ClientId::new(2)));
}

#[test]
fn remove_client_returns_empty_when_no_forwards_in_flight() {
    let mut s = with_client(crate::ClientId::new(1));
    assert!(s.remove_client(crate::ClientId::new(1)).is_empty());
}

#[test]
fn clear_forward_in_flight_removes_entry() {
    let mut s = with_client(crate::ClientId::new(1));
    s.mark_forward_in_flight(42, crate::ClientId::new(1));
    assert!(!s.clear_forward_in_flight(42, ClientId::new(2)));
    assert!(s.clear_forward_in_flight(42, ClientId::new(1)));
    let old = s.new_client().unwrap();
    s.next_client_id = Some(old.get());
    let replacement = s.new_client().unwrap();
    s.mark_forward_in_flight(42, replacement);
    assert!(!s.clear_forward_in_flight(42, old));
    assert!(s.remove_client(old).is_empty());
    assert!(s.clear_forward_in_flight(42, replacement));
    // After clear, removing the client yields no stuck tokens.
    assert!(s.remove_client(crate::ClientId::new(1)).is_empty());
}
#[test]
fn disconnect_targets_exclude_origin_and_watchers_but_include_pipe_clients() {
    let mut state = SessionState::new();
    let origin = state.new_client().unwrap();
    state.watchers.insert(ClientId::new(8));
    assert!(state.disconnect_targets(origin).is_empty());
    let other = state.new_client().unwrap();
    let pipe = state.new_client().unwrap();
    state.associate_pipe_with_client("pipe".into(), pipe);
    assert_eq!(state.disconnect_targets(origin), vec![other, pipe]);
    for id in state.disconnect_targets(origin) {
        state.remove_client(id);
    }
    assert_eq!(state.client_ids(), vec![origin]);
    assert_eq!(state.watcher_client_ids(), vec![ClientId::new(8)]);
}

fn plugin_keys_key(text: &str) -> KeyWithModifier {
    KeyWithModifier::from_str(text).unwrap()
}

fn plugin_keys_bindings(bindings: &[(InputMode, &str, Vec<Action>)]) -> Keybinds {
    let mut keybinds = Keybinds::default();
    for (mode, key, actions) in bindings {
        keybinds
            .0
            .entry(*mode)
            .or_default()
            .insert(plugin_keys_key(key), actions.clone());
    }
    keybinds
}

fn plugin_keys_config(bindings: &[(InputMode, &str, Vec<Action>)]) -> Config {
    Config {
        keybinds: plugin_keys_bindings(bindings),
        ..Default::default()
    }
}

/// The report for one key that is bound in one mode at most: its actions and its owner.
fn plugin_keys_entry(
    configuration: &SessionConfiguration,
    client: Option<ClientId>,
    key: &str,
) -> Option<(Vec<serde_json::Value>, Option<PluginId>)> {
    let mut keys = configuration
        .key_bindings(client, Some(&plugin_keys_key(key)))
        .keys;
    assert!(keys.len() <= 1, "{keys:?}");
    keys.pop().map(|binding| (binding.actions, binding.plugin))
}

/// Every binding of `keybinds` as the report should show it, from its own serde form.
fn plugin_keys_expected(keybinds: &Keybinds) -> Vec<(String, String, Vec<serde_json::Value>)> {
    let mut all: Vec<_> = keybinds
        .0
        .iter()
        .flat_map(|(mode, keys)| keys.iter().map(move |(key, actions)| (mode, key, actions)))
        .collect();
    all.sort_by_key(|(mode, key, _)| (*mode, *key));
    all.into_iter()
        .map(|(mode, key, actions)| {
            let actions = actions
                .iter()
                .map(|action| serde_json::to_value(action).unwrap())
                .collect();
            (format!("{mode:?}").to_lowercase(), key.to_string(), actions)
        })
        .collect()
}

fn plugin_keys_reported(report: KeyBindings) -> Vec<(String, String, Vec<serde_json::Value>)> {
    report
        .keys
        .into_iter()
        .map(|binding| (binding.mode, binding.key, binding.actions))
        .collect()
}

#[test]
fn plugin_keys_configuration_wins_over_a_default_until_it_is_unbound() {
    let client = ClientId::new(1);
    // The owner does not depend on whether the actions differ.
    for default in [Action::NoOp, Action::Quit] {
        let base = plugin_keys_config(&[(InputMode::Normal, "Ctrl g", vec![Action::Quit])]);
        let mut configuration = SessionConfiguration::default();
        configuration.set_saved_configuration(base.clone());
        configuration.set_client_runtime_configuration(client, base);
        configuration.register_plugin_default_keybinds(
            PluginId::new(2),
            plugin_keys_bindings(&[(InputMode::Normal, "Ctrl g", vec![default.clone()])]),
        );
        for reported in [Some(client), None] {
            assert_eq!(
                plugin_keys_entry(&configuration, reported, "Ctrl g"),
                Some((vec![serde_json::json!("Quit")], None))
            );
        }
        configuration.rebind_keys(
            &client,
            vec![],
            vec![(InputMode::Normal, plugin_keys_key("Ctrl g"))],
        );
        assert_eq!(
            plugin_keys_entry(&configuration, Some(client), "Ctrl g"),
            Some((
                vec![serde_json::to_value(&default).unwrap()],
                Some(PluginId::new(2))
            ))
        );
    }
}

#[test]
fn plugin_keys_lower_plugin_id_wins_and_its_removal_promotes_the_other() {
    let client = ClientId::new(1);
    let mut configuration = SessionConfiguration::default();
    configuration.set_client_runtime_configuration(client, Config::default());
    for (plugin, action) in [(9, Action::Quit), (3, Action::NoOp)] {
        configuration.register_plugin_default_keybinds(
            PluginId::new(plugin),
            plugin_keys_bindings(&[(InputMode::Normal, "Alt x", vec![action])]),
        );
    }
    for reported in [Some(client), None] {
        assert_eq!(
            plugin_keys_entry(&configuration, reported, "Alt x"),
            Some((vec![serde_json::json!("NoOp")], Some(PluginId::new(3))))
        );
    }
    configuration.register_plugin_default_keybinds(PluginId::new(3), Keybinds::default());
    assert_eq!(
        plugin_keys_entry(&configuration, Some(client), "Alt x"),
        Some((vec![serde_json::json!("Quit")], Some(PluginId::new(9))))
    );
    configuration.register_plugin_default_keybinds(PluginId::new(9), Keybinds::default());
    assert_eq!(
        plugin_keys_entry(&configuration, Some(client), "Alt x"),
        None
    );
}

#[test]
fn plugin_keys_report_the_bindings_that_key_handling_uses() {
    let client = ClientId::new(1);
    let base = plugin_keys_config(&[
        (InputMode::Normal, "Ctrl g", vec![Action::Quit]),
        (
            InputMode::Locked,
            "Ctrl g",
            vec![Action::Copy, Action::NoOp],
        ),
        // An empty list still takes the key.
        (InputMode::Normal, "Alt e", vec![]),
    ]);
    let mut configuration = SessionConfiguration::default();
    configuration.set_saved_configuration(base.clone());
    configuration.set_client_runtime_configuration(client, base);
    configuration.register_plugin_default_keybinds(
        PluginId::new(4),
        plugin_keys_bindings(&[
            (InputMode::Normal, "Alt e", vec![Action::Detach]),
            (InputMode::Tab, "Alt d", vec![Action::Detach]),
        ]),
    );
    configuration.rebind_keys(
        &client,
        vec![(
            InputMode::Normal,
            plugin_keys_key("Alt r"),
            vec![Action::Copy],
        )],
        vec![],
    );
    configuration.editor_overrides.push(Patch {
        reset: false,
        path: vec![
            "keybinds".into(),
            "normal".into(),
            "bind:[\"Alt o\"]".into(),
        ],
        node: Some(Node {
            name: "bind".into(),
            arguments: vec![serde_json::json!("Alt o")],
            properties: Default::default(),
            children: vec![Node {
                name: "Copy".into(),
                arguments: vec![],
                properties: Default::default(),
                children: vec![],
            }],
        }),
    });
    configuration.recompute_effective_keybinds();

    let report = configuration.key_bindings(Some(client), None);
    assert_eq!(report.client, Some(client));
    let reported = plugin_keys_reported(report);
    assert_eq!(
        reported,
        plugin_keys_expected(configuration.get_client_keybinds(&client))
    );
    let copy = vec![serde_json::json!("Copy")];
    for key in ["Alt r", "Alt o"] {
        assert_eq!(
            plugin_keys_entry(&configuration, Some(client), key),
            Some((copy.clone(), None)),
            "{key}"
        );
    }
    assert_eq!(
        plugin_keys_entry(&configuration, Some(client), "Alt e"),
        Some((vec![], None))
    );

    let detached = configuration.key_bindings(None, None);
    assert_eq!(detached.client, None);
    let defaults_applied = configuration
        .with_plugin_defaults(configuration.get_client_configuration(&ClientId::NONE))
        .keybinds;
    assert_eq!(
        plugin_keys_reported(detached),
        plugin_keys_expected(&defaults_applied)
    );
    assert_eq!(
        plugin_keys_entry(&configuration, None, "Alt d"),
        Some((vec![serde_json::json!("Detach")], Some(PluginId::new(4))))
    );
}

#[test]
fn plugin_keys_of_a_departed_client_are_those_of_the_detached_session() {
    let client = ClientId::new(1);
    let mut configuration = SessionConfiguration::default();
    configuration.set_client_runtime_configuration(client, Config::default());
    configuration.register_plugin_default_keybinds(
        PluginId::new(4),
        plugin_keys_bindings(&[(InputMode::Normal, "Alt d", vec![Action::Detach])]),
    );
    configuration.rebind_keys(
        &client,
        vec![(
            InputMode::Normal,
            plugin_keys_key("Alt r"),
            vec![Action::Copy],
        )],
        vec![],
    );
    assert!(configuration.has_client(&client));
    configuration.remove_client(client);
    assert!(!configuration.has_client(&client));
    let report = configuration.key_bindings(Some(client), None);
    assert_eq!(report.client, None);
    let found = |key: &str| {
        report
            .keys
            .iter()
            .find(|binding| binding.key == key)
            .map(|binding| binding.plugin)
    };
    assert_eq!(found("Alt r"), Some(None));
    assert_eq!(found("Alt d"), Some(Some(PluginId::new(4))));
}

#[test]
fn plugin_keys_filter_spans_modes_and_accepts_equal_spellings() {
    let client = ClientId::new(1);
    let mut configuration = SessionConfiguration::default();
    configuration.set_client_runtime_configuration(
        client,
        plugin_keys_config(&[
            (InputMode::Tab, "Ctrl Shift y", vec![Action::Copy]),
            (InputMode::Normal, "Ctrl Shift y", vec![Action::Quit]),
            (InputMode::Normal, "Ctrl y", vec![Action::NoOp]),
        ]),
    );
    for spelling in ["Ctrl Shift y", "Ctrl Y", "shift ctrl y"] {
        let report = configuration.key_bindings(Some(client), Some(&plugin_keys_key(spelling)));
        assert_eq!(
            report
                .keys
                .iter()
                .map(|binding| binding.mode.as_str())
                .collect::<Vec<_>>(),
            ["normal", "tab"],
            "{spelling}"
        );
    }
    let unbound = configuration.key_bindings(Some(client), Some(&plugin_keys_key("Alt q")));
    assert_eq!((unbound.client, unbound.keys), (Some(client), vec![]));
}

#[test]
fn plugin_keys_are_sorted_and_every_mode_and_key_parses_back() {
    let keys = [
        "space",
        "tab",
        "esc",
        "enter",
        "left",
        "right",
        "up",
        "down",
        "pagedown",
        "pageup",
        "home",
        "end",
        "backspace",
        "del",
        "insert",
        "F1",
        "F12",
        "capslock",
        "scrolllock",
        "numlock",
        "printscreen",
        "pause",
        "menu",
        "\"",
        "Ctrl Alt Shift Super a",
        "Alt Z",
        "Ctrl b",
        "f",
    ];
    let mut bindings = Vec::new();
    for mode in [
        InputMode::Normal,
        InputMode::Locked,
        InputMode::Resize,
        InputMode::Pane,
        InputMode::Tab,
        InputMode::Scroll,
        InputMode::EnterSearch,
        InputMode::Search,
        InputMode::RenameTab,
        InputMode::RenamePane,
        InputMode::Session,
        InputMode::Move,
        InputMode::Prompt,
        InputMode::Tmux,
        InputMode::Agent,
        InputMode::Select,
        InputMode::Notifications,
    ] {
        bindings.extend(keys.map(|key| (mode, key, vec![Action::NoOp])));
    }
    let mut configuration = SessionConfiguration::default();
    configuration.set_saved_configuration(plugin_keys_config(&bindings));
    let report = configuration.key_bindings(None, None);
    assert_eq!(report, configuration.key_bindings(None, None));
    let parsed: Vec<_> = report
        .keys
        .iter()
        .map(|binding| {
            (
                InputMode::from_str(&binding.mode).unwrap(),
                plugin_keys_key(&binding.key),
            )
        })
        .collect();
    assert!(parsed.is_sorted(), "{parsed:?}");
    assert_eq!(parsed.len(), bindings.len());
    for (mode, key, _) in bindings {
        assert!(parsed.contains(&(mode, plugin_keys_key(key))), "{key}");
    }
}

#[test]
fn plugin_keys_report_bindings_that_hold_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let layout = dir.path().join("work.kdl");
    std::fs::write(
        &layout,
        r#"layout {
    pane command="cat"
    swap_tiled_layout name="columns" {
        tab max_panes=3 { pane; pane; pane; }
    }
    swap_floating_layout name="floats" {
        floating_panes max_panes=2 { pane; pane; }
    }
}
"#,
    )
    .unwrap();
    let layout = layout.display().to_string();
    let mut config = Config::from_kdl(
        &format!(
            r#"keybinds clear-defaults=true {{
    normal {{
        bind "Ctrl t" {{ NewTab {{ layout {layout:?}; name "work"; }}; SwitchToMode "Normal"; }}
        bind "Ctrl d" {{ NewTab {{ name "plain"; }}; }}
        bind "Ctrl o" {{ OverrideLayout {{ layout {layout:?}; }}; }}
        bind "Ctrl q" {{ Quit; }}
    }}
}}"#
        ),
        None,
    )
    .unwrap();
    let normal = config.keybinds.0.get_mut(&InputMode::Normal).unwrap();
    let work = normal[&plugin_keys_key("Ctrl t")][0].clone();
    normal.insert(
        plugin_keys_key("Ctrl s"),
        vec![Action::SkipConfirm {
            action: Box::new(work),
        }],
    );
    // Without this the fixture would prove nothing.
    for key in ["Ctrl t", "Ctrl d", "Ctrl o", "Ctrl s"] {
        let action = &normal[&plugin_keys_key(key)][0];
        let loaded = match action {
            Action::NewTab {
                swap_tiled_layouts, ..
            } => swap_tiled_layouts.is_some(),
            Action::OverrideLayout { tabs, .. } => tabs[0].swap_tiled_layouts.is_some(),
            Action::SkipConfirm { .. } => true,
            other => panic!("{key}: {other:?}"),
        };
        assert!(loaded, "{key} holds no swap layouts");
        assert!(serde_json::to_value(action).is_err(), "{key}");
    }

    let client = ClientId::new(1);
    let mut configuration = SessionConfiguration::default();
    configuration.set_client_runtime_configuration(client, config);
    configuration.register_plugin_default_keybinds(
        PluginId::new(4),
        plugin_keys_bindings(&[(InputMode::Normal, "Ctrl x", vec![Action::Detach])]),
    );
    let report = configuration.key_bindings(Some(client), None);
    assert_eq!(
        report
            .keys
            .iter()
            .map(|binding| (binding.key.as_str(), binding.plugin))
            .collect::<Vec<_>>(),
        [
            ("Ctrl d", None),
            ("Ctrl o", None),
            ("Ctrl q", None),
            ("Ctrl s", None),
            ("Ctrl t", None),
            ("Ctrl x", Some(PluginId::new(4))),
        ]
    );
    let actions = |key: &str| {
        plugin_keys_entry(&configuration, Some(client), key)
            .unwrap()
            .0
    };
    let without_swaps = |fields: &serde_json::Value| {
        let fields = fields.as_object().unwrap();
        assert!(!fields.contains_key("swap_tiled_layouts"));
        assert!(!fields.contains_key("swap_floating_layouts"));
        assert!(fields["tiled_layout"].is_object());
    };

    let opened = actions("Ctrl t");
    assert_eq!(opened.len(), 2);
    assert_eq!(
        opened[1],
        serde_json::json!({"SwitchToMode": {"input_mode": "Normal"}})
    );
    let tab = &opened[0]["NewTab"];
    without_swaps(tab);
    assert_eq!(tab["layout_source"], layout.as_str());
    assert_eq!(tab["tab_name"], "work");
    assert_eq!(
        actions("Ctrl s"),
        [serde_json::json!({"SkipConfirm": {"action": opened[0]}})]
    );
    let plain = actions("Ctrl d");
    without_swaps(&plain[0]["NewTab"]);
    assert_eq!(plain[0]["NewTab"]["tab_name"], "plain");
    let replaced = actions("Ctrl o");
    let tabs = replaced[0]["OverrideLayout"]["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 1);
    without_swaps(&tabs[0]);
}

#[cfg(unix)]
#[test]
fn plugin_keys_show_an_action_that_json_refuses_by_name() {
    use std::os::unix::ffi::OsStringExt;
    let client = ClientId::new(1);
    let refused = Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name: None,
        should_change_focus_to_new_tab: true,
        cwd: Some(std::ffi::OsString::from_vec(vec![b'/', 0xff]).into()),
        initial_panes: None,
        first_pane_unblock_condition: None,
    };
    let error = serde_json::to_value(&refused).unwrap_err().to_string();
    let mut configuration = SessionConfiguration::default();
    configuration.set_client_runtime_configuration(
        client,
        plugin_keys_config(&[
            (InputMode::Normal, "Alt a", vec![refused, Action::Copy]),
            (InputMode::Normal, "Alt b", vec![Action::Quit]),
        ]),
    );
    assert_eq!(
        plugin_keys_entry(&configuration, Some(client), "Alt a"),
        Some((
            vec![
                serde_json::json!({"NewTab": {"error": error}}),
                serde_json::json!("Copy")
            ],
            None
        ))
    );
    assert_eq!(configuration.key_bindings(Some(client), None).keys.len(), 2);
}
