use super::*;
use yinz_types::internal_ids::TabId;

#[test]
#[serial(plugin_tests)]
pub fn run_command_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, background_jobs_receiver, screen_receiver, mut teardown) =
        owned_jobs(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_background_jobs_instructions = teardown.jobs_log(background_jobs_receiver);
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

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
    observed!(teardown, received_screen_instructions.permissions());
    teardown.witness().watch(&[Cmd::RunCommand]);
    let checkpoint = received_background_jobs_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('2')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_background_jobs_instructions.seen_since(
            checkpoint,
            "RunCommand",
            1,
            |e| matches!(e, BackgroundJob::RunCommand(..))
        )
    );
    observed!(teardown, teardown.key_reply(Cmd::RunCommand, client_id));
    teardown.finish();
    let new_background_job = received_background_jobs_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let BackgroundJob::RunCommand(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert!(format!("{:#?}", new_background_job).contains("user_value_1"));
}

#[test]
#[serial(plugin_tests)]
pub fn run_command_with_env_vars_and_cwd_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, background_jobs_receiver, screen_receiver, mut teardown) =
        owned_jobs(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_background_jobs_instructions = teardown.jobs_log(background_jobs_receiver);
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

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
    observed!(teardown, received_screen_instructions.permissions());
    teardown.witness().watch(&[Cmd::RunCommand]);
    let checkpoint = received_background_jobs_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('3')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_background_jobs_instructions.seen_since(
            checkpoint,
            "RunCommand",
            1,
            |e| matches!(e, BackgroundJob::RunCommand(..))
        )
    );
    observed!(teardown, teardown.key_reply(Cmd::RunCommand, client_id));
    teardown.finish();
    let new_tab_event = received_background_jobs_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let BackgroundJob::RunCommand(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", new_tab_event));
}

#[test]
#[serial(plugin_tests)]
pub fn web_request_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, background_jobs_receiver, screen_receiver, mut teardown) =
        owned_jobs(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_background_jobs_instructions = teardown.jobs_log(background_jobs_receiver);
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::WebAccess,
    );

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
    observed!(teardown, received_screen_instructions.permissions());
    teardown.witness().watch(&[Cmd::WebRequest]);
    let checkpoint = received_background_jobs_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('4')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_background_jobs_instructions.seen_since(
            checkpoint,
            "WebRequest",
            1,
            |e| matches!(e, BackgroundJob::WebRequest(..))
        )
    );
    observed!(teardown, teardown.key_reply(Cmd::WebRequest, client_id));
    teardown.finish();
    let new_tab_event = received_background_jobs_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let BackgroundJob::WebRequest(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", new_tab_event));
}

fn pipe_observers(
    teardown: &teardown::Teardown,
    server: Receiver<(ServerInstruction, ErrorContext)>,
    screen: Receiver<(ScreenInstruction, ErrorContext)>,
    cache: PathBuf,
    sender: &SenderWithContext<PluginInstruction>,
) -> (Log<ServerInstruction>, Log<ScreenInstruction>) {
    let server = teardown.server_log(server);
    let screen = teardown.answers(screen, cache, sender, |_| PermissionStatus::Granted);
    (server, screen)
}

#[test]
#[serial(plugin_tests)]
fn pipe_permission_miss_collects_server() {
    let dir = tempdir().unwrap();
    let (sender, server, screen, mut teardown) = owned_server(None, None);
    // Omit Load so no prompt can arrive, even with both readers live.
    teardown.deadline = std::time::Instant::now();
    let (server, screen) = pipe_observers(
        &teardown,
        server,
        screen,
        dir.path().join("permissions.kdl"),
        &sender,
    );
    let witness = teardown.witness();
    let error = screen.permissions().unwrap_err();
    assert!(error.contains("action timeout waiting for 1 permission answer"));
    teardown.owner.error(error.clone());
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| teardown.finish()))
        .expect_err("the owner must report the missed permission after collection");

    let report = witness.snapshot();
    assert_eq!(report.errors, [error]);
    assert!(report.first.is_none() && report.disconnected);
    let id = report.id("server");
    assert!(report.events.iter().any(|event| matches!(
        event, rv::Event::Send(plugin, "server", true) if *plugin == report.id("plugin")
    )));
    assert!(server
        .lock()
        .iter()
        .any(|event| matches!(event, ServerInstruction::KillSession)));
    assert!(report.marked(id, "received exit"));
    assert!(report.marked(id, "observer end"));
    assert_eq!(report.joined(id), Some(true));
}

