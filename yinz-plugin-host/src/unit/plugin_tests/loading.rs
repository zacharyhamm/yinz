use super::*;
use yinz_types::internal_ids::PluginId;
use yinz_types::internal_ids::TabId;

#[test]
#[serial(plugin_tests)]
fn new_tab_distinguishes_default_empty_and_explicit_floating_layouts() {
    use yinz_types::input::{command::RunCommand, layout::Run};

    let directory = tempdir().unwrap();
    let fixture = external_fixture(directory.path(), &[]);
    let layout = yinz_config::kdl::layout::from_kdl(
        &format!(
            r#"layout {{ new_tab_template {{
                pane {{ plugin location="file:{}"; }}
                floating_panes {{
                    pane command="default-floating-command"
                    pane {{ plugin location="file:{}"; }}
                }}
            }}; }}"#,
            fixture.display(),
            fixture.display()
        ),
        None,
        None,
        None,
    )
    .unwrap();
    let default_floating = layout.new_tab().1;
    assert_eq!(default_floating.len(), 2);
    let mut explicit_floating = default_floating.clone();
    explicit_floating[0].run = Some(Run::Command(RunCommand {
        command: PathBuf::from("explicit-floating-command"),
        ..Default::default()
    }));
    let (sender, pty_receiver, screen_receiver, teardown) =
        owned_pty_and_layout(None, None, None, Box::new(layout));
    teardown.screen_log(screen_receiver);
    let pty = teardown.pty_log(pty_receiver);
    let client_id = ClientId::new(1);
    sender
        .send(PluginInstruction::AddClient(client_id))
        .unwrap();
    for (floating, expected) in [
        (Some(vec![]), vec![]),
        (None, default_floating),
        (Some(explicit_floating.clone()), explicit_floating),
    ] {
        sender
            .send(PluginInstruction::NewTab(
                None,
                None,
                None,
                floating,
                TabId::new(1),
                None,
                false,
                false,
                ClientId::new(99),
                None,
            ))
            .unwrap();
        observed!(
            teardown,
            pty.wait("resolved new tab", |log| (!log.is_empty()).then_some(()))
        );
        let instruction = pty.lock().remove(0);
        let PtyInstruction::NewTab(request) = instruction else {
            panic!("expected a resolved new tab, got {instruction:?}");
        };
        let PtyNewTabRequest {
            floating_panes_layout: resolved,
            plugin_ids,
            client_id: requester,
            ..
        } = *request;
        assert_eq!(requester, ClientId::new(99));
        assert!(plugin_ids
            .values()
            .flatten()
            .all(|(_, recipient)| *recipient == client_id));
        // The handler requests plugins before handing commands to PTY. This also
        // proves an empty override keeps tiled chrome without starting a floating plugin.
        assert_eq!(resolved, expected);
        assert_eq!(
            plugin_ids.values().map(Vec::len).sum::<usize>(),
            if expected.is_empty() { 1 } else { 2 }
        );
    }
    teardown.finish();
}

