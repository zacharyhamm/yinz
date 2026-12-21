use super::*;
use yinz_types::internal_ids::TabId;

#[test]
#[serial(plugin_tests)]
pub fn send_configuration_to_plugins() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let mut configuration = BTreeMap::new();
    configuration.insert(
        "fake_config_key_1".to_owned(),
        "fake_config_value_1".to_owned(),
    );
    configuration.insert(
        "fake_config_key_2".to_owned(),
        "fake_config_value_2".to_owned(),
    );
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(external_fixture(
            temp_folder.path(),
            &[PermissionType::ChangeApplicationState],
        )),
        configuration: PluginUserConfiguration::new(configuration.clone()),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: plugin_should_float,
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: plugin_title,
        run_plugin_or_alias: run_plugin,
        tab_id: Some(TabId::new(tab_index)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );
    let checkpoint = received_screen_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('z')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "GoToTabName", 1, |e| matches!(
            e,
            ScreenInstruction::GoToTabName(..)
        ))
    );
    teardown.finish();
    let received_configuration = received_screen_instructions
        .lock()
        .iter()
        .find_map(|instruction| {
            if let ScreenInstruction::GoToTabName(name, _, _, _, _) = instruction {
                Some(serde_json::from_str::<BTreeMap<String, String>>(name).unwrap())
            } else {
                None
            }
        })
        .expect("fixture echoes its configuration through GoToTabName");
    assert_eq!(received_configuration, configuration);
}

#[test]
#[serial(plugin_tests)]
pub fn open_command_pane_without_run_commands_returns_none_and_plugin_survives() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);

    let client_id = ClientId::new(1);
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(external_fixture(temp_folder.path(), &[])),
        configuration: Default::default(),
        ..Default::default()
    });
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("test_plugin".to_owned()),
        run_plugin_or_alias: run_plugin,
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );

    // Ctrl+Shift+L: `open_command_pane`, which needs RunCommands.
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('l'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));
    observed!(
        teardown,
        received_screen_instructions.handled(
            yinz_types::internal_ids::PluginId::new(0),
            &["open_command_pane: None", "open_command_pane: Some"],
        )
    );
    // A second key proves the guest is still there to handle it.
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('a'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));
    observed!(teardown, received_screen_instructions.render("empty name"));

    teardown.finish();

    let log = received_screen_instructions.lock();
    let frames: Vec<String> = rendered_assets(&log)
        .into_iter()
        .map(|(_, frame)| frame)
        .collect();
    assert!(
        frames
            .iter()
            .any(|frame| frame.contains("open_command_pane: None")),
        "the denied open answers None, got: {frames:?}"
    );
    assert!(
        !frames
            .iter()
            .any(|frame| frame.contains("open_command_pane: Some")),
        "a denied command must not open a pane, got: {frames:?}"
    );
    assert!(
        !log.iter().any(|instruction| {
            matches!(
                instruction,
                ScreenInstruction::UpdatePluginLoadingStage(_, indication) if indication.is_error()
            )
        }),
        "the guest must not trap on a denied command"
    );
}