#[test]
#[serial(plugin_tests)]
pub fn unblock_input_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_folder = tempdir().unwrap();
    let cache_path = cache_folder.path().join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let (server_log, received_screen_instructions) = pipe_observers(
        &teardown,
        server_receiver,
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
    );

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
    observed!(teardown, received_screen_instructions.permissions());

    let _ = plugin_thread_sender.send(PluginInstruction::CliPipe {
        focus_plugin: false,
        is_eof: false,
        pipe_id: "input_pipe_id".to_owned(),
        name: "message_name".to_owned(),
        payload: Some("message_payload".to_owned()),
        plugin: None, // broadcast
        args: None,
        configuration: None,
        floating: None,
        pane_id_to_replace: None,
        pane_title: None,
        cwd: None,
        skip_cache: false,
        cli_client_id: client_id,
        source_pane_id: None,
    });
    observed!(teardown, server_log.wait("pipe success without screen acknowledgement", |log| {
        log.iter().any(|i| matches!(i, ServerInstruction::UnblockCliPipeInput(pipe) if pipe == "input_pipe_id")).then_some(())
    }));
    teardown.finish();
    assert!(!server_log
        .lock()
        .iter()
        .any(|i| matches!(i, ServerInstruction::CliPipeError(..))));
}

#[test]
#[serial(plugin_tests)]
pub fn block_input_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
                                          // Permission bookkeeping must not become input to the fixture's filesystem watcher.
    let plugin_host_folder = temp_folder.path().join("host");
    std::fs::create_dir(&plugin_host_folder).unwrap();
    let cache_path = temp_folder.path().join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let (server_log, received_screen_instructions) = pipe_observers(
        &teardown,
        server_receiver,
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
    );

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
    observed!(teardown, received_screen_instructions.permissions());

    let _ = plugin_thread_sender.send(PluginInstruction::CliPipe {
        focus_plugin: false,
        is_eof: false,
        pipe_id: "input_pipe_id".to_owned(),
        name: "message_name_block".to_owned(),
        payload: Some("message_payload".to_owned()),
        plugin: None, // broadcast
        args: None,
        configuration: None,
        floating: None,
        pane_id_to_replace: None,
        pane_title: None,
        cwd: None,
        skip_cache: false,
        cli_client_id: client_id,
        source_pane_id: None,
    });
    observed!(
        teardown,
        received_screen_instructions.wait("pipe callback's requested render", |log| {
            rendered_assets(log)
                .iter()
                .any(|(_, frame)| frame.contains("input_pipe_id blocked"))
                .then_some(())
        })
    );
    assert!(!server_log.lock().iter().any(
        |i| matches!(i, ServerInstruction::UnblockCliPipeInput(pipe) if pipe == "input_pipe_id")
    ));
    plugin_thread_sender
        .send(PluginInstruction::Unload(crate::PluginId::new(0)))
        .unwrap();
    observed!(teardown, server_log.wait("retirement fails an explicit hold", |log| {
        log.iter().any(|i| matches!(i, ServerInstruction::CliPipeError(pipe, _) if pipe == "input_pipe_id")).then_some(())
    }));
    teardown.finish();
    assert!(server_log
        .lock()
        .iter()
        .any(|i| matches!(i, ServerInstruction::CliPipeError(pipe, _) if pipe == "input_pipe_id")));
}