#[test]
#[serial(plugin_tests)]
pub fn load_new_plugin_from_hd() {
    // here we load our fixture plugin into the plugin thread, and then send it an update message
    // expecting tha thte plugin will log the received event and render it later after the update
    // message (this is what the fixture plugin does)
    // we then listen on our mock screen receiver to make sure we got a PluginBytes instruction
    // that contains said render, and assert against it
    let temp_folder = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) = owned_default(None, None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(external_fixture(
            temp_folder.path(),
            &[PermissionType::ReadApplicationState],
        )),
        configuration: Default::default(),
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
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::InputReceived,
    )])); // will be cached and sent to the plugin once it's loaded
    observed!(
        teardown,
        received_screen_instructions.render("InputReceived")
    );
    teardown.finish();
    let plugin_bytes_event = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
            for plugin_render_asset in plugin_render_assets {
                let plugin_id = plugin_render_asset.plugin_id;
                let client_id = plugin_render_asset.client_id;
                let plugin_bytes = plugin_render_asset.bytes.clone();
                let plugin_bytes = String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                if plugin_bytes.contains("InputReceived") {
                    return Some((plugin_id, client_id, plugin_bytes));
                }
            }
        }
        None
    });
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn shared_plugin_has_one_instance_serving_all_clients() {
    // a plugin declared with `shared true` is loaded once for the client that loaded it, and is
    // not re-instantiated when a second client connects. an event directed at the second client
    // must reach that single instance, and its render must reach both clients.
    let temp_folder = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) = owned_default(None, None);
    let mut configuration = BTreeMap::new();
    configuration.insert("shared".to_owned(), "true".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(external_fixture(
            temp_folder.path(),
            &[PermissionType::ReadApplicationState],
        )),
        configuration: PluginUserConfiguration::new(configuration),
        ..Default::default()
    });
    let first_client_id = ClientId::new(1);
    let second_client_id = ClientId::new(2);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(first_client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("test_plugin".to_owned()),
        run_plugin_or_alias: run_plugin,
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id: first_client_id,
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
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(second_client_id));
    // directed at the second client, which has no instance of its own
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(second_client_id),
        Event::InputReceived,
    )]));
    observed!(
        teardown,
        received_screen_instructions.described(
            "both clients to render the event",
            |log| {
                let frames = rendered_assets(log);
                [first_client_id, second_client_id]
                    .iter()
                    .all(|id| {
                        frames
                            .iter()
                            .any(|(client, frame)| client == id && frame.contains("InputReceived"))
                    })
                    .then_some(())
            },
            describe_renders,
        )
    );
    teardown.finish();
    let mut clients_that_rendered_the_event = vec![];
    for screen_instruction in received_screen_instructions.lock().iter() {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = screen_instruction {
            for plugin_render_asset in plugin_render_assets {
                let plugin_bytes =
                    String::from_utf8_lossy(plugin_render_asset.bytes.as_slice()).to_string();
                if plugin_bytes.contains("InputReceived") {
                    clients_that_rendered_the_event.push(plugin_render_asset.client_id);
                }
            }
        }
    }
    clients_that_rendered_the_event.sort();
    clients_that_rendered_the_event.dedup();
    assert_eq!(
        clients_that_rendered_the_event,
        vec![first_client_id, second_client_id],
        "the single shared instance handled the second client's event and rendered for both clients"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn load_new_plugin_with_plugin_alias() {
    let directory = tempdir().unwrap();
    let fixture = external_fixture(directory.path(), &[PermissionType::ReadApplicationState]);
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_with_user_plugin_dir(None, None, Some(directory.path().to_owned()));
    assert!(fixture.join("plugin.kdl").exists());
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::Alias(PluginAlias {
        name: "commands_peer".to_owned(),
        configuration: Default::default(),
        run_plugin: None,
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
        received_screen_instructions.render("Received events")
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::InputReceived,
    )]));
    observed!(
        teardown,
        received_screen_instructions.render("InputReceived")
    );
    teardown.finish();
    let plugin_bytes_event = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
            for plugin_render_asset in plugin_render_assets {
                let plugin_id = plugin_render_asset.plugin_id;
                let client_id = plugin_render_asset.client_id;
                let plugin_bytes = plugin_render_asset.bytes.clone();
                let plugin_bytes = String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                if plugin_bytes.contains("InputReceived") {
                    return Some((plugin_id, client_id, plugin_bytes));
                }
            }
        }
        None
    });
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn plugin_workers() {
    let temp_folder = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) = owned_default(None, None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(external_fixture(
            temp_folder.path(),
            &[PermissionType::ReadApplicationState],
        )),
        configuration: Default::default(),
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
    // we send a SystemClipboardFailure to trigger the custom handler in the fixture plugin that
    // will send a message to the worker and in turn back to the plugin to be rendered, so we know
    // that this cycle is working
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::SystemClipboardFailure,
    )])); // will be cached and sent to the plugin once it's loaded
    observed!(
        teardown,
        received_screen_instructions.render("Payload from worker")
    );
    teardown.finish();
    let plugin_bytes_event = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
            for plugin_render_asset in plugin_render_assets {
                let plugin_id = plugin_render_asset.plugin_id;
                let client_id = plugin_render_asset.client_id;
                let plugin_bytes = plugin_render_asset.bytes.clone();
                let plugin_bytes = String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                if plugin_bytes.contains("Payload from worker") {
                    return Some((plugin_id, client_id, plugin_bytes));
                }
            }
        }
        None
    });
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn plugin_workers_persist_state() {
    let temp_folder = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) = owned_default(None, None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(external_fixture(
            temp_folder.path(),
            &[PermissionType::ReadApplicationState],
        )),
        configuration: Default::default(),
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
    // we send a SystemClipboardFailure to trigger the custom handler in the fixture plugin that
    // will send a message to the worker and in turn back to the plugin to be rendered, so we know
    // that this cycle is working
    // we do this a second time so that the worker will log the first message on its own state and
    // then send us the "received 2 messages" indication we check for below, letting us know it
    // managed to persist its own state and act upon it
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::SystemClipboardFailure,
    )]));
    observed!(
        teardown,
        received_screen_instructions.render("Payload from worker")
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::SystemClipboardFailure,
    )]));
    observed!(
        teardown,
        received_screen_instructions.render("received 2 messages")
    );
    teardown.finish();
    let plugin_bytes_event = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
            for plugin_render_asset in plugin_render_assets {
                let plugin_bytes = plugin_render_asset.bytes.clone();
                let plugin_id = plugin_render_asset.plugin_id;
                let client_id = plugin_render_asset.client_id;
                let plugin_bytes = String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                if plugin_bytes.contains("received 2 messages") {
                    return Some((plugin_id, client_id, plugin_bytes));
                }
            }
        }
        None
    });
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn can_subscribe_to_hd_events() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    // The executable belongs to the harness, outside the folder being observed.
    let cache_folder = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(external_fixture(
            cache_folder.path(),
            &[PermissionType::ReadApplicationState],
        )),
        configuration: Default::default(),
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
    // The watcher starts during load, before this post-load state request.
    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );
    observed!(
        teardown,
        received_screen_instructions.wait("post-load state request", |log| {
            log.iter()
                .any(|i| matches!(i, ScreenInstruction::RequestStateUpdateForPlugins))
                .then_some(())
        })
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::InputReceived,
    )]));
    observed!(
        teardown,
        received_screen_instructions.render("InputReceived")
    );
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(PathBuf::from(temp_folder.path()).join("test1"))
        .unwrap();
    observed!(
        teardown,
        received_screen_instructions.render("\"FileSystemCreate\":[[\"/host/test1\",")
    );
    teardown.finish();
    let plugin_bytes_event = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
            for plugin_render_asset in plugin_render_assets {
                let plugin_id = plugin_render_asset.plugin_id;
                let client_id = plugin_render_asset.client_id;
                let plugin_bytes = plugin_render_asset.bytes.clone();
                let plugin_bytes = String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                if plugin_bytes.contains("\"FileSystemCreate\":[[\"/host/test1\",") {
                    return Some((plugin_id, client_id, plugin_bytes));
                }
            }
        }
        None
    });
    assert!(plugin_bytes_event.is_some());
}

#[test]
#[serial(plugin_tests)]
pub fn a_background_plugin_loaded_before_its_client_attached_is_not_instantiated_twice() {
    // on startup, background plugins are loaded before the first client attaches, keyed under the
    // initiating client's id. when that client's `AddClient` arrives, the plugin already has an
    // instance for it: loading another would instantiate the wasm module a second time and
    // replace the first instance, dropping its state. the fixture renders every event it has
    // received, so state kept across the client's arrival is what this checks.
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let (plugin_thread_sender, screen_receiver, teardown) = owned_default(None, None);
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture),
        configuration: Default::default(),
        ..Default::default()
    });
    let client_id = ClientId::new(1); // the harness's initiating client, not yet connected
    let plugin_id = PluginId::new(0); // the first plugin the thread loads
    let received_screen_instructions = teardown.screen_log(screen_receiver);
    // the index of the first render at or after `from` that contains `needle`, and the number of
    // times it contains it
    let render_containing = |log: &[ScreenInstruction], from: usize, needle: &str| {
        log.iter()
            .enumerate()
            .skip(from)
            .find_map(|(i, instruction)| {
                let ScreenInstruction::PluginBytes(render_assets) = instruction else {
                    return None;
                };
                let rendered = render_assets
                    .iter()
                    .filter(|asset| asset.plugin_id == plugin_id)
                    .map(|asset| String::from_utf8_lossy(&asset.bytes).to_string())
                    .collect::<String>();
                let occurrences = rendered.matches(needle).count();
                (occurrences > 0).then_some((i, occurrences))
            })
    };
    let describe = |log: &[ScreenInstruction]| {
        log.iter()
            .map(|instruction| match instruction {
                ScreenInstruction::PluginBytes(render_assets) => render_assets
                    .iter()
                    .map(|asset| {
                        format!(
                            "PluginBytes(plugin {}, client {}: {:?})",
                            asset.plugin_id,
                            asset.client_id,
                            String::from_utf8_lossy(&asset.bytes)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
                other => {
                    let name: &'static str = other.into();
                    name.to_owned()
                },
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let _ = plugin_thread_sender.send(PluginInstruction::LoadBackgroundPlugin(
        run_plugin, client_id,
    ));
    // background plugins have no size until something gives them one, and the fixture renders
    // nothing at 0x0. the render also proves the load (permissions included) is complete: events
    // sent from here on reach the instance directly rather than being cached for it
    let _ = plugin_thread_sender.send(PluginInstruction::Resize(plugin_id, 121, 20));
    let (resized, _) = observed!(
        teardown,
        received_screen_instructions.described(
            "the background plugin to load and render at its new size",
            |log| render_containing(log, 0, "Rows: 20"),
            describe,
        )
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        Some(plugin_id),
        None,
        Event::InputReceived,
    )]));
    let (first_event_render, _) = observed!(
        teardown,
        received_screen_instructions.described(
            "the background plugin to render its first event",
            |log| render_containing(log, resized + 1, "InputReceived"),
            describe,
        )
    );

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        Some(plugin_id),
        None,
        Event::InputReceived,
    )]));
    let (_, events_rendered) = observed!(
        teardown,
        received_screen_instructions.described(
            "the plugin to render an event after its client attached",
            |log| render_containing(log, first_event_render + 1, "InputReceived"),
            describe,
        )
    );
    teardown.finish();

    assert_eq!(
        events_rendered, 2,
        "the client's arrival must not reload a plugin it already owns: the instance that \
         received the first event should have received the second one too"
    );
}