#[test]
#[serial(plugin_tests)]
pub fn pipe_output_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );
    let received_server_instruction = teardown.server_log(server_receiver);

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
        received_screen_instructions.render("Rows: 20, Cols: 121")
    );

    let _ = plugin_thread_sender.send(PluginInstruction::CliPipe {
        focus_plugin: false,
        is_eof: false,
        pipe_id: "input_pipe_id".to_owned(),
        name: "pipe_output".to_owned(),
        payload: Some("message_payload".to_owned()),
        plugin: None, // broadcast
        args: None,
        configuration: None,
        floating: None,
        pane_id_to_replace: None,
        pane_title: None,
        cwd: None,
        skip_cache: false,
        cli_client_id: client_id,
        source_pane_id: None,
    });
    observed!(
        teardown,
        received_server_instruction.wait("pipe output reaches the server", |log| {
            log.iter()
                .any(|event| matches!(event, ServerInstruction::CliPipeOutput(..)))
                .then_some(())
        })
    );
    teardown.finish();
    let plugin_bytes_events = received_server_instruction
        .lock()
        .iter()
        .rev()
        .find_map(|i| {
            if let ServerInstruction::CliPipeOutput(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", plugin_bytes_events));
}

#[test]
#[serial(plugin_tests)]
pub fn pipe_message_to_plugin_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Granted
        });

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
    observed!(teardown, received_screen_instructions.permissions());
    let _ = plugin_thread_sender.send(PluginInstruction::CliPipe {
        focus_plugin: false,
        is_eof: false,
        pipe_id: "input_pipe_id".to_owned(),
        name: "pipe_message_to_plugin".to_owned(),
        payload: Some("payload_sent_to_self".to_owned()),
        plugin: None, // broadcast
        args: None,
        configuration: None,
        floating: None,
        pane_id_to_replace: None,
        pane_title: None,
        cwd: None,
        skip_cache: false,
        cli_client_id: client_id,
        source_pane_id: None,
    });
    observed!(
        teardown,
        received_screen_instructions.render("Payload from self:")
    );
    teardown.finish();
    let plugin_bytes_event = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
            for plugin_render_asset in plugin_render_assets {
                let plugin_id = plugin_render_asset.plugin_id;
                let client_id = plugin_render_asset.client_id;
                let plugin_bytes = plugin_render_asset.bytes.clone();
                let plugin_bytes = String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                if plugin_bytes.contains("Payload from self:") {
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
pub fn switch_session_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Granted
        });
    let received_server_instruction = teardown.server_log(server_receiver);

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
        received_screen_instructions.render("Rows: 20, Cols: 121")
    );

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('5')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_server_instruction.wait(
            "the session switch to reach the server before teardown",
            |log| {
                log.iter()
                    .any(|event| matches!(event, ServerInstruction::SwitchSession(..)))
                    .then_some(())
            },
        )
    );
    teardown.finish();
    let switch_session_event = received_server_instruction
        .lock()
        .iter()
        .rev()
        .find_map(|i| {
            if let ServerInstruction::SwitchSession(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    // we do the replace below to avoid the randomness of the temporary folder in the snapshot
    // while still testing it
    assert_snapshot!(format!("{:#?}", switch_session_event)
        .replace(&format!("{:?}", temp_folder.path()), "\"CWD\""));
}

#[test]
#[serial(plugin_tests)]
pub fn switch_session_with_layout_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );
    let received_server_instruction = teardown.server_log(server_receiver);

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
        received_screen_instructions.render("Rows: 20, Cols: 121")
    );

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('7')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_server_instruction.wait(
            "the session switch to reach the server before teardown",
            |log| {
                log.iter()
                    .any(|event| matches!(event, ServerInstruction::SwitchSession(..)))
                    .then_some(())
            },
        )
    );
    teardown.finish();
    let switch_session_event = received_server_instruction
        .lock()
        .iter()
        .rev()
        .find_map(|i| {
            if let ServerInstruction::SwitchSession(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    // we do the replace below to avoid the randomness of the temporary folder in the snapshot
    // while still testing it
    assert_snapshot!(format!("{:#?}", switch_session_event)
        .replace(&format!("{:?}", temp_folder.path()), "\"CWD\""));
}

#[test]
#[serial(plugin_tests)]
pub fn switch_session_with_layout_and_cwd_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );
    let received_server_instruction = teardown.server_log(server_receiver);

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
        received_screen_instructions.render("Rows: 20, Cols: 121")
    );

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('9')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_server_instruction.wait(
            "the session switch to reach the server before teardown",
            |log| {
                log.iter()
                    .any(|event| matches!(event, ServerInstruction::SwitchSession(..)))
                    .then_some(())
            },
        )
    );
    teardown.finish();
    let switch_session_event = received_server_instruction
        .lock()
        .iter()
        .rev()
        .find_map(|i| {
            if let ServerInstruction::SwitchSession(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", switch_session_event));
}

#[test]
#[serial(plugin_tests)]
pub fn disconnect_other_clients_plugins_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );
    let received_server_instruction = teardown.server_log(server_receiver);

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
        received_screen_instructions.render("Rows: 20, Cols: 121")
    );

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('6')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_server_instruction.wait(
            "the disconnect request to reach the server before teardown",
            |log| {
                log.iter()
                    .any(|event| matches!(event, ServerInstruction::DisconnectAllClientsExcept(..)))
                    .then_some(())
            },
        )
    );
    teardown.finish();
    let switch_session_event = received_server_instruction
        .lock()
        .iter()
        .rev()
        .find_map(|i| {
            if let ServerInstruction::DisconnectAllClientsExcept(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", switch_session_event));
}

#[test]
#[serial(plugin_tests)]
pub fn reconfigure_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Granted
        });
    let received_server_instruction = teardown.server_log(server_receiver);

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
    observed!(teardown, received_screen_instructions.permissions());

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('0')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_server_instruction.wait(
            "the configuration change to reach the server before teardown",
            |log| {
                log.iter()
                    .any(|event| matches!(event, ServerInstruction::Reconfigure { .. }))
                    .then_some(())
            },
        )
    );
    teardown.finish();
    let reconfigure_event = received_server_instruction
        .lock()
        .iter()
        .rev()
        .find_map(|i| {
            if let ServerInstruction::Reconfigure { .. } = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", reconfigure_event));
}

#[test]
#[serial(plugin_tests)]
pub fn run_plugin_in_specific_cwd() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder.clone()), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let plugin_initial_cwd = plugin_host_folder.join("custom_plugin_cwd");
    std::fs::create_dir_all(&plugin_initial_cwd).unwrap();
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        initial_cwd: Some(plugin_initial_cwd.clone()),
        relative_path: None,
        declared_path: None,
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Granted
        });
    let received_server_instruction = teardown.server_log(server_receiver);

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
    observed!(teardown, received_screen_instructions.permissions());

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('8')).with_ctrl_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.render(r#""bare_key":{"Char":"8"}"#)
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('8'))), // this sends this quit command so tha the test exits cleanly
    )]));
    observed!(
        teardown,
        received_server_instruction.wait(
            "the plugin's quit command to reach the server before teardown",
            |log| {
                log.iter()
                    .any(|event| matches!(event, ServerInstruction::ClientExit(..)))
                    .then_some(())
            },
        )
    );
    teardown.finish();
    assert!(
        std::fs::read_dir(plugin_initial_cwd)
            .unwrap()
            .map(|d| d.unwrap().path().to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(",")
            .contains("hi-from-plugin.txt"),
        "File written into plugin initial cwd"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn cli_pipe_is_released_when_plugin_panics_while_handling_it() {
    // a plugin that traps while handling a CLI pipe message is not unloaded (its pane just shows
    // the error), so nothing else would ever release the pipe: the `yinz pipe` client would
    // stay blocked until the plugin is unloaded or the session ends. the pipe must be released at
    // crash time.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ReadCliPipes,
    );
    let received_server_instructions = teardown.server_log(server_receiver);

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
    // the plugin's first render is proof that it is loaded and ready for the pipe
    observed!(
        teardown,
        received_screen_instructions.wait("the plugin to load and render", |log| {
            log.iter()
                .any(|i| matches!(i, ScreenInstruction::PluginBytes(..)))
                .then_some(())
        })
    );

    let _ = plugin_thread_sender.send(PluginInstruction::CliPipe {
        focus_plugin: false,
        is_eof: false,
        pipe_id: "input_pipe_id".to_owned(),
        name: "panic_while_handling_pipe".to_owned(),
        payload: None,
        plugin: None, // broadcast
        args: None,
        configuration: None,
        floating: None,
        pane_id_to_replace: None,
        pane_title: None,
        cwd: None,
        skip_cache: false,
        cli_client_id: client_id,
        source_pane_id: None,
    });
    observed!(teardown, received_server_instructions.described(
        "the pipe to be released when the plugin crashes while handling it (otherwise the \
         `yinz pipe` client stays blocked until the plugin is unloaded)",
        |log| {
            log.iter()
                .any(|i| {
                    matches!(i, ServerInstruction::CliPipeError(pipe_name, _) if pipe_name == "input_pipe_id")
                })
                .then_some(())
        },
        |log| format!("{:#?}", log),
    ));
    teardown.finish();
}

/// A keybind is routed without a pane id, so its `in_place` arrives as a flag rather than as a
/// `pane_id_to_replace`; the host must still ask the screen to replace the client's focused pane.
#[test]
#[serial(plugin_tests)]
pub fn a_keybind_pipe_opened_in_place_asks_the_screen_to_replace_the_focused_pane() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let client_id = ClientId::new(1);
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ReadCliPipes,
    );

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::KeybindPipe {
        key_origin: None,
        name: "go".to_owned(),
        payload: None,
        plugin: Some(format!("file:{}", *PLUGIN_FIXTURE)),
        args: None,
        configuration: None,
        floating: Some(false),
        should_open_in_place: true,
        pane_id_to_replace: None,
        pane_title: None,
        cwd: None,
        skip_cache: false,
        cli_client_id: client_id,
        plugin_and_client_id: None,
        notification_end: None,
    });
    observed!(
        teardown,
        received_screen_instructions.seen("AddPlugin", 1, |e| matches!(
            e,
            ScreenInstruction::AddPlugin(..)
        ))
    );
    teardown.finish();
    let placement = received_screen_instructions
        .lock()
        .iter()
        .find_map(|instruction| match instruction {
            ScreenInstruction::AddPlugin(request) => Some((
                request.should_float,
                request.should_be_in_place,
                request.pane_id_to_replace,
            )),
            _ => None,
        })
        .expect("the pipe loaded the plugin");
    assert_eq!(
        placement,
        (Some(false), true, None),
        "in place, with the focused pane left for the screen to resolve"
    );
}