#[test]
#[serial(plugin_tests)]
fn pane_tabs_lazy_children_subscribe_as_foreground_plugins() {
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsId};

    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let (sender, screen_receiver, teardown) = owned_default(None, None);
    let client_id = ClientId::new(1);
    let log = teardown.screen_log(screen_receiver);
    sender
        .send(PluginInstruction::AddClient(client_id))
        .unwrap();
    sender
        .send(PluginInstruction::LoadPaneTab {
            skip_cache: false,
            id: PaneTabsId(7),
            index: 1,
            generation: 1,
            descriptor: PaneTabDescriptor {
                metadata: Default::default(),
                label: "Child".into(),
                location: format!("file:{}", fixture.display()),
                configuration: BTreeMap::from([("subscribe_mode_update".into(), "true".into())]),
                initial_cwd: Some(temp_folder.path().to_path_buf()),
            },
            client_id,
            tab_id: TabId::new(42),
            size: Size {
                cols: 121,
                rows: 20,
            },
        })
        .unwrap();
    observed!(teardown, log.render("Received events:"));
    sender
        .send(PluginInstruction::Update(vec![(
            None,
            Some(client_id),
            Event::InputReceived,
        )]))
        .unwrap();
    observed!(teardown, log.render("InputReceived"));
    teardown.finish();
    let log = log.lock();
    assert!(log.iter().any(|instruction| matches!(
        instruction,
        ScreenInstruction::PaneTabLoaded {
            id: PaneTabsId(7),
            result: Ok(_),
            ..
        }
    )));
    // Background registration would make this child receive unrelated-tab input and a
    // second ModeUpdate in addition to the one sent by its owning tab.
    assert!(!log.iter().any(|instruction| matches!(
        instruction,
        ScreenInstruction::UpdateBackgroundPluginSubscriptions(..)
    )));
}

#[test]
#[serial(plugin_tests)]
fn new_tab_prefixes_floating_template_plugin_cwd() {
    let directory = tempdir().unwrap();
    let fixture = external_fixture(
        directory.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::WriteFiles,
        ],
    );
    let base = directory.path().join("base");
    let absolute = directory.path().join("other");
    for child in [PathBuf::from("files"), absolute] {
        let expected = base.join(&child);
        std::fs::create_dir_all(&expected).unwrap();
        let child = child.display();
        let layout = yinz_config::kdl::layout::from_kdl(
            &format!(
                r#"layout {{ new_tab_template {{
                    pane
                    floating_panes {{ pane {{ plugin location="file:{}" cwd="{child}"; }}; }}
                }}; }}"#,
                fixture.display()
            ),
            None,
            None,
            None,
        )
        .unwrap();
        let (sender, pty_receiver, screen_receiver, teardown) =
            owned_pty_and_layout(None, None, None, Box::new(layout));
        let screen = teardown.screen_log(screen_receiver);
        let pty = teardown.pty_log(pty_receiver);
        let client = ClientId::new(1);
        sender.send(PluginInstruction::AddClient(client)).unwrap();
        sender
            .send(PluginInstruction::NewTab(
                Some(base.clone()),
                None,
                None,
                None,
                TabId::new(1),
                None,
                false,
                false,
                client,
                None,
            ))
            .unwrap();
        observed!(
            teardown,
            pty.wait("floating plugin launch", |log| (!log.is_empty())
                .then_some(()))
        );
        let PtyInstruction::NewTab(request) = pty.lock().remove(0) else {
            panic!("expected new tab");
        };
        assert_eq!(request.plugin_ids.len(), 1);
        let (plugin, ids) = request.plugin_ids.iter().next().unwrap();
        assert_eq!(plugin.get_initial_cwd().as_ref(), Some(&expected));
        let id = ids[0].0;
        sender.send(PluginInstruction::Resize(id, 121, 20)).unwrap();
        observed!(teardown, screen.render("Received events:"));
        // The SDK fixture writes /host/hi-from-plugin.txt on Ctrl+8.
        sender
            .send(PluginInstruction::Update(vec![(
                Some(id),
                Some(client),
                Event::Key(KeyWithModifier::new(BareKey::Char('8')).with_ctrl_modifier()),
            )]))
            .unwrap();
        observed!(teardown, screen.render(r#""bare_key":{"Char":"8"}"#));
        teardown.finish();
        assert!(expected.join("hi-from-plugin.txt").is_file());
    }
}

#[test]
fn new_tab_initial_plugin_resolves_slot_and_alias_directories_once() {
    use std::path::Path;
    use yinz_types::data::CommandOrPlugin;
    use yinz_types::input::layout::{Run, TiledPaneLayout};

    let mut aliases = PluginAliases::default();
    aliases.aliases.insert(
        "files".into(),
        RunPlugin {
            location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("strider")),
            initial_cwd: Some("/alias".into()),
            ..Default::default()
        },
    );
    for (root, slot, own, expected) in [
        (None, None, None, "/alias"),
        (Some("/project"), None, None, "/project"),
        (Some("/project"), Some("src"), None, "/project/src"),
        (Some("relative"), Some("src"), None, "relative/src"),
        (
            Some("/project"),
            Some("src"),
            Some("other"),
            "/project/other",
        ),
        (Some("/project"), Some("src"), Some("/abs"), "/abs"),
    ] {
        let mut tiled = TiledPaneLayout {
            run: slot.map(|s| Run::Cwd(PathBuf::from(s))),
            ..Default::default()
        };
        let plugin =
            RunPluginOrAlias::Alias(PluginAlias::new("files", &None, own.map(PathBuf::from)));
        crate::prepare_tab_plugins(
            &mut tiled,
            &mut [],
            &[CommandOrPlugin::Plugin(plugin)],
            &aliases,
            root.map(Path::new),
        )
        .unwrap();
        let Some(Run::Plugin(placed)) = tiled.run else {
            panic!("missing initial plugin");
        };
        assert_eq!(
            placed.get_initial_cwd().as_deref(),
            Some(Path::new(expected))
        );
        assert_eq!(
            placed.get_run_plugin().unwrap().initial_cwd.as_deref(),
            Some(Path::new(expected))
        );
    }
}

#[test]
#[serial(plugin_tests)]
fn a_closed_new_tab_reservation_stops_before_loading_plugins_or_starting_commands() {
    use std::sync::{Arc, Weak};
    use yinz_bus::route::{LayoutReservation, NotificationEnd};

    let directory = tempdir().unwrap();
    let fixture = external_fixture(directory.path(), &[]);
    let layout = yinz_config::kdl::layout::from_kdl(
        &format!(
            r#"layout {{ new_tab_template {{ pane {{ plugin location="file:{}"; }}; }}; }}"#,
            fixture.display()
        ),
        None,
        None,
        None,
    )
    .unwrap();
    let (sender, pty_receiver, screen_receiver, teardown) =
        owned_pty_and_layout(None, None, None, Box::new(layout));
    teardown.screen_log(screen_receiver);
    let pty = teardown.pty_log(pty_receiver);
    let client = ClientId::new(1);
    sender.send(PluginInstruction::AddClient(client)).unwrap();
    let live = Arc::new(());
    let (tx, mut result) = tokio::sync::oneshot::channel();
    for (id, lifetime, mut completion) in [
        (1, Weak::new(), NotificationEnd::new(tx)),
        (2, Arc::downgrade(&live), NotificationEnd::detached()),
    ] {
        completion.layout_tab = Some(Box::new(LayoutReservation {
            lifetime,
            adoption: None,
        }));
        sender
            .send(PluginInstruction::NewTab(
                None,
                None,
                None,
                None,
                TabId::new(id),
                None,
                false,
                false,
                client,
                Some(completion),
            ))
            .unwrap();
    }
    // The same plugin thread dispatches both requests on one PTY channel.
    // The live request therefore marks the end of the cancelled request.
    observed!(
        teardown,
        pty.wait("live tab", |log| {
            log.iter().any(|instruction|
        matches!(instruction, PtyInstruction::NewTab(tab) if tab.tab_id == TabId::new(2))
    ).then_some(())
        })
    );
    assert!(!pty.lock().iter().any(|instruction|
        matches!(instruction, PtyInstruction::NewTab(tab) if tab.tab_id == TabId::new(1))
    ));
    let result = result.try_recv().unwrap();
    assert_eq!(result.exit_status, Some(1));
    assert!(result.error_message.unwrap().contains("closed"));
    teardown.finish();
}
