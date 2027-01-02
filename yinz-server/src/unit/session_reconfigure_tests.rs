use super::*;
use std::str::FromStr;
use yinz_config::screen_config::ScreenConfig;
use yinz_types::cli::{PluginOperation, PluginResponse, PluginState, PluginStatus};
use yinz_types::input::command::RunCommand;

const CLIENT: ClientId = ClientId::new(1);
const RECONFIGURE_TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn scheduled_plugins() -> PluginResponse {
    PluginResponse {
        plugins: [PluginState::Running, PluginState::Loading]
            .into_iter()
            .enumerate()
            .map(|(id, state)| PluginStatus {
                runner_name: None,
                runner_version: None,
                protocol_version: None,

                id: PluginId::new(id as u32),
                location: "yinz:tab-bar".into(),
                configuration: Default::default(),
                background: true,
                shared: true,
                clients: vec![],
                state,
                pending_permissions: vec![],
                latest_error: None,
                pane: None,
                commands: vec![],
                subscriptions: vec![],
                permissions: None,
            })
            .collect(),
        ..Default::default()
    }
}

fn assert_reconfiguration_returns_before_reply(server_message_count: usize) {
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let (server_tx, server_rx) = channels::bounded(50);
    let server_tx = SenderWithContext::new(server_tx);
    let (returned_tx, returned_rx) = channels::bounded(1);
    let (ready_tx, ready_rx) = channels::bounded(1);
    let (drain_tx, drain_rx) = channels::bounded(1);
    let (reply_tx, reply_rx) = channels::bounded(1);
    let (completion_tx, mut completion_rx) = tokio::sync::oneshot::channel();
    let server = thread::spawn(move || {
        let session = reconfiguration_session(
            ThreadSenders {
                context: Some(crate::test_context()),
                to_plugin: Some(SenderWithContext::new(plugin_tx)),
                ..Default::default()
            }
            .or_sink(),
        );
        reconfigure_all_clients(
            "mouse_mode false\nload_plugins clear-defaults=true {}".into(),
            false,
            Some(NotificationEnd::new(completion_tx)),
            &Arc::new(RwLock::new(SessionState::new())),
            &Arc::new(RwLock::new(Some(session))),
        );
        returned_tx.send(()).unwrap();
        drain_rx.recv_timeout(RECONFIGURE_TEST_TIMEOUT).unwrap();
        for _ in 0..server_message_count {
            assert!(matches!(
                server_rx.recv_timeout(RECONFIGURE_TEST_TIMEOUT).unwrap().0,
                ServerInstruction::EventUpdateToClient(..)
            ));
        }
    });
    let plugin = thread::spawn(move || {
        let event =
            ServerInstruction::EventUpdateToClient(CLIENT, "ModeUpdate".into(), "{}".into());
        for _ in 0..server_message_count.min(50) {
            server_tx.send(event.clone()).unwrap();
        }
        ready_tx.send(()).unwrap();
        // The 51st send cannot finish until dispatch returns and the server drains its queue.
        for _ in 50..server_message_count {
            server_tx.send(event.clone()).unwrap();
        }
        loop {
            if let PluginInstruction::PluginRequest { request, reply, .. } =
                plugin_rx.recv_timeout(RECONFIGURE_TEST_TIMEOUT).unwrap().0
            {
                assert_eq!(request.operation, PluginOperation::List);
                reply_rx.recv_timeout(RECONFIGURE_TEST_TIMEOUT).unwrap();
                reply.send(Ok(scheduled_plugins())).unwrap();
                break;
            }
        }
    });
    returned_rx.recv_timeout(RECONFIGURE_TEST_TIMEOUT).unwrap();
    ready_rx.recv_timeout(RECONFIGURE_TEST_TIMEOUT).unwrap();
    assert!(matches!(
        completion_rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    drain_tx.send(()).unwrap();
    reply_tx.send(()).unwrap();
    let result = global_async_runtime::get_tokio_runtime().block_on(async {
        tokio::time::timeout(RECONFIGURE_TEST_TIMEOUT, completion_rx)
            .await
            .unwrap()
            .unwrap()
    });
    assert!(result.confirmed);
    assert_eq!(result.exit_status, None);
    assert_eq!(result.error_message, None);
    assert_eq!(
        result.stdout_message.as_deref(),
        Some("Scheduled plugin state: plugin_0 Running, plugin_1 Loading")
    );
    server.join().unwrap();
    plugin.join().unwrap();
}

#[test]
fn background_reconfiguration_returns_with_completion_pending_until_plugin_reply() {
    assert_reconfiguration_returns_before_reply(0);
}

#[test]
fn background_reconfiguration_drains_a_full_server_queue_before_plugin_reply() {
    assert_reconfiguration_returns_before_reply(51);
}

#[test]
fn background_reconfiguration_reports_reply_errors_disconnects_and_timeouts() {
    for failure in ["plugin", "disconnected", "timeout"] {
        let (reply, receiver) = std::sync::mpsc::channel();
        let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
        let expected_error = match failure {
            "plugin" => {
                reply.send(Err("plugin query failed".into())).unwrap();
                "plugin query failed".to_owned()
            },
            "disconnected" => {
                drop(reply);
                format!(
                    "background plugin scheduling timed out: {}",
                    std::sync::mpsc::RecvTimeoutError::Disconnected
                )
            },
            _ => format!(
                "background plugin scheduling timed out: {}",
                std::sync::mpsc::RecvTimeoutError::Timeout
            ),
        };
        complete_plugin_reconfiguration(
            receiver,
            Some(NotificationEnd::new(completion_tx)),
            Duration::ZERO,
        );
        let result = global_async_runtime::get_tokio_runtime().block_on(async {
            tokio::time::timeout(RECONFIGURE_TEST_TIMEOUT, completion_rx)
                .await
                .unwrap()
                .unwrap()
        });
        assert!(result.confirmed);
        assert_eq!(result.exit_status, Some(1));
        assert_eq!(result.error_message, Some(expected_error));
        assert_eq!(result.stdout_message, None);
    }
}

#[test]
fn background_reconfiguration_validation_and_enqueue_failures_complete_synchronously() {
    for (config, error) in [
        ("load_plugins {", "Deserialization error"),
        (
            "load_plugins clear-defaults=true {}",
            "query scheduled background plugins",
        ),
    ] {
        let (plugin_tx, plugin_rx) = channels::unbounded();
        drop(plugin_rx);
        let session = reconfiguration_session(ThreadSenders {
            context: Some(crate::test_context()),
            to_plugin: Some(SenderWithContext::new(plugin_tx)),
            ..Default::default()
        });
        let (completion_tx, mut completion_rx) = tokio::sync::oneshot::channel();
        reconfigure_all_clients(
            config.into(),
            false,
            Some(NotificationEnd::new(completion_tx)),
            &Arc::new(RwLock::new(SessionState::new())),
            &Arc::new(RwLock::new(Some(session))),
        );
        let result = completion_rx.try_recv().unwrap();
        assert!(result.confirmed);
        assert_eq!(result.exit_status, Some(1));
        assert!(
            result.error_message.as_ref().unwrap().contains(error),
            "{result:?}"
        );
        assert_eq!(result.stdout_message, None);
    }
}

fn reconfiguration_session(senders: ThreadSenders) -> SessionMetaData {
    SessionMetaData {
        final_save: Default::default(),
        shutdown: Default::default(),
        senders,
        data_access: std::sync::Arc::new(yinz_storage::data_access::DataAccess::sqlite(
            std::path::Path::new("/unused"),
        )),
        default_shell: None,
        current_input_modes: HashMap::new(),
        session_configuration: Default::default(),
        effective_layout: Default::default(),
        key_passthrough_clients: HashMap::new(),
        locked_escapes: HashMap::new(),
        input_layers: Default::default(),
        command_palette_restore_modes: HashMap::new(),
        pending_mouse_updates: Vec::new(),
        keyboards: HashMap::new(),
        screen_thread: None,
        pty_thread: None,
        plugin_thread: None,
        web_server: None,
        pty_writer_thread: None,
        background_jobs_thread: None,
        config_file_path: None,
        config_dir: Some(PathBuf::from("/yinz-config")),
    }
}

/// A session with `CLIENT` attached, whose screen channel can be read.
fn keyboard_session() -> (
    SessionMetaData,
    channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
) {
    let (to_screen, screen) = channels::unbounded();
    let mut session = reconfiguration_session(
        ThreadSenders {
            context: Some(crate::test_context()),
            to_screen: Some(SenderWithContext::new(to_screen)),
            ..Default::default()
        }
        .or_sink(),
    );
    session
        .session_configuration
        .set_client_runtime_configuration(CLIENT, Config::default());
    (session, screen)
}

fn configure_keyboard_protocol(session: &mut SessionMetaData, enabled: Option<bool>) {
    let mut config = Config::default();
    config.options.support_kitty_keyboard_protocol = enabled;
    let changes = session.session_configuration.change_saved_config(config);
    session.propagate_configuration_changes(changes, false);
}

/// The capabilities the screen was told since the last call.
fn sent_keyboard_capabilities(
    screen: &channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
) -> Vec<bool> {
    screen
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::SetKeyboardCapability { client_id, kitty } => {
                assert_eq!(client_id, CLIENT);
                Some(kitty)
            },
            _ => None,
        })
        .collect()
}

fn native_selected() -> yinz_types::render_negotiation::Decision {
    use yinz_types::render_negotiation::{Agreement, Decision};
    Decision::Selected(Agreement::default())
}

#[test]
fn keyboard_capability_of_a_native_client_needs_no_report() {
    let (mut session, screen) = keyboard_session();
    session.observe_native_decision(CLIENT, &native_selected());
    assert!(session.keyboard_capability(CLIENT));
    assert_eq!(sent_keyboard_capabilities(&screen), [true]);
}

#[test]
fn keyboard_capability_of_a_native_client_ignores_the_disabled_protocol() {
    let (mut session, screen) = keyboard_session();
    configure_keyboard_protocol(&mut session, Some(false));
    session.observe_native_decision(CLIENT, &native_selected());
    configure_keyboard_protocol(&mut session, None);
    configure_keyboard_protocol(&mut session, Some(false));
    assert!(session.keyboard_capability(CLIENT));
    assert_eq!(sent_keyboard_capabilities(&screen), [true]);
}

#[test]
fn keyboard_capability_follows_the_protocol_setting_over_a_positive_report() {
    let (mut session, screen) = keyboard_session();
    session.report_keyboard_support(CLIENT, true);
    assert_eq!(sent_keyboard_capabilities(&screen), [true]);
    configure_keyboard_protocol(&mut session, Some(false));
    assert!(!session.keyboard_capability(CLIENT));
    assert_eq!(sent_keyboard_capabilities(&screen), [false]);
    // An unrelated change sends nothing, and a report cannot override the setting.
    configure_keyboard_protocol(&mut session, Some(false));
    session.report_keyboard_support(CLIENT, true);
    assert!(sent_keyboard_capabilities(&screen).is_empty());
    configure_keyboard_protocol(&mut session, Some(true));
    assert!(session.keyboard_capability(CLIENT));
    assert_eq!(sent_keyboard_capabilities(&screen), [true]);
}

#[test]
fn keyboard_capability_of_a_silent_client_is_legacy() {
    let (mut session, screen) = keyboard_session();
    configure_keyboard_protocol(&mut session, Some(true));
    assert!(!session.keyboard_capability(CLIENT));
    assert!(sent_keyboard_capabilities(&screen).is_empty());
    session.report_keyboard_support(CLIENT, false);
    assert!(!session.keyboard_capability(CLIENT));
    assert_eq!(sent_keyboard_capabilities(&screen), [false]);
}

#[test]
fn keyboard_capability_returns_to_the_report_after_native_withdrawal() {
    use yinz_types::render_negotiation::Decision;
    for (report, expected) in [(None, false), (Some(false), false), (Some(true), true)] {
        let (mut session, screen) = keyboard_session();
        if let Some(supported) = report {
            session.report_keyboard_support(CLIENT, supported);
        }
        session.observe_native_decision(CLIENT, &native_selected());
        session.observe_native_decision(CLIENT, &Decision::Rejected("used".into()));
        assert!(session.keyboard_capability(CLIENT));
        session.observe_native_decision(CLIENT, &Decision::Withdrawn(3));
        assert_eq!(session.keyboard_capability(CLIENT), expected);
        assert_eq!(sent_keyboard_capabilities(&screen).last(), Some(&expected));
    }
}

#[test]
fn keyboard_capability_is_forgotten_with_the_client() {
    let (mut session, screen) = keyboard_session();
    session.report_keyboard_support(CLIENT, true);
    session.forget_client(CLIENT);
    assert!(!session.keyboard_capability(CLIENT));
    assert!(session.keyboards.is_empty());
    sent_keyboard_capabilities(&screen);
    configure_keyboard_protocol(&mut session, Some(false));
    assert!(sent_keyboard_capabilities(&screen).is_empty());
}

fn normal_mode_keybinds(bindings: &[(&str, Action)]) -> Keybinds {
    let mut keybinds = Keybinds::default();
    let normal = keybinds.0.entry(InputMode::Normal).or_default();
    for (key, action) in bindings {
        normal.insert(
            KeyWithModifier::from_str(key).unwrap(),
            vec![action.clone()],
        );
    }
    keybinds
}

fn new_pane() -> Action {
    Action::NewPane {
        direction: None,
        pane_name: None,
        start_suppressed: false,
    }
}

/// What the server sends every thread when a client's config changes: the client's effective
/// config, with the plugins' default keybinds filled into the slots it leaves free. The screen
/// tests reconfigure under the default configuration, where no plugin has registered defaults,
/// so the merge is only checked here.
#[test]
fn runtime_repository_aliases_resolve_before_replacing_configuration() {
    use yinz_types::input::layout::RunPluginLocation;
    let directory = tempfile::tempdir().unwrap();
    let mut configuration = SessionConfiguration::default();
    let (resolved, changed) = configuration
        .reconfigure_runtime_config(
            &CLIENT,
            "plugins { panel repo=\"tools\" entrypoint=\"plugin.kdl\"; }".into(),
            Some(Path::new("/elsewhere/config.kdl")),
            Some(directory.path()),
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    assert!(changed);
    let resolved = resolved.unwrap();
    let RunPluginLocation::Git(plugin) = &resolved.plugins.aliases["panel"].location else {
        panic!("Git alias")
    };
    assert_eq!(Path::new(&plugin.repo), directory.path().join("tools"));
    let (again, changed) = configuration
        .reconfigure_runtime_config(
            &CLIENT,
            "plugins { panel repo=\"tools\" entrypoint=\"plugin.kdl\"; }".into(),
            None,
            Some(directory.path()),
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    assert!(!changed);
    assert_eq!(again, Some(resolved.clone()));
    // Resolution also validates aliases inherited from the previous configuration.
    let mut invalid = resolved.clone();
    let RunPluginLocation::Git(plugin) =
        &mut invalid.plugins.aliases.get_mut("panel").unwrap().location
    else {
        panic!("Git alias")
    };
    plugin.repo = "ext::invalid".into();
    configuration.set_client_runtime_configuration(CLIENT, invalid.clone());
    assert!(configuration
        .reconfigure_runtime_config(
            &CLIENT,
            "mouse_mode false".into(),
            None,
            Some(directory.path()),
            &yinz_runtime::ConfigSearch::empty()
        )
        .is_err());
    assert_eq!(configuration.get_client_configuration(&CLIENT), invalid);
}

/// A fragment's actions name layouts as the session's config does: from the `layouts` folder
/// of the session's config dir, explicit or discovered.
#[test]
fn a_rejected_theme_fragment_names_the_invalid_setting_just_like_runtime_config() {
    let mut session = SessionConfiguration::default();
    let search = yinz_runtime::ConfigSearch::empty();
    let fragment = r#"default_mode "missing-mode""#;
    let runtime = session
        .reconfigure_runtime_config(&CLIENT, fragment.into(), None, None, &search)
        .unwrap_err();
    let theme = session
        .application_theme_source_with(fragment, None, &search)
        .unwrap_err();
    assert!(theme.to_string().contains("missing-mode"), "{theme:#}");
    assert_eq!(theme.to_string(), runtime.to_string());
}

#[test]
fn runtime_fragment_naming_a_user_layout_resolves_in_the_session_layout_dir() {
    let root = tempfile::tempdir().unwrap();
    let fragment = r#"keybinds { normal { bind "Alt y" { NewTab { layout "dev"; }; }; }; }"#;
    let explicit = root.path().join("explicit");
    std::fs::create_dir_all(explicit.join("layouts")).unwrap();
    std::fs::write(explicit.join("layouts/dev.kdl"), "layout { pane; }\n").unwrap();
    let mut configuration = SessionConfiguration::default();
    let (_, changed) = configuration
        .reconfigure_runtime_config(
            &CLIENT,
            fragment.into(),
            None,
            Some(&explicit),
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    assert!(changed);

    let discovered = root.path().join("home-config");
    std::fs::create_dir_all(discovered.join("layouts")).unwrap();
    std::fs::write(discovered.join("layouts/dev.kdl"), "layout { pane; }\n").unwrap();
    let search = yinz_runtime::ConfigSearch::new(
        Some(discovered),
        root.path().join("missing-xdg"),
        root.path().join("missing-system"),
    );
    let mut configuration = SessionConfiguration::default();
    configuration
        .reconfigure_runtime_config(&CLIENT, fragment.into(), None, None, &search)
        .unwrap();
    // No config dir at all: only builtin layouts are found by name.
    let mut without_dir = SessionConfiguration::default();
    without_dir
        .reconfigure_runtime_config(
            &CLIENT,
            fragment.into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    for (state, missing) in [(&configuration, 0), (&without_dir, 1)] {
        let unresolved = state.get_client_configuration(&CLIENT).unresolved_layouts();
        assert_eq!(unresolved.len(), missing, "{unresolved:?}");
        assert!(unresolved.iter().all(|u| u.layout == Path::new("dev")));
    }
}

#[test]
fn a_config_change_reconfigures_every_thread_with_plugin_default_keybinds() {
    for was_written_to_disk in [false, true] {
        let (to_screen, screen_rx) = channels::unbounded();
        let (to_plugin, plugin_rx) = channels::unbounded();
        let (to_pty, pty_rx) = channels::unbounded();
        let mut session = reconfiguration_session(ThreadSenders {
            context: Some(crate::test_context()),
            to_screen: Some(SenderWithContext::new(to_screen)),
            to_plugin: Some(SenderWithContext::new(to_plugin)),
            to_pty: Some(SenderWithContext::new(to_pty)),
            ..Default::default()
        });
        let saved = Config {
            keybinds: normal_mode_keybinds(&[("Ctrl g", Action::Quit)]),
            ..Default::default()
        };
        let configuration = &mut session.session_configuration;
        configuration.set_saved_configuration(saved.clone());
        configuration.set_client_runtime_configuration(CLIENT, saved.clone());
        // One slot the config already binds, which the config keeps, and one it leaves free.
        configuration.register_plugin_default_keybinds(
            PluginId::new(2),
            normal_mode_keybinds(&[("Ctrl g", Action::NoOp), ("Alt x", new_pane())]),
        );
        let mut reloaded = saved;
        reloaded.options.default_shell = Some(PathBuf::from("/bin/fish"));
        reloaded.options.default_cwd = Some(PathBuf::from("/work"));
        reloaded.options.scrollback_editor = Some(PathBuf::from("/usr/bin/vi"));
        let changes = configuration.change_saved_config(reloaded.clone());
        session.propagate_configuration_changes(changes, was_written_to_disk);

        let effective_keybinds =
            normal_mode_keybinds(&[("Ctrl g", Action::Quit), ("Alt x", new_pane())]);
        let shell = RunCommand {
            command: PathBuf::from("/bin/fish"),
            cwd: Some(PathBuf::from("/work")),
            use_terminal_title: true,
            ..Default::default()
        };
        let screen: Vec<_> = screen_rx.try_iter().map(|(message, _)| message).collect();
        match screen.as_slice() {
            [ScreenInstruction::Reconfigure {
                client_id,
                keybinds,
                config,
            }] => {
                assert_eq!(*client_id, CLIENT);
                assert_eq!(keybinds, &effective_keybinds);
                let mut expected = ScreenConfig::from_config(&reloaded);
                expected.layout_dir = Some(PathBuf::from("/yinz-config/layouts"));
                assert_eq!(config, &expected);
            },
            other => panic!("expected one screen Reconfigure, got {other:?}"),
        }
        let mut plugin = plugin_rx.try_iter().map(|(message, _)| message);
        match plugin.next() {
            Some(PluginInstruction::Reconfigure {
                client_id,
                keybinds,
                default_shell: Some(TerminalAction::RunCommand(default_shell)),
                layout_dir,
                user_plugin_dir,
                was_written_to_disk: reported_written,
                ..
            }) => {
                assert_eq!(client_id, CLIENT);
                assert_eq!(keybinds.as_ref(), Some(&effective_keybinds));
                assert_eq!(default_shell, shell);
                assert_eq!(layout_dir, Some(PathBuf::from("/yinz-config/layouts")));
                assert_eq!(user_plugin_dir, Some(PathBuf::from("/yinz-config/plugins")));
                assert_eq!(reported_written, was_written_to_disk);
            },
            other => panic!("expected a plugin Reconfigure with the new shell, got {other:?}"),
        }
        assert!(matches!(
            plugin.next(),
            Some(PluginInstruction::ReconcileBackgroundPlugins {
                client_id: CLIENT,
                ..
            })
        ));
        if was_written_to_disk {
            match plugin.next() {
                Some(PluginInstruction::DetectPluginConfigChanges(plugins)) => {
                    assert_eq!(plugins, reloaded.plugins)
                },
                other => panic!("expected the plugins to look for config changes, got {other:?}"),
            }
        }
        let rest: Vec<_> = plugin.collect();
        assert!(rest.is_empty(), "unexpected plugin instructions: {rest:?}");
        let pty: Vec<_> = pty_rx.try_iter().map(|(message, _)| message).collect();
        match pty.as_slice() {
            [PtyInstruction::Reconfigure {
                client_id,
                default_editor,
                post_command_discovery_hook: None,
            }] => {
                assert_eq!(*client_id, CLIENT);
                assert_eq!(default_editor, &Some(PathBuf::from("/usr/bin/vi")));
            },
            other => panic!("expected one pty Reconfigure, got {other:?}"),
        }
        assert!(
            matches!(&session.default_shell, Some(TerminalAction::RunCommand(s)) if *s == shell),
            "{:?}",
            session.default_shell
        );

        // A reload that changed no client's config tells no thread anything and keeps the shell.
        session.propagate_configuration_changes(vec![], was_written_to_disk);
        assert!(screen_rx.try_recv().is_err());
        assert!(plugin_rx.try_recv().is_err());
        assert!(pty_rx.try_recv().is_err());
        assert!(session.default_shell.is_some());

        if was_written_to_disk {
            // Exercise the forced writer notification when the runtime already matches
            // the candidate and the saved-config diff would be empty.
            let directory = tempfile::tempdir().unwrap();
            session.config_dir = Some(directory.path().to_path_buf());
            let fragment = "mouse_mode false".to_owned();
            let (config, changed) = session
                .session_configuration
                .reconfigure_runtime_config(
                    &CLIENT,
                    fragment.clone(),
                    None,
                    Some(directory.path()),
                    &yinz_runtime::ConfigSearch::empty(),
                )
                .unwrap();
            assert!(changed);
            let source = session
                .session_configuration
                .application_theme_source_with(
                    &fragment,
                    session.config_dir.as_deref(),
                    &session.config_search().unwrap(),
                )
                .unwrap();
            let save = PendingSave {
                writer_tabs: WriterTabs::default(),
                client: CLIENT,
                candidate: config.unwrap(),
                force_writer: changed,
                changed,
                source,
                staged: session.session_configuration.clone(),
                apply_on_failure: false,
            };
            let (definitions, _) = Config::runner_fragment(&fragment).unwrap();
            let disk = session.disk_source();
            let session = Arc::new(RwLock::new(Some(session)));
            let written = write_managed_config_fragment(&session, &fragment)
                .unwrap()
                .map(|_| disk.observe());
            with_session_mut(&session, |session| {
                update_new_saved_config(session, save, definitions, SaveScope::Settings, written)
            })
            .unwrap()
            .unwrap()
            .unwrap();
            assert!(screen_rx.try_iter().any(|(message, _)| matches!(
                message,
                ScreenInstruction::Reconfigure { client_id, .. } if client_id == CLIENT
            )));
            assert!(plugin_rx.try_iter().any(|(message, _)| matches!(
                message,
                PluginInstruction::DetectPluginConfigChanges(_)
            )));
        }
    }
}

#[test]
fn reconfigure_resolves_layout_overrides_and_resets_from_the_active_config_directory() {
    let (to_screen, screen_rx) = channels::unbounded();
    let (to_plugin, plugin_rx) = channels::unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_context()),
        to_screen: Some(SenderWithContext::new(to_screen)),
        to_plugin: Some(SenderWithContext::new(to_plugin)),
        ..Default::default()
    }
    .or_sink();
    let cwd = std::env::current_dir().unwrap();
    for (configured, config_dir, expected) in [
        (
            Some("/explicit-layouts"),
            "/active-config",
            PathBuf::from("/explicit-layouts"),
        ),
        (
            None,
            "/active-config",
            PathBuf::from("/active-config/layouts"),
        ),
        (
            Some("custom/../layouts"),
            "/active-config",
            cwd.join("custom/../layouts"),
        ),
        (
            None,
            "relative/./config",
            cwd.join("relative/./config/layouts"),
        ),
    ] {
        let mut config = Config::default();
        config.options.layout_dir = configured.map(PathBuf::from);
        senders.reconfigure_threads(
            vec![(CLIENT, config)],
            Some(Path::new(config_dir)),
            None,
            false,
        );
        let screen_layout_dir = screen_rx.try_iter().find_map(|(message, _)| match message {
            ScreenInstruction::Reconfigure { config, .. } => Some(config.layout_dir),
            _ => None,
        });
        let plugin_layout_dir = plugin_rx.try_iter().find_map(|(message, _)| match message {
            PluginInstruction::Reconfigure { layout_dir, .. } => Some(layout_dir),
            _ => None,
        });
        assert!(expected.is_absolute());
        let expected = Some(Some(expected));
        assert_eq!(screen_layout_dir, expected);
        assert_eq!(plugin_layout_dir, expected);
    }
}

#[test]
fn session_handoff_loads_custom_layout_from_relative_directories() {
    use yinz_types::data::{LayoutInfo, SessionConnection};
    use yinz_types::input::cli_assets::CliAssets;

    let cwd = std::env::current_dir().unwrap();
    let root = tempfile::tempdir_in(&cwd).unwrap();
    let relative_root = root.path().strip_prefix(&cwd).unwrap();
    let config_dir = relative_root.join("config");
    let explicit_dir = relative_root.join("custom-layouts");
    for configured in [None, Some(explicit_dir)] {
        let layout_dir =
            yinz_runtime::home::layout_dir_for(configured.clone(), Some(config_dir.clone()))
                .unwrap();
        std::fs::create_dir_all(&layout_dir).unwrap();
        std::fs::write(
            layout_dir.join("custom.kdl"),
            "layout { tab name=\"Custom handoff tab\" { pane; }; }",
        )
        .unwrap();
        let mut connection = SessionConnection {
            layout: Some(LayoutInfo::File("custom".into(), Default::default())),
            ..Default::default()
        };
        connection.apply_layout_dir(&layout_dir);
        let (_, layout) = yinz_config::cli_assets::load_config_and_layout(
            &CliAssets {
                config_dir: Some(config_dir.clone()),
                configuration_options: Some(Options {
                    layout_dir: configured,
                    ..Default::default()
                }),
                layout: connection.layout,
                ..Default::default()
            },
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(layout.tabs.len(), 1);
        assert_eq!(layout.tabs[0].0.as_deref(), Some("Custom handoff tab"));
    }
}

#[test]
fn stale_client_rebinding_preserves_session_background_reconciliation() {
    let mut configuration = SessionConfiguration::default();
    let other = ClientId::new(2);
    let saved = Config::from_kdl("load_plugins { \"yinz:tab-bar\"; }", None).unwrap();
    configuration.set_saved_configuration(saved.clone());
    configuration.set_client_runtime_configuration(CLIENT, saved.clone());
    configuration.set_client_runtime_configuration(other, saved);
    let (to_plugin, plugin_rx) = channels::unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_context()),
        to_plugin: Some(SenderWithContext::new(to_plugin)),
        ..Default::default()
    }
    .or_sink();
    for (fragment, action) in [
        ("load_plugins { \"yinz:status-bar\"; }", Action::Quit),
        ("load_plugins clear-defaults=true {}", Action::NoOp),
    ] {
        let (current, changed) = configuration
            .reconfigure_runtime_config(
                &CLIENT,
                fragment.into(),
                None,
                None,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
        assert!(changed);
        let current = current.unwrap().background_plugins;
        let (rebound, changed) = configuration.rebind_keys(
            &other,
            vec![(
                InputMode::Normal,
                KeyWithModifier::from_str("Ctrl g").unwrap(),
                vec![action],
            )],
            vec![],
        );
        assert!(changed);
        let rebound = rebound.unwrap();
        assert_eq!(rebound.background_plugins, current);
        senders.reconfigure_threads(vec![(other, rebound)], None, None, false);
        let reconciliations: Vec<_> = plugin_rx
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::ReconcileBackgroundPlugins { plugins, client_id } => {
                    Some((client_id, plugins))
                },
                _ => None,
            })
            .collect();
        assert_eq!(reconciliations, vec![(other, current)]);
    }
}

#[test]
fn background_declarations_are_session_wide_and_preserve_kdl_merge_rules() {
    let mut configuration = SessionConfiguration::default();
    let other = ClientId::new(2);
    configuration.set_client_runtime_configuration(other, Config::default());
    let apply = |configuration: &mut SessionConfiguration, client, fragment: &str| {
        configuration
            .reconfigure_runtime_config(
                &client,
                fragment.into(),
                None,
                None,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
    };
    apply(
        &mut configuration,
        CLIENT,
        "load_plugins { \"yinz:tab-bar\"; }",
    );
    let first = configuration
        .get_client_configuration(&other)
        .background_plugins;
    assert_eq!(first.len(), 1);
    apply(&mut configuration, other, "mouse_mode false");
    assert_eq!(
        configuration
            .get_client_configuration(&CLIENT)
            .background_plugins,
        first
    );
    apply(
        &mut configuration,
        other,
        "load_plugins { \"yinz:status-bar\"; }",
    );
    assert_eq!(
        configuration
            .get_client_configuration(&CLIENT)
            .background_plugins
            .len(),
        2
    );
    apply(
        &mut configuration,
        CLIENT,
        "load_plugins clear-defaults=true { \"yinz:compact-bar\"; }",
    );
    assert_eq!(
        configuration
            .get_client_configuration(&other)
            .background_plugins
            .len(),
        1
    );
    assert!(configuration
        .reconfigure_runtime_config(
            &CLIENT,
            "load_plugins {".into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty()
        )
        .is_err());
    for invalid in [
        "load_plugins { missing-alias; }",
        "load_plugins { \"yinz:missing-builtin\"; }",
    ] {
        let before = configuration.get_client_configuration(&CLIENT);
        assert!(configuration
            .reconfigure_runtime_config(
                &CLIENT,
                invalid.into(),
                None,
                None,
                &yinz_runtime::ConfigSearch::empty()
            )
            .is_err());
        assert_eq!(configuration.get_client_configuration(&CLIENT), before);
    }
}

#[test]
fn unsaved_background_aliases_survive_attachment_and_staged_reconfiguration() {
    let saved = Config::default();
    let other = ClientId::new(2);
    let mut configuration = SessionConfiguration::default();
    configuration.set_saved_configuration(saved.clone());
    configuration.set_client_runtime_configuration(CLIENT, saved.clone());
    configuration
        .reconfigure_runtime_config(
            &CLIENT,
            "plugins { background location=\"yinz:compact-bar\"; }\nload_plugins { background; }"
                .into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    configuration.set_client_runtime_configuration(other, saved);
    let expected = configuration.get_client_configuration(&CLIENT);
    for client in [other, CLIENT] {
        let (updated, changed) = configuration
            .reconfigure_runtime_config(
                &client,
                "mouse_mode false".into(),
                None,
                None,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
        assert!(changed);
        let updated = updated.unwrap();
        assert_eq!(updated.background_plugins, expected.background_plugins);
        assert_eq!(updated.plugins, expected.plugins);
    }
    // The all-client command stages successive updates on one cloned session.
    for clients in [[CLIENT, other], [other, CLIENT]] {
        let mut staged = configuration.clone();
        for client in clients {
            let (_, changed) = staged
                .reconfigure_runtime_config(
                    &client,
                    "pane_frames false".into(),
                    None,
                    None,
                    &yinz_runtime::ConfigSearch::empty(),
                )
                .unwrap();
            assert!(changed);
        }
        for client in clients {
            assert_eq!(
                staged.get_client_configuration(&client).background_plugins,
                expected.background_plugins
            );
        }
    }
    for invalid in [
        "plugins { background location=\"yinz:missing-builtin\"; }",
        "load_plugins clear-defaults=true { missing-alias; }",
    ] {
        let before = [CLIENT, other].map(|id| configuration.get_client_configuration(&id));
        assert!(configuration
            .reconfigure_runtime_config(
                &other,
                invalid.into(),
                None,
                None,
                &yinz_runtime::ConfigSearch::empty()
            )
            .is_err());
        assert_eq!(
            [CLIENT, other].map(|id| configuration.get_client_configuration(&id)),
            before
        );
    }
}

/// The session's background aliases replace a client's own, which can leave two of its entries
/// for one plugin. A live update must still be able to carry that configuration.
#[test]
fn plugin_text_sizes_that_conflict_through_a_shared_alias_survive_the_update_inventory() {
    use yinz_config::{config::PluginTextSize, kdl::plugin_text_sizes::resolve};
    let parse = |text: &str| Config::from_kdl(text, None).unwrap();
    let mut configuration = SessionConfiguration::default();
    configuration.set_saved_configuration(Config::default());
    configuration.set_client_runtime_configuration(CLIENT, Config::default());
    configuration
        .reconfigure_runtime_config(
            &CLIENT,
            "plugins { panel location=\"yinz:compact-bar\"; }\nload_plugins { panel; }".into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    let attached = parse(
        r#"plugins { panel location="yinz:strider"; }
        plugin_text_sizes { panel "compact"; "yinz:compact-bar" "normal"; }"#,
    );
    let resolved = |config: &Config| resolve(&config.plugin_text_sizes, &config.plugins, []);
    assert!(resolved(&attached).warnings.is_empty());
    let other = ClientId::new(2);
    configuration.set_client_runtime_configuration(other, attached.clone());

    let carried = configuration.get_client_configuration(&other);
    let conflict = resolved(&carried);
    assert_eq!(conflict.warnings.len(), 1);
    assert_eq!(
        conflict.sizes.into_values().collect::<Vec<_>>(),
        [PluginTextSize::NORMAL]
    );
    let decoded = parse(&carried.to_string(false).unwrap());
    assert_eq!(decoded.plugin_text_sizes, attached.plugin_text_sizes);
    assert_eq!(resolved(&decoded), resolved(&carried));
}

#[test]
fn background_aliases_keep_overrides_when_rebinding_and_reset_on_saved_replacement() {
    let saved = Config::from_kdl(
        r#"
            plugins {
                background location="file:saved/plugin.kdl"
                unrelated location="file:saved-only/plugin.kdl"
            }
            load_plugins { background; }
        "#,
        None,
    )
    .unwrap();
    let other = ClientId::new(2);
    let mut configuration = SessionConfiguration::default();
    configuration.set_saved_configuration(saved.clone());
    configuration.set_client_runtime_configuration(CLIENT, saved.clone());
    configuration
        .reconfigure_runtime_config(
            &CLIENT,
            r#"
                plugins {
                    background location="yinz:compact-bar" {
                        cwd "/alias cwd"
                        inherited "alias value"
                        override "alias value"
                    }
                    unrelated location="file:first-client/plugin.kdl"
                }
                load_plugins clear-defaults=true {
                    background {
                        cwd "/declaration cwd"
                        override "declaration value"
                    }
                }
            "#
            .into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    // The attached client's saved alias is stale; its unrelated alias remains its own.
    configuration.set_client_runtime_configuration(other, saved.clone());
    let expected = configuration.get_client_configuration(&CLIENT);
    for client in [CLIENT, other] {
        let (rebound, changed) = configuration.rebind_keys(
            &client,
            vec![(
                InputMode::Normal,
                KeyWithModifier::from_str("Ctrl g").unwrap(),
                vec![Action::Quit],
            )],
            vec![],
        );
        assert!(changed);
        let rebound = rebound.unwrap();
        let reloaded =
            Config::from_kdl(&rebound.to_string(false).unwrap(), Some(saved.clone())).unwrap();
        assert_eq!(reloaded.background_plugins, expected.background_plugins);
        assert!(reloaded.background_plugins_cleared);
        assert_eq!(
            reloaded.plugins.aliases["background"],
            expected.plugins.aliases["background"]
        );
        assert_eq!(
            reloaded.plugins.aliases["unrelated"],
            if client == CLIENT { &expected } else { &saved }
                .plugins
                .aliases["unrelated"]
        );
        let mut declaration = reloaded.background_plugins.first().unwrap().clone();
        assert!(matches!(declaration, RunPluginOrAlias::Alias(_)));
        declaration.populate_run_plugin_if_needed(&reloaded.plugins);
        let run = declaration.get_run_plugin().unwrap();
        assert_eq!(run.location.display(), "yinz:compact-bar");
        assert_eq!(run.initial_cwd, Some(PathBuf::from("/declaration cwd")));
        assert_eq!(run.configuration.inner()["inherited"], "alias value");
        assert_eq!(run.configuration.inner()["override"], "declaration value");
    }
    assert_eq!(configuration.change_saved_config(saved.clone()).len(), 2);
    for client in [CLIENT, other] {
        assert_eq!(configuration.get_client_configuration(&client), saved);
    }
    // Initialization also captures required aliases, even over a differing client config.
    configuration.set_saved_configuration(expected.clone());
    let current = configuration.get_client_configuration(&other);
    assert_eq!(current.background_plugins, expected.background_plugins);
    assert_eq!(
        current.background_plugins_cleared,
        expected.background_plugins_cleared
    );
    assert_eq!(
        current.plugins.aliases["background"],
        expected.plugins.aliases["background"]
    );
    assert_eq!(
        current.plugins.aliases["unrelated"],
        saved.plugins.aliases["unrelated"]
    );
}

#[test]
fn unsaved_background_clear_survives_attachment_keybinding_save_and_default_reload() {
    let saved = Config::from_default_assets().unwrap();
    assert!(!saved.background_plugins.is_empty());
    let other = ClientId::new(2);
    let mut configuration = SessionConfiguration::default();
    configuration.set_saved_configuration(saved.clone());
    configuration.set_client_runtime_configuration(CLIENT, saved.clone());
    configuration
        .reconfigure_runtime_config(
            &CLIENT,
            "load_plugins clear-defaults=true {}".into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    configuration.set_client_runtime_configuration(other, saved.clone());
    let (rebound, changed) = configuration.rebind_keys(
        &other,
        vec![(
            InputMode::Normal,
            KeyWithModifier::from_str("Ctrl g").unwrap(),
            vec![Action::Quit],
        )],
        vec![],
    );
    assert!(changed);
    let rebound = rebound.unwrap();
    assert!(rebound.background_plugins.is_empty());
    assert!(rebound.background_plugins_cleared);
    let reloaded = Config::from_kdl(&rebound.to_string(false).unwrap(), Some(saved)).unwrap();
    assert!(reloaded.background_plugins_cleared);
    assert!(reloaded.background_plugins.is_empty());
}

#[test]
fn theme_save_escapes_names_preserves_other_settings_and_stages_until_written() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.kdl");
    std::fs::write(&main, "mouse_mode false\n").unwrap();
    let overlay = dir.path().join("config.d");
    Config::write_managed_fragment(&overlay, "pane_frames false\n").unwrap();
    let name = "custom \"quoted\" \\ theme";
    let mut config = Config::from_kdl("mouse_mode false\npane_frames false\n", None).unwrap();
    config.themes.insert(
        name.into(),
        yinz_config::theme::Theme {
            terminal: None,
            palette: Default::default(),
            sourced_from_external_file: true,
        },
    );
    let mut configuration = SessionConfiguration::default();
    configuration.set_client_runtime_configuration(CLIENT, config.clone());
    let saved = save_palette_theme(
        &configuration,
        CLIENT,
        name,
        Some(&main),
        Some(dir.path()),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(configuration.get_client_configuration(&CLIENT), config);
    assert_eq!(saved.options.theme.as_deref(), Some(name));
    assert_eq!(saved.options.theme_dark, None);
    assert_eq!(saved.options.theme_light, None);
    assert_eq!(saved.options.mouse_mode, Some(false));
    assert_eq!(std::fs::read_to_string(main).unwrap(), "mouse_mode false\n");
    let text = std::fs::read_to_string(overlay.join("yinz-managed.kdl")).unwrap();
    let loaded = Config::from_kdl(&text, Some(config)).unwrap();
    assert_eq!(loaded.options, saved.options);
    assert!(text.contains("pane_frames false"));
    assert!(!text.contains("keybinds"));
    assert!(!text.contains("themes {"));
}

#[test]
fn theme_save_preserves_configured_variants_after_reload() {
    for variants in [
        "",
        "theme_dark \"nightfox\"\n",
        "theme_light \"dayfox\"\n",
        "theme_dark \"nightfox\"\ntheme_light \"dayfox\"\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let themes = Config::from_kdl(
            include_str!("../../../yinz-config/assets/themes/dracula.kdl"),
            None,
        )
        .unwrap();
        let config = Config::from_kdl(variants, Some(themes)).unwrap();
        let mut configuration = SessionConfiguration::default();
        configuration.set_client_runtime_configuration(CLIENT, config.clone());
        let saved = save_palette_theme(
            &configuration,
            CLIENT,
            "dracula",
            None,
            Some(dir.path()),
            &Default::default(),
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("config.d/yinz-managed.kdl")).unwrap();
        let loaded = Config::from_kdl(&text, Some(config.clone())).unwrap();
        assert_eq!(loaded.options, saved.options);
        assert_eq!(loaded.options.theme.as_deref(), Some("dracula"));
        assert_eq!(
            loaded.options.theme_dark.as_deref(),
            config.options.theme_dark.as_ref().map(|_| "dracula")
        );
        assert_eq!(
            loaded.options.theme_light.as_deref(),
            config.options.theme_light.as_ref().map(|_| "dracula")
        );
    }
}

#[test]
fn theme_save_rejects_stale_names_and_write_failure_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.themes.insert(
        "custom".into(),
        yinz_config::theme::Theme {
            terminal: None,
            palette: Default::default(),
            sourced_from_external_file: false,
        },
    );
    let mut configuration = SessionConfiguration::default();
    configuration.set_client_runtime_configuration(CLIENT, config.clone());
    assert!(save_palette_theme(
        &configuration,
        CLIENT,
        "stale",
        None,
        Some(dir.path()),
        &Default::default()
    )
    .is_err());
    assert!(save_palette_theme(
        &configuration,
        CLIENT,
        "custom",
        None,
        Some(dir.path()),
        &std::sync::atomic::AtomicBool::new(true)
    )
    .is_err());
    assert!(!dir.path().join("config.d").exists());
    std::fs::write(dir.path().join("config.d"), "not a directory").unwrap();
    assert!(save_palette_theme(
        &configuration,
        CLIENT,
        "custom",
        None,
        Some(dir.path()),
        &Default::default()
    )
    .is_err());
    assert_eq!(configuration.get_client_configuration(&CLIENT), config);
}

#[test]
fn detached_runtime_changes_accumulate_without_client_entries() {
    let mut configuration = SessionConfiguration::default();
    configuration
        .reconfigure_runtime_config(
            &ClientId::NONE,
            "mouse_mode false".into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    for key in ["Ctrl g", "Ctrl h"] {
        let (_, changed) = configuration.rebind_keys(
            &ClientId::NONE,
            vec![(InputMode::Normal, key.parse().unwrap(), vec![Action::NoOp])],
            vec![],
        );
        assert!(changed);
    }
    let (config, changed) = configuration
        .reconfigure_runtime_config(
            &ClientId::NONE,
            "pane_frames false".into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    assert!(changed);
    let config = config.unwrap();
    assert_eq!(config.options.mouse_mode, Some(false));
    assert_eq!(config.options.pane_frames, Some(false));
    assert_eq!(
        config.keybinds,
        normal_mode_keybinds(&[("Ctrl g", Action::NoOp), ("Ctrl h", Action::NoOp)])
    );
    assert_eq!(
        configuration.get_client_keybinds(&ClientId::NONE),
        &config.keybinds
    );
    assert!(configuration.runtime_config.is_empty());
    assert!(configuration.editor_effective.is_empty());
    assert!(configuration.effective_keybinds.is_empty());
    assert_eq!(
        configuration.get_client_configuration(&CLIENT),
        Config::default()
    );
}

#[test]
fn saved_configuration_resets_detached_overrides_even_if_disk_is_unchanged() {
    for disk_changed in [false, true] {
        let mut configuration = SessionConfiguration::default();
        configuration
            .reconfigure_runtime_config(
                &ClientId::NONE,
                "mouse_mode false".into(),
                None,
                None,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
        let mut saved = Config::default();
        if disk_changed {
            saved.options.pane_frames = Some(false);
        }
        let changes = configuration.change_saved_config(saved.clone());
        assert_eq!(changes, vec![(ClientId::NONE, saved.clone())]);
        assert_eq!(
            configuration.get_client_configuration(&ClientId::NONE),
            saved
        );
        assert!(configuration.detached_runtime_config.is_none());
        assert!(configuration.change_saved_config(saved).is_empty());
    }
}

#[test]
fn the_last_client_leaves_a_baseline_without_leaving_its_identity() {
    let mut configuration = SessionConfiguration::default();
    let mut runtime = Config::default();
    runtime.options.mouse_mode = Some(false);
    configuration.set_client_runtime_configuration(CLIENT, runtime.clone());
    configuration.remove_client(CLIENT);
    assert!(configuration.runtime_config.is_empty());
    assert_eq!(
        configuration.get_client_configuration(&ClientId::NONE),
        runtime
    );
    assert_eq!(
        configuration.get_client_configuration(&CLIENT),
        Config::default()
    );
    configuration.set_client_runtime_configuration(ClientId::new(2), Config::default());
    configuration.remove_client(ClientId::new(2));
    assert_eq!(
        configuration.get_client_configuration(&ClientId::NONE),
        Config::default()
    );
}

/// Saved key rebindings: written as per-binding edits to `config.d/yinz-managed.kdl` over the
/// first-run bootstrap `config.kdl`, which is never rewritten.
mod rebind_saves {
    use super::*;

    #[path = "layout_bindings.rs"]
    mod layout_bindings;

    use yinz_config::config::{FIRST_RUN_CONFIG, MANAGED_CONFIG_FILE_NAME};

    type PluginReconfigure = (ClientId, Option<Keybinds>, bool);
    type WriteFailure = (Option<PathBuf>, Option<String>);

    struct Fixture {
        dir: yinz_test_support::SyncedFixture,
        session: Arc<RwLock<Option<SessionMetaData>>>,
        state: Arc<RwLock<SessionState>>,
        screen: channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
        plugin: channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
        pty: channels::Receiver<(PtyInstruction, yinz_types::diagnostics::ErrorContext)>,
    }

    impl Fixture {
        /// A session over a first-run config directory, with `attached` clients attached.
        fn new(attached: &[ClientId]) -> Self {
            // The saves of one test sync many files.
            let dir = yinz_test_support::SyncedFixture::new().unwrap();
            std::fs::write(dir.path().join("config.kdl"), FIRST_RUN_CONFIG).unwrap();
            let (to_screen, screen) = channels::unbounded();
            let (to_plugin, plugin) = channels::unbounded();
            let (to_pty, pty) = channels::unbounded();
            let mut session = reconfiguration_session(
                ThreadSenders {
                    context: Some(crate::test_context()),
                    to_screen: Some(SenderWithContext::new(to_screen)),
                    to_plugin: Some(SenderWithContext::new(to_plugin)),
                    to_pty: Some(SenderWithContext::new(to_pty)),
                    ..Default::default()
                }
                .or_sink(),
            );
            session.config_dir = Some(dir.path().to_path_buf());
            let saved = Self::load(&dir);
            session
                .session_configuration
                .set_saved_configuration(saved.clone());
            let mut state = SessionState::new();
            for client in attached {
                state.clients.insert(*client);
                state.interactive_clients.insert(*client);
                session
                    .session_configuration
                    .set_client_runtime_configuration(*client, saved.clone());
            }
            Fixture {
                dir,
                session: Arc::new(RwLock::new(Some(session))),
                state: Arc::new(RwLock::new(state)),
                screen,
                plugin,
                pty,
            }
        }

        /// What the config watcher loads after a write.
        fn load(dir: &yinz_test_support::SyncedFixture) -> Config {
            Config::load(
                Some(&dir.path().join("config.kdl")),
                Some(dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap()
        }

        fn reload(&self) -> Config {
            Self::load(&self.dir)
        }

        fn managed(&self) -> PathBuf {
            self.dir
                .path()
                .join("config.d")
                .join(MANAGED_CONFIG_FILE_NAME)
        }

        fn with<R>(&self, f: impl FnOnce(&mut SessionMetaData) -> R) -> R {
            with_session_mut(&self.session, f).unwrap().unwrap()
        }

        fn client_config(&self, client: ClientId) -> Config {
            self.with(|session| {
                session
                    .session_configuration
                    .get_client_configuration(&client)
            })
        }

        fn rebind(
            &self,
            client: ClientId,
            rebind: Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
            unbind: Vec<(InputMode, KeyWithModifier)>,
            save: bool,
        ) -> Result<()> {
            rebind_client_keys(client, rebind, unbind, save, &self.state, &self.session)
        }

        fn screen_reconfigures(&self) -> Vec<(ClientId, Keybinds)> {
            self.screen
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    ScreenInstruction::Reconfigure {
                        client_id,
                        keybinds,
                        ..
                    } => Some((client_id, keybinds)),
                    _ => None,
                })
                .collect()
        }

        /// The plugin `Reconfigure`s (client, keybinds, written to disk) and write failures.
        fn plugin_messages(&self) -> (Vec<PluginReconfigure>, Vec<WriteFailure>) {
            let mut reconfigures = vec![];
            let mut failures = vec![];
            for (instruction, _) in self.plugin.try_iter() {
                match instruction {
                    PluginInstruction::Reconfigure {
                        client_id,
                        keybinds,
                        was_written_to_disk,
                        ..
                    } => reconfigures.push((client_id, keybinds, was_written_to_disk)),
                    PluginInstruction::FailedToWriteConfigToDisk { file_path, reason } => {
                        failures.push((file_path, reason))
                    },
                    _ => {},
                }
            }
            (reconfigures, failures)
        }

        fn drain(&self) {
            while self.screen.try_recv().is_ok() {}
            while self.plugin.try_recv().is_ok() {}
            while self.pty.try_recv().is_ok() {}
        }
    }

    const A: &str = "plugin_runners { demo \"A\"; sibling \"S\"; }";
    const B: &str = "plugin_runners { demo \"B\"; }";

    impl Fixture {
        fn dirs(&self) -> ConfigWatchDirs {
            ConfigWatchDirs::Session {
                config_dir: Some(self.dir.path().into()),
                search: Default::default(),
            }
        }

        fn seed(&self, primary: &str) -> DiskConfigObservation {
            let path = self.dir.path().join("config.kdl");
            std::fs::write(&path, primary).unwrap();
            let config = self.dirs().observe(Some(&path)).unwrap().resolved;
            self.with(|session| {
                session.config_file_path = Some(path.clone());
                let state = &mut session.session_configuration;
                let seed = state
                    .initialize_config(config.clone(), self.dirs(), Some(&path))
                    .unwrap();
                for id in self.state.read().unwrap().interactive_client_ids() {
                    session.senders.session.register_attachment(id);
                    state.set_client_runtime_configuration(id, config.clone());
                }
                seed
            })
        }

        fn messages(&self) -> Vec<PluginInstruction> {
            self.plugin.try_iter().map(|(i, _)| i).collect()
        }
        fn silent(&self) {
            assert!(self.messages().is_empty());
            assert!(self.screen.is_empty() && self.pty.is_empty());
        }
        fn apply(&self, id: ClientId, fragment: &str, save: bool, all: bool) -> Result<()> {
            if !all {
                return reconfigure_client(id, fragment.into(), save, &self.state, &self.session)
                    .map(|_| ());
            }
            let (tx, mut rx) = tokio::sync::oneshot::channel();
            reconfigure_all_clients(
                fragment.into(),
                save,
                Some(NotificationEnd::new(tx)),
                &self.state,
                &self.session,
            );
            let completion = rx.try_recv().unwrap();
            if let Some(error) = completion.error_message {
                assert_eq!(completion.exit_status, Some(1));
                bail!("{error}");
            }
            assert_eq!(completion.exit_status, None);
            Ok(())
        }
        fn observe_save(
            &self,
            previous: DiskConfigObservation,
        ) -> yinz_config::config::DiskConfigChange {
            let change = self.observe_change(previous, |config| {
                bound(&config.keybinds, InputMode::Normal, "Ctrl Alt y") == Some(vec![Action::Quit])
            });
            assert!(change.requires_live_reload);
            change
        }
        fn observe_change(
            &self,
            previous: DiskConfigObservation,
            matches: impl Fn(&Config) -> bool,
        ) -> yinz_config::config::DiskConfigChange {
            let changes = yinz_test_support::Watched::new(None);
            let received = changes.clone();
            let main = self.dir.path().join("config.kdl");
            let dirs = self.dirs();
            let runtime = global_async_runtime::get_tokio_runtime();
            let task = runtime.spawn(dirs.watch_seeded(main, Some(previous), move |change| {
                *received.lock() = Some(change);
                async { DiskConfigDelivery::Accepted }
            }));
            let change =
                changes.wait_until("settled managed change", Duration::from_secs(15), |c| {
                    c.as_ref().filter(|c| matches(&c.config)).cloned()
                });
            task.abort();
            assert!(runtime.block_on(task).unwrap_err().is_cancelled());
            change
        }
        fn inventory(&self) -> Config {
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
            let result = crate::update::handle(request, CLIENT, &self.state, &self.session)
                .result
                .unwrap();
            let inventory: Inventory = serde_json::from_value(result).unwrap();
            let config = Config::from_kdl(inventory.configuration.as_str().unwrap(), None).unwrap();
            for client in inventory.clients {
                assert_eq!(
                    Config::from_kdl(&client.configuration, None)
                        .unwrap()
                        .plugin_runners,
                    config.plugin_runners
                );
            }
            config
        }
    }

    fn disk(config: Config) -> yinz_config::config::DiskConfigChange {
        yinz_config::config::DiskConfigChange {
            read_started: std::time::Instant::now(),
            main_revision: Default::default(),
            config,
            requires_live_reload: true,
            unchanged_managed_revision: None,
        }
    }

    #[test]
    fn plugin_runners_watcher_delivers_new_alias_directory() {
        use PluginInstruction::*;

        for pending_editor in [false, true] {
            let f = Fixture::new(&[CLIENT]);
            let root = f.dir.path().canonicalize().unwrap();
            let main = root.join("config.kdl");
            let old = root.join("old");
            let new = root.join("new");
            std::fs::create_dir(&old).unwrap();
            std::fs::create_dir(&new).unwrap();
            let text = |runner: &str, cwd: &Path| {
                format!(
                    r#"{runner}
plugins {{ tool location="yinz:strider" {{ cwd {cwd:?}; }}; }}
overlay_tab_plugins {{ tool; }}"#
                )
            };
            let mut seed = f.seed(&text(A, &old));
            if pending_editor {
                f.rebind(
                    CLIENT,
                    vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
                    vec![],
                    true,
                )
                .unwrap();
                seed = f.dirs().observe(Some(&main)).unwrap();
                f.with(|s| {
                    assert!(s
                        .session_configuration
                        .pending_editor_reload
                        .as_ref()
                        .unwrap()
                        .same_settings(&seed.resolved))
                });
                f.drain();
            }
            std::fs::write(&main, text(B, &new)).unwrap();
            let change = f.observe_change(seed.clone(), |c| {
                c.plugin_runners["demo"].program == "B" && alias_cwd(c, "tool") == Some(&new)
            });
            assert!(change.requires_live_reload);
            assert_eq!(seed.resolved.plugins, change.config.plugins);
            assert!(seed.resolved.client_settings_changed(&change.config));
            let check = |config: &Config| {
                assert_eq!(alias_cwd(config, "tool"), Some(new.as_path()));
                assert_eq!(
                    config.resolved_overlay_tab_plugins().unwrap()[0]
                        .initial_cwd
                        .as_ref(),
                    Some(&new)
                );
            };
            for first in [true, false] {
                assert_eq!(
                    handle_disk_change(&f.session, change.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                if first {
                    let ScreenInstruction::Reconfigure {
                        client_id: CLIENT,
                        config,
                        ..
                    } = f.screen.try_recv().unwrap().0
                    else {
                        panic!("expected a new overlay directory")
                    };
                    assert_eq!(
                        config.overlay_tab_plugins[0].initial_cwd.as_ref(),
                        Some(&new)
                    );
                    assert_eq!(
                        config.plugin_aliases.aliases["tool"].initial_cwd.as_ref(),
                        Some(&new)
                    );
                    assert!(matches!(f.messages().as_slice(), [
                        ReplacePluginRunners(table),
                        Reconfigure { client_id: CLIENT, plugin_aliases, was_written_to_disk: true, .. },
                        ReconcileBackgroundPlugins { .. },
                        DetectPluginConfigChanges(detected)
                    ] if table == &change.config.plugin_runners
                        && plugin_aliases.aliases["tool"].initial_cwd.as_ref() == Some(&new)
                        && detected.aliases["tool"].initial_cwd.as_ref() == Some(&new)));
                    assert_eq!(f.pty.try_iter().count(), 1);
                }
                check(&f.client_config(CLIENT));
                check(&f.inventory());
                f.with(|s| {
                    let state = &s.session_configuration;
                    assert!(state.pending_editor_reload.is_none());
                    check(&state.saved_config);
                    check(&state.thread_config);
                    check(state.disk_view.as_ref().unwrap());
                });
                f.silent();
            }
            // With the same directory, only the registry and write event change.
            let seed = f.dirs().observe(Some(&main)).unwrap();
            std::fs::write(&main, text(A, &new)).unwrap();
            let pure = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "A");
            assert_eq!(
                handle_disk_change(&f.session, pure).unwrap(),
                DiskConfigDelivery::Accepted
            );
            assert!(
                matches!(f.messages().as_slice(), [ReplacePluginRunners(table), ConfigWritten(ClientId::NONE)] if table["demo"].program == "A")
            );
            check(&f.client_config(CLIENT));
            f.silent();
        }
    }

    #[test]
    fn plugin_runners_queued_binding_echo_after_successful_save() {
        use PluginInstruction::*;

        let f = Fixture::new(&[CLIENT]);
        let overlay = f.dir.path().join("config.d");
        Config::write_managed_fragment(&overlay, A).unwrap();
        let seed = f.seed("");
        f.rebind(
            CLIENT,
            vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
            vec![],
            true,
        )
        .unwrap();
        f.drain();
        f.apply(CLIENT, r#"plugin_runners { sibling "R"; }"#, false, false)
            .unwrap();
        assert!(
            matches!(f.messages().as_slice(), [ReplacePluginRunners(table)]
            if table["demo"].program == "A" && table["sibling"].program == "R")
        );
        f.silent();

        // Hold the watcher's successful binding read across the next successful write.
        let held = f.observe_save(seed);
        let after_binding = f.dirs().observe(None).unwrap();
        assert_eq!(after_binding.resolved, held.config);
        f.with(|s| {
            assert_eq!(
                s.session_configuration.pending_editor_reload.as_ref(),
                Some(&held.config)
            );
        });
        f.apply(CLIENT, B, true, false).unwrap();
        let live = f.client_config(CLIENT);
        assert_eq!(live.plugin_runners["demo"].program, "B");
        assert_eq!(live.plugin_runners["sibling"].program, "R");
        assert!(
            matches!(f.messages().as_slice(), [ReplacePluginRunners(table), ConfigWritten(CLIENT)]
            if table == &live.plugin_runners)
        );
        f.silent();
        let current = f.observe_save(after_binding);
        let after_save = f.dirs().observe(None).unwrap();
        assert_eq!(after_save.resolved, current.config);
        assert_eq!(current.config.plugin_runners["demo"].program, "B");
        assert_eq!(current.config.plugin_runners["sibling"].program, "S");
        for change in [&held, &held, &current, &current] {
            handle_disk_change(&f.session, change.clone()).unwrap();
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(
                    state.saved_config.plugin_runners,
                    current.config.plugin_runners
                );
                assert_eq!(state.enqueued_runners, live.plugin_runners);
                assert_eq!(state.disk_view.as_ref(), Some(&current.config));
            });
            assert_eq!(f.client_config(CLIENT), live);
            f.silent();
        }

        // An invalid main cannot give the held observation authority again.
        let main = f.dir.path().join("config.kdl");
        std::fs::write(&main, "broken {").unwrap();
        assert_eq!(
            handle_disk_change(&f.session, held.clone()).unwrap(),
            DiskConfigDelivery::Retry
        );
        assert_eq!(f.client_config(CLIENT), live);
        f.silent();
        std::fs::write(&main, "").unwrap();

        // The same A/S from a later layer really is a new table.
        std::fs::write(overlay.join("zz.kdl"), A).unwrap();
        let later = f.observe_save(after_save);
        assert_eq!(later.config, held.config);
        handle_disk_change(&f.session, later.clone()).unwrap();
        assert!(
            matches!(f.messages().as_slice(), [ReplacePluginRunners(table), ConfigWritten(ClientId::NONE)]
            if table == &later.config.plugin_runners)
        );
        assert_eq!(
            f.client_config(CLIENT).plugin_runners,
            later.config.plugin_runners
        );
        handle_disk_change(&f.session, later).unwrap();
        f.silent();
    }

    struct SaveWatcher {
        server: channels::Receiver<(ServerInstruction, yinz_types::diagnostics::ErrorContext)>,
        task: tokio::task::JoinHandle<()>,
    }

    impl SaveWatcher {
        fn start(f: &Fixture, seed: DiskConfigObservation) -> Self {
            let (sender, server) = channels::unbounded();
            let task =
                global_async_runtime::get_tokio_runtime().spawn(report_changes_in_config_file(
                    f.dir.path().join("config.kdl"),
                    f.dirs(),
                    Some(seed),
                    SenderWithContext::new(sender),
                ));
            Self { server, task }
        }

        fn receive(
            &self,
        ) -> (
            DiskConfigChange,
            tokio::sync::mpsc::UnboundedSender<DiskConfigDelivery>,
        ) {
            let (ServerInstruction::ConfigWrittenToDisk { change, reply }, _) =
                self.server.recv_timeout(RECONFIGURE_TEST_TIMEOUT).unwrap()
            else {
                panic!("expected a watcher delivery");
            };
            (change, reply)
        }

        fn join(self) {
            global_async_runtime::get_tokio_runtime().block_on(async {
                tokio::time::timeout(RECONFIGURE_TEST_TIMEOUT, self.task)
                    .await
                    .expect("watcher stopped after the reply channel closed")
                    .unwrap();
            });
        }
    }

    #[test]
    fn plugin_runners_save_reads_transient_main() {
        use std::fs;
        use PluginInstruction::*;

        for (restore, higher) in [(true, false), (true, true), (false, false)] {
            let f = Fixture::new(&[CLIENT]);
            let main = f.dir.path().join("config.kdl");
            let seed = f.seed(A);
            f.apply(CLIENT, r#"plugin_runners { sibling "R"; }"#, false, false)
                .unwrap();
            f.drain();
            let winner = if higher { "C" } else { "B" };
            reconfigure_target(
                ConfigurationTarget {
                    client_id: CLIENT,
                    save_only: false,
                },
                B.into(),
                Some(|fragment: &str| {
                    let written = write_managed_config_fragment(&f.session, fragment)?;
                    assert!(written.is_ok());
                    if higher {
                        fs::write(
                            f.dir.path().join("config.d/zz.kdl"),
                            r#"plugin_runners { demo "C"; }"#,
                        )
                        .unwrap();
                    }
                    // Leave the main empty across the save's own checked read.
                    fs::File::create(&main).unwrap();
                    Ok(written)
                }),
                &f.session,
            )
            .unwrap()
            .unwrap();
            let live = f.client_config(CLIENT);
            assert_eq!(live.plugin_runners["demo"].program, winner);
            assert_eq!(live.plugin_runners["sibling"].program, "R");
            assert!(matches!(f.messages().as_slice(),
                [ReplacePluginRunners(table), ConfigWritten(CLIENT)] if table == &live.plugin_runners));
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(state.saved_config.plugin_runners["sibling"].program, "S");
                assert_eq!(
                    state.confirmed_disk_runners().unwrap()["sibling"].program,
                    "S"
                );
            });
            f.silent();

            if restore {
                fs::write(&main, A).unwrap();
            }
            let settled = f.observe_change(seed, |c| c.plugin_runners["demo"].program == winner);
            assert_eq!(
                settled.config.plugin_runners.contains_key("sibling"),
                restore
            );
            for first in [true, false] {
                assert_eq!(
                    handle_disk_change(&f.session, settled.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                if restore {
                    assert_eq!(f.client_config(CLIENT), live);
                } else {
                    assert_eq!(
                        f.client_config(CLIENT).plugin_runners,
                        settled.config.plugin_runners
                    );
                    if first {
                        assert!(matches!(f.messages().as_slice(),
                            [ReplacePluginRunners(table), ConfigWritten(ClientId::NONE)]
                            if table == &settled.config.plugin_runners));
                    }
                }
                f.silent();
            }
        }
    }

    #[test]
    fn plugin_runners_save_with_retired_main_layout() {
        use std::fs;
        use PluginInstruction::*;

        let f = Fixture::new(&[CLIENT]);
        let layout = f.dir.path().join("retired.kdl");
        fs::write(&layout, "layout { pane; }").unwrap();
        let overlay = f.dir.path().join("config.d");
        fs::create_dir_all(&overlay).unwrap();
        fs::write(overlay.join("zz.kdl"), r#"plugin_runners { demo "C"; }"#).unwrap();
        let seed = f.seed(&format!(
            "default_layout \"{}\"\nplugin_runners {{ sibling \"S\"; }}",
            layout.display()
        ));
        f.apply(CLIENT, r#"plugin_runners { sibling "R"; }"#, false, false)
            .unwrap();
        let live = f.client_config(CLIENT);
        assert_eq!(live.plugin_runners["demo"].program, "C");
        f.drain();

        fs::write(f.dir.path().join("config.kdl"), "").unwrap();
        fs::remove_file(layout).unwrap();
        // Also save again before settlement. Neither read confirms the removal.
        for _ in 0..2 {
            f.apply(CLIENT, B, true, false).unwrap();
            assert_eq!(f.client_config(CLIENT).plugin_runners, live.plugin_runners);
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(
                    state.saved_config.plugin_runners,
                    seed.resolved.plugin_runners
                );
                assert_eq!(state.enqueued_runners, live.plugin_runners);
                assert!(state.pending_runner_saves.is_empty());
            });
            f.silent();
        }

        let settled = f.observe_change(seed, |c| !c.plugin_runners.contains_key("sibling"));
        assert_eq!(settled.config.plugin_runners["demo"].program, "C");
        for first in [true, false] {
            assert_eq!(
                handle_disk_change(&f.session, settled.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            let winners = &settled.config.plugin_runners;
            assert_eq!(&f.client_config(CLIENT).plugin_runners, winners);
            let messages = f.messages();
            let replacements = messages.iter().filter_map(|message| match message {
                ReplacePluginRunners(table) => Some(table),
                _ => None,
            });
            assert!(replacements.eq(first.then_some(winners)));
        }
    }

    #[test]
    fn plugin_runners_queued_save_during_in_place_rewrite() {
        use std::fs;
        use PluginInstruction::*;

        let f = Fixture::new(&[CLIENT]);
        let main = f.dir.path().join("config.kdl");
        let sibling = r#"plugin_runners { sibling "S"; }"#;
        let seed = f.seed(sibling);
        f.apply(CLIENT, B, true, false).unwrap();
        let saved = f.dirs().observe(Some(&main)).unwrap().resolved;
        assert!(
            matches!(f.messages().as_slice(), [ReplacePluginRunners(table), ConfigWritten(CLIENT)]
            if table == &saved.plugin_runners)
        );
        f.apply(CLIENT, r#"plugin_runners { sibling "R"; }"#, false, false)
            .unwrap();
        let live = f.client_config(CLIENT);
        assert_eq!(live.plugin_runners["demo"].program, "B");
        assert_eq!(live.plugin_runners["sibling"].program, "R");
        assert!(
            matches!(f.messages().as_slice(), [ReplacePluginRunners(table)]
            if table == &live.plugin_runners)
        );
        f.silent();

        let watcher = SaveWatcher::start(&f, seed);
        let (held, reply) = watcher.receive();
        assert!(held.requires_live_reload);
        assert_eq!(held.config, saved);
        f.apply(CLIENT, B, true, false).unwrap();
        f.silent();

        // Hold the main empty for the entire server decision. Restore it before
        // releasing the watcher so the test never races the settle deadline.
        fs::File::create(&main).unwrap();
        let delivery = handle_disk_change(&f.session, held).unwrap();
        assert_eq!(delivery, DiskConfigDelivery::Retry);
        assert_eq!(f.client_config(CLIENT), live);
        f.silent();
        fs::write(&main, sibling).unwrap();
        reply.send(delivery).unwrap();

        let (fresh, reply) = watcher.receive();
        assert_eq!(fresh.config, saved);
        assert!(fresh.requires_live_reload);
        for _ in 0..2 {
            assert_eq!(
                handle_disk_change(&f.session, fresh.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            assert_eq!(f.client_config(CLIENT), live);
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(state.disk_view.as_ref(), Some(&saved));
                assert_eq!(state.saved_config.plugin_runners, saved.plugin_runners);
                assert_eq!(state.enqueued_runners, live.plugin_runners);
            });
            f.silent();
        }
        drop(reply);
        watcher.join();
    }

    #[test]
    fn plugin_runners_queued_save_retry_with_startup_dimensions() {
        use PluginInstruction::*;

        let f = Fixture::new(&[CLIENT]);
        let seed = f.seed(A);
        let original = seed.resolved.plugin_runners.clone();
        f.apply(CLIENT, B, true, false).unwrap();
        assert!(
            matches!(f.messages().as_slice(), [ReplacePluginRunners(table), ConfigWritten(CLIENT)]
            if table["demo"].program == "B")
        );
        let watcher = SaveWatcher::start(&f, seed);
        let (held, reply) = watcher.receive();
        assert!(held.requires_live_reload);
        assert_eq!(held.config.plugin_runners["demo"].program, "B");
        f.apply(CLIENT, B, true, false).unwrap();
        f.with(|s| {
            let state = &s.session_configuration;
            assert_eq!(state.disk_view.as_ref(), Some(&held.config));
            assert!(state.pending_runner_saves.is_empty());
        });

        // The server confirmed B, but the watcher still compares against A.
        // Restore A in a higher layer before releasing the overtaken delivery.
        std::fs::write(
            f.dir.path().join("config.d/zz.kdl"),
            format!("{A}\nterminal {{ initial_columns 100; }}"),
        )
        .unwrap();
        let delivery = handle_disk_change(&f.session, held).unwrap();
        assert_eq!(delivery, DiskConfigDelivery::Retry);
        assert_eq!(f.client_config(CLIENT).plugin_runners["demo"].program, "B");
        f.silent();
        reply.send(delivery).unwrap();

        let (fresh, reply) = watcher.receive();
        assert!(!fresh.requires_live_reload);
        assert_eq!(fresh.config.terminal.initial_columns, Some(100));
        assert_eq!(fresh.config.plugin_runners, original);
        for first in [true, false] {
            assert_eq!(
                handle_disk_change(&f.session, fresh.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            let live = f.client_config(CLIENT);
            assert_eq!(live.plugin_runners, original);
            assert_eq!(live.terminal.initial_columns, None);
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(state.disk_view.as_ref().unwrap().plugin_runners, original);
                assert_eq!(state.saved_config.plugin_runners, original);
                assert_eq!(state.enqueued_runners, original);
            });
            if first {
                assert!(
                    matches!(f.messages().as_slice(), [ReplacePluginRunners(table), ConfigWritten(ClientId::NONE)]
                    if table == &original)
                );
            }
            f.silent();
        }

        // Now only the dimensions change. A new runtime override must survive.
        f.apply(
            CLIENT,
            r#"plugin_runners { demo "runtime"; }"#,
            false,
            false,
        )
        .unwrap();
        let overridden = f.client_config(CLIENT);
        assert_eq!(overridden.plugin_runners["demo"].program, "runtime");
        assert!(
            matches!(f.messages().as_slice(), [ReplacePluginRunners(table)]
            if table == &overridden.plugin_runners)
        );
        std::fs::write(
            f.dir.path().join("config.kdl"),
            format!("{A}\nterminal {{ initial_rows 41; }}"),
        )
        .unwrap();
        reply.send(DiskConfigDelivery::Accepted).unwrap();
        let (axes, reply) = watcher.receive();
        assert!(!axes.requires_live_reload);
        assert_eq!(axes.config.terminal.initial_rows, Some(41));
        assert_eq!(axes.config.plugin_runners, original);
        assert_eq!(
            handle_disk_change(&f.session, axes).unwrap(),
            DiskConfigDelivery::Accepted
        );
        assert_eq!(f.client_config(CLIENT), overridden);
        f.silent();
        drop(reply);
        watcher.join();
    }

    #[test]
    fn plugin_runners_mixed_save_shadowed_setting() {
        use PluginInstruction::*;

        let f = Fixture::new(&[CLIENT]);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(overlay.join("zz.kdl"), r#"default_shell "/bin/sh""#).unwrap();
        let seed = f.seed(A);
        f.apply(
            CLIENT,
            &format!("{B}\ndefault_shell \"/bin/bash\""),
            true,
            true,
        )
        .unwrap();
        let winner = Path::new("/bin/sh");
        let written = f.dirs().observe(None).unwrap().resolved;
        assert_eq!(written.options.default_shell.as_deref(), Some(winner));
        assert_eq!(written.plugin_runners["demo"].program, "B");
        assert!(matches!(f.messages().as_slice(), [
            ReplacePluginRunners(table),
            Reconfigure { default_shell: Some(TerminalAction::RunCommand(cmd)), was_written_to_disk: true, .. },
            ReconcileBackgroundPlugins { .. }, DetectPluginConfigChanges(_)
        ] if table == &written.plugin_runners && cmd.command == winner));
        f.with(|s| {
            assert!(matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd)) if cmd.command == winner));
        });
        f.drain();

        // A later runtime choice must survive even the first matching delivery.
        f.apply(CLIENT, "mouse_mode false", false, false).unwrap();
        f.drain();
        let echo = f.observe_change(seed, |c| *c == written);
        assert!(echo.requires_live_reload);
        for _ in 0..2 {
            assert_eq!(
                handle_disk_change(&f.session, echo.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            let live = f.client_config(CLIENT);
            assert_eq!(live.options.mouse_mode, Some(false));
            assert_eq!(live.options.default_shell.as_deref(), Some(winner));
            assert_eq!(live.plugin_runners, written.plugin_runners);
            f.with(|s| {
                assert_eq!(s.session_configuration.saved_config.options.default_shell.as_deref(), Some(winner));
                assert!(matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd)) if cmd.command == winner));
            });
            f.silent();
        }
    }

    /// The value a later drop-in shadows is restored to the disk winner everywhere the session
    /// keeps it. The resolved view alone would be right without that restore.
    #[test]
    fn plugin_runners_mixed_save_shadowed_remote_transport() {
        use yinz_types::input::native_terminal::RemoteTransport::{Quic, Ssh};

        let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
        let clients = f.state.read().unwrap().interactive_client_ids();
        assert_eq!(clients.len(), 2);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(
            overlay.join("zz.kdl"),
            r#"terminal { remote_transport "ssh"; }"#,
        )
        .unwrap();
        f.seed(A);
        f.apply(
            clients[0],
            &format!("{B}\nterminal {{ remote_transport \"quic\"; }}"),
            true,
            true,
        )
        .unwrap();

        let managed = std::fs::read_to_string(overlay.join("yinz-managed.kdl")).unwrap();
        let managed = Config::from_kdl(&managed, None).unwrap();
        assert_eq!(managed.terminal.remote_transport, Some(Quic));
        let resolved = f.dirs().observe(None).unwrap().resolved;
        assert_eq!(resolved.plugin_runners["demo"].program, "B");
        assert_eq!(resolved.terminal.remote_transport, Some(Ssh));
        f.with(|s| {
            let state = &s.session_configuration;
            assert_eq!(state.saved_config.terminal.remote_transport, Some(Ssh));
            assert_eq!(
                state.application_theme_source().terminal.remote_transport,
                Some(Ssh)
            );
        });
        for client in clients {
            let live = f.client_config(client);
            assert_eq!(live.plugin_runners["demo"].program, "B");
            assert_eq!(live.terminal.remote_transport, Some(Ssh), "{client:?}");
        }
    }

    #[test]
    fn plugin_runners_mixed_save_shadowed_macro() {
        let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
        let clients = f.state.read().unwrap().interactive_client_ids();
        assert_eq!(clients.len(), 2);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(overlay.join("zz.kdl"), r#"macros { "Leave" { detach; }; }"#).unwrap();
        f.seed(A);
        let saved = r#"macros { "Leave" { close-tab; }; }"#;
        f.apply(clients[0], &format!("{B}\n{saved}"), true, true)
            .unwrap();
        let resolved = f.dirs().observe(None).unwrap().resolved;
        assert_eq!(resolved.plugin_runners["demo"].program, "B");
        assert_eq!(resolved.macros["Leave"].steps[0].name, "detach");
        for client in clients {
            let live = f.client_config(client);
            assert_eq!(live.macros, resolved.macros, "{client:?}");
        }
    }

    /// The screen compares its macros with the edit to tell the user whether it took effect.
    #[test]
    fn a_macro_save_keeps_what_a_later_file_defines() {
        const LATER: &str = r#"macros { "Leave" { detach; }; }"#;
        let close = Config::from_kdl(r#"macros { "Leave" { close-tab; }; }"#, None)
            .unwrap()
            .macros;
        let edit = |replaces: Option<&str>, stored: Option<&str>| {
            let stored = stored.map(|name| (name, &close["Leave"]));
            yinz_config::macros::edit_fragment(replaces, stored).unwrap()
        };
        let edited = edit(Some("Leave"), Some("Leave"));
        let renamed = edit(Some("Leave"), Some("Renamed"));
        let deleted = edit(Some("Leave"), None);
        for (later, fragment, expected) in [
            (true, &edited, vec![("Leave", "detach")]),
            (
                true,
                &renamed,
                vec![("Leave", "detach"), ("Renamed", "close-tab")],
            ),
            (true, &deleted, vec![("Leave", "detach")]),
            (false, &edited, vec![("Leave", "close-tab")]),
            (false, &renamed, vec![("Renamed", "close-tab")]),
            (false, &deleted, vec![]),
        ] {
            for all in [false, true] {
                let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
                let clients = f.state.read().unwrap().interactive_client_ids();
                if later {
                    let overlay = f.dir.path().join("config.d");
                    std::fs::create_dir_all(&overlay).unwrap();
                    std::fs::write(overlay.join("zz.kdl"), LATER).unwrap();
                }
                f.seed(if later { "" } else { LATER });
                f.drain();
                f.apply(clients[0], fragment, true, all).unwrap();

                let case = format!("later={later} all={all} {fragment}");
                let check = |macros: &yinz_config::macros::Macros| {
                    let macros: Vec<_> = macros
                        .iter()
                        .map(|(name, it)| (name.as_str(), it.steps[0].name.as_str()))
                        .collect();
                    assert_eq!(macros, expected, "{case}");
                };
                check(&f.reload().macros);
                for client in &clients {
                    check(&f.client_config(*client).macros);
                }
                f.with(|session| {
                    let state = &session.session_configuration;
                    check(&state.saved_config.macros);
                    check(&state.application_theme_source().macros);
                });
                for (instruction, _) in f.screen.try_iter() {
                    if let ScreenInstruction::Reconfigure { config, .. } = instruction {
                        check(&config.macros);
                    }
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_shadowed_predictive_echo() {
        let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
        let clients = f.state.read().unwrap().interactive_client_ids();
        assert_eq!(clients.len(), 2);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(
            overlay.join("zz.kdl"),
            r#"terminal { predictive_echo false; }"#,
        )
        .unwrap();
        f.seed(A);
        f.apply(
            clients[0],
            &format!("{B}\nterminal {{ predictive_echo true; }}"),
            true,
            true,
        )
        .unwrap();

        let managed = std::fs::read_to_string(overlay.join("yinz-managed.kdl")).unwrap();
        let managed = Config::from_kdl(&managed, None).unwrap();
        assert_eq!(managed.terminal.predictive_echo, Some(true));
        let resolved = f.dirs().observe(None).unwrap().resolved;
        assert_eq!(resolved.plugin_runners["demo"].program, "B");
        assert_eq!(resolved.terminal.predictive_echo, Some(false));
        f.with(|s| {
            let state = &s.session_configuration;
            assert_eq!(state.saved_config.terminal.predictive_echo, Some(false));
            assert_eq!(
                state.application_theme_source().terminal.predictive_echo,
                Some(false)
            );
        });
        for client in clients {
            let live = f.client_config(client);
            assert_eq!(live.plugin_runners["demo"].program, "B");
            assert_eq!(live.terminal.predictive_echo, Some(false), "{client:?}");
        }
    }

    #[test]
    fn plugin_runners_mixed_save_shadowed_mouse_preserves_shell_and_theme() {
        let f = Fixture::new(&[CLIENT]);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(overlay.join("zz.kdl"), "mouse_mode false").unwrap();
        let seed = f.seed(&format!("default_shell \"/bin/sh\"\n{A}"));
        f.apply(
            CLIENT,
            "default_shell \"/bin/bash\"\ntheme \"dracula\"",
            false,
            true,
        )
        .unwrap();
        let theme = f.with(|s| s.session_configuration.application_theme_configuration());
        assert_ne!(theme, ApplicationThemeConfig::from_config(&seed.resolved));
        f.drain();

        let check_live = |program: &str| {
            let live = f.client_config(CLIENT);
            assert_eq!(live.plugin_runners["demo"].program, program);
            assert_eq!(live.options.mouse_mode, Some(false));
            assert_eq!(
                live.options.default_shell.as_deref(),
                Some(Path::new("/bin/bash"))
            );
            assert_eq!(live.options.theme.as_deref(), Some("dracula"));
            f.with(|s| {
                assert!(
                    matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd))
                    if cmd.command == Path::new("/bin/bash"))
                );
                assert_eq!(
                    s.session_configuration.application_theme_configuration(),
                    theme
                );
            });
            assert!(!f.screen.try_iter().any(|(instruction, _)| matches!(
                instruction,
                ScreenInstruction::SetApplicationThemeConfig(_)
            )));
        };
        f.apply(CLIENT, &format!("{B}\nmouse_mode true"), true, true)
            .unwrap();
        check_live("B");
        // Coalesce a second save before the watcher settles the first one.
        f.apply(CLIENT, r#"plugin_runners { demo "C"; }"#, true, true)
            .unwrap();
        check_live("C");
        f.drain();
        let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "C");
        assert!(echo.requires_live_reload);
        assert_eq!(echo.config.options.mouse_mode, Some(false));
        assert_eq!(
            echo.config.options.default_shell.as_deref(),
            Some(Path::new("/bin/sh"))
        );
        for _ in 0..2 {
            assert_eq!(
                handle_disk_change(&f.session, echo.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            check_live("C");
            f.silent();
        }
    }

    #[test]
    fn plugin_runners_mixed_save_preserves_active_thread_settings() {
        for all in [false, true] {
            for (writer_active, simplified) in
                [(true, true), (true, false), (false, true), (false, false)]
            {
                let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
                let clients = f.state.read().unwrap().interactive_client_ids();
                let (writer, peer) = (clients[0], clients[1]);
                let seed = f.seed(&format!(
                    "{A}\ndefault_shell \"/bin/sh\"\nmouse_mode false\nmirror_session true\noverlay_tab_plugins {{}}"
                ));
                let (active, changed) = if writer_active {
                    (writer, peer)
                } else {
                    (peer, writer)
                };
                let mode = InputMode::Normal;
                let chord = "Ctrl Alt y";
                f.rebind(
                    active,
                    vec![(mode, key(chord), vec![Action::Quit])],
                    vec![],
                    false,
                )
                .unwrap();
                // Leave the normal UI implicit to cover an unset preference
                // on either side of the mixed save.
                let (active_ui, changed_ui) = if simplified {
                    ("simplified_ui true", "")
                } else {
                    ("", "simplified_ui true")
                };
                f.apply(
                    changed,
                    &format!(
                        "mouse_mode true\n{changed_ui}\nui {{ pane_frames {{ hide_session_name true; }}; }}"
                    ),
                    false,
                    false,
                )
                .unwrap();
                f.drain();
                f.apply(
                    active,
                    &format!(
                        r#"default_shell "/bin/bash"
{active_ui}
mirror_session false
overlay_tab_plugins {{ "yinz:tab-bar"; "yinz:status-bar"; }}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let client_ui = |id| {
                    if id == active {
                        simplified
                    } else {
                        !simplified
                    }
                };
                let next_screen = |expected| {
                    let ScreenInstruction::Reconfigure {
                        client_id,
                        keybinds,
                        config,
                    } = f.screen.try_recv().unwrap().0
                    else {
                        panic!("expected a screen reconfigure");
                    };
                    assert_eq!(client_id, expected);
                    assert_eq!(
                        config
                            .client_simplified_ui_override
                            .unwrap_or(config.simplified_ui),
                        client_ui(expected)
                    );
                    assert_eq!(keybinds, f.client_config(expected).keybinds);
                    assert!(f.screen.is_empty());
                    config
                };
                let shared = next_screen(active);
                assert_eq!(
                    shared.default_shell.as_deref(),
                    Some(Path::new("/bin/bash"))
                );
                assert!(!shared.session_is_mirrored);
                assert_eq!(shared.overlay_tab_plugins.len(), 2);
                assert_eq!(shared.simplified_ui, simplified);
                assert!(!shared.hide_session_name);
                f.with(|s| s.pending_mouse_updates.clear());
                f.drain();

                let check = |program: &str| {
                    f.with(|s| {
                        assert_eq!(
                            s.session_configuration
                                .thread_config
                                .options
                                .simplified_ui
                                .unwrap_or(false),
                            shared.simplified_ui,
                            "a peer update must retain the shared arrow font setting"
                        );
                        assert!(
                            matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd))
                            if cmd.command == Path::new("/bin/bash"))
                        );
                    });
                    for id in [writer, peer] {
                        let live = f.client_config(id);
                        assert_eq!(live.plugin_runners["demo"].program, program);
                        assert_eq!(live.options.mouse_mode, Some(false));
                        assert_eq!(live.options.simplified_ui.unwrap_or(false), client_ui(id));
                        assert_eq!(live.ui.pane_frames.hide_session_name, id == changed);
                        let shell = if id == active { "/bin/bash" } else { "/bin/sh" };
                        assert_eq!(
                            live.options.default_shell.as_deref(),
                            Some(Path::new(shell))
                        );
                        assert_eq!(
                            bound(&live.keybinds, mode, chord),
                            (id == active).then(|| vec![Action::Quit])
                        );
                    }
                };
                f.apply(writer, &format!("{B}\nmouse_mode false"), true, all)
                    .unwrap();
                // Even a temporary switch to mirroring would move focus before
                // the next instruction could restore the session's settings.
                let delivered = next_screen(changed);
                assert_eq!(delivered.simplified_ui, simplified);
                assert!(delivered.hide_session_name);
                assert_eq!(
                    delivered,
                    ScreenConfig {
                        client_simplified_ui_override: Some(!simplified),
                        hide_session_name: true,
                        ..shared.clone()
                    }
                );
                let keybinds = f.client_config(changed).keybinds;
                assert!(matches!(f.messages().as_slice(), [
                    PluginInstruction::ReplacePluginRunners(table),
                    PluginInstruction::Reconfigure {
                        client_id,
                        keybinds: Some(keys),
                        default_shell: Some(TerminalAction::RunCommand(cmd)),
                        was_written_to_disk: true,
                        ..
                    },
                    PluginInstruction::ReconcileBackgroundPlugins { .. },
                    PluginInstruction::DetectPluginConfigChanges(_),
                ] if table["demo"].program == "B" && *client_id == changed
                    && keys == &keybinds && cmd.command == Path::new("/bin/bash")));
                f.with(|s| assert_eq!(s.pending_mouse_updates, [(changed, false)]));
                check("B");
                f.drain();
                f.apply(writer, r#"plugin_runners { demo "C"; }"#, true, all)
                    .unwrap();
                check("C");
                assert!(f.screen.is_empty());
                f.drain();
                let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "C");
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check("C");
                    f.silent();
                }
                // An explicit setting still replaces the active value, even
                // when it repeats the disk value. Omitted tabs stay active.
                f.apply(
                    writer,
                    &format!("{B}\ndefault_shell \"/bin/sh\""),
                    true,
                    all,
                )
                .unwrap();
                let config = next_screen(active);
                assert_eq!(config.default_shell.as_deref(), Some(Path::new("/bin/sh")));
                assert_eq!(config.simplified_ui, simplified);
                assert!(!config.hide_session_name);
                assert_eq!(config.overlay_tab_plugins, shared.overlay_tab_plugins);
                assert!(!config.session_is_mirrored);
            }
        }
    }

    fn mixed_save_screen(f: &Fixture, aliases: &PluginAliases) -> ScreenConfig {
        mixed_save_screen_for(f, CLIENT, aliases)
    }

    fn mixed_save_screen_for(
        f: &Fixture,
        writer: ClientId,
        aliases: &PluginAliases,
    ) -> ScreenConfig {
        let ScreenInstruction::Reconfigure {
            client_id, config, ..
        } = f.screen.try_recv().unwrap().0
        else {
            panic!("expected the writer's screen reconfigure");
        };
        assert_eq!(client_id, writer);
        assert!(f.screen.is_empty());
        assert!(config.plugin_aliases.aliases.contains_key("unrelated"));
        // Alias map equality compares plugin identity and skips initial_cwd.
        let matches_aliases = |actual: &PluginAliases| {
            actual == aliases
                && aliases.aliases.iter().all(|(name, expected)| {
                    actual.aliases[name].initial_cwd == expected.initial_cwd
                })
        };
        assert!(matches_aliases(&config.plugin_aliases));
        assert!(matches!(f.messages().as_slice(), [
            PluginInstruction::ReplacePluginRunners(table),
            PluginInstruction::Reconfigure {
                client_id,
                plugin_aliases,
                was_written_to_disk: true,
                ..
            },
            PluginInstruction::ReconcileBackgroundPlugins { .. },
            PluginInstruction::DetectPluginConfigChanges(detected),
        ] if table["demo"].program == "B" && *client_id == writer
            && matches_aliases(plugin_aliases) && matches_aliases(detected)));
        config
    }

    #[test]
    fn plugin_runners_mixed_save_replaces_overlay_after_peer_disconnects() {
        let group = r#"overlay_tab_plugins { "yinz:configuration"; "yinz:strider"; }"#;
        let web = "web { allow_non_loopback false; }";
        let empty = "overlay_tab_plugins {}";
        let named = r#"overlay_tab_plugins { custom label="Saved"; }"#;
        let edit = r#"configuration_edits { set "overlay_tab_plugins" { overlay_tab_plugins { custom label="Saved"; }; }; }"#;
        let saved = r#"plugins { custom location="file:saved/plugin.kdl" { cwd "/work"; }; }"#;
        let with_helper = r#"plugins {
    custom location="file:saved/plugin.kdl" { cwd "/work"; }
    helper location="file:help/plugin.kdl" { cwd "/work"; }
}"#;
        let shadowed = format!("{saved}\n{named}");
        let alias_edit = |extra: &str| {
            format!(
                r#"{named}
configuration_edits {{
    {extra}
    set "plugins" "custom" {{ custom location="file:saved/plugin.kdl" {{ cwd "/work"; }}; }}
    set "plugins" "unrelated" {{ unrelated location="file:temporary/plugin.kdl"; }}
    reset "plugins" "unrelated"
}}"#
            )
        };
        let later_alias = format!(
            r#"{empty}
plugins {{ custom location="file:winner/plugin.kdl"; }}"#
        );
        let missing_helper = format!(
            r#"{shadowed}
configuration_edits {{ set "plugins" "helper" "cwd" {{ cwd "/work"; }}; }}"#
        );
        let edited_with_helper = alias_edit(
            r#"remove "plugins"
    reset "plugins"
    set "plugins" "helper" "cwd" { cwd "/work"; }"#,
        );
        let alias_edit = alias_edit("");
        for all in [false, true] {
            for (disk, requested, later) in [
                (empty, empty, ""),
                (named, named, ""),
                (named, edit, ""),
                // The winning list no longer needs custom. Its explicit edit
                // must still reach fresh launches by name.
                (empty, &shadowed, empty),
                (empty, &shadowed, &later_alias),
                (empty, &alias_edit, empty),
                // Editing a missing sibling cannot erase an independent alias.
                (empty, &missing_helper, empty),
                (empty, &missing_helper, &later_alias),
                (empty, &edited_with_helper, empty),
            ] {
                let peer = ClientId::new(2);
                let f = Fixture::new(&[CLIENT, peer]);
                // The managed document must resolve the named tab on its own.
                let layers = f.dir.path().join("config.d");
                Config::write_managed_fragment(&layers, &format!("{with_helper}\n{disk}")).unwrap();
                if !later.is_empty() {
                    std::fs::write(layers.join("zz.kdl"), later).unwrap();
                }
                // A root reset removes the managed declarations. The nested
                // helper edit must still be valid on the underlying layer.
                let seed = f.seed(&format!("{A}\n{web}\n{with_helper}\nmirror_session true"));
                let expected = seed.resolved.resolved_overlay_tab_plugins().unwrap();
                f.apply(CLIENT, group, false, false).unwrap();
                f.apply(
                    peer,
                    &format!(
                        r#"{group}
mirror_session false
plugins {{ custom location="yinz:new-agent"; unrelated location="yinz:status-bar"; }}
configuration_edits {{ remove "plugins" "helper"; }}
web {{ address "192.0.2.1"; allow_non_loopback true; }}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let mut aliases = f.client_config(peer).plugins;
                assert!(!aliases.aliases.contains_key("helper"));
                if requested != empty {
                    aliases.aliases.insert(
                        "custom".into(),
                        seed.resolved.plugins.aliases["custom"].clone(),
                    );
                }
                f.state.write().unwrap().remove_client(peer);
                let fragment = format!("{B}\n{web}\n{requested}");
                f.with(|s| {
                    s.session_configuration.remove_client(peer);
                    s.senders.session.retire_attachment(peer);
                    let active = &s.session_configuration.thread_config;
                    assert_eq!(active.resolved_overlay_tab_plugins().unwrap().len(), 2);
                    assert!(f
                        .dirs()
                        .replay_saved_settings(None, active, &fragment)
                        .is_err());
                });
                f.drain();

                f.apply(CLIENT, &fragment, true, all).unwrap();
                let config = mixed_save_screen(&f, &aliases);
                assert!(!config.session_is_mirrored);
                let check = || {
                    let live = f.client_config(CLIENT);
                    assert_eq!(live.plugin_runners["demo"].program, "B");
                    assert_eq!(live.resolved_overlay_tab_plugins().unwrap(), expected);
                    assert_eq!(config.overlay_tab_plugins, expected);
                    f.with(|s| {
                        let state = &s.session_configuration;
                        assert_eq!(state.thread_config.plugins, aliases);
                        assert_eq!(live.plugins, state.saved_config.plugins);
                        assert_eq!(
                            state.saved_config.resolved_overlay_tab_plugins().unwrap(),
                            expected
                        );
                        assert_eq!(
                            state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                            expected
                        );
                    });
                };
                check();
                f.drain();
                let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
                assert_eq!(
                    echo.config.resolved_overlay_tab_plugins().unwrap(),
                    expected
                );
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_losing_alias_preserves_omitted_tabs() {
        let web = "web { allow_non_loopback false; }";
        for all in [false, true] {
            for (writer_tabs, peer_tool) in [
                ("unrelated;", ""),
                ("", ""),
                // A genuine change to a dependency still uses the validated client tabs.
                ("unrelated;", r#"tool location="yinz:new-agent";"#),
            ] {
                let peer = ClientId::new(2);
                let f = Fixture::new(&[CLIENT, peer]);
                let layers = f.dir.path().join("config.d");
                std::fs::create_dir_all(&layers).unwrap();
                std::fs::write(
                    layers.join("zz.kdl"),
                    r#"plugins { tool location="file:winner/plugin.kdl"; }"#,
                )
                .unwrap();
                let seed = f.seed(&format!(
                    "{A}\n{web}\nmouse_mode false\noverlay_tab_plugins {{}}"
                ));
                f.apply(
                    CLIENT,
                    &format!(
                        r#"mouse_mode true
plugins {{ unrelated location="file:private/plugin.kdl"; }}
overlay_tab_plugins {{ {writer_tabs} }}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let writer = f.client_config(CLIENT);
                f.apply(
                    peer,
                    &format!(
                        r#"plugins {{ unrelated location="file:active/plugin.kdl"; {peer_tool} }}
overlay_tab_plugins {{ tool; "yinz:strider"; }}
web {{ address "192.0.2.1"; allow_non_loopback true; }}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let active = f.client_config(peer);
                assert_eq!(active.resolved_overlay_tab_plugins().unwrap().len(), 2);
                assert_ne!(
                    active.plugins.aliases["unrelated"],
                    writer.plugins.aliases["unrelated"]
                );
                let expected = if peer_tool.is_empty() {
                    &active
                } else {
                    &writer
                };
                let tabs = expected.resolved_overlay_tab_plugins().unwrap();
                let fragment = format!(
                    r#"{B}
mouse_mode false
{web}
plugins {{ tool location="file:saved/plugin.kdl"; }}"#
                );
                f.state.write().unwrap().remove_client(peer);
                f.with(|s| {
                    s.session_configuration.remove_client(peer);
                    s.senders.session.retire_attachment(peer);
                    let shared = &s.session_configuration.thread_config;
                    assert_eq!(shared.plugins, active.plugins);
                    assert!(f
                        .dirs()
                        .replay_saved_settings(None, shared, &fragment)
                        .is_err());
                });
                f.drain();

                f.apply(CLIENT, &fragment, true, all).unwrap();
                let config = mixed_save_screen(&f, &expected.plugins);
                assert_eq!(config.overlay_tab_plugins, tabs);
                let check = || {
                    let live = f.client_config(CLIENT);
                    assert_eq!(live.options.mouse_mode, Some(false));
                    assert_eq!(live.plugin_runners["demo"].program, "B");
                    assert_eq!(live.plugins, writer.plugins);
                    assert_eq!(live.overlay_tab_plugins, writer.overlay_tab_plugins);
                    f.with(|s| {
                        let shared = &s.session_configuration.thread_config;
                        assert_eq!(shared.plugins, expected.plugins);
                        assert_eq!(shared.resolved_overlay_tab_plugins().unwrap(), tabs);
                    });
                };
                check();
                f.drain();
                let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_nested_cwd_keeps_live_alias() {
        let nested = r#"configuration_edits { set "plugins" "tool" "cwd" { cwd "/lower"; }; }"#;
        // A real mouse change forces delivery of the reconciled shared aliases.
        let with_mouse = format!("mouse_mode false\n{nested}");
        let declaration = r#"plugins { tool location="yinz:configuration" { cwd "/lower"; }; }"#;
        for all in [false, true] {
            for (edit, disk_target, live_cwd) in [
                (nested, "configuration", "/winner"),
                (nested, "configuration", "/private"),
                (with_mouse.as_str(), "configuration", "/winner"),
                (declaration, "configuration", "/winner"),
                // Only the directory can require delivery at the same URL.
                (nested, "strider", "/winner"),
                (nested, "strider", "/private"),
            ] {
                let group = if disk_target == "strider" {
                    r#"tool; "yinz:configuration";"#
                } else {
                    ""
                };
                let f = Fixture::new(&[CLIENT]);
                let layers = f.dir.path().join("config.d");
                std::fs::create_dir_all(&layers).unwrap();
                std::fs::write(
                    layers.join("zz.kdl"),
                    r#"configuration_edits { set "plugins" "tool" "cwd" { cwd "/winner"; }; }"#,
                )
                .unwrap();
                let seed = f.seed(&format!(
                    r#"{A}
mouse_mode false
overlay_tab_plugins {{ {group} }}
plugins {{ tool location="yinz:{disk_target}" {{ cwd "/winner"; }}; }}"#
                ));
                f.apply(
                    CLIENT,
                    &format!(
                        r#"mouse_mode true
plugins {{
    tool location="yinz:strider" {{ cwd "{live_cwd}"; view "private"; }}
    unrelated location="yinz:status-bar"
}}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let disk = seed.resolved.plugins.aliases["tool"].clone();
                let mut expected = f.client_config(CLIENT).plugins;
                if disk_target == "strider" {
                    assert_eq!(expected.aliases["tool"].location, disk.location);
                } else {
                    assert_ne!(expected.aliases["tool"].location, disk.location);
                }
                assert_eq!(
                    expected.aliases["tool"].initial_cwd.as_deref(),
                    Some(Path::new(live_cwd))
                );
                assert_eq!(
                    expected.aliases["tool"].configuration.inner()["view"],
                    "private"
                );
                if edit == declaration {
                    expected.aliases.insert("tool".into(), disk.clone());
                } else {
                    expected.aliases.get_mut("tool").unwrap().initial_cwd = Some("/winner".into());
                }
                f.with(|s| {
                    assert_eq!(
                        alias_cwd(&s.session_configuration.thread_config, "tool"),
                        Some(Path::new(live_cwd))
                    );
                });
                f.drain();

                f.apply(CLIENT, &format!("{B}\n{edit}"), true, all).unwrap();
                let check_alias = |config: &Config| {
                    assert_eq!(config.plugins.aliases["tool"], expected.aliases["tool"]);
                    assert_eq!(alias_cwd(config, "tool"), Some(Path::new("/winner")));
                    if !group.is_empty() {
                        let first = &config.resolved_overlay_tab_plugins().unwrap()[0];
                        assert_eq!(first.location, "yinz:strider");
                        assert_eq!(first.configuration["view"], "private");
                        assert_eq!(first.initial_cwd.as_deref(), Some(Path::new("/winner")));
                    }
                };
                let check = || {
                    let live = f.client_config(CLIENT);
                    assert_eq!(live.plugin_runners["demo"].program, "B");
                    assert_eq!(live.options.mouse_mode, Some(edit != with_mouse));
                    check_alias(&live);
                    f.with(|s| {
                        let state = &s.session_configuration;
                        check_alias(&state.thread_config);
                        assert_eq!(state.saved_config.plugins.aliases["tool"], disk);
                    });
                };
                check();
                if edit == nested && live_cwd == "/winner" {
                    assert!(matches!(f.messages().as_slice(), [
                        PluginInstruction::ReplacePluginRunners(table),
                        PluginInstruction::ConfigWritten(CLIENT),
                    ] if table["demo"].program == "B"));
                    f.silent();
                } else {
                    let screen = mixed_save_screen(&f, &expected);
                    assert_eq!(
                        screen.overlay_tab_plugins,
                        f.client_config(CLIENT)
                            .resolved_overlay_tab_plugins()
                            .unwrap()
                    );
                    f.drain();
                }
                let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
                assert_eq!(echo.config.plugins.aliases["tool"], disk);
                assert_eq!(alias_cwd(&echo.config, "tool"), Some(Path::new("/winner")));
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_recovers_nested_cwd_without_promoting_private_alias() {
        check_private_alias_cwd("tool", "tool", false);
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_live_cwd() {
        check_private_alias_cwd("bind", "bind:[]", true);
        check_private_alias_cwd("unbind", "unbind:[]", false);
    }

    fn check_private_alias_cwd(name: &str, key: &str, isolate: bool) {
        // The web conflict fails only full replay. A missing helper forces
        // isolation of individual plugin edits as well.
        let (helper, conflict, failure) = if isolate {
            (
                r#"helper location="file:helper/plugin.kdl" { cwd "/work"; };"#,
                r#"configuration_edits { remove "plugins" "helper"; }"#,
                r#"set "plugins" "helper" "cwd" { cwd "/work"; };"#,
            )
        } else {
            (
                "",
                r#"web { address "192.0.2.1"; allow_non_loopback true; }"#,
                "",
            )
        };
        let web = "web { allow_non_loopback false; }";
        for all in [false, true] {
            for mouse in ["mouse_mode false", ""] {
                let peer = ClientId::new(2);
                let f = Fixture::new(&[CLIENT, peer]);
                let seed = f.seed(&format!(
                    r#"{A}
mouse_mode false
{web}
plugins {{ {name} location="yinz:strider" {{ cwd "/winner"; }}; {helper} }}
overlay_tab_plugins {{ {name} label="Files"; }}"#
                ));
                f.apply(
                    CLIENT,
                    &format!(
                        r#"mouse_mode true
plugins {{ {name} location="yinz:configuration" {{ cwd "/winner"; view "private"; }}; }}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let writer = f.client_config(CLIENT);
                assert_eq!(
                    writer.resolved_overlay_tab_plugins().unwrap()[0].location,
                    "yinz:configuration"
                );
                f.apply(
                    peer,
                    &format!(
                        r#"plugins {{
    {name} location="yinz:strider" {{ cwd "/peer"; view "active"; }}
    unrelated location="yinz:status-bar"
}}
{conflict}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let cwd = format!(r#"set "plugins" "{key}" "cwd" {{ cwd "/winner"; }}"#);
                let restricted = format!("configuration_edits {{ {cwd}; {failure} }}");
                let fragment = format!("{B}\n{mouse}\n{web}\n{restricted}");
                f.state.write().unwrap().remove_client(peer);
                let mut expected = f.with(|s| {
                    s.session_configuration.remove_client(peer);
                    s.senders.session.retire_attachment(peer);
                    let active = &s.session_configuration.thread_config;
                    assert_eq!(active.overlay_tab_plugins, writer.overlay_tab_plugins);
                    assert_eq!(alias_cwd(active, name), Some(Path::new("/peer")));
                    assert!(f
                        .dirs()
                        .replay_saved_settings(None, active, &fragment)
                        .is_err());
                    let replay = f.dirs().replay_saved_settings(None, active, &restricted);
                    if isolate {
                        assert!(replay
                            .unwrap_err()
                            .diagnostic_message()
                            .contains("alias helper requires"));
                    } else {
                        assert!(replay.is_ok());
                    }
                    active.as_ref().clone()
                });
                let reference = f
                    .dirs()
                    .replay_saved_settings(
                        None,
                        &expected,
                        &format!("configuration_edits {{ {cwd}; }}"),
                    )
                    .unwrap();
                let tool = expected.plugins.aliases.get_mut(name).unwrap();
                tool.initial_cwd = Some("/winner".into());
                assert_aliases(&expected.plugins, &reference.plugins);
                let tabs = expected.resolved_overlay_tab_plugins().unwrap();
                assert_eq!(tabs[0].location, "yinz:strider");
                assert_eq!(tabs[0].configuration["view"], "active");
                assert_eq!(tabs[0].initial_cwd.as_deref(), Some(Path::new("/winner")));
                f.drain();

                f.apply(CLIENT, &fragment, true, all).unwrap();
                let screen = mixed_save_screen(&f, &expected.plugins);
                assert_eq!(screen.overlay_tab_plugins, tabs);
                let saved_tabs = seed.resolved.resolved_overlay_tab_plugins().unwrap();
                let check = || {
                    let live = f.client_config(CLIENT);
                    assert_eq!(live.plugin_runners["demo"].program, "B");
                    assert_eq!(live.options.mouse_mode, Some(mouse.is_empty()));
                    assert_aliases(&live.plugins, &writer.plugins);
                    assert_eq!(alias_cwd(&live, name), Some(Path::new("/winner")));
                    f.with(|s| {
                        let state = &s.session_configuration;
                        assert_eq!(
                            state.saved_config.resolved_overlay_tab_plugins().unwrap(),
                            saved_tabs
                        );
                        assert_aliases(&state.thread_config.plugins, &expected.plugins);
                        assert_aliases(&state.saved_config.plugins, &seed.resolved.plugins);
                        assert_eq!(
                            alias_cwd(&state.thread_config, name),
                            Some(Path::new("/winner"))
                        );
                        assert_eq!(
                            state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                            tabs
                        );
                    });
                };
                check();
                f.drain();
                let echo =
                    f.observe_change(seed.clone(), |c| c.plugin_runners["demo"].program == "B");
                assert!(SessionConfiguration::same_disk_settings(
                    &seed.resolved,
                    &echo.config
                ));
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_recovers_missing_url_alias_cwd() {
        #[derive(Clone, Copy)]
        enum Case {
            Direct,
            Layered,
            Collision,
            Reset,
        }
        for all in [false, true] {
            for case in [Case::Direct, Case::Layered, Case::Collision, Case::Reset] {
                let collision = matches!(case, Case::Collision);
                let layered = matches!(case, Case::Layered);
                let reset = matches!(case, Case::Reset);
                let peer = ClientId::new(2);
                let f = Fixture::new(&[CLIENT, peer]);
                if layered {
                    // Only the missing dependency needs a change, and a later layer wins.
                    let layers = f.dir.path().join("config.d");
                    std::fs::create_dir_all(&layers).unwrap();
                    std::fs::write(
                        layers.join("zz.kdl"),
                        r#"configuration_edits { set "plugins" "yinz:strider" "cwd" { cwd "/project"; }; }"#,
                    )
                    .unwrap();
                }
                let seed = f.seed(&format!(
                    r#"{A}
plugins {{
    tool location="yinz:configuration" {{ cwd "/winner"; }}
    "yinz:strider" location="yinz:strider" {{ cwd "/old"; }}
}}
overlay_tab_plugins {{ tool; "yinz:strider"; }}"#
                ));
                if collision {
                    f.apply(
                        CLIENT,
                        r#"plugins { "yinz:strider" location="file:active/plugin.kdl"; }"#,
                        false,
                        false,
                    )
                    .unwrap();
                }
                let saved_cwd = if reset { "/old" } else { "/project" };
                let mut writer = f.client_config(CLIENT);
                let strider = writer.plugins.aliases.get_mut("yinz:strider").unwrap();
                strider.initial_cwd = Some(saved_cwd.into());
                let peer_cwd = if layered { "/winner" } else { "/peer" };
                let peer_target = if collision {
                    "file:active/plugin.kdl"
                } else {
                    "yinz:configuration"
                };
                f.apply(
                    peer,
                    &format!(
                        r#"plugins {{
    tool location="{peer_target}" {{ cwd "{peer_cwd}"; view "active"; }}
    unrelated location="yinz:status-bar"
}}
configuration_edits {{ remove "plugins" "yinz:strider"; }}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let requested = if layered { "/lower" } else { "/project" };
                let undo = if reset {
                    r#"reset "plugins" "yinz:strider" "cwd""#
                } else {
                    ""
                };
                let fragment = format!(
                    r#"{B}
configuration_edits {{
    set "plugins" "tool" "cwd" {{ cwd "/winner"; }}
    set "plugins" "yinz:strider" "cwd" {{ cwd "{requested}"; }}
    {undo}
}}"#
                );
                f.state.write().unwrap().remove_client(peer);
                let mut expected = f.with(|s| {
                    s.session_configuration.remove_client(peer);
                    s.senders.session.retire_attachment(peer);
                    let active = &s.session_configuration.thread_config;
                    assert!(!active.plugins.aliases.contains_key("yinz:strider"));
                    assert!(active.resolved_overlay_tab_plugins().unwrap()[1]
                        .initial_cwd
                        .is_none());
                    assert!(f
                        .dirs()
                        .replay_saved_settings(None, active, &fragment)
                        .is_err());
                    active.as_ref().clone()
                });
                let tool = expected.plugins.aliases.get_mut("tool").unwrap();
                tool.initial_cwd = Some("/winner".into());
                if !reset {
                    expected.plugins.aliases.insert(
                        "yinz:strider".into(),
                        writer.plugins.aliases["yinz:strider"].clone(),
                    );
                }
                if collision {
                    // The composed tabs would open the peer's first target twice.
                    assert!(expected.resolved_overlay_tab_plugins().is_err());
                    expected
                        .plugins
                        .aliases
                        .insert("tool".into(), writer.plugins.aliases["tool"].clone());
                }
                let tabs = expected.resolved_overlay_tab_plugins().unwrap();
                assert_eq!(tabs[0].initial_cwd.as_deref(), Some(Path::new("/winner")));
                assert_eq!(
                    tabs[1].initial_cwd.as_deref(),
                    (!reset).then_some(Path::new("/project"))
                );
                f.drain();

                f.apply(CLIENT, &fragment, true, all).unwrap();
                let screen = mixed_save_screen(&f, &expected.plugins);
                assert_eq!(screen.overlay_tab_plugins, tabs);
                let check = || {
                    let live = f.client_config(CLIENT);
                    assert_eq!(live.plugin_runners["demo"].program, "B");
                    assert_eq!(
                        live.resolved_overlay_tab_plugins(),
                        writer.resolved_overlay_tab_plugins()
                    );
                    f.with(|s| {
                        let state = &s.session_configuration;
                        assert_eq!(
                            alias_cwd(&state.saved_config, "yinz:strider"),
                            Some(Path::new(saved_cwd))
                        );
                        assert_eq!(state.thread_config.plugins, expected.plugins);
                        assert_eq!(
                            state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                            tabs
                        );
                    });
                };
                check();
                f.drain();
                let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
                assert_eq!(
                    alias_cwd(&echo.config, "yinz:strider"),
                    Some(Path::new(saved_cwd))
                );
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    fn check_shared_overlay_deliveries(
        f: &Fixture,
        expected: &Config,
        messages: Vec<PluginInstruction>,
    ) {
        let tabs = expected.resolved_overlay_tab_plugins().unwrap();
        let check_aliases = |aliases: &PluginAliases| {
            assert_eq!(aliases, &expected.plugins);
            // Alias equality ignores the working directory.
            for (key, alias) in &expected.plugins.aliases {
                assert_eq!(aliases.aliases[key].initial_cwd, alias.initial_cwd);
            }
        };
        let mut messages = messages.into_iter();
        assert!(matches!(messages.next(),
            Some(PluginInstruction::ReplacePluginRunners(table)) if table["demo"].program == "B"
        ));
        let mut recipients = f.state.read().unwrap().interactive_clients.clone();
        for (instruction, _) in f.screen.try_iter() {
            let ScreenInstruction::Reconfigure {
                client_id, config, ..
            } = instruction
            else {
                panic!("expected a screen reconfigure");
            };
            assert!(recipients.remove(&client_id));
            assert_eq!(config.overlay_tab_plugins, tabs);
            check_aliases(&config.plugin_aliases);
            let Some(PluginInstruction::Reconfigure {
                client_id: recipient,
                plugin_aliases,
                was_written_to_disk: true,
                ..
            }) = messages.next()
            else {
                panic!("expected a saved plugin reconfigure");
            };
            assert_eq!(recipient, client_id);
            check_aliases(&plugin_aliases);
        }
        assert!(recipients.is_empty());
        assert!(matches!(
            messages.next(),
            Some(PluginInstruction::ReconcileBackgroundPlugins { plugins, .. })
                if plugins == expected.background_plugins
        ));
        let Some(PluginInstruction::DetectPluginConfigChanges(detected)) = messages.next() else {
            panic!("expected alias detection after saved reconfigures");
        };
        check_aliases(&detected);
        assert!(messages.next().is_none());
    }

    #[test]
    fn plugin_runners_mixed_save_shares_recovered_cwd_across_private_labels() {
        for all in [false, true] {
            check_shared_cwd_recovery(all, "");
            // Neither recipient needs to have the retained declarations.
            check_shared_cwd_recovery(all, "overlay_tab_plugins {}");
        }
    }

    fn check_shared_cwd_recovery(all: bool, private_tabs: &str) {
        let other = ClientId::new(2);
        let departed = ClientId::new(3);
        let web = "web { allow_non_loopback false; }";
        let fragment = format!(
            r#"{B}
mouse_mode false
{web}
configuration_edits {{ set "plugins" "tool" "cwd" {{ cwd "/winner"; }}; }}"#
        );
        let f = Fixture::new(&[CLIENT, other, departed]);
        let seed = f.seed(&format!(
            r#"{A}
mouse_mode false
{web}
plugins {{ tool location="yinz:strider" {{ cwd "/winner"; show_hidden_files false; }}; }}
overlay_tab_plugins {{ tool label="Files"; }}"#
        ));
        f.apply(
            CLIENT,
            &format!("mouse_mode true\n{private_tabs}"),
            false,
            false,
        )
        .unwrap();
        f.apply(
            other,
            r#"mouse_mode true
overlay_tab_plugins { tool label="Browse"; }"#,
            false,
            false,
        )
        .unwrap();
        let clients = [CLIENT, other].map(|id| (id, f.client_config(id)));
        assert_eq!(clients[0].1.plugins, clients[1].1.plugins);
        assert_ne!(
            clients[0].1.overlay_tab_plugins,
            clients[1].1.overlay_tab_plugins
        );
        f.apply(
            departed,
            r#"plugins { tool location="yinz:strider" { cwd "/peer"; show_hidden_files true; }; }
web { address "192.0.2.1"; allow_non_loopback true; }"#,
            false,
            false,
        )
        .unwrap();
        f.state.write().unwrap().remove_client(departed);
        let mut expected = f.with(|s| {
            s.session_configuration.remove_client(departed);
            s.senders.session.retire_attachment(departed);
            s.session_configuration.thread_config.as_ref().clone()
        });
        assert!(f
            .dirs()
            .replay_saved_settings(None, &expected, &fragment)
            .is_err());
        assert_eq!(alias_cwd(&expected, "tool"), Some(Path::new("/peer")));
        let tool = expected.plugins.aliases.get_mut("tool").unwrap();
        tool.initial_cwd = Some("/winner".into());
        let tabs = expected.resolved_overlay_tab_plugins().unwrap();
        assert_eq!(tabs[0].label, "Files");
        assert_eq!(tabs[0].configuration["show_hidden_files"], "true");
        let saved = seed.resolved.resolved_overlay_tab_plugins().unwrap();
        f.drain();

        f.apply(CLIENT, &fragment, true, all).unwrap();
        check_shared_overlay_deliveries(&f, &expected, f.messages());
        let check = || {
            for (id, before) in &clients {
                let live = f.client_config(*id);
                assert_eq!(live.options.mouse_mode, Some(false));
                assert_eq!(live.plugin_runners["demo"].program, "B");
                assert_eq!(live.overlay_tab_plugins, before.overlay_tab_plugins);
                assert_eq!(live.plugins, before.plugins);
                assert_eq!(alias_cwd(&live, "tool"), Some(Path::new("/winner")));
            }
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(state.thread_config.plugins, expected.plugins);
                assert_eq!(
                    state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                    tabs
                );
                assert_eq!(
                    state.saved_config.resolved_overlay_tab_plugins().unwrap(),
                    saved
                );
            });
        };
        check();
        f.drain();
        let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
        for _ in 0..2 {
            assert_eq!(
                handle_disk_change(&f.session, echo.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            check();
            f.silent();
        }
    }

    #[test]
    fn plugin_runners_mixed_save_shares_recovered_url_alias_across_recipients() {
        check_shared_url_recovery(false);
    }

    #[test]
    fn plugin_runners_mixed_save_keeps_active_tabs_when_matching_source_collides() {
        check_shared_url_recovery(true);
    }

    fn check_shared_url_recovery(collision: bool) {
        let other = ClientId::new(2);
        let departed = ClientId::new(3);
        let name = "yinz:strider";
        let project = Path::new("/project");
        for all in [false, true] {
            let f = Fixture::new(&[other, CLIENT, departed]);
            let seed = f.seed(&format!(
                r#"{A}
mouse_mode false
plugins {{ "yinz:strider" location="yinz:strider" {{ cwd "/old"; }}; }}
overlay_tab_plugins {{ "yinz:strider"; }}"#
            ));
            let clients = [(CLIENT, name, "one"), (other, "yinz:configuration", "two")];
            for (id, target, view) in clients {
                f.apply(
                    id,
                    &format!(
                        r#"mouse_mode true
plugins {{ "yinz:strider" location="{target}" {{ view "{view}"; }}; }}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
            }
            let active = if collision {
                // Only the second recipient matches the active declarations.
                // Its URL alias would collide with the shared unrelated target.
                f.apply(
                    other,
                    r#"plugins { unrelated location="yinz:status-bar"; }
overlay_tab_plugins { "yinz:strider"; unrelated; }"#,
                    false,
                    false,
                )
                .unwrap();
                r#"plugins { unrelated location="yinz:configuration"; }
overlay_tab_plugins { "yinz:strider"; unrelated; }"#
            } else {
                r#"plugins { unrelated location="yinz:status-bar"; }"#
            };
            f.apply(
                departed,
                &format!(
                    r#"{active}
configuration_edits {{ remove "plugins" "yinz:strider"; }}"#
                ),
                false,
                false,
            )
            .unwrap();
            f.state.write().unwrap().remove_client(departed);
            let mut expected = f.with(|s| {
                s.session_configuration.remove_client(departed);
                s.senders.session.retire_attachment(departed);
                s.session_configuration.thread_config.as_ref().clone()
            });
            assert!(!expected.plugins.aliases.contains_key(name));
            assert!(expected.plugins.aliases.contains_key("unrelated"));
            if collision {
                let matching = f.client_config(other);
                assert_eq!(matching.overlay_tab_plugins, expected.overlay_tab_plugins);
                expected
                    .plugins
                    .aliases
                    .insert(name.into(), matching.plugins.aliases[name].clone());
                assert!(expected.resolved_overlay_tab_plugins().is_err());
            }
            let mut alias = f.client_config(CLIENT).plugins.aliases[name].clone();
            alias.initial_cwd = Some(project.into());
            expected.plugins.aliases.insert(name.into(), alias);
            let tabs = expected.resolved_overlay_tab_plugins().unwrap();
            assert_eq!(tabs[0].location, name);
            assert_eq!(tabs[0].configuration["view"], "one");
            assert_eq!(tabs[0].initial_cwd.as_deref(), Some(project));
            f.drain();

            f.apply(
                other,
                &format!(
                    r#"{B}
mouse_mode false
configuration_edits {{ set "plugins" "yinz:strider" "cwd" {{ cwd "/project"; }}; }}"#
                ),
                true,
                all,
            )
            .unwrap();
            check_shared_overlay_deliveries(&f, &expected, f.messages());
            let check = || {
                for (id, target, view) in clients {
                    let live = f.client_config(id);
                    assert_eq!(live.options.mouse_mode, Some(false));
                    assert_eq!(live.plugin_runners["demo"].program, "B");
                    let private = live.resolved_overlay_tab_plugins().unwrap();
                    assert_eq!(private[0].location, target);
                    assert_eq!(private[0].configuration["view"], view);
                    assert_eq!(private[0].initial_cwd.as_deref(), Some(project));
                }
                f.with(|s| {
                    let state = &s.session_configuration;
                    assert_eq!(state.thread_config.plugins, expected.plugins);
                    assert_eq!(alias_cwd(&state.thread_config, name), Some(project));
                    assert_eq!(
                        state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                        tabs
                    );
                    let saved = state.saved_config.resolved_overlay_tab_plugins().unwrap();
                    assert!(saved[0].configuration.is_empty());
                    assert_eq!(saved[0].initial_cwd.as_deref(), Some(project));
                });
            };
            check();
            f.drain();
            let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_recovers_matching_options_on_missing_peer_alias() {
        for all in [false, true] {
            for (option, edit) in [
                ("mouse_mode false", ""),
                ("", r#"set "mouse_mode" { mouse_mode false; }"#),
            ] {
                let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
                let seed = f.seed(&format!(
                    r#"{A}
mouse_mode false
plugins {{ aux location="file:aux/plugin.kdl" {{ cwd "/old"; }}; }}"#
                ));
                let ids = f.state.read().unwrap().interactive_client_ids();
                let (writer, peer) = (ids[0], ids[1]);
                f.apply(
                    peer,
                    r#"mouse_mode true
theme "dayfox"
configuration_edits { remove "plugins" "aux"; }"#,
                    false,
                    false,
                )
                .unwrap();
                f.rebind(
                    peer,
                    vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
                    vec![],
                    false,
                )
                .unwrap();
                let mut expected = f.client_config(peer);
                let fragment = format!(
                    r#"{B}
{option}
configuration_edits {{
    set "plugins" "aux" "cwd" {{ cwd "/old"; }}
    {edit}
}}"#
                );
                let error = f
                    .dirs()
                    .replay_saved_settings(None, &expected, &fragment)
                    .unwrap_err();
                assert!(error.diagnostic_message().contains("alias aux requires"));
                f.with(|s| s.pending_mouse_updates.clear());
                f.drain();
                f.apply(writer, &fragment, true, all).unwrap();
                f.with(|s| assert_eq!(s.pending_mouse_updates, [(peer, false)]));
                assert_eq!(f.screen_reconfigures(), [(peer, expected.keybinds.clone())]);
                let written = f.dirs().observe(None).unwrap().resolved;
                assert_eq!(written.plugin_runners["demo"].program, "B");
                assert_eq!(written.options.mouse_mode, Some(false));
                assert_eq!(alias_cwd(&written, "aux"), Some(Path::new("/old")));
                expected.options.mouse_mode = Some(false);
                expected.plugin_runners.clone_from(&written.plugin_runners);
                let check = || {
                    assert!(f.client_config(peer).same_settings(&expected));
                    assert!(f.client_config(writer).same_settings(&written));
                };
                check();
                f.drain();
                let echo = f.observe_change(seed, |c| c.same_settings(&written));
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_recovers_keybinds_on_missing_peer_alias() {
        for all in [false, true] {
            for (tabs, declarations, edits, remove_binding, writer_alias) in [
                (
                    "",
                    r#"keybinds { normal { bind "Ctrl Alt y" { NewPane; }; }; }"#,
                    "",
                    false,
                    false,
                ),
                (
                    "overlay_tab_plugins {}",
                    r#"overlay_tab_plugins {}
keybinds { normal { bind "Ctrl Alt y" { NewPane; }; }; }"#,
                    "",
                    false,
                    false,
                ),
                (
                    "overlay_tab_plugins {}",
                    r#"keybinds { normal { bind "Ctrl Alt y" { NewPane; }; }; }"#,
                    r#"reset "overlay_tab_plugins"
    set "overlay_tab_plugins" { overlay_tab_plugins {}; }"#,
                    false,
                    false,
                ),
                (
                    r#"overlay_tab_plugins { strider label="Saved"; }"#,
                    r#"overlay_tab_plugins { strider label="Saved"; }
keybinds { normal { bind "Ctrl Alt y" { NewPane; }; }; }"#,
                    CANCEL_LIST,
                    false,
                    true,
                ),
                (
                    r#"overlay_tab_plugins { strider label="Saved"; }"#,
                    "",
                    r#"set "overlay_tab_plugins" { overlay_tab_plugins { strider label="Saved"; }; }
    set "keybinds" "normal" "bind:[\"Ctrl Alt y\"]" { bind "Ctrl Alt y" { NewPane; }; }
    set "keybinds" "normal" "bind:[\"Ctrl Alt z\"]" { bind "Ctrl Alt z" { NewPane; }; }
    reset "keybinds" "normal" "bind:[\"Ctrl Alt z\"]"
    remove "keybinds" "normal" "bind:[\"Ctrl Alt u\"]""#,
                    true,
                    true,
                ),
            ] {
                let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
                let seed = f.seed(&format!(
                    r#"{A}
{tabs}
keybinds {{ normal {{ bind "Ctrl Alt y" {{ NewPane; }}; }}; }}
plugins {{ aux location="file:aux/plugin.kdl" {{ cwd "/old"; }}; }}"#
                ));
                let saved_tabs = seed.resolved.resolved_overlay_tab_plugins().unwrap();
                let ids = f.state.read().unwrap().interactive_client_ids();
                let (writer, peer) = (ids[0], ids[1]);
                f.apply(
                    peer,
                    r#"overlay_tab_plugins { "yinz:configuration"; "yinz:strider"; }
plugins { strider location="yinz:strider" { cwd "/private"; }; }
configuration_edits { remove "plugins" "aux"; }"#,
                    false,
                    false,
                )
                .unwrap();
                let mode = InputMode::Normal;
                let private = ["Ctrl Alt y", "Ctrl Alt z", "Ctrl Alt u", "Ctrl Alt x"]
                    .map(|chord| (mode, key(chord), vec![Action::Quit]));
                f.rebind(peer, private.into(), vec![], false).unwrap();
                let mut expected = f.client_config(peer);
                let active_tabs = expected.resolved_overlay_tab_plugins().unwrap();
                assert_eq!(active_tabs.len(), 2);
                // Omission preserves the active group. An explicit list,
                // including an empty one, takes its dependencies from the writer.
                let shared_tabs = if tabs.is_empty() {
                    &active_tabs
                } else {
                    &saved_tabs
                };
                assert_eq!(
                    bound(&expected.keybinds, mode, "Ctrl Alt y"),
                    Some(vec![Action::Quit])
                );
                let fragment = format!(
                    r#"{B}
{declarations}
configuration_edits {{
    set "plugins" "aux" "cwd" {{ cwd "/old"; }}
    {edits}
}}"#
                );
                let error = f
                    .dirs()
                    .replay_saved_settings(None, &expected, &fragment)
                    .unwrap_err();
                assert!(error.diagnostic_message().contains("alias aux requires"));
                f.drain();
                f.apply(writer, &fragment, true, all).unwrap();
                let written = f.dirs().observe(None).unwrap().resolved;
                assert_eq!(written.plugin_runners["demo"].program, "B");
                assert_eq!(written.resolved_overlay_tab_plugins().unwrap(), saved_tabs);
                assert_eq!(
                    written.overlay_tab_plugins,
                    seed.resolved.overlay_tab_plugins
                );
                if tabs == "overlay_tab_plugins {}" {
                    assert_eq!(written.overlay_tab_plugins, Some(vec![]));
                }
                assert_eq!(written.keybinds, seed.resolved.keybinds);
                assert_eq!(
                    bound(&written.keybinds, mode, "Ctrl Alt y"),
                    Some(vec![new_pane()])
                );
                expected.plugin_runners.clone_from(&written.plugin_runners);
                // Reset restores the peer's z binding. The untouched x also
                // stays private, while only the editor case removes u.
                let keys = expected.keybinds.get_input_mode_mut(&mode);
                keys.insert(key("Ctrl Alt y"), vec![new_pane()]);
                if remove_binding {
                    keys.remove(&key("Ctrl Alt u"));
                }
                let check = || {
                    f.with(|s| {
                        let state = &s.session_configuration;
                        assert_eq!(
                            bound(state.get_client_keybinds(&peer), mode, "Ctrl Alt y"),
                            Some(vec![new_pane()])
                        );
                        assert_eq!(state.get_client_keybinds(&peer), &expected.keybinds);
                        assert!(state
                            .get_client_configuration(&peer)
                            .same_settings(&expected));
                        assert!(state
                            .get_client_configuration(&writer)
                            .same_settings(&written));
                        assert!(state.saved_config.same_settings(&written));
                        assert_eq!(
                            &state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                            shared_tabs
                        );
                    });
                };
                // Only the peer needs a keymap update.
                let ScreenInstruction::Reconfigure {
                    client_id,
                    keybinds,
                    config,
                } = f.screen.try_recv().unwrap().0
                else {
                    panic!("expected a screen reconfigure");
                };
                assert_eq!(client_id, peer);
                assert_eq!(keybinds, expected.keybinds);
                assert_eq!(&config.overlay_tab_plugins, shared_tabs);
                let strider = &config.plugin_aliases.aliases["strider"];
                if !writer_alias {
                    // Neither list uses the alias, so its private cwd survives.
                    assert_eq!(strider.initial_cwd.as_deref(), Some(Path::new("/private")));
                } else {
                    assert_eq!(
                        strider.initial_cwd,
                        written.plugins.aliases["strider"].initial_cwd
                    );
                }
                assert!(f.screen.is_empty());
                check();
                assert_eq!(
                    f.plugin_messages(),
                    (vec![(peer, Some(expected.keybinds.clone()), true)], vec![])
                );
                f.drain();
                let echo = f.observe_change(seed, |c| c.same_settings(&written));
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    #[test]
    fn mixed_save_preserves_peer_binding_with_overlay_declaration_at_eof() {
        for all in [false, true] {
            let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
            f.seed(&format!("{A}\noverlay_tab_plugins {{}}"));
            let ids = f.state.read().unwrap().interactive_client_ids();
            let (writer, peer) = (ids[0], ids[1]);
            f.rebind(
                peer,
                vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
                vec![],
                false,
            )
            .unwrap();
            let private = f.client_config(peer).keybinds;
            let original = f.client_config(writer).keybinds;
            assert_ne!(private, original);
            f.drain();

            // The final declaration has no terminator until replay moves it before the edits.
            let fragment = format!(
                "{B}\nconfiguration_edits {{ {REMOVE_FINDER}; }}\noverlay_tab_plugins {{}}"
            );
            f.apply(writer, &fragment, true, all).unwrap();
            let written = f.dirs().observe(None).unwrap().resolved;
            assert_eq!(written.plugin_runners["demo"].program, "B");
            assert_eq!(written.overlay_tab_plugins, Some(vec![]));
            assert_eq!(written.keybinds, original);
            for (id, keys) in [(peer, private), (writer, original)] {
                let live = f.client_config(id);
                assert_eq!(
                    bound(&live.keybinds, InputMode::Normal, "Ctrl Alt y"),
                    bound(&keys, InputMode::Normal, "Ctrl Alt y")
                );
                assert_eq!(live.keybinds, keys);
                assert_eq!(live.plugin_runners, written.plugin_runners);
                assert_eq!(live.overlay_tab_plugins, written.overlay_tab_plugins);
            }
            assert!(f.screen_reconfigures().is_empty());
            assert_eq!(f.plugin_messages(), (vec![], vec![]));
        }
    }

    #[test]
    fn mixed_save_overlay_intent_follows_managed_order() {
        let f = Fixture::new(&[CLIENT]);
        let disk = f.with(|s| s.disk_source());
        let base =
            Config::from_kdl(r#"overlay_tab_plugins { "yinz:configuration"; }"#, None).unwrap();
        for (declaration, patches, intent, locations) in [
            (
                "",
                r#"set "overlay_tab_plugins" "a" { a; }
reset "overlay_tab_plugins""#,
                None,
                vec!["yinz:configuration"],
            ),
            (
                "",
                r#"set "overlay_tab_plugins" { overlay_tab_plugins { a; }; }
reset "overlay_tab_plugins" "yinz:configuration""#,
                Some(TabEdit::WholeList),
                vec!["a", "yinz:configuration"],
            ),
            (
                "",
                r#"set "overlay_tab_plugins" "a" { a; }
set "overlay_tab_plugins" "b" { b; }
set "overlay_tab_plugins" "a" { a label="Last"; }"#,
                Some(TabEdit::Child),
                vec!["yinz:configuration", "b", "a"],
            ),
            (
                "overlay_tab_plugins { declared; }",
                CANCEL_LIST,
                Some(TabEdit::WholeList),
                vec!["declared"],
            ),
        ] {
            let saved = SavedEdits::read(&format!(
                "{declaration}\nconfiguration_edits {{\n{patches}\n}}"
            ))
            .unwrap();
            assert_eq!(saved.tab_edit, intent);
            let projected = saved.project(&disk, &base).unwrap().unwrap();
            assert_eq!(
                projected
                    .iter()
                    .map(|tab| tab.location.as_str())
                    .collect::<Vec<_>>(),
                locations
            );
        }
    }

    const CANCEL_LIST: &str = r#"set "overlay_tab_plugins" { overlay_tab_plugins { strider; }; }
    reset "overlay_tab_plugins""#;
    const CANCEL_CHILD: &str = r#"remove "overlay_tab_plugins" "yinz:strider"
    set "overlay_tab_plugins" "yinz:strider" { "yinz:strider" label="Temporary"; }
    reset "overlay_tab_plugins" "yinz:strider""#;
    const REMOVE_FINDER: &str = r#"remove "overlay_tab_plugins" "yinz:file-finder""#;

    enum TabSave {
        CanceledList,
        CanceledListThreadFailure,
        CanceledChild,
        CanceledChildOwnerLast,
        RemoveSibling,
        RemoveSiblingThreadFailure,
        ShadowedRemoval,
        ShadowedList,
    }

    #[test]
    fn mixed_save_canceled_list() {
        for all in [false, true] {
            check_saved_tabs(all, TabSave::CanceledList);
            check_saved_tabs(all, TabSave::CanceledListThreadFailure);
            check_saved_tabs(all, TabSave::ShadowedList);
        }
    }

    #[test]
    fn mixed_save_canceled_child() {
        for all in [false, true] {
            check_saved_tabs(all, TabSave::CanceledChild);
            check_saved_tabs(all, TabSave::CanceledChildOwnerLast);
        }
    }

    #[test]
    fn mixed_save_canceled_child_with_surviving_sibling() {
        for all in [false, true] {
            check_saved_tabs(all, TabSave::RemoveSibling);
            check_saved_tabs(all, TabSave::RemoveSiblingThreadFailure);
            check_saved_tabs(all, TabSave::ShadowedRemoval);
        }
    }

    fn check_saved_tabs(all: bool, case: TabSave) {
        use TabSave::*;
        let f = Fixture::new(&[CLIENT, ClientId::new(2), ClientId::new(3)]);
        let ids = f.state.read().unwrap().interactive_client_ids();
        let (writer, peer, owner) = (ids[0], ids[1], ids[2]);
        let omitted = matches!(case, CanceledList | CanceledListThreadFailure);
        let later = matches!(case, ShadowedRemoval | ShadowedList);
        let missing_peer = !matches!(case, CanceledListThreadFailure);
        let missing_active = matches!(case, CanceledListThreadFailure | RemoveSiblingThreadFailure);
        let remove = matches!(
            case,
            RemoveSibling | RemoveSiblingThreadFailure | ShadowedRemoval
        );
        let owner_last = remove || matches!(case, CanceledChildOwnerLast);
        let combined = format!("{CANCEL_CHILD}\n    {REMOVE_FINDER}");
        let edits = match case {
            CanceledList | CanceledListThreadFailure => CANCEL_LIST,
            ShadowedList => r#"set "overlay_tab_plugins" { overlay_tab_plugins {}; }"#,
            CanceledChild | CanceledChildOwnerLast => CANCEL_CHILD,
            RemoveSibling | RemoveSiblingThreadFailure | ShadowedRemoval => &combined,
        };
        let tabs = if omitted {
            ""
        } else {
            r#"overlay_tab_plugins { "yinz:strider" label="First"; "yinz:configuration" label="Second"; }"#
        };
        let binding = r#"keybinds { normal { bind "Ctrl Alt y" { NewPane; }; }; }"#;
        let primary = format!(
            r#"{A}
{tabs}
{binding}
plugins {{ aux location="file:aux/plugin.kdl" {{ cwd "/old"; }}; }}"#
        );
        if later {
            std::fs::create_dir(f.managed().parent().unwrap()).unwrap();
            std::fs::write(
                f.dir.path().join("config.d/zz.kdl"),
                r#"overlay_tab_plugins { "yinz:file-finder" label="Later"; strider; }"#,
            )
            .unwrap();
        }
        let seed = f.seed(&primary);
        assert_eq!(seed.resolved.overlay_tab_plugins.is_none(), omitted);
        let private = r#"overlay_tab_plugins { "yinz:configuration" label="Private"; "yinz:file-finder"; }
plugins { strider location="yinz:strider" { cwd "/private"; }; }"#;
        let missing = r#"configuration_edits { remove "plugins" "aux"; }"#;
        if missing_peer {
            f.apply(peer, &format!("{private}\n{missing}"), false, false)
                .unwrap();
        }
        f.rebind(
            peer,
            vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
            vec![],
            false,
        )
        .unwrap();
        if owner_last || !missing_peer {
            let group = r#"overlay_tab_plugins { "yinz:strider" label="Start"; custom label="Keep"; "yinz:file-finder"; }
plugins { custom location="file:custom/plugin.kdl" { cwd "/owner"; }; }"#;
            f.apply(
                owner,
                if owner_last { group } else { private },
                false,
                false,
            )
            .unwrap();
        }
        let (mut shared, mut theme) = f.with(|s| {
            let state = &mut s.session_configuration;
            if owner_last {
                // Give the theme its own order and labels, independent of the writer.
                let mut source = state.get_client_configuration(&owner);
                let tabs = source.overlay_tab_plugins.as_mut().unwrap();
                tabs.swap(1, 2);
                tabs[0].label = "Theme".into();
                state.set_application_theme_source(source);
            }
            if missing_active {
                // Only the thread base lacks this dependency among the successful clients.
                Arc::make_mut(&mut state.thread_config)
                    .plugins
                    .aliases
                    .remove("aux");
            }
            (
                state.thread_config.as_ref().clone(),
                state.application_theme_source().clone(),
            )
        });
        let fragment = format!(
            r#"{B}
{binding}
configuration_edits {{
    set "plugins" "aux" "cwd" {{ cwd "/old"; }}
    {edits}
}}"#
        );
        let replay = |base: &Config| f.dirs().replay_saved_settings(None, base, &fragment);
        let mut expected: HashMap<_, _> = ids.iter().map(|&id| (id, f.client_config(id))).collect();
        if missing_peer {
            assert!(replay(&expected[&peer])
                .unwrap_err()
                .diagnostic_message()
                .contains("alias aux requires"));
        }
        if missing_active {
            assert!(replay(&shared)
                .unwrap_err()
                .diagnostic_message()
                .contains("alias aux requires"));
        }
        let mut recipients = HashSet::from([writer, peer]);
        let remove_finder = |base: &mut Config| {
            if let Some(tabs) = &mut base.overlay_tab_plugins {
                tabs.retain(|tab| tab.location != "yinz:file-finder");
            }
        };
        if owner_last {
            let mut reordered = expected[&owner].clone();
            reordered
                .overlay_tab_plugins
                .as_mut()
                .unwrap()
                .rotate_left(1);
            if remove {
                remove_finder(&mut reordered);
                remove_finder(expected.get_mut(&owner).unwrap());
                remove_finder(&mut shared);
                remove_finder(&mut theme);
                recipients.insert(owner);
            }
            assert_eq!(
                replay(&f.client_config(owner)).unwrap().overlay_tab_plugins,
                reordered.overlay_tab_plugins
            );
        }
        if later {
            if matches!(case, ShadowedList) {
                shared.plugins.aliases.insert(
                    "strider".into(),
                    seed.resolved.plugins.aliases["strider"].clone(),
                );
            }
            for base in expected.values_mut().chain([&mut shared, &mut theme]) {
                base.overlay_tab_plugins
                    .clone_from(&seed.resolved.overlay_tab_plugins);
            }
        }
        let keys = expected
            .get_mut(&peer)
            .unwrap()
            .keybinds
            .get_input_mode_mut(&InputMode::Normal);
        assert_eq!(
            keys.insert(key("Ctrl Alt y"), vec![new_pane()]),
            Some(vec![Action::Quit])
        );
        f.drain();
        f.apply(writer, &fragment, true, all).unwrap();
        let written = f.dirs().observe(None).unwrap().resolved;
        assert_eq!(written.plugin_runners["demo"].program, "B");
        assert_eq!(
            written.overlay_tab_plugins,
            seed.resolved.overlay_tab_plugins
        );
        assert_eq!(
            std::fs::read_to_string(f.dir.path().join("config.kdl")).unwrap(),
            primary
        );
        let managed = std::fs::read_to_string(f.managed()).unwrap();
        let doc = managed.parse().unwrap();
        yinz_config::kdl::options::from_kdl(&doc).unwrap();
        let patches = editor::patches_from_kdl(doc.get(editor::EDITS_BLOCK).unwrap()).unwrap();
        let overlays: Vec<_> = patches
            .iter()
            .filter(|p| p.path[0] == "overlay_tab_plugins")
            .collect();
        assert_eq!(
            overlays.len(),
            usize::from(remove || matches!(case, ShadowedList))
        );
        if matches!(case, ShadowedList) {
            assert_eq!(overlays[0].path, ["overlay_tab_plugins"]);
            assert!(overlays[0].node.is_some());
        }
        if remove {
            assert_eq!(
                overlays[0].path,
                ["overlay_tab_plugins", "yinz:file-finder"]
            );
            assert!(!overlays[0].reset && overlays[0].node.is_none());
        }
        let direct = replay(&written).unwrap();
        if omitted {
            assert_eq!(direct.overlay_tab_plugins, Some(vec![]));
        } else if later {
            assert_ne!(direct.overlay_tab_plugins, written.overlay_tab_plugins);
        } else {
            let mut reversed = seed.resolved.overlay_tab_plugins.clone().unwrap();
            reversed.reverse();
            assert_eq!(direct.overlay_tab_plugins, Some(reversed));
        }
        let check_tabs = |actual: &Config, before: &Config| {
            assert_eq!(actual.overlay_tab_plugins, before.overlay_tab_plugins);
            assert_eq!(
                actual.resolved_overlay_tab_plugins().unwrap(),
                before.resolved_overlay_tab_plugins().unwrap()
            );
            assert_aliases(&actual.plugins, &before.plugins);
        };
        let check = || {
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(
                    state.saved_config.overlay_tab_plugins,
                    written.overlay_tab_plugins
                );
                assert_eq!(state.saved_config.plugin_runners, written.plugin_runners);
                for (id, before) in &expected {
                    let effective = state.get_client_configuration(id);
                    assert_eq!(effective.plugin_runners, written.plugin_runners);
                    assert_eq!(effective.keybinds, before.keybinds);
                    check_tabs(&effective, before);
                    check_tabs(&state.base_client_configuration(id), before);
                }
                check_tabs(state.application_theme_source(), &theme);
                check_tabs(&state.thread_config, &shared);
            })
        };
        let mut screens = recipients.clone();
        for (instruction, _) in f.screen.try_iter() {
            let ScreenInstruction::Reconfigure {
                client_id,
                keybinds,
                config,
            } = instruction
            else {
                panic!("unexpected screen instruction")
            };
            assert!(screens.remove(&client_id));
            assert_eq!(keybinds, expected[&client_id].keybinds);
            assert_eq!(
                config.overlay_tab_plugins,
                shared.resolved_overlay_tab_plugins().unwrap()
            );
            assert_aliases(&config.plugin_aliases, &shared.plugins);
        }
        assert!(screens.is_empty(), "missing {screens:?}");
        let (plugins, failures) = f.plugin_messages();
        assert!(failures.is_empty());
        for (id, keys, saved) in plugins {
            assert!(recipients.remove(&id) && saved);
            assert_eq!(keys.as_ref(), Some(&expected[&id].keybinds));
        }
        assert!(recipients.is_empty());
        check();
        f.drain();
        let echo = f.observe_change(seed, |c| c.same_settings(&written));
        for _ in 0..2 {
            assert_eq!(
                handle_disk_change(&f.session, echo.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            check();
            f.silent();
        }
    }

    #[test]
    fn mixed_save_storage_failure_reports_live_scope() {
        for all in [false, true] {
            for (binding, runners, mirror) in [
                (false, true, true),
                (true, true, false),
                (true, false, false),
                (false, true, false),
                (false, false, false),
            ] {
                let changed = binding || mirror;
                let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
                let primary = format!(
                    "{A}\nmirror_session false\nkeybinds {{ normal {{ bind \"Ctrl Alt y\" {{ NewPane; }}; }}; }}"
                );
                f.seed(&primary);
                let ids = f.state.read().unwrap().interactive_client_ids();
                let (writer, other) = if all {
                    (ids[0], ids[1])
                } else {
                    (ids[1], ids[0])
                };
                f.rebind(
                    writer,
                    vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
                    vec![],
                    false,
                )
                .unwrap();
                let mut expected = f.client_config(writer).keybinds;
                let untouched = f.client_config(other).keybinds;
                assert_eq!(
                    bound(&expected, InputMode::Normal, "Ctrl Alt y"),
                    Some(vec![Action::Quit])
                );
                assert_eq!(
                    bound(&untouched, InputMode::Normal, "Ctrl Alt y"),
                    Some(vec![new_pane()])
                );
                if binding {
                    expected
                        .get_input_mode_mut(&InputMode::Normal)
                        .insert(key("Ctrl Alt y"), vec![new_pane()]);
                }
                f.drain();
                let blocker = f.dir.path().join("config.d");
                std::fs::write(&blocker, "blocked").unwrap();
                let definitions = if runners {
                    r#"plugin_runners { demo "B"; sibling "S"; added "private-program"; }"#
                } else {
                    A
                };
                let action = if binding { "NewPane" } else { "Quit" };
                let fragment = if mirror {
                    format!("{definitions}\nmirror_session true")
                } else {
                    format!("{definitions}\nkeybinds {{ normal {{ bind \"Ctrl Alt y\" {{ {action}; }}; }}; }}")
                };
                let error = f
                    .apply(writer, &fragment, true, all)
                    .unwrap_err()
                    .to_string();
                let messages = f.messages();
                let mut messages = messages.iter();
                assert!(
                    matches!(messages.next(), Some(PluginInstruction::FailedToWriteConfigToDisk {
                    file_path: Some(path), reason: Some(reason)
                }) if *path == f.managed() && reason == &error)
                );
                let writer_after = f.client_config(writer);
                assert_eq!(writer_after.keybinds, expected);
                assert_eq!(writer_after.options.mirror_session, Some(mirror));
                assert_eq!(f.client_config(other).options.mirror_session, Some(false));
                assert_eq!(f.client_config(other).keybinds, untouched);
                let table = writer_after.plugin_runners;
                assert_eq!(table, f.client_config(other).plugin_runners);
                assert_eq!(table["demo"].program, if runners { "B" } else { "A" });
                assert_eq!(table["sibling"].program, "S");
                assert_eq!(
                    table.get("added").map(|runner| runner.program.as_str()),
                    runners.then_some("private-program")
                );
                if runners {
                    assert!(
                        matches!(messages.next(), Some(PluginInstruction::ReplacePluginRunners(sent)) if *sent == table)
                    );
                }
                if changed {
                    assert!(
                        matches!(messages.next(), Some(PluginInstruction::Reconfigure {
                        client_id, keybinds: Some(keys), was_written_to_disk: false, ..
                    }) if *client_id == writer && keys == &expected)
                    );
                }
                assert!(!messages.any(|m| matches!(
                    m,
                    PluginInstruction::ReplacePluginRunners(_)
                        | PluginInstruction::Reconfigure { .. }
                )));
                if changed {
                    let (
                        ScreenInstruction::Reconfigure {
                            client_id,
                            keybinds,
                            config,
                        },
                        _,
                    ) = f.screen.try_recv().unwrap()
                    else {
                        panic!("expected a screen reconfigure")
                    };
                    assert_eq!(client_id, writer);
                    assert_eq!(keybinds, expected);
                    assert_eq!(config.session_is_mirrored, mirror);
                }
                assert!(f.screen.is_empty());
                assert_eq!(
                    std::fs::read_to_string(f.dir.path().join("config.kdl")).unwrap(),
                    primary
                );
                assert_eq!(std::fs::read_to_string(&blocker).unwrap(), "blocked");
                let settings = if mirror {
                    format!("Settings changed for client {writer} (reconfiguration target). Session mirroring may move all clients to the same tab and pane.")
                } else if changed {
                    format!("Settings changed for client {writer} (reconfiguration target).")
                } else {
                    "Client settings unchanged.".into()
                };
                let registry = if runners {
                    "Session runners changed (added, demo)."
                } else {
                    "Session runners unchanged."
                };
                assert!(
                    error.starts_with(&format!("Changes not saved. {settings} {registry} ")),
                    "{error}"
                );
                assert!(
                    error.contains("failed to create") && error.contains(blocker.to_str().unwrap())
                );
                assert!(!error.contains("private-program") && !error.contains("sibling"));
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_removes_only_the_named_shared_tab() {
        for all in [false, true] {
            for (update_peer, peer_last) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let f = Fixture::new(&[CLIENT, ClientId::new(2), ClientId::new(3)]);
                // Exercise both a bystander and a peer needing a mouse update.
                let mouse = if update_peer { "mouse_mode false" } else { "" };
                let seed = f.seed(&format!(
                    r#"{A}
overlay_tab_plugins {{}}
{mouse}
plugins {{ aux location="file:aux/plugin.kdl" {{ cwd "/old"; }}; }}"#
                ));
                let ids = f.state.read().unwrap().interactive_client_ids();
                let (writer, peer, owner) = (ids[0], ids[1], ids[2]);
                let group = r#"overlay_tab_plugins { "yinz:strider"; "yinz:configuration"; "yinz:file-finder"; }"#;
                let remove_aux = r#"configuration_edits { remove "plugins" "aux"; }"#;
                let peer_mouse = if update_peer { "mouse_mode true" } else { "" };
                // The last update determines whether the active group also lacks aux.
                if peer_last {
                    f.apply(owner, group, false, false).unwrap();
                    f.apply(
                        peer,
                        &format!("{group}\n{peer_mouse}\n{remove_aux}"),
                        false,
                        false,
                    )
                    .unwrap();
                } else {
                    f.apply(peer, &format!("{peer_mouse}\n{remove_aux}"), false, false)
                        .unwrap();
                    f.apply(owner, group, false, false).unwrap();
                }
                let tabs = |client| {
                    f.client_config(client)
                        .resolved_overlay_tab_plugins()
                        .unwrap()
                };
                let private_tabs = tabs(peer);
                let mut siblings = tabs(owner);
                assert_eq!(siblings.len(), 3);
                if peer_last {
                    assert_eq!(private_tabs, siblings);
                } else {
                    assert!(private_tabs.is_empty());
                }
                assert_eq!(siblings.remove(0).location, "yinz:strider");
                let fragment = format!(
                    r#"{B}
{mouse}
configuration_edits {{
    set "plugins" "aux" "cwd" {{ cwd "/old"; }}
    remove "overlay_tab_plugins" "yinz:strider"
}}"#
                );
                let error = f
                    .dirs()
                    .replay_saved_settings(None, &f.client_config(peer), &fragment)
                    .unwrap_err();
                assert!(error.diagnostic_message().contains("alias aux requires"));
                f.with(|s| {
                    let active = &s.session_configuration.thread_config;
                    assert_eq!(active.resolved_overlay_tab_plugins().unwrap().len(), 3);
                    let replay = f.dirs().replay_saved_settings(None, active, &fragment);
                    if peer_last {
                        assert!(replay
                            .unwrap_err()
                            .diagnostic_message()
                            .contains("alias aux requires"));
                    } else {
                        assert_eq!(
                            replay.unwrap().resolved_overlay_tab_plugins().unwrap(),
                            siblings
                        );
                    }
                });
                f.drain();
                f.apply(writer, &fragment, true, all).unwrap();
                let mut recipients = HashSet::from([owner]);
                if update_peer {
                    recipients.insert(peer);
                }
                for (instruction, _) in f.screen.try_iter() {
                    let ScreenInstruction::Reconfigure {
                        client_id, config, ..
                    } = instruction
                    else {
                        panic!("expected a screen reconfigure");
                    };
                    assert_eq!(config.overlay_tab_plugins, siblings);
                    assert!(recipients.remove(&client_id));
                }
                assert!(recipients.is_empty());
                let check = || {
                    assert_eq!(tabs(owner), siblings);
                    assert!(tabs(writer).is_empty());
                    assert_eq!(tabs(peer), private_tabs);
                    if update_peer {
                        assert_eq!(f.client_config(peer).options.mouse_mode, Some(false));
                    }
                    f.with(|s| {
                        let state = &s.session_configuration;
                        assert_eq!(
                            state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                            siblings
                        );
                        assert_eq!(state.saved_config.plugin_runners["demo"].program, "B");
                    });
                };
                check();
                f.drain();
                let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_recovers_edited_alias_alongside_surviving_tab() {
        check_surviving_tab("tool", "tool", "unchanged", "unchanged");
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_missing_cwd() {
        // A bind node serializes with a child block, invalid as a tab entry.
        // Use unbind as the writer's tab and bind as the unchanged sibling.
        check_surviving_tab("unbind", "unbind:[]", "bind", "bind:[]");
    }

    fn check_surviving_tab(name: &str, key: &str, other: &str, other_key: &str) {
        use yinz_types::input::layout::PluginAlias;

        for all in [false, true] {
            let f = Fixture::new(&[CLIENT, ClientId::new(2), ClientId::new(3)]);
            let seed = f.seed(&format!(
                r#"{A}
plugins {{
    {name} location="yinz:strider" {{ cwd "/old"; }}
    aux location="file:aux/plugin.kdl" {{ cwd "/old"; }}
    {other} location="file:unchanged/plugin.kdl" {{ cwd "/old"; }}
}}
overlay_tab_plugins {{ {name}; }}"#
            ));
            // The all-client save uses the first interactive client as writer.
            let ids = f.state.read().unwrap().interactive_client_ids();
            let (writer, peer, departed) = (ids[0], ids[1], ids[2]);
            f.apply(
                peer,
                &format!(
                    r#"configuration_edits {{
    remove "plugins" "aux"
    set "plugins" "{key}" "cwd" {{ cwd "/project"; }}
}}"#
                ),
                false,
                false,
            )
            .unwrap();
            let private = f.client_config(peer);
            f.apply(
                departed,
                &format!(
                    r#"plugins {{ unrelated location="yinz:status-bar"; }}
overlay_tab_plugins {{ "yinz:file-finder"; "yinz:configuration"; }}
configuration_edits {{
    remove "plugins" "{key}"
    remove "plugins" "{other_key}"
}}"#
                ),
                false,
                false,
            )
            .unwrap();
            f.state.write().unwrap().remove_client(departed);
            let mut expected = f.with(|s| {
                s.session_configuration.remove_client(departed);
                s.senders.session.retire_attachment(departed);
                s.session_configuration.thread_config.as_ref().clone()
            });
            let fragment = format!(
                r#"{B}
configuration_edits {{
    set "plugins" "{key}" "cwd" {{ cwd "/project"; }}
    set "plugins" "aux" "cwd" {{ cwd "/old"; }}
    set "plugins" "{other_key}" "cwd" {{ cwd "/old"; }}
    remove "overlay_tab_plugins" "yinz:file-finder"
}}"#
            );
            for (base, missing) in [(&private, "aux"), (&expected, key)] {
                let error = f
                    .dirs()
                    .replay_saved_settings(None, base, &fragment)
                    .unwrap_err();
                assert!(error
                    .diagnostic_message()
                    .contains(&format!("alias {missing} requires")));
            }
            // Only the requested alias changed on disk. Leave the other removal and the
            // unrelated alias from the departed client in the shared map.
            assert!(!expected.plugins.aliases.contains_key(other));
            let replayed = f
                .dirs()
                .replay_saved_settings(None, &seed.resolved, &fragment)
                .unwrap();
            let mut tool = seed.resolved.plugins.aliases[name].clone();
            tool.initial_cwd = Some("/project".into());
            expected.plugins.aliases.insert(name.into(), tool);
            expected.overlay_tab_plugins.as_mut().unwrap().remove(0);
            let tabs = expected.resolved_overlay_tab_plugins().unwrap();
            assert_eq!(tabs.len(), 1);
            assert_eq!(tabs[0].location, "yinz:configuration");
            f.drain();

            f.apply(writer, &fragment, true, all).unwrap();
            let screen = mixed_save_screen_for(&f, writer, &expected.plugins);
            assert_eq!(screen.overlay_tab_plugins, tabs);
            let check_tool = |config: &Config| {
                let mut alias = RunPluginOrAlias::Alias(PluginAlias::new(name, &None, None));
                alias.populate_run_plugin_if_needed(&config.plugins);
                let plugin = alias.get_run_plugin().unwrap();
                assert_eq!(plugin.location_for_serialization(), "yinz:strider");
                assert_eq!(plugin.initial_cwd.as_deref(), Some(Path::new("/project")));
                assert_eq!(config.plugin_runners["demo"].program, "B");
            };
            let check = || {
                let live = f.client_config(peer);
                assert_aliases(&live.plugins, &private.plugins);
                assert_eq!(live.overlay_tab_plugins, private.overlay_tab_plugins);
                check_tool(&live);
                let live = f.client_config(writer);
                assert_aliases(&live.plugins, &replayed.plugins);
                assert_eq!(live.overlay_tab_plugins, seed.resolved.overlay_tab_plugins);
                check_tool(&live);
                f.with(|s| {
                    let state = &s.session_configuration;
                    check_tool(&state.saved_config);
                    check_tool(&state.thread_config);
                    assert_aliases(&state.thread_config.plugins, &expected.plugins);
                    assert_aliases(&state.saved_config.plugins, &replayed.plugins);
                    assert_eq!(
                        state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                        tabs
                    );
                });
            };
            check();
            f.drain();
            let echo = f.observe_change(seed.clone(), |c| c.plugin_runners["demo"].program == "B");
            check_tool(&echo.config);
            assert_eq!(
                SessionConfiguration::normalized_disk_settings(&seed.resolved, &echo.config),
                echo.config
            );
            assert_aliases(&echo.config.plugins, &replayed.plugins);
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_resolves_peer_layout_and_honors_later_binding() {
        let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(
            overlay.join("zz.kdl"),
            r#"keybinds { normal { bind "Ctrl Alt w" { NewPane; }; }; }"#,
        )
        .unwrap();
        for dir in ["layouts", "private"] {
            let path = f.dir.path().join(dir);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(
                path.join("dev.kdl"),
                format!(r#"layout {{ tab name="{dir}" {{ pane; }}; }}"#),
            )
            .unwrap();
        }
        let layout = r#"bind "Ctrl Alt t" { NewTab { layout "dev"; }; }"#;
        f.seed(&format!(
            r#"{A}
keybinds {{ normal {{ {layout}; }}; }}
plugins {{ aux location="file:aux/plugin.kdl" {{ cwd "/old"; }}; }}"#
        ));
        let ids = f.state.read().unwrap().interactive_client_ids();
        let (writer, peer) = (ids[0], ids[1]);
        f.apply(
            peer,
            &format!(
                r#"layout_dir {:?}
configuration_edits {{ remove "plugins" "aux"; }}"#,
                f.dir.path().join("private")
            ),
            false,
            false,
        )
        .unwrap();
        f.drain();
        f.apply(
            writer,
            &format!(
                r#"{B}
keybinds {{ normal {{ {layout}; bind "Ctrl Alt w" {{ Quit; }}; }}; }}
configuration_edits {{ set "plugins" "aux" "cwd" {{ cwd "/old"; }}; }}"#
            ),
            true,
            true,
        )
        .unwrap();
        // The same layout name resolves differently on the peer. Only the
        // binding shadowed by zz.kdl must come back from disk.
        let updates = f.screen_reconfigures();
        for (id, name) in [(writer, "layouts"), (peer, "private")] {
            let keys = f.client_config(id).keybinds;
            assert!(matches!(
                bound(&keys, InputMode::Normal, "Ctrl Alt t").as_deref(),
                Some([Action::NewTab { tab_name: Some(tab), .. }]) if tab == name
            ));
            assert_eq!(
                bound(&keys, InputMode::Normal, "Ctrl Alt w"),
                Some(vec![new_pane()])
            );
            assert!(updates.contains(&(id, keys)));
        }
    }

    /// The peer gets the whole save. Only its binding to the layout that it does not have is
    /// refused there, and the user hears of it once.
    #[test]
    fn a_saved_binding_is_unresolved_only_on_a_peer_without_the_layout() {
        for save_all in [false, true] {
            let peer = ClientId::new(2);
            let f = Fixture::new(&[CLIENT, peer]);
            for dir in ["layouts", "private"] {
                std::fs::create_dir_all(f.dir.path().join(dir)).unwrap();
            }
            let dev = "layout { tab name=\"dev\" { pane; }; }";
            std::fs::write(f.dir.path().join("layouts/dev.kdl"), dev).unwrap();
            let settings = r#"keybinds { normal {
                bind "Alt d" { NewTab { layout "dev"; }; }
                bind "Alt e" { Quit; }
            }; }"#;
            f.seed(&format!("{A}\n{settings}"));
            // The save repeats what the files say, so it is replayed over the peer's settings.
            let private = format!(
                r#"layout_dir {:?}
keybinds {{ normal {{ bind "Alt e" {{ Copy; }}; }}; }}"#,
                f.dir.path().join("private")
            );
            f.apply(peer, &private, false, false).unwrap();
            f.drain();
            let applied = f.apply(CLIENT, &format!("{B}\n{settings}"), true, save_all);
            // Only `yinz action reconfigure`, which is for all clients, has a caller to tell.
            assert_eq!(applied.is_err(), save_all, "{applied:?}");
            if let Err(error) = applied {
                let error = error.to_string();
                assert!(error.contains("private/dev.kdl"), "{error}");
            }
            let notices: Vec<_> = f
                .screen
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    ScreenInstruction::Notify(text, ..) => Some(text),
                    _ => None,
                })
                .collect();
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert!(notices[0].contains("private/dev.kdl"), "{notices:?}");
            for (client, missing) in [(CLIENT, false), (peer, true)] {
                let keys = f.client_config(client).keybinds;
                assert_eq!(
                    bound(&keys, InputMode::Normal, "Alt e"),
                    Some(vec![Action::Quit])
                );
                let dev = bound(&keys, InputMode::Normal, "Alt d").unwrap();
                assert_eq!(dev[0].unresolved_layout().is_some(), missing, "{dev:?}");
            }
            assert_eq!(f.reload().unresolved_layouts(), []);
        }
    }

    #[test]
    fn plugin_runners_mixed_save_skips_stale_alias_after_failed_peer_replay() {
        check_failed_peer_replay(None);
    }

    #[test]
    fn plugin_runners_mixed_save_keeps_active_tabs_when_alias_source_disables_grouping() {
        check_failed_peer_replay(Some("overlay_tab_plugins {}"));
    }

    #[test]
    fn plugin_runners_mixed_save_keeps_active_tabs_when_alias_source_has_other_tabs() {
        check_failed_peer_replay(Some(
            r#"overlay_tab_plugins { "yinz:configuration"; }
plugins { "yinz:strider" location="yinz:strider" { view "private"; }; }"#,
        ));
    }

    fn check_failed_peer_replay(private_tabs: Option<&str>) {
        let other = ClientId::new(2);
        let departed = ClientId::new(3);
        let name = "yinz:strider";
        let project = Path::new("/project");
        let fragment = format!(
            r#"{B}
mouse_mode true
configuration_edits {{
    set "plugins" "yinz:strider" "cwd" {{ cwd "/project"; }}
    set "plugins" "aux" "cwd" {{ cwd "/another"; }}
}}"#
        );
        for (all, save_only) in [(false, true), (false, false), (true, false)] {
            let f = if save_only && private_tabs.is_none() {
                // The departed writer saves against the saved configuration.
                // The only recipient is the peer whose replay fails.
                Fixture::new(&[CLIENT, departed])
            } else {
                Fixture::new(&[CLIENT, other, departed])
            };
            let layers = f.dir.path().join("config.d");
            std::fs::create_dir_all(&layers).unwrap();
            std::fs::write(layers.join("zz.kdl"), "mouse_mode false").unwrap();
            let seed = f.seed(&format!(
                r#"{A}
plugins {{
    "yinz:strider" location="yinz:strider" {{ cwd "/old"; }}
    aux location="file:aux/plugin.kdl" {{ cwd "/old"; }}
}}
overlay_tab_plugins {{ "yinz:strider"; }}"#
            ));
            // The all-client API stages its first interactive client. For the
            // targeted save always put the stale alias on the lower client ID.
            let (writer, peer) = if all {
                let clients = f.state.read().unwrap().interactive_client_ids();
                let mut attached = clients.into_iter().filter(|id| *id != departed);
                (attached.next().unwrap(), attached.next().unwrap())
            } else if save_only {
                (departed, CLIENT)
            } else {
                (other, CLIENT)
            };
            f.apply(
                peer,
                r#"mouse_mode true
configuration_edits { remove "plugins" "aux"; }"#,
                false,
                false,
            )
            .unwrap();
            let successful = if save_only { other } else { writer };
            let private = private_tabs.map(|tabs| {
                // The only matching recipient already has the desired cwd but
                // fails replay. The other recipient applies both edits.
                f.apply(
                    peer,
                    r#"plugins { "yinz:strider" location="yinz:strider" { cwd "/project"; }; }"#,
                    false,
                    false,
                )
                .unwrap();
                f.apply(
                    successful,
                    &format!("mouse_mode true\n{tabs}"),
                    false,
                    false,
                )
                .unwrap();
                f.client_config(successful)
            });
            f.apply(
                departed,
                r#"plugins { unrelated location="yinz:status-bar"; }
configuration_edits { remove "plugins" "yinz:strider"; }"#,
                false,
                false,
            )
            .unwrap();
            f.state.write().unwrap().remove_client(departed);
            let mut expected = f.with(|s| {
                s.session_configuration.remove_client(departed);
                s.senders.session.retire_attachment(departed);
                s.session_configuration.thread_config.as_ref().clone()
            });
            assert!(!expected.plugins.aliases.contains_key(name));
            let error = f
                .dirs()
                .replay_saved_settings(None, &f.client_config(peer), &fragment)
                .unwrap_err();
            assert!(
                error.diagnostic_message().contains("alias aux requires"),
                "{error:?}"
            );
            let applied = f
                .dirs()
                .replay_saved_settings(None, &f.client_config(writer), &fragment)
                .unwrap();
            expected
                .plugins
                .aliases
                .insert(name.into(), applied.plugins.aliases[name].clone());
            expected.plugins.aliases.get_mut("aux").unwrap().initial_cwd = Some("/another".into());
            let tabs = expected.resolved_overlay_tab_plugins().unwrap();
            assert_eq!(tabs[0].initial_cwd.as_deref(), Some(project));
            assert_eq!(tabs[0].location, name);
            assert_eq!(
                f.client_config(peer).overlay_tab_plugins,
                expected.overlay_tab_plugins
            );
            if let Some(private) = &private {
                assert_ne!(private.overlay_tab_plugins, expected.overlay_tab_plugins);
            }
            f.drain();

            f.apply(writer, &fragment, true, all).unwrap();
            check_shared_overlay_deliveries(&f, &expected, f.messages());
            let check = || {
                let live = f.client_config(peer);
                assert_eq!(live.options.mouse_mode, Some(false));
                assert!(!live.plugins.aliases.contains_key("aux"));
                assert_eq!(live.overlay_tab_plugins, expected.overlay_tab_plugins);
                if let Some(private) = &private {
                    assert_eq!(alias_cwd(&live, name), Some(project));
                    let live = f.client_config(successful);
                    assert_eq!(live.options.mouse_mode, Some(false));
                    assert_eq!(live.overlay_tab_plugins, private.overlay_tab_plugins);
                    assert_eq!(live.plugins, private.plugins);
                    assert_eq!(alias_cwd(&live, name), Some(project));
                    assert_eq!(alias_cwd(&live, "aux"), Some(Path::new("/another")));
                } else {
                    assert_eq!(alias_cwd(&live, name), Some(Path::new("/old")));
                }
                if !save_only {
                    assert_eq!(alias_cwd(&f.client_config(writer), name), Some(project));
                }
                f.with(|s| {
                    let state = &s.session_configuration;
                    assert_eq!(alias_cwd(&state.saved_config, name), Some(project));
                    assert_eq!(
                        state.saved_config.overlay_tab_plugins,
                        expected.overlay_tab_plugins
                    );
                    assert_eq!(state.thread_config.plugins, expected.plugins);
                    assert_eq!(alias_cwd(&state.thread_config, name), Some(project));
                    assert_eq!(
                        alias_cwd(&state.thread_config, "aux"),
                        Some(Path::new("/another"))
                    );
                    assert_eq!(
                        state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                        tabs
                    );
                });
            };
            check();
            f.drain();
            let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
            assert_eq!(alias_cwd(&echo.config, name), Some(project));
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PluginReport {
        Silent,
        Scheduled,
        Rejected,
    }

    fn check_plugin_report(fragment: &str, report: PluginReport) {
        let clients = [CLIENT, ClientId::new(2)];
        for save in [false, true] {
            let f = Fixture::new(&clients);
            let initial = f
                .seed(&format!(
                    "{A}\nmouse_mode true\nload_plugins {{ \"yinz:link\"; }}"
                ))
                .resolved;
            let (tx, mut rx) = tokio::sync::oneshot::channel();
            reconfigure_all_clients(
                fragment.into(),
                save,
                Some(NotificationEnd::new(tx)),
                &f.state,
                &f.session,
            );

            // Dispatch enqueues List before returning. Retain every reply sender while
            // checking completion so dropping a request cannot unblock the caller.
            let messages = f.messages();
            let queries: Vec<_> = messages
                .iter()
                .filter_map(|message| match message {
                    PluginInstruction::PluginRequest { request, reply, .. }
                        if request.operation == PluginOperation::List =>
                    {
                        Some(reply)
                    },
                    _ => None,
                })
                .collect();
            let scheduled = report == PluginReport::Scheduled;
            assert_eq!(
                queries.len(),
                usize::from(scheduled),
                "{fragment}, save={save}"
            );
            let result = if scheduled {
                assert!(matches!(
                    rx.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                ));
                queries[0].send(Ok(scheduled_plugins())).unwrap();
                global_async_runtime::get_tokio_runtime().block_on(async {
                    tokio::time::timeout(RECONFIGURE_TEST_TIMEOUT, rx)
                        .await
                        .unwrap()
                        .unwrap()
                })
            } else {
                rx.try_recv().unwrap()
            };
            assert!(result.confirmed);
            assert_eq!(
                result.stdout_message.as_deref(),
                scheduled.then_some("Scheduled plugin state: plugin_0 Running, plugin_1 Loading")
            );
            let expected = if report == PluginReport::Rejected {
                assert_eq!(result.exit_status, Some(1));
                assert!(result.error_message.is_some());
                assert!(!f.managed().exists());
                initial.clone()
            } else {
                assert_eq!(result.error_message, None, "{fragment}, save={save}");
                assert_eq!(result.exit_status, None);
                Config::from_kdl(fragment, Some(initial.clone())).unwrap()
            };
            let check_settings = |actual: Config, expected: &Config| {
                assert_eq!(actual.plugin_runners, expected.plugin_runners);
                assert_eq!(actual.options.mouse_mode, expected.options.mouse_mode);
                assert_eq!(actual.env, expected.env);
                assert_eq!(actual.background_plugins, expected.background_plugins);
            };
            for client in clients {
                check_settings(f.client_config(client), &expected);
            }
            check_settings(f.reload(), if save { &expected } else { &initial });
        }
    }

    #[test]
    fn incidental_load_plugins_mentions_complete_silently() {
        let runner = r#"plugin_runners { demo "C" "load_plugins"; }"#;
        check_plugin_report(runner, PluginReport::Silent);
        check_plugin_report(&format!("{runner}\nmouse_mode false"), PluginReport::Silent);
        check_plugin_report("// load_plugins {}\nmouse_mode false", PluginReport::Silent);
        check_plugin_report(r#"env { load_plugins "value"; }"#, PluginReport::Silent);
    }

    #[test]
    fn explicit_load_plugins_with_runners_defers_one_report_per_batch() {
        for declaration in [
            r#"load_plugins { "yinz:link"; }"#,
            r#""load\u{5f}plugins" { "yinz:configuration"; }"#,
            "load_plugins clear-defaults=true {}",
        ] {
            check_plugin_report(&format!("{B}\n{declaration}"), PluginReport::Scheduled);
        }
    }

    #[test]
    fn invalid_load_plugins_rejects_siblings_without_a_query() {
        for invalid in ["load_plugins {", "load_plugins {}\nload_plugins {}"] {
            check_plugin_report(
                &format!("{B}\nmouse_mode false\n{invalid}"),
                PluginReport::Rejected,
            );
        }
    }

    fn save_background_plugins(
        f: &Fixture,
        writer: ClientId,
        fragment: String,
        all: bool,
    ) -> Vec<PluginInstruction> {
        if !all {
            f.apply(writer, &fragment, true, false).unwrap();
            return f.messages();
        }
        // load_plugins defers completion until the host answers the list request.
        let (tx, rx) = tokio::sync::oneshot::channel();
        reconfigure_all_clients(
            fragment,
            true,
            Some(NotificationEnd::new(tx)),
            &f.state,
            &f.session,
        );
        let mut messages = f.messages();
        let Some(PluginInstruction::PluginRequest { request, reply, .. }) = messages.pop() else {
            panic!("expected scheduled plugin query");
        };
        assert_eq!(request.operation, PluginOperation::List);
        reply.send(Ok(scheduled_plugins())).unwrap();
        let result = global_async_runtime::get_tokio_runtime().block_on(async {
            tokio::time::timeout(RECONFIGURE_TEST_TIMEOUT, rx)
                .await
                .unwrap()
                .unwrap()
        });
        assert_eq!(result.error_message, None);
        assert_eq!(result.exit_status, None);
        messages
    }

    #[test]
    fn plugin_runners_mixed_save_restores_background_alias_after_peer_disconnects() {
        use PluginInstruction::*;

        let peer = ClientId::new(2);
        let restore = "load_plugins clear-defaults=true { helper; }\noverlay_tab_plugins {}";
        for all in [false, true] {
            for (alias, edit) in [
                (r#"helper location="yinz:strider";"#, ""),
                ("", r#"configuration_edits { remove "plugins" "helper"; }"#),
            ] {
                let f = Fixture::new(&[CLIENT, peer]);
                std::fs::create_dir_all(f.managed().parent().unwrap()).unwrap();
                std::fs::write(
                    f.managed(),
                    format!(
                        "{A}\nplugins {{ helper location=\"yinz:agent-service\"; }}\n{restore}"
                    ),
                )
                .unwrap();
                let seed = f.seed("");
                f.apply(
                    peer,
                    &format!(
                        r#"load_plugins clear-defaults=true {{}}
overlay_tab_plugins {{ "yinz:configuration"; }}
plugins {{ unrelated location="yinz:status-bar"; {alias} }}
{edit}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let writer = f.client_config(CLIENT);
                assert!(writer.background_plugins.is_empty());
                let helper = &writer.plugins.aliases["helper"];
                assert_eq!(helper.location.display(), "yinz:agent-service");
                let mut expected = f.client_config(peer).plugins;
                assert_eq!(
                    expected
                        .aliases
                        .get("helper")
                        .map(|run| run.location.display())
                        .as_deref(),
                    edit.is_empty().then_some("yinz:strider")
                );
                assert!(!writer.plugins.aliases.contains_key("unrelated"));
                f.state.write().unwrap().remove_client(peer);
                f.with(|s| {
                    s.session_configuration.remove_client(peer);
                    s.senders.session.retire_attachment(peer);
                    assert_eq!(s.session_configuration.thread_config.plugins, expected);
                });
                f.drain();
                expected.aliases.insert("helper".into(), helper.clone());

                let messages = save_background_plugins(&f, CLIENT, format!("{B}\n{restore}"), all);
                let [ReplacePluginRunners(table), Reconfigure {
                    client_id: CLIENT,
                    plugin_aliases,
                    was_written_to_disk: true,
                    ..
                }, ReconcileBackgroundPlugins {
                    plugins,
                    client_id: CLIENT,
                }, DetectPluginConfigChanges(detected)] = messages.as_slice()
                else {
                    panic!("expected a single saved settings batch");
                };
                assert_eq!(table["demo"].program, "B");
                assert_eq!(plugins, &seed.resolved.background_plugins);
                let mut declaration = plugins.first().unwrap().clone();
                declaration.populate_run_plugin_if_needed(plugin_aliases);
                assert_eq!(
                    declaration.get_run_plugin().as_ref(),
                    Some(helper),
                    "{alias}{edit}"
                );
                assert_eq!(plugin_aliases, &expected);
                assert_eq!(detected, &expected);
                assert!(matches!(f.screen.try_recv().unwrap().0,
                    ScreenInstruction::Reconfigure { client_id: CLIENT, config, .. }
                    if config.plugin_aliases == expected && config.overlay_tab_plugins.is_empty()
                ));
                assert!(matches!(
                    f.pty.try_recv().unwrap().0,
                    PtyInstruction::Reconfigure {
                        client_id: CLIENT,
                        ..
                    }
                ));
                let check = || {
                    let live = f.client_config(CLIENT);
                    assert_eq!(&live.background_plugins, plugins);
                    assert_eq!(live.plugins, writer.plugins);
                    f.with(|s| {
                        let state = &s.session_configuration;
                        assert_eq!(state.thread_config.plugins, expected);
                        assert_eq!(&state.thread_config.background_plugins, plugins);
                        assert_eq!(state.saved_config.plugins, writer.plugins);
                    });
                    f.silent();
                };
                check();
                let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
                assert!(echo.requires_live_reload);
                assert_eq!(&echo.config.background_plugins, plugins);
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_shares_tabs_when_restoring_background_alias() {
        let other = ClientId::new(2);
        let departed = ClientId::new(3);
        let restore = "load_plugins clear-defaults=true { helper; }";
        for all in [false, true] {
            let f = Fixture::new(&[CLIENT, other, departed]);
            std::fs::create_dir_all(f.managed().parent().unwrap()).unwrap();
            std::fs::write(
                f.managed(),
                format!(
                    r#"{A}
plugins {{
    helper location="yinz:agent-service"
    files location="yinz:strider" {{ show_hidden_files false; }}
}}
{restore}
overlay_tab_plugins {{ files; }}"#
                ),
            )
            .unwrap();
            let seed = f.seed("");
            f.apply(
                other,
                r#"plugins { files location="yinz:strider" { show_hidden_files true; }; }"#,
                false,
                false,
            )
            .unwrap();
            f.apply(
                departed,
                r#"load_plugins clear-defaults=true {}
plugins { helper location="yinz:configuration"; unrelated location="yinz:status-bar"; }
overlay_tab_plugins { helper; }"#,
                false,
                false,
            )
            .unwrap();
            f.state.write().unwrap().remove_client(departed);
            let active = f.with(|s| {
                s.session_configuration.remove_client(departed);
                s.senders.session.retire_attachment(departed);
                s.session_configuration.thread_config.clone()
            });
            assert_eq!(
                active.resolved_overlay_tab_plugins().unwrap()[0].location,
                "yinz:configuration"
            );
            let clients = [CLIENT, other].map(|id| (id, f.client_config(id)));
            assert!(clients.iter().all(|(_, c)| c.background_plugins.is_empty()));
            let mut expected = seed.resolved.clone();
            expected.plugins.aliases.insert(
                "unrelated".into(),
                active.plugins.aliases["unrelated"].clone(),
            );
            let tabs = expected.resolved_overlay_tab_plugins().unwrap();
            assert_eq!(tabs[0].location, "yinz:strider");
            assert_eq!(tabs[0].configuration["show_hidden_files"], "false");
            f.drain();

            let messages = save_background_plugins(&f, CLIENT, format!("{B}\n{restore}"), all);
            check_shared_overlay_deliveries(&f, &expected, messages);
            let check = || {
                for (id, before) in &clients {
                    let live = f.client_config(*id);
                    assert_eq!(live.plugin_runners["demo"].program, "B");
                    assert_eq!(live.background_plugins, expected.background_plugins);
                    assert_eq!(live.plugins, before.plugins);
                    let private = live.resolved_overlay_tab_plugins().unwrap();
                    assert_eq!(
                        private[0].configuration["show_hidden_files"],
                        if *id == other { "true" } else { "false" }
                    );
                }
                f.with(|s| {
                    let state = &s.session_configuration;
                    assert_eq!(state.thread_config.plugins, expected.plugins);
                    assert_eq!(
                        state.thread_config.background_plugins,
                        expected.background_plugins
                    );
                    assert_eq!(
                        state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                        tabs
                    );
                    assert_eq!(
                        state.saved_config.resolved_overlay_tab_plugins().unwrap(),
                        tabs
                    );
                });
            };
            check();
            f.drain();
            let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
            assert!(echo.requires_live_reload);
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_restores_background_alias_with_session_editor_tabs() {
        check_background_alias_with_session_editor_tabs(MissingAux::Neither, "yinz:strider");
    }

    #[test]
    fn plugin_runners_mixed_save_keeps_session_editor_tabs_after_peer_child_replay_fails() {
        check_background_alias_with_session_editor_tabs(MissingAux::Peer, "yinz:strider");
    }

    #[test]
    fn plugin_runners_mixed_save_keeps_valid_shared_companion_after_peer_child_replay_fails() {
        check_background_alias_with_session_editor_tabs(MissingAux::Peer, "yinz:file-finder");
    }

    #[test]
    fn plugin_runners_mixed_save_validates_editor_tabs_after_active_child_replay_fails() {
        for companion in ["yinz:strider", "yinz:file-finder"] {
            check_background_alias_with_session_editor_tabs(MissingAux::PeerAndActive, companion);
        }
    }

    enum MissingAux {
        Neither,
        Peer,
        PeerAndActive,
    }

    fn check_background_alias_with_session_editor_tabs(missing: MissingAux, companion: &str) {
        use yinz_config::editor;
        use yinz_types::configuration::{Destination, Edit, Patch};

        let restore = "load_plugins clear-defaults=true { helper; }";
        let failed_peer = !matches!(missing, MissingAux::Neither);
        let remove_aux = r#"configuration_edits { remove "plugins" "aux"; }"#;
        for all in [false, true] {
            let mut attached = vec![CLIENT, ClientId::new(2)];
            if failed_peer {
                attached.push(ClientId::new(3));
            }
            let f = Fixture::new(&attached);
            // The all-client save takes the first interactive client as writer.
            let mut ids = f.state.read().unwrap().interactive_client_ids();
            let departed = ids.pop().unwrap();
            let writer = ids[0];
            std::fs::create_dir_all(f.managed().parent().unwrap()).unwrap();
            std::fs::write(
                f.managed(),
                format!(
                    r#"{A}
plugins {{
    helper location="yinz:strider"
    companion location="yinz:configuration"
    aux location="file:aux/plugin.kdl" {{ cwd "/old"; }}
}}
{restore}
overlay_tab_plugins {{}}"#
                ),
            )
            .unwrap();
            let seed = f.seed("");
            let mut expected = Config::from_kdl(
                "overlay_tab_plugins { helper; companion; }",
                Some(seed.resolved.clone()),
            )
            .unwrap();
            let tabs = expected.resolved_overlay_tab_plugins().unwrap();
            assert_eq!(tabs[0].location, "yinz:strider");
            assert_eq!(tabs[1].location, "yinz:configuration");
            f.with(|s| {
                let revision = s.configuration_editor(None).unwrap().revision;
                let path = vec!["overlay_tab_plugins".into()];
                let nodes = editor::document(&expected).unwrap();
                s.configuration_editor(Some(Edit {
                    destination: Destination::Session,
                    revision,
                    patches: vec![Patch {
                        node: Some(editor::find_node(&nodes, &path).unwrap().clone()),
                        path,
                        reset: false,
                    }],
                    reset: vec![],
                    preview: false,
                }))
                .unwrap();
            });
            let mut fragment = format!("{B}\n{restore}");
            if failed_peer {
                let peer = ids[1];
                f.apply(peer, remove_aux, false, false).unwrap();
                fragment.push_str(
                    r#"
configuration_edits {
    set "plugins" "aux" "cwd" { cwd "/old"; }
    remove "overlay_tab_plugins" "helper"
}"#,
                );
                let error = f
                    .dirs()
                    .replay_saved_settings(None, &f.client_config(peer), &fragment)
                    .unwrap_err();
                assert!(error.diagnostic_message().contains("alias aux requires"));
            }
            let active_edit = if matches!(missing, MissingAux::PeerAndActive) {
                expected.plugins.aliases.remove("aux");
                remove_aux
            } else {
                ""
            };
            f.apply(
                departed,
                &format!(
                    r#"load_plugins clear-defaults=true {{}}
plugins {{
    helper location="yinz:configuration"
    companion location="{companion}"
    unrelated location="yinz:status-bar"
}}
{active_edit}"#
                ),
                false,
                false,
            )
            .unwrap();
            f.state.write().unwrap().remove_client(departed);
            f.with(|s| {
                s.session_configuration.remove_client(departed);
                s.senders.session.retire_attachment(departed);
                let active = &s.session_configuration.thread_config;
                if matches!(missing, MissingAux::PeerAndActive) {
                    let error = f
                        .dirs()
                        .replay_saved_settings(None, active, &fragment)
                        .unwrap_err();
                    assert!(error.diagnostic_message().contains("alias aux requires"));
                }
                let active_tabs = active.resolved_overlay_tab_plugins().unwrap();
                assert_eq!(active_tabs[0].location, tabs[1].location);
                assert_eq!(active_tabs[1].location, companion);
                // Only a collision with the restored helper needs the writer's companion.
                if companion != tabs[0].location {
                    expected.plugins.aliases.insert(
                        "companion".into(),
                        active.plugins.aliases["companion"].clone(),
                    );
                }
                expected.plugins.aliases.insert(
                    "unrelated".into(),
                    active.plugins.aliases["unrelated"].clone(),
                );
            });
            let clients: Vec<_> = ids.iter().map(|&id| (id, f.client_config(id))).collect();
            for (_, before) in &clients {
                assert!(before.background_plugins.is_empty());
                assert_eq!(before.resolved_overlay_tab_plugins().unwrap(), tabs);
            }
            f.drain();

            let messages = save_background_plugins(&f, writer, fragment, all);
            check_shared_overlay_deliveries(&f, &expected, messages);
            let shared_tabs = expected.resolved_overlay_tab_plugins().unwrap();
            let check = || {
                for (id, before) in &clients {
                    let live = f.client_config(*id);
                    assert_eq!(live.plugin_runners["demo"].program, "B");
                    assert_eq!(live.background_plugins, expected.background_plugins);
                    assert_eq!(live.plugins, before.plugins);
                    assert_eq!(live.resolved_overlay_tab_plugins().unwrap(), tabs);
                }
                f.with(|s| {
                    let state = &s.session_configuration;
                    let shared = &state.thread_config;
                    assert_eq!(shared.plugins, expected.plugins);
                    assert_eq!(shared.background_plugins, expected.background_plugins);
                    assert_eq!(shared.resolved_overlay_tab_plugins().unwrap(), shared_tabs);
                    assert_eq!(state.saved_config.plugin_runners["demo"].program, "B");
                    // The group is a session override, including after the save.
                    for base in state.runtime_config.values().chain([&state.saved_config]) {
                        assert_eq!(base.overlay_tab_plugins, Some(vec![]));
                    }
                });
            };
            check();
            f.drain();
            let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
            assert!(echo.requires_live_reload);
            assert!(echo.config.overlay_tab_plugin_declarations().is_empty());
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_recovers_winning_alias_cwd() {
        let web = "web { allow_non_loopback false; }";
        let winner = r#"tool location="yinz:strider" { cwd "/winner"; };"#;
        let tabs = r#"overlay_tab_plugins { tool; "yinz:configuration"; }"#;
        let private = r#"plugins { unrelated location="file:private/plugin.kdl"; }"#;
        let private_cwd = r#"plugins { tool location="yinz:strider" { cwd "/private"; }; }"#;
        let peer_view = r#"cwd "/peer"; view "peer";"#;
        let fragment = format!(
            r#"{B}
mouse_mode false
{web}
plugins {{ tool location="yinz:strider" {{ cwd "/lower"; }}; }}"#
        );
        for all in [false, true] {
            // In recovery, a real cwd change selects the recipient's validated
            // tabs even at the same URL. Successful replay also checks the view.
            let conflict = r#"web { address "192.0.2.1"; allow_non_loopback true; }"#;
            let mouse = "mouse_mode true";
            for (peer_settings, peer_web, label, writer_edit, private_sibling) in [
                (r#"cwd "/winner";"#, conflict, "Active", mouse, false),
                (r#"cwd "/peer";"#, conflict, "tool", mouse, false),
                (r#"cwd "/winner";"#, "", "Active", mouse, false),
                // The writer already has /winner. Only the threads need the new cwd.
                (r#"cwd "/peer";"#, "", "Active", "", false),
                // Clearing the peer's view selects the writer's tabs. The writer
                // must neither remove nor redirect the unrelated alias, including
                // when the writer itself needs a directory correction.
                (peer_view, "", "tool", "", false),
                (peer_view, "", "tool", "", true),
                (peer_view, "", "tool", private_cwd, false),
                (peer_view, "", "tool", private_cwd, true),
            ] {
                let peer = ClientId::new(2);
                let f = Fixture::new(&[CLIENT, peer]);
                let layers = f.dir.path().join("config.d");
                std::fs::create_dir_all(&layers).unwrap();
                std::fs::write(layers.join("zz.kdl"), format!("plugins {{ {winner} }}")).unwrap();
                let sibling = if private_sibling {
                    r#"unrelated location="yinz:status-bar";"#
                } else {
                    ""
                };
                let seed = f.seed(&format!(
                    "{A}\nmouse_mode false\n{web}\nplugins {{ {winner} {sibling} }}\n{tabs}"
                ));
                if !writer_edit.is_empty() {
                    f.apply(CLIENT, writer_edit, false, false).unwrap();
                }
                if private_sibling {
                    f.apply(CLIENT, private, false, false).unwrap();
                }
                let writer = f.client_config(CLIENT);
                let initial = if writer_edit == private_cwd {
                    "/private"
                } else {
                    "/winner"
                };
                assert_eq!(alias_cwd(&writer, "tool"), Some(Path::new(initial)));
                f.apply(
                    peer,
                    &format!(
                        r#"plugins {{
    tool location="yinz:strider" {{ {peer_settings} }}
    unrelated location="yinz:status-bar"
}}
overlay_tab_plugins {{ tool label="Active"; "yinz:configuration"; }}
{peer_web}"#
                    ),
                    false,
                    false,
                )
                .unwrap();
                let mut aliases = f.client_config(peer).plugins;
                assert_eq!(
                    writer.plugins.aliases.contains_key("unrelated"),
                    private_sibling
                );
                assert_ne!(
                    writer.plugins.aliases.get("unrelated"),
                    aliases.aliases.get("unrelated")
                );
                aliases
                    .aliases
                    .insert("tool".into(), seed.resolved.plugins.aliases["tool"].clone());
                f.state.write().unwrap().remove_client(peer);
                f.with(|s| {
                    s.session_configuration.remove_client(peer);
                    s.senders.session.retire_attachment(peer);
                    let shared = &s.session_configuration.thread_config;
                    let replay = f.dirs().replay_saved_settings(None, shared, &fragment);
                    assert_eq!(replay.is_ok(), peer_web.is_empty());
                });
                f.drain();

                f.apply(CLIENT, &fragment, true, all).unwrap();
                let screen = mixed_save_screen(&f, &aliases);
                let cwd = Some(Path::new("/winner"));
                let first = &screen.overlay_tab_plugins[0];
                assert_eq!(first.initial_cwd.as_deref(), cwd);
                assert_eq!(first.label, label);
                let check_cwd = |config: &Config| {
                    let tabs = config.resolved_overlay_tab_plugins().unwrap();
                    assert_eq!(tabs[0].initial_cwd.as_deref(), cwd);
                };
                let check = || {
                    let live = f.client_config(CLIENT);
                    check_cwd(&live);
                    assert_eq!(live.plugins, writer.plugins);
                    f.with(|s| {
                        let state = &s.session_configuration;
                        check_cwd(&state.saved_config);
                        assert_eq!(state.thread_config.plugins, aliases);
                        let retained = state.thread_config.resolved_overlay_tab_plugins().unwrap();
                        assert_eq!(retained, screen.overlay_tab_plugins);
                    });
                };
                check();
                f.drain();
                let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
                check_cwd(&echo.config);
                for _ in 0..2 {
                    assert_eq!(
                        handle_disk_change(&f.session, echo.clone()).unwrap(),
                        DiskConfigDelivery::Accepted
                    );
                    check();
                    f.silent();
                }
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_recovers_winning_alias_cwd_after_tab_collision() {
        let web = "web { allow_non_loopback false; }";
        let winner = r#"tool location="yinz:strider" { cwd "/winner"; };"#;
        let fragment = format!(
            r#"{B}
mouse_mode false
{web}
plugins {{ tool location="yinz:strider" {{ cwd "/lower"; }}; }}"#
        );
        // At /winner the target changes without any change in launch directories.
        for (all, peer_cwd) in [
            (false, "/peer"),
            (true, "/peer"),
            (false, "/winner"),
            (true, "/winner"),
        ] {
            let peer = ClientId::new(2);
            let f = Fixture::new(&[CLIENT, peer]);
            let layers = f.dir.path().join("config.d");
            std::fs::create_dir_all(&layers).unwrap();
            std::fs::write(layers.join("zz.kdl"), format!("plugins {{ {winner} }}")).unwrap();
            let seed = f.seed(&format!(
                r#"{A}
mouse_mode false
{web}
plugins {{ {winner} unrelated location="yinz:configuration"; }}
overlay_tab_plugins {{ tool; unrelated; }}"#
            ));
            f.apply(
                CLIENT,
                r#"plugins { unrelated location="yinz:strider"; }
overlay_tab_plugins { tool; }"#,
                false,
                false,
            )
            .unwrap();
            let writer = f.client_config(CLIENT);
            let tabs = writer.resolved_overlay_tab_plugins().unwrap();
            assert_eq!(tabs[0].initial_cwd.as_deref(), Some(Path::new("/winner")));
            let disk = seed.resolved.plugins.aliases["unrelated"].clone();
            assert_ne!(writer.plugins.aliases["unrelated"], disk);
            f.apply(
                peer,
                &format!(
                    r#"plugins {{
    tool location="yinz:configuration" {{ cwd "{peer_cwd}"; }}
    unrelated location="yinz:strider"
}}
overlay_tab_plugins {{ tool; "yinz:strider"; }}"#
                ),
                false,
                false,
            )
            .unwrap();
            f.state.write().unwrap().remove_client(peer);
            f.with(|s| {
                s.session_configuration.remove_client(peer);
                s.senders.session.retire_attachment(peer);
                // Both the peer's list and the disk list would now open Strider twice.
                let shared = &s.session_configuration.thread_config;
                assert_eq!(alias_cwd(shared, "tool"), Some(Path::new(peer_cwd)));
                let mut replay = f
                    .dirs()
                    .replay_saved_settings(None, shared, &fragment)
                    .unwrap();
                assert_eq!(replay.plugins, writer.plugins);
                assert!(replay.resolved_overlay_tab_plugins().is_err());
                replay
                    .overlay_tab_plugins
                    .clone_from(&seed.resolved.overlay_tab_plugins);
                assert!(replay.resolved_overlay_tab_plugins().is_err());
            });
            f.drain();

            f.apply(CLIENT, &fragment, true, all).unwrap();
            let screen = mixed_save_screen(&f, &writer.plugins);
            assert_eq!(screen.overlay_tab_plugins, tabs);
            let check = || {
                let live = f.client_config(CLIENT);
                assert_eq!(live.plugins, writer.plugins);
                assert_eq!(live.resolved_overlay_tab_plugins().unwrap(), tabs);
                f.with(|s| {
                    let state = &s.session_configuration;
                    assert_eq!(state.saved_config.plugins.aliases["unrelated"], disk);
                    assert_eq!(state.thread_config.plugins, writer.plugins);
                    assert_eq!(
                        state.thread_config.resolved_overlay_tab_plugins().unwrap(),
                        tabs
                    );
                });
            };
            check();
            f.drain();
            let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
            assert_eq!(echo.config.plugins.aliases["unrelated"], disk);
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    fn assert_aliases(actual: &PluginAliases, expected: &PluginAliases) {
        assert_eq!(actual, expected);
        for (name, alias) in &expected.aliases {
            assert_eq!(
                actual.aliases[name].initial_cwd, alias.initial_cwd,
                "{name}"
            );
        }
    }

    #[derive(Default)]
    struct AliasCase<'a> {
        disk: &'a str,
        peer: &'a str,
        declarations: &'a str,
        edits: &'a str,
        after_custom: &'a str,
        later: &'a str,
        collision: bool,
    }

    fn check_alias_save(case: AliasCase, probe: impl Fn(&Config, &Config, &Config)) {
        const CUSTOM: &str = r#"custom location="file:saved/plugin.kdl";"#;
        const HELPER: &str = r#"helper location="file:helper/plugin.kdl" { cwd "/work"; };"#;
        let custom = format!(r#"set "plugins" "custom" {{ {CUSTOM} }}"#);
        let (failure, diagnostic) = if case.collision {
            (
                r#"remove "plugins" "bind:[]""#,
                "Edit the ordered parent collection instead",
            )
        } else {
            (
                r#"set "plugins" "helper" "cwd" { cwd "/work"; }"#,
                "alias helper requires location or repo",
            )
        };
        let settings = |failure: &str| {
            format!(
                "{}\nconfiguration_edits {{\n{}\n{custom}\n{}\n{failure}\n}}",
                case.declarations, case.edits, case.after_custom
            )
        };
        let restricted = settings(failure);
        let fragment = format!("{B}\n{restricted}");
        for all in [false, true] {
            let peer = ClientId::new(2);
            let f = Fixture::new(&[CLIENT, peer]);
            if !case.later.is_empty() {
                let dir = f.dir.path().join("config.d");
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("zz.kdl"), case.later).unwrap();
            }
            let seed = f.seed(&format!(
                r#"{A}
plugins {{ {CUSTOM} {HELPER} {} }}
overlay_tab_plugins {{ "yinz:configuration"; }}"#,
                case.disk
            ));
            let old = &seed.resolved;
            if case.disk.is_empty() && case.later.is_empty() {
                for name in ["bind", "unbind", "bind:[]", "unbind:[]"] {
                    assert!(!old.plugins.aliases.contains_key(name));
                }
            }
            let writer = f.client_config(CLIENT);
            assert!(writer.same_settings(old));
            assert_eq!(writer.plugin_runners["demo"].program, "A");
            assert_eq!(writer.plugin_runners["sibling"].program, "S");
            assert_eq!(alias_cwd(old, "helper"), Some(Path::new("/work")));
            let remove = if case.collision {
                ""
            } else {
                r#"configuration_edits { remove "plugins" "helper"; }"#
            };
            f.apply(
                peer,
                &format!(
                    r#"plugins {{
    custom location="yinz:new-agent"
    unrelated location="yinz:status-bar"
    {}
}}
{remove}"#,
                    case.peer
                ),
                false,
                false,
            )
            .unwrap();
            let departed = f.client_config(peer);
            f.state.write().unwrap().remove_client(peer);
            let active = f.with(|s| {
                s.session_configuration.remove_client(peer);
                s.senders.session.retire_attachment(peer);
                s.session_configuration.thread_config.as_ref().clone()
            });
            assert_aliases(&active.plugins, &departed.plugins);
            assert_eq!(
                active.plugins.aliases["custom"].location_for_serialization(),
                "yinz:new-agent"
            );
            assert!(active.plugins.aliases.contains_key("unrelated"));
            assert_eq!(
                active.plugins.aliases.contains_key("helper"),
                case.collision
            );
            assert!(writer.same_settings(&f.client_config(CLIENT)));
            f.drain();

            let dirs = f.dirs();
            for request in [&fragment, &restricted] {
                let err = dirs
                    .replay_saved_settings(None, &active, request)
                    .unwrap_err()
                    .diagnostic_message();
                assert!(err.contains(diagnostic), "{err}");
            }
            let mut expected = dirs
                .replay_saved_settings(None, &active, &format!("{B}\n{}", settings("")))
                .unwrap();
            let replayed = dirs.replay_saved_settings(None, old, &fragment).unwrap();
            let staged = dirs
                .replay_saved_settings(None, &writer, &fragment)
                .unwrap();
            assert_aliases(&staged.plugins, &replayed.plugins);
            probe(&active, &expected, &replayed);
            f.apply(CLIENT, &fragment, true, all).unwrap();
            let echo = f.observe_change(seed.clone(), |c| c.plugin_runners["demo"].program == "B");
            let disk = &echo.config;
            let prior = SessionConfiguration::normalized_disk_settings(old, disk);
            assert_eq!(prior, *disk);
            assert!(prior.same_settings(disk));
            if case.later.is_empty() {
                assert_aliases(&disk.plugins, &replayed.plugins);
            } else {
                assert!(!replayed.plugins.aliases.contains_key("bind"));
                expected
                    .plugins
                    .aliases
                    .insert("bind".into(), disk.plugins.aliases["bind"].clone());
            }
            let tabs = disk.resolved_overlay_tab_plugins().unwrap();
            let check = || {
                let live = f.client_config(CLIENT);
                f.with(|s| {
                    let state = &s.session_configuration;
                    let shared = state.thread_config.as_ref();
                    for view in [&live, &state.saved_config, shared] {
                        assert_eq!(view.plugin_runners["demo"].program, "B");
                        assert_eq!(view.plugin_runners["sibling"].program, "S");
                        assert_eq!(view.resolved_overlay_tab_plugins().unwrap(), tabs);
                    }
                    assert_aliases(&live.plugins, &disk.plugins);
                    assert_aliases(&state.saved_config.plugins, &disk.plugins);
                    let aliases = &shared.plugins.aliases;
                    assert_eq!(aliases["custom"], old.plugins.aliases["custom"]);
                    assert_eq!(aliases["unrelated"], active.plugins.aliases["unrelated"]);
                    assert_eq!(aliases.contains_key("helper"), case.collision);
                    for name in ["bind", "bind:[]", "unbind", "unbind:[]"] {
                        assert_eq!(
                            aliases.get(name),
                            expected.plugins.aliases.get(name),
                            "{name}"
                        );
                    }
                    assert_aliases(&shared.plugins, &expected.plugins);
                });
            };
            check();
            assert_eq!(
                mixed_save_screen(&f, &expected.plugins).overlay_tab_plugins,
                tabs
            );
            f.drain();
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_removal() {
        for name in ["bind", "unbind"] {
            let key = format!("{name}:[]");
            check_alias_save(
                AliasCase {
                    peer: &format!(r#"{name} location="file:live/plugin.kdl";"#),
                    after_custom: &format!(r#"remove "plugins" "{key}""#),
                    ..Default::default()
                },
                |active, expected, disk| {
                    assert!(active.plugins.aliases.contains_key(name));
                    assert!(!active.plugins.aliases.contains_key(&key));
                    for view in [expected, disk] {
                        assert!(!view.plugins.aliases.contains_key(name));
                        assert!(!view.plugins.aliases.contains_key(&key));
                    }
                },
            );
        }
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_implicit_parent_cancellation() {
        use yinz_config::editor;
        for name in ["bind", "unbind"] {
            let key = format!("{name}:[]");
            let create =
                format!(r#"set "plugins" "{name}" "location" {{ location "yinz:agent-exit"; }}"#);
            check_alias_save(
                AliasCase {
                    edits: &format!("{create}\nremove \"plugins\" \"{key}\""),
                    ..Default::default()
                },
                |active, expected, disk| {
                    for view in [active, expected, disk] {
                        assert!(!view.plugins.aliases.contains_key(name));
                        assert!(!view.plugins.aliases.contains_key(&key));
                    }
                    let patch = editor::patches_from_kdl(
                        &format!("configuration_edits {{ {create}; }}")
                            .parse()
                            .unwrap(),
                    )
                    .unwrap();
                    let mut nodes = editor::document(active).unwrap();
                    editor::patch_document(&mut nodes, &patch[0]).unwrap();
                    let parent =
                        editor::find_node(&nodes, &["plugins".into(), key.clone()]).unwrap();
                    assert_eq!(parent.name, name);
                    assert!(parent.arguments.is_empty());
                    assert_eq!(editor::node_key(parent), key);
                    let created = editor::apply(active, &patch).unwrap();
                    assert_eq!(
                        created.plugins.aliases[name].location_for_serialization(),
                        "yinz:agent-exit"
                    );
                },
            );
        }
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_collision() {
        use yinz_config::editor;
        check_alias_save(
            AliasCase {
                collision: true,
                peer: r#"bind location="file:bare/plugin.kdl" { cwd "/bare"; mode "bare"; }
                    "bind:[]" location="file:literal/plugin.kdl" { cwd "/literal"; mode "literal"; }"#,
                ..Default::default()
            },
            |active, expected, disk| {
                let mut nodes = editor::document(active).unwrap();
                let block = editor::find_node(&nodes, &["plugins".into()]).unwrap();
                for name in ["bind", "bind:[]"] {
                    assert!(!disk.plugins.aliases.contains_key(name));
                    assert_eq!(
                        editor::node_key(block.children.iter().find(|n| n.name == name).unwrap()),
                        "bind:[]"
                    );
                }
                let remove = yinz_types::configuration::Patch {
                    path: vec!["plugins".into(), "bind:[]".into()],
                    node: None,
                    reset: false,
                };
                assert_eq!(
                    editor::patch_document(&mut nodes, &remove).unwrap_err(),
                    "Edit the ordered parent collection instead"
                );
                let mut preserved = active.plugins.clone();
                preserved
                    .aliases
                    .insert("custom".into(), disk.plugins.aliases["custom"].clone());
                assert_aliases(&expected.plugins, &preserved);
            },
        );
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_overlapping_literal() {
        check_alias_save(
            AliasCase {
                disk: r#"bind location="yinz:compact-bar";"#,
                peer: r#"bind location="file:live/plugin.kdl";"#,
                edits: r#"set "plugins" "bind:[2]" { bind 2 location="yinz:tab-bar"; }
                     set "plugins" "bind:[1]" { bind 1 location="yinz:compact-bar"; }"#,
                ..Default::default()
            },
            |active, expected, disk| {
                assert_ne!(active.plugins.aliases["bind"], disk.plugins.aliases["bind"]);
                for view in [expected, disk] {
                    assert_eq!(
                        view.plugins.aliases["bind"].location_for_serialization(),
                        "yinz:compact-bar"
                    );
                }
            },
        );
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_literal_and_later_winner() {
        check_alias_save(
            AliasCase {
                peer: r#""bind:[]" location="file:literal/plugin.kdl"; "other:[]" location="yinz:status-bar";"#,
                edits: r#"remove "plugins" "bind:[]""#,
                ..Default::default()
            },
            |active, expected, _| {
                assert!(active.plugins.aliases.contains_key("bind:[]"));
                assert!(!expected.plugins.aliases.contains_key("bind:[]"));
                assert_eq!(
                    active.plugins.aliases["other:[]"],
                    expected.plugins.aliases["other:[]"]
                );
            },
        );
        check_alias_save(
            AliasCase {
                later: r#"plugins { bind location="file:winner/plugin.kdl"; }"#,
                peer: r#"bind location="file:live/plugin.kdl";"#,
                edits: r#"remove "plugins" "bind:[]""#,
                ..Default::default()
            },
            |_, expected, _| assert!(!expected.plugins.aliases.contains_key("bind")),
        );
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_resets() {
        check_alias_save(
            AliasCase {
                disk: r#"bind location="file:disk/plugin.kdl" { cwd "/disk"; };"#,
                peer: r#"bind location="file:live/plugin.kdl" { cwd "/live"; };"#,
                edits: r#"set "plugins" "bind:[]" "cwd" { cwd "/temp"; }
                          reset "plugins" "bind:[]" "cwd""#,
                ..Default::default()
            },
            |_, expected, disk| {
                assert_eq!(alias_cwd(expected, "bind"), Some(Path::new("/live")));
                assert_eq!(alias_cwd(disk, "bind"), Some(Path::new("/disk")));
            },
        );
        for edits in [
            r#"set "plugins" "bind:[]" { bind location="yinz:agent-exit"; }
               reset "plugins" "bind:[]""#,
            r#"remove "plugins"
               reset "plugins""#,
        ] {
            check_alias_save(
                AliasCase {
                    disk: r#"bind location="file:declared/plugin.kdl";"#,
                    peer: r#"bind location="file:live/plugin.kdl";"#,
                    declarations: r#"plugins { bind location="file:declared/plugin.kdl"; }"#,
                    edits,
                    ..Default::default()
                },
                |active, expected, disk| {
                    assert_ne!(
                        active.plugins.aliases["bind"],
                        expected.plugins.aliases["bind"]
                    );
                    assert_eq!(
                        expected.plugins.aliases["bind"],
                        disk.plugins.aliases["bind"]
                    );
                },
            );
        }
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_block() {
        // A whole-block replacement must keep the builtin background dependencies.
        let defaults = Config::from_default_assets().unwrap();
        let block = yinz_config::kdl::plugin_aliases::to_kdl(&defaults.plugins, false);
        check_alias_save(
            AliasCase {
                disk: r#"unrelated location="yinz:status-bar";"#,
                peer: r#"bind location="file:live/plugin.kdl"; omitted location="file:omit/plugin.kdl";"#,
                edits: &format!(
                    r#"set "plugins" {{ plugins {{
                {}
                bind location="yinz:agent-exit"
                unrelated location="yinz:status-bar"
                helper location="yinz:agent-exit"
            }}; }}
            remove "plugins" "bind:[]"
            reset "plugins" "helper""#,
                    block.children().unwrap()
                ),
                ..Default::default()
            },
            |active, expected, _| {
                assert!(active.plugins.aliases.contains_key("omitted"));
                assert!(!expected.plugins.aliases.contains_key("omitted"));
                assert!(!expected.plugins.aliases.contains_key("bind"));
            },
        );
    }

    #[test]
    fn plugin_runners_mixed_save_editor_key_cwd_dependencies() {
        let aliases = |entries: &str| {
            Config::from_kdl(&format!("plugins {{ {entries} }}"), None)
                .unwrap()
                .plugins
        };
        let resolved = aliases(r#"bind location="file:disk/plugin.kdl";"#);
        let empty = PluginAliases::default();
        let track = |base: &PluginAliases, disk: &PluginAliases, edits: &str, applied| {
            let patches = editor::patches_from_kdl(
                &format!("configuration_edits {{\n{edits}\n}}")
                    .parse()
                    .unwrap(),
            )
            .unwrap();
            let mut recovery = OverlayRecovery::default();
            recovery.track_alias_edits(base, &patches, disk, applied);
            recovery
        };
        let cwd = r#"remove "plugins" "bind:[]" "cwd""#;
        let bind = HashSet::from(["bind".to_owned()]);
        let missing = track(&empty, &resolved, cwd, false);
        assert_eq!(missing.missing_aliases, bind);
        assert_eq!(missing.edited_cwds, bind);
        let literal = aliases(r#""bind:[]" location="file:literal/plugin.kdl";"#);
        assert_eq!(
            track(&literal, &resolved, cwd, true).edited_cwds,
            HashSet::from(["bind:[]".to_owned()])
        );
        let create = r#"set "plugins" "bind" "location" { location "file:live/plugin.kdl"; }"#;
        let edits = format!("{cwd}\n{create}");
        assert_eq!(
            track(&literal, &resolved, &edits, true).edited_cwds,
            HashSet::from(["bind:[]".to_owned()])
        );
        let mut ambiguous = literal;
        ambiguous.merge(resolved.clone());
        let rejected = track(&empty, &ambiguous, cwd, false);
        assert!(rejected.missing_aliases.is_empty() && rejected.edited_cwds.is_empty());

        for cancel in [
            r#"reset "plugins" "bind:[]" "cwd""#,
            r#"reset "plugins" "bind:[]""#,
            r#"reset "plugins""#,
            r#"set "plugins" "bind:[]" { bind location="file:new/plugin.kdl"; }"#,
            r#"set "plugins" { plugins { bind location="file:new/plugin.kdl"; }; }"#,
        ] {
            let edits = format!("{cwd}\n{cancel}");
            let failed = track(&empty, &resolved, &edits, false);
            assert!(
                failed.missing_aliases.is_empty() && failed.edited_cwds.is_empty(),
                "{cancel}"
            );
            assert!(
                track(&resolved, &resolved, &edits, true)
                    .edited_cwds
                    .is_empty(),
                "{cancel}"
            );
        }
        // Updating an earlier node in place cannot change the literal winner.
        let writes = r#"set "plugins" "bind:[2]" { bind 2 location="yinz:tab-bar"; }
                        set "plugins" "bind:[1]" { bind 1 location="yinz:compact-bar"; }"#;
        let edits = format!("{writes}\nremove \"plugins\" \"bind:[2]\" \"cwd\"");
        assert!(track(&empty, &resolved, &edits, true)
            .edited_cwds
            .is_empty());
        let edits = format!("{edits}\nremove \"plugins\" \"bind:[1]\"");
        assert_eq!(track(&empty, &resolved, &edits, true).edited_cwds, bind);
    }

    #[test]
    fn mixed_save_custom_alias_delivery_control() {
        let custom = r#"custom location="yinz:strider" { cwd "/custom"; };"#;
        let fragment = format!("{B}\nplugins {{ {custom} }}");
        for all in [false, true] {
            let peer = ClientId::new(2);
            let f = Fixture::new(&[CLIENT, peer]);
            let seed = f.seed(&format!(
                r#"{A}
plugins {{
    {custom}
    unrelated location="yinz:configuration" {{ cwd "/other"; }}
}}"#
            ));
            let old = seed.resolved.clone();
            let writer = f.client_config(CLIENT);
            assert!(writer.same_settings(&old));
            assert_eq!(old.plugin_runners["demo"].program, "A");
            assert_eq!(old.plugin_runners["sibling"].program, "S");
            for name in ["bind", "unbind", "bind:[]", "unbind:[]"] {
                assert!(!old.plugins.aliases.contains_key(name));
            }

            // Only the departed peer's custom location should force a shared delivery.
            let mut stale = writer.clone();
            let peer_location = writer.plugins.aliases["unrelated"].location.clone();
            assert_ne!(peer_location, writer.plugins.aliases["custom"].location);
            stale.plugins.aliases.get_mut("custom").unwrap().location = peer_location;
            f.apply(
                peer,
                r#"plugins { custom location="yinz:configuration" { cwd "/custom"; }; }"#,
                false,
                false,
            )
            .unwrap();
            f.state.write().unwrap().remove_client(peer);
            f.with(|s| {
                s.session_configuration.remove_client(peer);
                s.senders.session.retire_attachment(peer);
                assert!(s.session_configuration.thread_config.same_settings(&stale));
            });
            assert!(f.client_config(CLIENT).same_settings(&writer));
            f.drain();

            f.apply(CLIENT, &fragment, true, all).unwrap();
            mixed_save_screen(&f, &writer.plugins);
            let check = || {
                let live = f.client_config(CLIENT);
                assert!(!writer.client_settings_changed(&live));
                assert_eq!(live.plugin_runners["demo"].program, "B");
                assert_eq!(live.plugin_runners["sibling"].program, "S");
                f.with(|s| {
                    let state = &s.session_configuration;
                    assert!(state.thread_config.same_settings(&live));
                    assert!(state.saved_config.same_settings(&live));
                });
            };
            check();
            f.drain();
            let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
            assert_eq!(echo.config.plugin_runners["sibling"].program, "S");
            assert!(SessionConfiguration::same_disk_settings(&old, &echo.config));
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    #[test]
    fn plugin_runners_mixed_save_delivers_same_cwd_alias_after_tab_collision() {
        let tool = r#"tool location="yinz:strider" { cwd "/winner"; };"#;
        let fragment = format!("{B}\nplugins {{ {tool} }}");
        for all in [false, true] {
            let peer = ClientId::new(2);
            let f = Fixture::new(&[CLIENT, peer]);
            let seed = f.seed(&format!(
                r#"{A}
plugins {{
    {tool}
    unrelated location="yinz:configuration" {{ cwd "/disk"; }}
}}
overlay_tab_plugins {{ tool; unrelated; }}"#
            ));
            let writer = f.client_config(CLIENT);
            let tabs = writer.resolved_overlay_tab_plugins().unwrap();
            f.apply(
                peer,
                r#"plugins {
    tool location="yinz:configuration" { cwd "/winner"; }
    unrelated location="yinz:strider"
}"#,
                false,
                false,
            )
            .unwrap();
            f.state.write().unwrap().remove_client(peer);
            f.with(|s| {
                s.session_configuration.remove_client(peer);
                s.senders.session.retire_attachment(peer);
                let shared = &s.session_configuration.thread_config;
                assert_eq!(shared.overlay_tab_plugins, writer.overlay_tab_plugins);
                assert_ne!(
                    shared.plugins.aliases["tool"],
                    writer.plugins.aliases["tool"]
                );
                // Replay collides at Strider without changing either directory.
                let replay = f
                    .dirs()
                    .replay_saved_settings(None, shared, &fragment)
                    .unwrap();
                assert!(replay.resolved_overlay_tab_plugins().is_err());
                for name in ["tool", "unrelated"] {
                    assert_eq!(alias_cwd(&replay, name), alias_cwd(shared, name));
                }
            });
            f.drain();

            f.apply(CLIENT, &fragment, true, all).unwrap();
            let screen = mixed_save_screen(&f, &writer.plugins);
            assert_eq!(screen.overlay_tab_plugins, tabs);
            let check = || {
                let live = f.client_config(CLIENT);
                assert_eq!(live.plugin_runners["demo"].program, "B");
                f.with(|s| {
                    let state = &s.session_configuration;
                    for config in [&live, &state.saved_config, state.thread_config.as_ref()] {
                        assert_eq!(config.plugins, writer.plugins);
                        assert_eq!(config.resolved_overlay_tab_plugins().unwrap(), tabs);
                    }
                });
            };
            check();
            f.drain();
            let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
        }
    }

    enum ShellReplay {
        MatchingWriter,
        WebConflict,
        LayoutConflict,
    }

    #[test]
    fn plugin_runners_mixed_save_honors_explicit_shell_after_peer_disconnects() {
        for all in [false, true] {
            check_departed_peer_shell(all, ShellReplay::MatchingWriter);
            check_departed_peer_shell(all, ShellReplay::WebConflict);
            check_departed_peer_shell(all, ShellReplay::LayoutConflict);
        }
    }

    fn check_departed_peer_shell(all: bool, case: ShellReplay) {
        let peer = ClientId::new(2);
        let f = Fixture::new(&[CLIENT, peer]);
        let (conflict, edit) = if matches!(case, ShellReplay::LayoutConflict) {
            let layouts = f.dir.path().join("layouts");
            std::fs::create_dir_all(&layouts).unwrap();
            std::fs::write(layouts.join("dev.kdl"), "layout { pane; }").unwrap();
            (
                format!("layout_dir {:?}", f.dir.path().join("peer-layouts")),
                r#"keybinds { normal { bind "Alt y" { NewTab { layout "dev"; }; }; }; }"#,
            )
        } else if matches!(case, ShellReplay::WebConflict) {
            (
                r#"web { address "192.0.2.1"; allow_non_loopback true; }"#.to_owned(),
                "web { allow_non_loopback false; }",
            )
        } else {
            (String::new(), "")
        };
        let seed = f.seed(&format!(
            "{A}\ndefault_shell \"/bin/sh\"\n{edit}\nmirror_session true"
        ));
        let settings = if matches!(case, ShellReplay::LayoutConflict) {
            format!(
                r#"configuration_edits {{ set "default_shell" {{ default_shell "/bin/sh"; }}; }}
{edit}"#
            )
        } else {
            format!("default_shell \"/bin/sh\"\n{edit}")
        };
        if !matches!(case, ShellReplay::MatchingWriter) {
            f.apply(CLIENT, r#"default_shell "/bin/bash""#, false, false)
                .unwrap();
        }
        f.apply(
            peer,
            &format!(
                r#"default_shell "/bin/bash"
mirror_session false
overlay_tab_plugins {{ "yinz:configuration"; "yinz:strider"; }}
{conflict}"#
            ),
            false,
            false,
        )
        .unwrap();
        f.state.write().unwrap().remove_client(peer);
        f.with(|s| {
            s.session_configuration.remove_client(peer);
            s.senders.session.retire_attachment(peer);
            let active = &s.session_configuration.thread_config;
            assert_eq!(
                active.options.default_shell.as_deref(),
                Some(Path::new("/bin/bash"))
            );
            let replayed = f.dirs().replay_saved_settings(None, active, &settings);
            assert_eq!(replayed.is_err(), matches!(case, ShellReplay::WebConflict));
            if matches!(case, ShellReplay::LayoutConflict) {
                let bound = bound(&replayed.unwrap().keybinds, InputMode::Normal, "Alt y");
                assert!(matches!(
                    bound.as_deref(),
                    Some([action @ Action::NewTab { .. }])
                        if action.unresolved_layout() == Some(Path::new("dev"))
                ));
            }
        });
        f.drain();

        if matches!(case, ShellReplay::MatchingWriter) {
            // Only the threads still use bash. Changing just the runner must
            // leave those defaults alone until the explicit shell save.
            assert_eq!(
                f.client_config(CLIENT).options.default_shell.as_deref(),
                Some(Path::new("/bin/sh"))
            );
            f.apply(CLIENT, r#"plugin_runners { demo "C"; }"#, true, all)
                .unwrap();
            assert!(matches!(f.messages().as_slice(), [
                PluginInstruction::ReplacePluginRunners(table),
                PluginInstruction::ConfigWritten(CLIENT)
            ] if table["demo"].program == "C"));
            f.silent();
            f.with(|s| {
                assert!(
                    matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd))
                    if cmd.command == Path::new("/bin/bash"))
                );
            });
        }
        // Keep the departed client's omitted mirroring choice and tabs,
        // including when its web address prevents replay or its layout directory lacks a layout.
        f.apply(CLIENT, &format!("{B}\n{settings}"), true, all)
            .unwrap();
        let shell = Path::new("/bin/sh");
        let check = || {
            let live = f.client_config(CLIENT);
            assert_eq!(live.plugin_runners["demo"].program, "B");
            assert_eq!(live.options.default_shell.as_deref(), Some(shell));
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(state.saved_config.options.default_shell.as_deref(), Some(shell));
                assert!(matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd)) if cmd.command == shell));
                assert_eq!(state.thread_config.options.mirror_session, Some(false));
            });
        };
        let ScreenInstruction::Reconfigure {
            client_id, config, ..
        } = f.screen.try_recv().unwrap().0
        else {
            panic!("expected the writer's screen reconfigure");
        };
        assert_eq!(client_id, CLIENT);
        assert_eq!(config.default_shell.as_deref(), Some(shell));
        assert!(!config.session_is_mirrored);
        assert_eq!(config.overlay_tab_plugins.len(), 2);
        assert!(f.screen.is_empty());
        assert!(matches!(f.messages().as_slice(), [
            PluginInstruction::ReplacePluginRunners(table),
            PluginInstruction::Reconfigure {
                client_id: CLIENT,
                default_shell: Some(TerminalAction::RunCommand(cmd)),
                was_written_to_disk: true,
                ..
            },
            PluginInstruction::ReconcileBackgroundPlugins { .. },
            PluginInstruction::DetectPluginConfigChanges(_),
        ] if table["demo"].program == "B" && cmd.command == shell));
        check();
        f.drain();
        let echo = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "B");
        for _ in 0..2 {
            assert_eq!(
                handle_disk_change(&f.session, echo.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            check();
            f.silent();
        }
    }

    #[test]
    fn plugin_runners_mixed_save_preserves_client_and_session_values_separately() {
        let f = Fixture::new(&[CLIENT]);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(overlay.join("zz.kdl"), r#"env { MODE "disk"; }"#).unwrap();
        f.seed(A);
        f.apply(CLIENT, r#"theme "dracula""#, false, true).unwrap();
        let theme = f.with(|s| s.session_configuration.application_theme_configuration());
        f.apply(
            CLIENT,
            "theme \"dayfox\"\nenv { EXTRA \"local\"; }",
            false,
            false,
        )
        .unwrap();
        f.drain();

        f.apply(
            CLIENT,
            &format!("{B}\nenv {{ MODE \"requested\"; }}"),
            true,
            false,
        )
        .unwrap();
        let live = f.client_config(CLIENT);
        assert_eq!(live.plugin_runners["demo"].program, "B");
        assert_eq!(live.env.inner()["MODE"], "disk");
        assert_eq!(live.env.inner()["EXTRA"], "local");
        assert_eq!(live.options.theme.as_deref(), Some("dayfox"));
        f.with(|s| {
            let state = &s.session_configuration;
            assert_eq!(state.application_theme_configuration(), theme);
            let source = state.application_theme_source();
            assert_eq!(source.options.theme.as_deref(), Some("dracula"));
            assert_eq!(source.env.inner()["MODE"], "disk");
            assert!(!source.env.inner().contains_key("EXTRA"));
        });
        assert!(!f.screen.try_iter().any(|(instruction, _)| matches!(
            instruction,
            ScreenInstruction::SetApplicationThemeConfig(_)
        )));
    }

    #[test]
    fn plugin_runners_shadowed_save_keeps_private_bindings_until_explicit_save() {
        let other = ClientId::new(2);
        let f = Fixture::new(&[CLIENT, other]);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(overlay.join("zz.kdl"), "mouse_mode false").unwrap();
        let seed = f.seed(A);
        let mode = InputMode::Normal;
        let chord = "Ctrl Alt y";
        let binding = || vec![(mode, key(chord), vec![Action::Quit])];
        assert_eq!(bound(&seed.resolved.keybinds, mode, chord), None);
        f.rebind(CLIENT, binding(), vec![], false).unwrap();
        // The second client has its own live choices too. The winning mouse
        // setting changes it, so check both outgoing keymaps.
        f.apply(other, "mouse_mode true\ntheme \"dayfox\"", false, false)
            .unwrap();
        f.drain();
        f.apply(CLIENT, &format!("{B}\nmouse_mode true"), true, false)
            .unwrap();
        let written = f.dirs().observe(None).unwrap().resolved;
        assert_eq!(written.plugin_runners["demo"].program, "B");
        assert_eq!(bound(&written.keybinds, mode, chord), None);
        let bytes = std::fs::read(f.managed()).unwrap();
        let check = || {
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(bound(&state.saved_config.keybinds, mode, chord), None);
                assert!(state.saved_config == written);
                for id in [CLIENT, other] {
                    let live = state.get_client_configuration(&id);
                    assert_eq!(live.options.mouse_mode, Some(false));
                    assert_eq!(live.plugin_runners, written.plugin_runners);
                    assert_eq!(state.get_client_keybinds(&id), &live.keybinds);
                    assert_eq!(
                        bound(&live.keybinds, mode, chord),
                        (id == CLIENT).then(|| vec![Action::Quit])
                    );
                }
            });
            assert_eq!(
                f.client_config(other).options.theme.as_deref(),
                Some("dayfox")
            );
        };
        check();
        let updates = f.screen_reconfigures();
        assert_eq!(updates.len(), 2);
        for id in [CLIENT, other] {
            assert!(updates.contains(&(id, f.client_config(id).keybinds)));
        }
        f.drain();
        let echo = f.observe_change(seed, |c| *c == written);
        for _ in 0..2 {
            assert_eq!(
                handle_disk_change(&f.session, echo.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            check();
            f.silent();
        }
        assert_eq!(std::fs::read(f.managed()).unwrap(), bytes);
        f.rebind(CLIENT, binding(), vec![], true).unwrap();
        assert_ne!(std::fs::read(f.managed()).unwrap(), bytes);
        assert_eq!(
            bound(&f.reload().keybinds, mode, chord),
            Some(vec![Action::Quit])
        );
        assert_eq!(
            bound(&f.client_config(other).keybinds, mode, chord),
            Some(vec![Action::Quit])
        );
    }

    #[test]
    fn plugin_runners_shadowed_save_validates_alias_and_overlay_together() {
        for (companion, conflicting_disk_alias) in [
            ("yinz:tab-bar", false),
            ("yinz:status-bar", false),
            ("yinz:tab-bar", true),
        ] {
            let f = Fixture::new(&[CLIENT]);
            let overlay = f.dir.path().join("config.d");
            std::fs::create_dir_all(&overlay).unwrap();
            std::fs::write(
                overlay.join("zz.kdl"),
                r#"plugins { custom location="yinz:tab-bar"; }"#,
            )
            .unwrap();
            // The fallback tabs may themselves depend on a locally changed alias.
            let (disk_tabs, local_alias) = if conflicting_disk_alias {
                (
                    r#"plugins { extra location="yinz:%73ession-palette"; }
overlay_tab_plugins { extra; "yinz:plugin-palette"; }"#,
                    r#"extra location="yinz:plugin-palette";"#,
                )
            } else {
                (r#"overlay_tab_plugins { "yinz:%73ession-palette"; }"#, "")
            };
            let seed = f.seed(&format!("{A}\n{disk_tabs}"));
            f.apply(
                CLIENT,
                &format!(
                    r#"plugins {{ custom location="yinz:compact-bar"; {local_alias} }}
overlay_tab_plugins {{ custom; "{companion}"; }}"#
                ),
                false,
                true,
            )
            .unwrap();
            assert_eq!(
                f.client_config(CLIENT)
                    .resolved_overlay_tab_plugins()
                    .unwrap()
                    .len(),
                2
            );
            f.drain();
            f.apply(
                CLIENT,
                &format!(
                    r#"{B}
plugins {{ custom location="yinz:layout-palette"; }}"#
                ),
                true,
                true,
            )
            .unwrap();
            let written = f.dirs().observe(None).unwrap().resolved;
            assert_eq!(written.plugin_runners["demo"].program, "B");
            assert_eq!(written.plugins, seed.resolved.plugins);
            assert_eq!(
                written.overlay_tab_plugins,
                seed.resolved.overlay_tab_plugins
            );
            let mut expected = written.clone();
            if companion != "yinz:tab-bar" {
                expected = Config::from_kdl(
                    &format!(r#"overlay_tab_plugins {{ custom; "{companion}"; }}"#),
                    Some(expected),
                )
                .unwrap();
            }
            let tabs = expected.resolved_overlay_tab_plugins().unwrap();
            let check = || {
                f.with(|s| {
                    let state = &s.session_configuration;
                    let writer = state.get_client_configuration(&CLIENT);
                    for config in [&writer, state.application_theme_source()] {
                        assert_eq!(config.plugins, written.plugins);
                        assert_eq!(config.resolved_overlay_tab_plugins().unwrap(), tabs);
                    }
                    assert!(state.saved_config == written);
                });
            };
            check();
            assert!(f.screen.try_iter().any(|(i, _)| matches!(i,
                ScreenInstruction::Reconfigure { client_id: CLIENT, config, .. } if config.overlay_tab_plugins == tabs
            )));
            f.drain();
            let echo = f.observe_change(seed, |c| *c == written);
            for _ in 0..2 {
                assert_eq!(
                    handle_disk_change(&f.session, echo.clone()).unwrap(),
                    DiskConfigDelivery::Accepted
                );
                check();
                f.silent();
            }
            f.apply(CLIENT, r#"plugin_runners { demo "D"; }"#, false, true)
                .unwrap();
            assert_eq!(f.client_config(CLIENT).plugin_runners["demo"].program, "D");
            assert!(
                matches!(f.messages().as_slice(), [PluginInstruction::ReplacePluginRunners(table)] if table["demo"].program == "D")
            );
            f.silent();
        }
    }

    #[test]
    fn plugin_runners_shadowed_save_shared_alias_and_client_tabs() {
        check_shadowed_client_tabs(ShadowedTabs::LiteralCompanion, true);
        check_shadowed_client_tabs(ShadowedTabs::PrivateCompanion, true);
        for all in [true, false] {
            check_shadowed_client_tabs(ShadowedTabs::NextAttachment(Attachment::RunnerOnly), all);
        }
    }

    #[test]
    fn plugin_runners_reattachment_keeps_inherited_tab() {
        for all in [true, false] {
            check_shadowed_client_tabs(ShadowedTabs::NextAttachment(Attachment::Reattach), all);
        }
    }

    #[test]
    fn plugin_runners_attachment_ignores_alias_named_like_resolved_url() {
        for all in [true, false] {
            check_shadowed_client_tabs(ShadowedTabs::NextAttachment(Attachment::UrlAlias), all);
        }
    }

    #[test]
    fn manifest_location_overlay_shared_alias() {
        let peer = ClientId::new(2);
        let f = Fixture::new(&[CLIENT, peer]);
        let tools = f.dir.path().join("tools");
        std::fs::create_dir(&tools).unwrap();
        std::fs::write(
            tools.join("plugin.kdl"),
            "runner \"exec\"\ncommand \"demo\"\n",
        )
        .unwrap();
        let alias = |name: &str| {
            format!(
                r#"plugins {{ panel location="{name}"; }}
load_plugins {{ panel; }}"#
            )
        };
        f.apply(CLIENT, &alias("yinz:tab-bar"), false, false)
            .unwrap();
        f.apply(
            peer,
            &format!(
                r#"overlay_tab_plugins {{ "file:{}"; panel; }}"#,
                tools.display()
            ),
            false,
            false,
        )
        .unwrap();
        let before = [CLIENT, peer].map(|id| f.client_config(id));
        let error = f
            .apply(
                CLIENT,
                &alias(&format!("file:{}", tools.join("plugin.kdl").display())),
                false,
                false,
            )
            .unwrap_err();
        assert!(
            format!("{error:#}")
                .contains("Duplicate resolved plugin in overlay_tab_plugins: panel"),
            "{error:#}"
        );
        assert_eq!([CLIENT, peer].map(|id| f.client_config(id)), before);
        f.apply(CLIENT, &alias("yinz:status-bar"), false, false)
            .unwrap();
        assert_eq!(
            f.client_config(peer)
                .resolved_overlay_tab_plugins()
                .unwrap()[1]
                .location,
            "yinz:status-bar"
        );
    }

    #[test]
    fn plugin_runners_attachment_revalidates_changed_aliases() {
        for all in [true, false] {
            check_shadowed_client_tabs(
                ShadowedTabs::NextAttachment(Attachment::ChangeAliases),
                all,
            );
        }
    }

    #[test]
    fn plugin_runners_attachment_shared_alias_settings() {
        for all in [true, false] {
            check_shadowed_client_tabs(
                ShadowedTabs::NextAttachment(Attachment::SharedSettings),
                all,
            );
        }
    }

    #[test]
    fn plugin_runners_shadowed_save_explicit_mouse_survives_alias_replay() {
        for all in [true, false] {
            check_shadowed_client_tabs(ShadowedTabs::Inherited, all);
            check_shadowed_client_tabs(ShadowedTabs::Explicit, all);
            check_shadowed_client_tabs(ShadowedTabs::Editor, all);
        }
    }

    enum Attachment {
        RunnerOnly,
        Reattach,
        UrlAlias,
        ChangeAliases,
        SharedSettings,
    }

    enum ShadowedTabs {
        LiteralCompanion,
        PrivateCompanion,
        NextAttachment(Attachment),
        Inherited,
        Explicit,
        Editor,
    }

    fn check_shadowed_client_tabs(case: ShadowedTabs, all: bool) {
        use ShadowedTabs::*;
        let f = Fixture::new(&[CLIENT, ClientId::new(2)]);
        let clients = f.state.read().unwrap().interactive_client_ids();
        let (writer, other) = (clients[0], clients[1]);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(
            overlay.join("zz.kdl"),
            r#"plugins { custom location="yinz:tab-bar"; }"#,
        )
        .unwrap();
        // The shared cases conflict with the final winner. The mouse cases
        // conflict only with the intermediate alias in the saved fragment.
        let (disk, session, private, setting) = match case {
            LiteralCompanion => (
                r#"plugins { extra location="yinz:%73ession-palette"; }
load_plugins { extra; }
overlay_tab_plugins { extra; "yinz:plugin-palette"; }"#,
                r#"plugins { custom location="yinz:compact-bar"; extra location="yinz:plugin-palette"; }
overlay_tab_plugins { custom; "yinz:status-bar"; }"#,
                r#"overlay_tab_plugins { custom; "yinz:tab-bar"; }"#,
                "",
            ),
            PrivateCompanion | NextAttachment(_) => (
                r#"plugins { extra location="yinz:%73ession-palette"; companion location="yinz:plugin-palette"; }
load_plugins { extra; }
overlay_tab_plugins { extra; companion; }"#,
                r#"plugins { custom location="yinz:compact-bar"; extra location="yinz:plugin-palette"; }
overlay_tab_plugins { extra; "yinz:%73ession-palette"; "file:writer-only/plugin.kdl"; }"#,
                r#"plugins { companion location="yinz:configuration-palette"; }
overlay_tab_plugins { custom; "yinz:tab-bar"; }"#,
                "",
            ),
            Inherited => (
                r#"mouse_mode false
overlay_tab_plugins { "yinz:%73ession-palette"; }"#,
                "",
                r#"mouse_mode true
overlay_tab_plugins { custom; "yinz:layout-palette"; }"#,
                "mouse_mode false",
            ),
            Explicit | Editor => (
                r#"mouse_mode false
plugins { custom location="yinz:tab-bar"; companion location="yinz:compact-bar"; }
overlay_tab_plugins { custom; companion; }"#,
                "",
                r#"mouse_mode true
plugins { companion location="yinz:layout-palette"; }"#,
                if matches!(case, Editor) {
                    r#"mouse_mode false
configuration_edits { set "overlay_tab_plugins" { overlay_tab_plugins { custom; companion; }; }; }"#
                } else {
                    "mouse_mode false\noverlay_tab_plugins { custom; companion; }"
                },
            ),
        };
        let seed = if matches!(case, Explicit | Editor) {
            std::fs::write(f.managed(), format!("{A}\n{disk}")).unwrap();
            f.seed("")
        } else if matches!(case, NextAttachment(Attachment::UrlAlias)) {
            // Only the canonical URL is an alias. The writer's yinz:%73ession-palette is a literal.
            let disk = disk.replacen(
                "plugins {",
                r#"plugins { "yinz:session-palette" location="yinz:plugin-palette";"#,
                1,
            );
            f.seed(&format!("{A}\n{disk}\nmouse_mode false"))
        } else if matches!(case, NextAttachment(_)) {
            f.seed(&format!("{A}\n{disk}\nmouse_mode false"))
        } else {
            f.seed(&format!("{A}\n{disk}"))
        };
        if !session.is_empty() {
            f.apply(writer, session, false, true).unwrap();
        }
        if matches!(case, NextAttachment(_)) {
            // Establish a valid attachment base before the mixed save separates
            // the disk declarations from the session's background aliases.
            f.apply(writer, "mouse_mode false", true, all).unwrap();
            assert_eq!(
                f.client_config(ClientId::new(3))
                    .resolved_overlay_tab_plugins()
                    .unwrap(),
                f.client_config(writer)
                    .resolved_overlay_tab_plugins()
                    .unwrap()
            );
        }
        f.apply(other, &format!("{private}\ntheme \"dayfox\""), false, false)
            .unwrap();
        let before = f.client_config(other);
        let writer_before = f.client_config(writer);
        let private_tabs = before.resolved_overlay_tab_plugins().unwrap();
        assert_eq!(private_tabs.len(), 2);
        f.with(|s| s.pending_mouse_updates.clear());
        f.drain();
        f.apply(
            writer,
            &format!(
                r#"{B}
plugins {{ custom location="yinz:layout-palette"; }}
{setting}"#
            ),
            true,
            all,
        )
        .unwrap();
        let written = f.dirs().observe(None).unwrap().resolved;
        assert_eq!(written.plugin_runners["demo"].program, "B");
        assert_eq!(written.plugins, seed.resolved.plugins);
        assert_eq!(
            written.overlay_tab_plugins,
            seed.resolved.overlay_tab_plugins
        );
        let disk_tabs = written.resolved_overlay_tab_plugins().unwrap();
        let (writer_tabs, other_tabs) = match case {
            LiteralCompanion => {
                let expected = Config::from_kdl(
                    r#"overlay_tab_plugins { custom; "yinz:status-bar"; }"#,
                    Some(written.clone()),
                )
                .unwrap();
                (expected.resolved_overlay_tab_plugins().unwrap(), disk_tabs)
            },
            PrivateCompanion | NextAttachment(_) => {
                let mut fallback = before.clone();
                fallback
                    .overlay_tab_plugins
                    .clone_from(&written.overlay_tab_plugins);
                (
                    writer_before.resolved_overlay_tab_plugins().unwrap(),
                    fallback.resolved_overlay_tab_plugins().unwrap(),
                )
            },
            Inherited | Explicit | Editor => (disk_tabs, private_tabs),
        };
        let check = |program: &str| {
            let first = f.client_config(writer);
            let second = f.client_config(other);
            assert_eq!(first.resolved_overlay_tab_plugins().unwrap(), writer_tabs);
            assert_eq!(second.resolved_overlay_tab_plugins().unwrap(), other_tabs);
            assert_eq!(second.options.theme.as_deref(), Some("dayfox"));
            for config in [&first, &second] {
                assert_eq!(
                    config.plugins.aliases["custom"],
                    written.plugins.aliases["custom"]
                );
            }
            let mut runners = written.plugin_runners.clone();
            runners.get_mut("demo").unwrap().program = program.into();
            assert_eq!(first.plugin_runners, runners);
            assert_eq!(second.plugin_runners, runners);
            if matches!(
                case,
                LiteralCompanion | PrivateCompanion | NextAttachment(_)
            ) {
                let expected = if matches!(case, PrivateCompanion | NextAttachment(_)) {
                    &writer_before
                } else {
                    &written
                };
                assert_eq!(
                    first.plugins.aliases["extra"],
                    expected.plugins.aliases["extra"]
                );
                assert_eq!(
                    first.plugins.aliases["extra"],
                    second.plugins.aliases["extra"]
                );
            } else {
                assert_eq!(second.options.mouse_mode, Some(false));
            }
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(state.saved_config, written);
                assert_eq!(
                    state
                        .application_theme_source()
                        .resolved_overlay_tab_plugins()
                        .unwrap(),
                    writer_tabs
                );
            });
        };
        check("B");
        if matches!(case, Inherited | Explicit | Editor) {
            f.with(|s| {
                assert_eq!(s.pending_mouse_updates.len(), 2);
                for id in [writer, other] {
                    assert!(s.pending_mouse_updates.contains(&(id, false)));
                }
            });
        }
        let updates: Vec<_> = f
            .screen
            .try_iter()
            .filter_map(|(i, _)| match i {
                ScreenInstruction::Reconfigure {
                    client_id, config, ..
                } => Some((client_id, config.overlay_tab_plugins)),
                _ => None,
            })
            .collect();
        assert_eq!(updates.len(), 2);
        assert!(updates.contains(&(writer, writer_tabs.clone())));
        assert!(updates.contains(&(other, other_tabs.clone())));
        f.drain();
        let echo = f.observe_change(seed, |c| *c == written);
        for _ in 0..2 {
            assert_eq!(
                handle_disk_change(&f.session, echo.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            check("B");
            f.silent();
        }
        let attach = |id| {
            f.with(|s| {
                s.senders.session.register_attachment(id);
                let state = &mut s.session_configuration;
                state.set_client_runtime_configuration(id, state.saved_config.clone());
                let config = state.get_client_configuration(&id);
                s.propagate_configuration_changes(vec![(id, config)], false);
            });
            f.state.write().unwrap().interactive_clients.insert(id);
        };
        let third = ClientId::new(3);
        if matches!(case, NextAttachment(_)) {
            let expected = written.resolved_overlay_tab_plugins().unwrap();
            attach(third);
            let attached = f.client_config(third);
            assert_eq!(attached.resolved_overlay_tab_plugins().unwrap(), expected);
            assert_eq!(attached.overlay_tab_plugins, written.overlay_tab_plugins);
            if matches!(case, NextAttachment(Attachment::UrlAlias)) {
                assert_eq!(
                    attached.plugins.aliases["yinz:session-palette"],
                    written.plugins.aliases["companion"]
                );
            }
            // The source-update inventory serializes each effective client as standalone KDL.
            let snapshot = Config::from_kdl(&attached.to_string(false).unwrap(), None).unwrap();
            assert_eq!(snapshot.resolved_overlay_tab_plugins().unwrap(), expected);
            assert_eq!(
                snapshot.plugins.aliases["extra"],
                attached.plugins.aliases["extra"]
            );
            assert_eq!(
                attached.plugins.aliases["extra"],
                writer_before.plugins.aliases["extra"]
            );
            assert_eq!(
                attached.plugins.aliases["companion"],
                written.plugins.aliases["companion"]
            );
            assert_eq!(attached.plugin_runners, written.plugin_runners);
            assert!(f.screen.try_iter().any(|(i, _)| matches!(i,
                ScreenInstruction::Reconfigure { client_id, config, .. }
                    if client_id == third && config.overlay_tab_plugins == expected
            )));
            check("B");
            f.drain();
        }
        if matches!(case, NextAttachment(Attachment::Reattach)) {
            // Save the third client's fallback, then stop sharing the displaced
            // alias. The saved aliases still collide when only companion is shared.
            f.apply(third, "mouse_mode false", true, false).unwrap();
            f.apply(
                third,
                "load_plugins clear-defaults=true { companion; }",
                false,
                false,
            )
            .unwrap();
            f.drain();
            let fourth = ClientId::new(4);
            attach(fourth);
            let expected = written.resolved_overlay_tab_plugins().unwrap();
            let check_clients = |program: &str| {
                for id in [writer, other, third, fourth] {
                    let live = f.client_config(id);
                    assert_eq!(live.overlay_tab_plugins, written.overlay_tab_plugins);
                    assert_eq!(live.resolved_overlay_tab_plugins().unwrap(), expected);
                    assert_eq!(live.plugin_runners["demo"].program, program);
                }
            };
            check_clients("B");
            assert!(f.screen.try_iter().any(|(i, _)| matches!(i,
                ScreenInstruction::Reconfigure { client_id, config, .. }
                    if client_id == fourth && config.overlay_tab_plugins == expected
            )));
            f.drain();
            f.apply(writer, r#"plugin_runners { demo "D"; }"#, false, true)
                .unwrap();
            check_clients("D");
            assert!(matches!(f.messages().as_slice(),
                [PluginInstruction::ReplacePluginRunners(table)] if table["demo"].program == "D"
            ));
            f.silent();
            return;
        }
        if matches!(case, NextAttachment(Attachment::SharedSettings)) {
            check_shared_alias_settings(&f, writer, other, third, &written);
            return;
        }
        if matches!(case, NextAttachment(Attachment::ChangeAliases)) {
            // A different collision must still be refused, with no partial publication.
            let invalid = r#"plugin_runners { demo "C"; }
plugins { extra location="yinz:context-menu"; companion location="yinz:context-menu"; }"#;
            let error = f.apply(third, invalid, false, false).unwrap_err();
            assert!(
                format!("{error:#}").contains("Duplicate resolved plugin"),
                "{error:#}"
            );
            check("B");
            assert_eq!(
                f.client_config(third).plugin_runners,
                written.plugin_runners
            );
            f.silent();
            let update = r#"plugin_runners { demo "D"; }
plugins { extra location="yinz:context-menu"; companion location="yinz:%73ession-palette"; }"#;
            f.apply(writer, update, false, true).unwrap();
            let expected = Config::from_kdl(update, Some(written.clone())).unwrap();
            let tabs = expected.resolved_overlay_tab_plugins().unwrap();
            assert_eq!(tabs[0].location, "yinz:context-menu");
            assert_eq!(tabs[1].location, "yinz:session-palette");
            for client in [other, third] {
                let config = f.client_config(client);
                assert_eq!(config.plugin_runners, expected.plugin_runners);
                assert_eq!(config.resolved_overlay_tab_plugins().unwrap(), tabs);
            }
            let writer_after = Config::from_kdl(update, Some(writer_before.clone())).unwrap();
            let writer_tabs = writer_after.resolved_overlay_tab_plugins().unwrap();
            assert_eq!(
                f.client_config(writer)
                    .resolved_overlay_tab_plugins()
                    .unwrap(),
                writer_tabs
            );
            assert_eq!(
                f.client_config(other).options.theme.as_deref(),
                Some("dayfox")
            );
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(state.saved_config, written);
                assert_eq!(
                    state
                        .application_theme_source()
                        .resolved_overlay_tab_plugins()
                        .unwrap(),
                    writer_tabs
                );
            });
            assert!(f.screen.try_iter().any(|(i, _)| matches!(i,
                ScreenInstruction::Reconfigure { client_id, config, .. }
                    if client_id == third && config.overlay_tab_plugins == tabs
            )));
            use PluginInstruction::*;
            assert!(matches!(f.messages().as_slice(),
                [ReplacePluginRunners(table), Reconfigure { .. }, Reconfigure { .. },
                 Reconfigure { .. }, ReconcileBackgroundPlugins { .. }] if *table == expected.plugin_runners
            ));
            f.drain();
            let previous_collision = r#"plugin_runners { demo "E"; }
plugins { extra location="yinz:plugin-palette"; companion location="yinz:plugin-palette"; }"#;
            let error = f
                .apply(third, previous_collision, false, false)
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("Duplicate resolved plugin"),
                "{error:#}"
            );
            assert_eq!(
                f.client_config(third).plugin_runners,
                expected.plugin_runners
            );
            f.silent();
            return;
        }
        f.apply(writer, r#"plugin_runners { demo "D"; }"#, false, true)
            .unwrap();
        check("D");
        if matches!(case, NextAttachment(_)) {
            let attached = f.client_config(third);
            assert_eq!(attached.overlay_tab_plugins, written.overlay_tab_plugins);
            assert_eq!(attached.plugin_runners["demo"].program, "D");
            assert_eq!(
                attached.resolved_overlay_tab_plugins().unwrap(),
                written.resolved_overlay_tab_plugins().unwrap()
            );
        }
        assert!(matches!(f.messages().as_slice(),
            [PluginInstruction::ReplacePluginRunners(table)] if table["demo"].program == "D"
        ));
        f.silent();
    }

    fn check_shared_alias_settings(
        f: &Fixture,
        writer: ClientId,
        other: ClientId,
        third: ClientId,
        written: &Config,
    ) {
        // Only the writer edits the shared alias. Its new cwd belongs to e,
        // not to the third client's validated fallback d.
        let edit = r#"plugins { extra location="yinz:plugin-palette" { cwd "/work"; }; }"#;
        let expected_writer = Config::from_kdl(edit, Some(f.client_config(writer))).unwrap();
        let expected_other = Config::from_kdl(edit, Some(f.client_config(other))).unwrap();
        f.apply(writer, edit, false, false).unwrap();
        let check_tabs = |program: &str| {
            for (id, expected) in [
                (writer, &expected_writer),
                (other, &expected_other),
                (third, written),
            ] {
                let live = f.client_config(id);
                assert_eq!(live.plugin_runners["demo"].program, program);
                assert_eq!(live.overlay_tab_plugins, expected.overlay_tab_plugins);
                assert_eq!(
                    live.plugins.aliases["extra"],
                    expected_writer.plugins.aliases["extra"]
                );
                assert_eq!(
                    live.resolved_overlay_tab_plugins().unwrap(),
                    expected.resolved_overlay_tab_plugins().unwrap()
                );
            }
            assert_eq!(
                f.client_config(other).options.theme.as_deref(),
                Some("dayfox")
            );
            f.with(|s| assert_eq!(&s.session_configuration.saved_config, written));
        };
        check_tabs("B");
        f.drain();
        // Pointing at the other client's private companion is a new collision.
        // The writer alone would accept it. Reject the entire staged edit.
        let invalid = r#"plugin_runners { demo "C"; }
plugins { extra location="yinz:configuration-palette"; }"#;
        let error = f.apply(writer, invalid, false, false).unwrap_err();
        assert!(
            format!("{error:#}").contains("Duplicate resolved plugin"),
            "{error:#}"
        );
        check_tabs("B");
        f.silent();
        // A failed save must not install that same invalid runtime fallback.
        let error = reconfigure_target(
            ConfigurationTarget {
                client_id: writer,
                save_only: false,
            },
            invalid.into(),
            Some(|_: &str| {
                Ok(Err((
                    Some(f.managed()),
                    "write failed".into(),
                    WriteFailureKind::OutputIo,
                )))
            }),
            &f.session,
        )
        .unwrap_err();
        let reason = format!("{error:#}");
        assert!(
            reason.contains("Changes refused")
                && reason.contains("write failed")
                && reason.contains("Duplicate resolved plugin"),
            "{reason}"
        );
        assert!(matches!(
            f.messages().as_slice(),
            [PluginInstruction::FailedToWriteConfigToDisk { .. }]
        ));
        check_tabs("B");
        f.silent();

        f.apply(writer, r#"plugin_runners { demo "D"; }"#, false, true)
            .unwrap();
        check_tabs("D");
        assert!(matches!(f.messages().as_slice(),
            [PluginInstruction::ReplacePluginRunners(table)] if table["demo"].program == "D"
        ));
        f.silent();
        // A companion edit keeps its new settings even while extra is shadowed.
        let companion =
            r#"plugins { companion location="yinz:plugin-palette" { setting "new"; }; }"#;
        f.apply(third, companion, false, false).unwrap();
        let live = f.client_config(third);
        let expected = Config::from_kdl(companion, Some(written.clone()))
            .unwrap()
            .resolved_overlay_tab_plugins()
            .unwrap();
        assert_eq!(live.resolved_overlay_tab_plugins().unwrap(), expected);
        let snapshot = Config::from_kdl(&live.to_string(false).unwrap(), None).unwrap();
        assert_eq!(snapshot.resolved_overlay_tab_plugins().unwrap(), expected);
        f.drain();

        // Once a targeted edit removes the collision, the old fallback is spent.
        f.apply(
            writer,
            r#"plugins { extra location="yinz:context-menu"; }"#,
            false,
            false,
        )
        .unwrap();
        let tabs = f
            .client_config(third)
            .resolved_overlay_tab_plugins()
            .unwrap();
        assert_eq!(tabs[0].location, "yinz:context-menu");
        f.drain();
        let error = f.apply(writer, edit, false, false).unwrap_err();
        assert!(
            format!("{error:#}").contains("Duplicate resolved plugin"),
            "{error:#}"
        );
        assert_eq!(
            f.client_config(third)
                .resolved_overlay_tab_plugins()
                .unwrap(),
            tabs
        );
        f.silent();
    }

    enum MixedSaveSetup {
        Initial,
        ClientOverride,
        PendingRunnerSave,
    }

    #[test]
    fn plugin_runners_mixed_save_matching_echo() {
        check_mixed_save_echo(None, MixedSaveSetup::Initial);
    }

    #[test]
    fn plugin_runners_mixed_save_during_main_rewrite() {
        check_mixed_save_echo(Some("/bin/sh"), MixedSaveSetup::Initial);
        check_mixed_save_echo(Some("/bin/sh"), MixedSaveSetup::ClientOverride);
        check_mixed_save_echo(Some("/bin/zsh"), MixedSaveSetup::Initial);
    }

    #[test]
    fn plugin_runners_mixed_save_during_main_rewrite_with_pending_echo() {
        check_mixed_save_echo(Some("/bin/sh"), MixedSaveSetup::PendingRunnerSave);
        check_mixed_save_echo(Some("/bin/zsh"), MixedSaveSetup::PendingRunnerSave);
    }

    fn check_mixed_save_echo(rewritten_shell: Option<&str>, setup: MixedSaveSetup) {
        use PluginInstruction::*;

        let f = Fixture::new(&[CLIENT]);
        let primary = |shell: &str| format!("default_shell \"{shell}\"\nmouse_mode false\n{A}");
        let seed = f.seed(&primary("/bin/sh"));
        match setup {
            MixedSaveSetup::Initial => {},
            MixedSaveSetup::ClientOverride => {
                f.apply(CLIENT, r#"default_shell "/bin/zsh""#, false, false)
                    .unwrap();
                f.drain();
            },
            MixedSaveSetup::PendingRunnerSave => {
                // Both saves see B/S before the watcher delivers either write.
                // Keep the first publication queued to check for duplicates.
                f.apply(CLIENT, B, true, false).unwrap();
            },
        }
        let mixed = format!("{B}\nmouse_mode false");
        if let Some(shell) = rewritten_shell {
            let main = f.dir.path().join("config.kdl");
            reconfigure_target(
                ConfigurationTarget {
                    client_id: CLIENT,
                    save_only: false,
                },
                mixed,
                Some(|fragment: &str| {
                    let written = write_managed_config_fragment(&f.session, fragment)?;
                    assert!(written.is_ok());
                    // Hold the main empty for the save's read, then restore it
                    // before the watcher settles the managed write.
                    std::fs::File::create(&main).unwrap();
                    Ok(written)
                }),
                &f.session,
            )
            .unwrap()
            .unwrap();
            std::fs::write(&main, primary(shell)).unwrap();
        } else {
            f.apply(CLIENT, &mixed, true, false).unwrap();
        }
        assert!(matches!(f.messages().as_slice(),
            [ReplacePluginRunners(table), ConfigWritten(CLIENT)]
            if table["demo"].program == "B" && table["sibling"].program == "S"));
        f.silent();
        f.apply(
            CLIENT,
            r#"default_shell "/bin/bash"
plugin_runners { sibling "R"; }"#,
            false,
            false,
        )
        .unwrap();
        let live = f.client_config(CLIENT);
        assert_eq!(
            live.options.default_shell.as_deref(),
            Some(Path::new("/bin/bash"))
        );
        assert_eq!(live.plugin_runners["sibling"].program, "R");
        f.drain();

        let written = f.dirs().observe(None).unwrap().resolved;
        let independent_edit = rewritten_shell == Some("/bin/zsh");
        assert_eq!(
            seed.resolved.client_settings_changed(&written),
            independent_edit
        );
        let echo = f.observe_change(seed, |c| *c == written);
        assert!(echo.requires_live_reload);
        let expected = if independent_edit { &written } else { &live };
        for first in [true, false] {
            assert_eq!(
                handle_disk_change(&f.session, echo.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            let current = f.client_config(CLIENT);
            assert_eq!(
                current.options.default_shell,
                expected.options.default_shell
            );
            assert_eq!(current.plugin_runners, expected.plugin_runners);
            assert_eq!(&current, expected);
            f.with(|s| {
                assert!(
                    matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd))
                    if Some(&cmd.command) == expected.options.default_shell.as_ref())
                );
                assert_eq!(s.session_configuration.disk_view.as_ref(), Some(&written));
                assert_eq!(
                    s.session_configuration.enqueued_runners,
                    expected.plugin_runners
                );
            });
            if independent_edit && first {
                assert!(matches!(f.messages().as_slice(), [
                    ReplacePluginRunners(table),
                    Reconfigure { default_shell: Some(TerminalAction::RunCommand(cmd)), .. },
                    ReconcileBackgroundPlugins { .. }, DetectPluginConfigChanges(_)
                ] if table == &written.plugin_runners && cmd.command == Path::new("/bin/zsh")));
                assert_eq!(f.screen_reconfigures().len(), 1);
                assert_eq!(f.pty.try_iter().count(), 1);
            }
            f.silent();
        }
    }

    #[test]
    fn plugin_runners_mixed_save_retains_known_disk_settings() {
        use PluginInstruction::*;

        let f = Fixture::new(&[CLIENT]);
        let seed = f.seed(&format!("default_shell \"/bin/sh\"\nmouse_mode false\n{A}"));
        f.apply(CLIENT, r#"default_shell "/bin/zsh""#, false, false)
            .unwrap();
        f.drain();
        f.apply(CLIENT, &format!("{B}\nmouse_mode false"), true, false)
            .unwrap();
        let written = f.dirs().observe(None).unwrap().resolved;
        assert!(!seed.resolved.client_settings_changed(&written));
        assert_eq!(written.plugin_runners["demo"].program, "B");
        assert_eq!(
            f.client_config(CLIENT).options.default_shell.as_deref(),
            Some(Path::new("/bin/zsh"))
        );
        assert!(
            matches!(f.messages().as_slice(), [ReplacePluginRunners(table), ConfigWritten(CLIENT)]
            if table == &written.plugin_runners)
        );
        f.silent();

        f.apply(CLIENT, r#"default_shell "/bin/bash""#, false, false)
            .unwrap();
        f.drain();
        let mut expected = f.client_config(CLIENT);
        assert_eq!(
            expected.options.default_shell.as_deref(),
            Some(Path::new("/bin/bash"))
        );
        std::fs::write(
            f.dir.path().join("config.d/zz.kdl"),
            r#"plugin_runners { demo "C"; }"#,
        )
        .unwrap();
        let change = f.observe_change(seed, |c| c.plugin_runners["demo"].program == "C");
        assert!(change.requires_live_reload);
        assert!(!written.client_settings_changed(&change.config));
        expected
            .plugin_runners
            .clone_from(&change.config.plugin_runners);
        for first in [true, false] {
            assert_eq!(
                handle_disk_change(&f.session, change.clone()).unwrap(),
                DiskConfigDelivery::Accepted
            );
            if first {
                assert!(
                    matches!(f.messages().as_slice(), [ReplacePluginRunners(table), ConfigWritten(ClientId::NONE)]
                    if table == &expected.plugin_runners)
                );
            }
            f.silent();
            assert_eq!(f.client_config(CLIENT), expected);
            f.with(|s| {
                assert!(matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd)) if cmd.command == Path::new("/bin/bash")));
                assert_eq!(s.session_configuration.disk_view.as_ref(), Some(&change.config));
                assert_eq!(s.session_configuration.saved_config.plugin_runners, expected.plugin_runners);
            });
        }
    }

    #[test]
    fn plugin_runners_save_coalesced_settings() {
        use yinz_config::editor::{keybinding_patches, KeybindingChange};
        use yinz_types::configuration::{Destination, Edit};
        use PluginInstruction::*;

        for (origin, without_baseline) in [
            ("runner", false),
            ("mixed", false),
            ("rebind", false),
            ("editor", false),
            ("editor", true),
            ("runner", true),
        ] {
            let f = Fixture::new(&[CLIENT]);
            let seed = f.seed(&format!("default_shell \"/bin/sh\"\n{A}"));
            let main = f.dir.path().join("config.kdl");
            if without_baseline {
                std::fs::write(&main, "broken {").unwrap();
                f.with(|s| {
                    assert!(s
                        .session_configuration
                        .initialize_config(seed.resolved.clone(), f.dirs(), Some(&main))
                        .is_none());
                });
            }
            // The main file changes before the save, with no intervening watcher delivery.
            std::fs::write(&main, format!("default_shell \"/bin/zsh\"\n{A}")).unwrap();
            let mode = InputMode::Normal;
            let chord = key("Ctrl Alt y");
            let actions = vec![Action::Quit];
            match origin {
                "runner" => f.apply(CLIENT, B, true, false).unwrap(),
                "mixed" => f
                    .apply(CLIENT, &format!("{B}\nmouse_mode false"), true, false)
                    .unwrap(),
                "rebind" => f
                    .rebind(CLIENT, vec![(mode, chord, actions)], vec![], true)
                    .unwrap(),
                _ => f.with(|s| {
                    let revision = s.configuration_editor(None).unwrap().revision;
                    let patches = keybinding_patches(&[KeybindingChange {
                        mode,
                        key: chord,
                        actions: Some(actions),
                    }])
                    .unwrap();
                    s.configuration_editor(Some(Edit {
                        destination: Destination::Permanent,
                        revision,
                        patches,
                        reset: vec![],
                        preview: false,
                    }))
                    .unwrap();
                }),
            }
            let before = f.client_config(CLIENT);
            assert_eq!(
                before.options.default_shell.as_deref(),
                Some(Path::new("/bin/sh"))
            );
            if origin == "runner" {
                assert!(matches!(f.messages().as_slice(),
                    [ReplacePluginRunners(table), ConfigWritten(CLIENT)] if table["demo"].program == "B"));
                f.silent();
            } else if origin == "mixed" {
                assert_eq!(before.options.mouse_mode, Some(false));
                assert!(matches!(f.messages().as_slice(), [
                    ReplacePluginRunners(table), Reconfigure { client_id: CLIENT, was_written_to_disk: true, .. },
                    ReconcileBackgroundPlugins { .. }, DetectPluginConfigChanges(_)
                ] if table["demo"].program == "B"));
                assert_eq!(f.screen_reconfigures().len(), 1);
                assert_eq!(f.pty.try_iter().count(), 1);
                let written = f.dirs().observe(Some(&main)).unwrap().resolved;
                assert_eq!(
                    written.options.default_shell.as_deref(),
                    Some(Path::new("/bin/zsh"))
                );
                assert_eq!(written.plugin_runners["demo"].program, "B");
                // A higher winner arrives after the mixed save read zsh/B, before delivery.
                std::fs::write(
                    f.dir.path().join("config.d/zz.kdl"),
                    r#"plugin_runners { demo "C"; }"#,
                )
                .unwrap();
            } else {
                assert_eq!(
                    bound(&before.keybinds, mode, "Ctrl Alt y"),
                    Some(vec![Action::Quit])
                );
                f.drain();
            }
            if without_baseline {
                // Both kinds of save have now observed the winning runners, but
                // the independent shell edit still awaits its first delivery.
                f.apply(CLIENT, r#"plugin_runners { sibling "R"; }"#, false, false)
                    .unwrap();
                let live = f.client_config(CLIENT).plugin_runners;
                assert_eq!(live["sibling"].program, "R");
                assert!(matches!(f.messages().as_slice(),
                    [ReplacePluginRunners(table)] if table == &live));
                let same = if origin == "runner" {
                    B
                } else {
                    r#"plugin_runners { demo "A"; }"#
                };
                f.apply(CLIENT, same, true, false).unwrap();
                f.silent();
                f.with(|s| {
                    let state = &s.session_configuration;
                    assert_eq!(state.saved_config.plugin_runners, before.plugin_runners);
                    assert_eq!(state.enqueued_runners, live);
                });
                assert_eq!(f.client_config(CLIENT).plugin_runners, live);
                assert_eq!(f.inventory().plugin_runners, live);
            }
            let change = f.observe_change(seed, |c| {
                c.options.default_shell.as_deref() == Some(Path::new("/bin/zsh"))
            });
            assert!(change.requires_live_reload);
            if origin == "mixed" {
                assert_eq!(change.config.plugin_runners["demo"].program, "C");
                assert_eq!(change.config.options.mouse_mode, Some(false));
            } else {
                assert_eq!(change.config.plugin_runners, before.plugin_runners);
            }
            assert_eq!(change.config.keybinds, before.keybinds);
            handle_disk_change(&f.session, change.clone()).unwrap();
            assert_eq!(
                f.client_config(CLIENT).options.default_shell,
                change.config.options.default_shell,
                "{origin}"
            );
            let mut messages = f.messages().into_iter();
            if without_baseline || origin == "mixed" {
                // The real settings reload still installs the whole disk table.
                assert!(matches!(messages.next(), Some(ReplacePluginRunners(table))
                    if table == change.config.plugin_runners));
            }
            assert!(matches!(messages.as_slice(), [
                Reconfigure { client_id: CLIENT, default_shell: Some(TerminalAction::RunCommand(cmd)), was_written_to_disk: true, .. },
                ReconcileBackgroundPlugins { client_id: CLIENT, .. }, DetectPluginConfigChanges(_)
            ] if cmd.command == Path::new("/bin/zsh")));
            assert_eq!(f.screen_reconfigures().len(), 1);
            assert!(matches!(
                f.pty.try_recv().unwrap().0,
                PtyInstruction::Reconfigure {
                    client_id: CLIENT,
                    ..
                }
            ));
            f.with(|s| {
                assert!(matches!(&s.default_shell, Some(TerminalAction::RunCommand(cmd)) if cmd.command == Path::new("/bin/zsh")));
                assert_eq!(s.session_configuration.saved_config, change.config);
            });
            handle_disk_change(&f.session, change).unwrap();
            f.silent();
        }
    }

    #[test]
    fn plugin_runners_save_unobserved_winner() {
        use PluginInstruction::*;
        enum Winner {
            Original,
            Written,
            Replaced,
            Removed,
        }
        let axes = "terminal { initial_columns 101; }";
        let sibling_only = r#"plugin_runners { sibling "S"; }"#;
        for (restored, superseded, winner) in [
            ("", false, Winner::Original),
            (axes, false, Winner::Original),
            ("", true, Winner::Original),
            (axes, true, Winner::Original),
            ("", true, Winner::Written),
            ("", true, Winner::Replaced),
            ("", true, Winner::Removed),
        ] {
            let f = Fixture::new(&[CLIENT]);
            let overlay = f.dir.path().join("config.d");
            std::fs::create_dir_all(&overlay).unwrap();
            let higher = overlay.join("zz.kdl");
            std::fs::write(&higher, A).unwrap();
            let seed = f.seed("");
            f.apply(
                CLIENT,
                r#"plugin_runners { sibling "runtime"; }"#,
                false,
                false,
            )
            .unwrap();
            f.drain();
            let main = f.dir.path().join("config.kdl");
            std::fs::write(&main, "broken {").unwrap();
            assert!(f.dirs().observe(Some(&main)).is_err());
            f.apply(CLIENT, B, true, false).unwrap();
            assert!(matches!(
                f.messages().as_slice(),
                [ReplacePluginRunners(table), ConfigWritten(CLIENT)]
                    if table["demo"].program == "B" && table["sibling"].program == "runtime"
            ));
            f.silent();
            if superseded {
                f.apply(CLIENT, r#"plugin_runners { demo "R"; }"#, false, false)
                    .unwrap();
                assert!(
                    matches!(f.messages().as_slice(), [ReplacePluginRunners(table)]
                    if table["demo"].program == "R" && table["sibling"].program == "runtime")
                );
                f.silent();
            }
            // Keep the disk sibling fixed so only demo can trigger a new table.
            let demo = match winner {
                Winner::Original => Some("A"),
                Winner::Written => {
                    std::fs::write(higher, sibling_only).unwrap();
                    Some("B")
                },
                Winner::Replaced => {
                    std::fs::write(higher, r#"plugin_runners { demo "C"; sibling "S"; }"#).unwrap();
                    Some("C")
                },
                Winner::Removed => {
                    std::fs::write(higher, sibling_only).unwrap();
                    std::fs::remove_file(f.managed()).unwrap();
                    None
                },
            };
            std::fs::write(&main, restored).unwrap();
            let expected = f.dirs().observe(Some(&main)).unwrap().resolved;
            if restored.is_empty() && matches!(winner, Winner::Original) {
                assert_eq!(expected, seed.resolved);
            }
            let saved = &expected.plugin_runners;
            assert_eq!(saved["sibling"].program, "S");
            assert_eq!(saved.get("demo").map(|r| r.program.as_str()), demo);
            let recovered = f.observe_change(seed.clone(), |c| *c == expected);
            assert_eq!(recovered.requires_live_reload, restored.is_empty());
            f.with(|s| s.publish_disk_config(recovered.clone()));
            let live = f.client_config(CLIENT).plugin_runners;
            let independent = matches!(winner, Winner::Replaced | Winner::Removed);
            if independent {
                assert_eq!(&live, saved);
            } else {
                assert_eq!(live["demo"].program, if superseded { "R" } else { "A" });
                assert_eq!(live["sibling"].program, "runtime");
            }
            let mut messages = f.messages().into_iter();
            if !superseded || independent {
                assert!(
                    matches!(messages.next(), Some(ReplacePluginRunners(table)) if table == live)
                );
            }
            if matches!(winner, Winner::Written) {
                assert!(messages.as_slice().is_empty());
            } else {
                assert!(matches!(
                    messages.as_slice(),
                    [ConfigWritten(ClientId::NONE)]
                ));
            }
            f.with(|s| {
                assert_eq!(&s.session_configuration.saved_config.plugin_runners, saved);
                assert_eq!(s.session_configuration.enqueued_runners, live);
                s.publish_disk_config(recovered);
            });
            assert_eq!(f.inventory().plugin_runners, live);
            assert_eq!(f.client_config(CLIENT).terminal, seed.resolved.terminal);
            f.silent();
        }
    }

    #[test]
    fn plugin_runners_save_preserves_unsaved_sibling_and_higher_layer() {
        let f = Fixture::new(&[CLIENT]);
        f.seed(A);
        f.apply(
            CLIENT,
            r#"plugin_runners { sibling "runtime"; }"#,
            false,
            false,
        )
        .unwrap();
        f.drain();
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        std::fs::write(
            overlay.join("zz.kdl"),
            r#"plugin_runners { demo "winner"; }"#,
        )
        .unwrap();
        f.apply(CLIENT, B, true, false).unwrap();
        let view = f.dirs().observe(None).unwrap().resolved;
        assert_eq!(view.plugin_runners["sibling"].program, "S");
        assert_eq!(view.plugin_runners["demo"].program, "winner");
        assert!(matches!(f.messages().as_slice(),
            [PluginInstruction::ReplacePluginRunners(table), PluginInstruction::ConfigWritten(_)]
            if table["demo"].program=="winner" && table["sibling"].program=="runtime"));
        for _ in 0..2 {
            f.with(|s| s.publish_disk_config(disk(view.clone())));
            f.silent();
            assert_eq!(
                f.client_config(CLIENT).plugin_runners["sibling"].program,
                "runtime"
            );
        }
    }

    #[test]
    fn plugin_runners_input_during_managed_save() {
        use interprocess::local_socket::traits::Listener;
        use std::fs::{File, TryLockError};
        use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcSenderWithContext};

        let other = ClientId::new(2);
        let f = Fixture::new(&[CLIENT, other]);
        f.seed(A);
        let overlay = f.dir.path().join("config.d");
        std::fs::create_dir_all(&overlay).unwrap();
        let path = overlay.join(format!(".{MANAGED_CONFIG_FILE_NAME}.lock"));
        let lock = File::create(&path).unwrap();
        lock.lock().unwrap();

        let socket = f.dir.path().join("input.sock");
        let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
        let mut peer = IpcSenderWithContext::<ClientToServerMsg>::new(
            yinz_ipc::consts::ipc_connect(&socket).unwrap(),
        );
        let router = IpcReceiverWithContext::new(listener.accept().unwrap());
        let (to_server, server) = channels::unbounded();
        let (waiting, ready) = channels::bounded(1);
        thread::scope(|scope| {
            // Release even on a failed assertion, before joining the blocked writer.
            let held = lock;
            let save = scope.spawn(|| {
                reconfigure_target(
                    ConfigurationTarget {
                        client_id: CLIENT,
                        save_only: false,
                    },
                    B.into(),
                    Some(|fragment: &str| {
                        // Fail before the writer's own path lookup if staging kept the lock.
                        assert!(f.session.try_write().is_ok());
                        // Signal only after staging, at a confirmed contended write.
                        assert!(matches!(
                            File::options().write(true).open(&path).unwrap().try_lock(),
                            Err(TryLockError::WouldBlock)
                        ));
                        waiting.send(()).unwrap();
                        write_managed_config_fragment(&f.session, fragment)
                    }),
                    &f.session,
                )
            });
            ready.recv_timeout(RECONFIGURE_TEST_TIMEOUT).unwrap();
            peer.send_client_msg(ClientToServerMsg::Text("still typing".into()))
                .unwrap();
            peer.send_client_msg(ClientToServerMsg::ClientExited)
                .unwrap();
            drop(peer);
            let route = scope.spawn(|| {
                crate::route::route_thread_main(
                    f.session.clone(),
                    f.state.clone(),
                    Box::new(crate::capturing_os::CapturingOs::default()),
                    SenderWithContext::new(to_server),
                    router,
                    other,
                    RECONFIGURE_TEST_TIMEOUT,
                )
            });
            let deadline = std::time::Instant::now() + RECONFIGURE_TEST_TIMEOUT;
            loop {
                let (instruction, _) = f
                    .screen
                    .recv_deadline(deadline)
                    .expect("input blocked by save");
                if let ScreenInstruction::TextFromClient(text, client, _) = instruction {
                    assert_eq!((text.as_str(), client), ("still typing", other));
                    break;
                }
            }
            assert!(matches!(
                server.recv_deadline(deadline).unwrap().0,
                ServerInstruction::RemoveClient(id) if id == other
            ));
            assert!(!save.is_finished());
            assert!(!f.managed().exists());
            {
                let guard = f
                    .session
                    .try_read()
                    .expect("session locked during persistence");
                let state = &guard.as_ref().unwrap().session_configuration;
                assert_eq!(
                    state.get_client_configuration(&other).plugin_runners["demo"].program,
                    "A"
                );
                assert_eq!(state.saved_config.plugin_runners["demo"].program, "A");
            }
            assert!(!f
                .messages()
                .iter()
                .any(|m| matches!(m, PluginInstruction::ReplacePluginRunners(_))));
            drop(held);
            route.join().unwrap().unwrap();
            save.join().unwrap().unwrap().unwrap();
        });
        assert_eq!(f.reload().plugin_runners["demo"].program, "B");
        assert_eq!(f.client_config(other).plugin_runners["demo"].program, "B");
        assert!(matches!(f.messages().as_slice(), [
            PluginInstruction::ReplacePluginRunners(table), PluginInstruction::ConfigWritten(CLIENT)
        ] if table["demo"].program == "B"));
    }

    #[test]
    fn plugin_runners_save_reports_delivery_failure() {
        for (blocked, deferred, mixed) in [
            (true, false, false),
            (true, true, false),
            (false, false, false),
            (true, false, true),
        ] {
            let f = Fixture::new(&[CLIENT]);
            f.seed(A);
            let overlay = f.dir.path().join("config.d");
            if blocked {
                std::fs::write(&overlay, "blocked").unwrap();
            }
            let (closed, receiver) = channels::unbounded();
            drop(receiver);
            let queue = f.with(|s| s.senders.to_plugin.replace(SenderWithContext::new(closed)));
            let fragment = if mixed {
                format!("{B}\nmouse_mode false")
            } else if deferred {
                format!("{B}\nterminal {{ underline_offset 2; }}")
            } else {
                B.to_owned()
            };
            let error = f
                .apply(CLIENT, &fragment, true, true)
                .unwrap_err()
                .to_string();
            if blocked {
                assert!(
                    error.contains("failed to create") && error.contains(overlay.to_str().unwrap()),
                    "{error}"
                );
            }
            if deferred {
                assert!(
                    error.contains("Session settings unchanged")
                        && error.contains("Could not notify plugins"),
                    "{error}"
                );
            } else {
                assert!(
                    error.contains("Delivery to the plugin thread failed")
                        && error.contains("publishing session plugin runners"),
                    "{error}"
                );
                assert!(
                    error.contains(if mixed {
                        "Changes not saved. Settings changed for client 1 (reconfiguration target). Session runners changed (demo)."
                    } else if blocked {
                        "updated but not saved"
                    } else {
                        "Changes saved"
                    }),
                    "{error}"
                );
            }
            f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(
                    state.runners["demo"].program,
                    if deferred { "A" } else { "B" }
                );
                assert_eq!(
                    state.saved_config.plugin_runners["demo"].program,
                    if blocked { "A" } else { "B" }
                );
                assert_eq!(state.enqueued_runners["demo"].program, "A");
                s.senders.to_plugin = queue;
            });
            if mixed {
                assert_eq!(f.client_config(CLIENT).options.mouse_mode, Some(false));
                // Registry publication failed before the screen send.
                assert!(f.screen.is_empty());
            }
            if !deferred {
                f.apply(CLIENT, B, false, true).unwrap();
                assert!(matches!(f.messages().as_slice(),
                    [PluginInstruction::ReplacePluginRunners(table)] if table["demo"].program == "B"));
            }
        }
    }

    #[test]
    fn plugin_runners_failed_delivery_retries_an_identical_change() {
        let fixture = Fixture::new(&[CLIENT]);
        fixture.seed(A);
        let (closed, receiver) = channels::unbounded();
        drop(receiver);
        let queue = fixture.with(|s| s.senders.to_plugin.replace(SenderWithContext::new(closed)));
        let error = fixture.apply(CLIENT, B, false, false).unwrap_err();
        assert!(format!("{error:#}").contains("publishing session plugin runners"));
        fixture.with(|s| {
            assert_eq!(s.session_configuration.runners["demo"].program, "B");
            assert_eq!(
                s.session_configuration.enqueued_runners["demo"].program,
                "A"
            );
            s.senders.to_plugin = queue;
        });
        fixture.silent();
        fixture.apply(CLIENT, B, false, false).unwrap();
        assert!(matches!(fixture.messages().as_slice(),
            [PluginInstruction::ReplacePluginRunners(table)] if table["demo"].program == "B"));
        fixture.apply(CLIENT, B, false, false).unwrap();
        fixture.silent();
    }

    #[test]
    fn plugin_runners_session_publication_order() {
        use PluginInstruction::*;
        let other = ClientId::new(2);
        let f = Fixture::new(&[CLIENT, other]);
        f.seed(&format!(
            "{A}\nhooks {{ notification \"file:policy/plugin.kdl\"; }}"
        ));
        f.apply(
            CLIENT,
            "plugins { extra location=\"file:extra/plugin.kdl\"; }",
            false,
            false,
        )
        .unwrap();
        assert!(
            matches!(&f.messages()[0],Reconfigure{plugin_aliases,..} if plugin_aliases.aliases.contains_key("extra"))
        );
        f.drain();
        for (value, save, all) in [("B", false, false), ("C", false, true), ("D", true, false)] {
            let text = format!("plugin_runners {{ demo \"{value}\" \"load_plugins\"; }}");
            f.apply(other, &text, save, all).unwrap();
            let messages = f.messages();
            assert_eq!(messages.len(), if save { 2 } else { 1 });
            assert!(
                matches!(&messages[0],ReplacePluginRunners(r) if r["demo"].program==value && r.len()==2)
            );
            if save {
                assert!(matches!(messages[1],ConfigWritten(c) if c==other));
                for _ in 0..2 {
                    f.with(|s| {
                        s.publish_disk_config(disk(f.dirs().observe(None).unwrap().resolved))
                    });
                }
            }
            f.apply(other, &text, save, all).unwrap();
            f.silent();
            for id in [CLIENT, other] {
                let config = f.client_config(id);
                assert_eq!(config.plugins.aliases.contains_key("extra"), id == CLIENT);
                assert_eq!(config.plugin_runners["demo"].program, value);
                assert!(f.with(|s| s.senders.session.owns_attachment(id)));
            }
            assert_eq!(f.inventory().plugin_runners["demo"].program, value);
        }
        for remove in [false, true] {
            let mut config = f.dirs().observe(None).unwrap().resolved;
            if remove {
                config.plugin_runners.clear();
            } else {
                config.plugin_runners.get_mut("demo").unwrap().program = "disk".into();
            }
            f.with(|s| s.publish_disk_config(disk(config.clone())));
            assert!(
                matches!(f.messages().as_slice(),[ReplacePluginRunners(r),ConfigWritten(_)] if *r==config.plugin_runners)
            );
            f.with(|s| s.publish_disk_config(disk(config.clone())));
            f.silent();
            assert!(f
                .client_config(CLIENT)
                .plugins
                .aliases
                .contains_key("extra"));
            assert!(!f.client_config(other).plugins.aliases.contains_key("extra"));
        }
        f.apply(ClientId::new(3), B, false, false).unwrap();
        f.silent();
        f.apply(
            other,
            &format!("{B}\nplugins {{ mixed location=\"file:mixed/plugin.kdl\"; }}"),
            false,
            false,
        )
        .unwrap();
        assert!(
            matches!(f.messages().as_slice(),[ReplacePluginRunners(_),Reconfigure{client_id,plugin_aliases,..},ReconcileBackgroundPlugins{..}] if *client_id==other && plugin_aliases.aliases.contains_key("mixed"))
        );
        for shell in ["/bin/sh", "/bin/zsh"] {
            for branch in ["projection", "unsaved", "full", "mixed", "explicit"] {
                let f = Fixture::new(&[CLIENT, other]);
                let initial = f.seed(&format!("default_shell \"{shell}\"\n{A}")).resolved;
                f.with(|s| {
                    for (id, path) in [(CLIENT, "/bin/zsh"), (other, "/bin/bash")] {
                        let mut config = initial.clone();
                        config.options.default_shell = Some(path.into());
                        s.session_configuration
                            .set_client_runtime_configuration(id, config.clone());
                        s.propagate_configuration_changes(vec![(id, config)], false);
                    }
                    for id in [other, CLIENT] {
                        s.session_configuration.remove_client(id);
                        s.senders.session.retire_attachment(id);
                    }
                });
                f.state.write().unwrap().interactive_clients.clear();
                let shells: Vec<_> = f
                    .messages()
                    .into_iter()
                    .filter_map(|i| match i {
                        Reconfigure {
                            default_shell: Some(TerminalAction::RunCommand(c)),
                            ..
                        } => Some(c.command),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    shells,
                    [PathBuf::from("/bin/zsh"), PathBuf::from("/bin/bash")]
                );
                f.drain();
                let divergent = || {
                    f.with(|s|{
                        assert!(s.session_configuration.runtime_config.is_empty() && s.session_configuration.detached_runtime_config.is_some());
                        assert!(matches!(&s.default_shell,Some(TerminalAction::RunCommand(c)) if c.command==Path::new("/bin/bash")));
                    });
                    assert_eq!(
                        f.client_config(ClientId::NONE)
                            .options
                            .default_shell
                            .as_deref(),
                        Some(Path::new("/bin/zsh"))
                    );
                };
                divergent();
                let mut next = initial.clone();
                if branch != "full" {
                    next = Config::from_kdl(B, Some(next)).unwrap();
                }
                if branch == "unsaved" {
                    f.apply(CLIENT, B, false, false).unwrap();
                    assert!(
                        matches!(f.messages().as_slice(),[ReplacePluginRunners(r)] if *r==next.plugin_runners)
                    );
                    divergent();
                    f.silent();
                    continue;
                }
                if branch == "projection" {
                    f.with(|s| s.publish_disk_config(disk(next.clone())));
                    assert!(
                        matches!(f.messages().as_slice(),[ReplacePluginRunners(r),ConfigWritten(ClientId::NONE)] if *r==next.plugin_runners)
                    );
                    f.with(|s| s.publish_disk_config(disk(next.clone())));
                    divergent();
                    f.silent();
                    assert_eq!(
                        f.client_config(ClientId::NONE).plugin_runners,
                        next.plugin_runners
                    );
                }
                next.options.default_shell = Some("/bin/zsh".into());
                if branch == "explicit" {
                    f.apply(
                        CLIENT,
                        &format!("default_shell \"/bin/zsh\"\n{B}"),
                        true,
                        false,
                    )
                    .unwrap();
                } else if branch == "mixed" && shell == "/bin/sh" {
                    f.with(|s| s.publish_disk_config(disk(next.clone())));
                } else {
                    f.with(|s| {
                        let changes = s.session_configuration.change_saved_config(next.clone());
                        s.propagate_configuration_changes(changes, true);
                    });
                }
                let mut messages = f.messages();
                if matches!(branch, "mixed" | "explicit") {
                    assert!(
                        matches!(messages.remove(0),ReplacePluginRunners(r) if r==next.plugin_runners)
                    );
                }
                assert!(
                    matches!(messages.as_slice(),[Reconfigure{client_id:ClientId::NONE,default_shell:Some(TerminalAction::RunCommand(c)),was_written_to_disk:true,..},ReconcileBackgroundPlugins{client_id:ClientId::NONE,..},DetectPluginConfigChanges(aliases)] if c.command==Path::new("/bin/zsh") && aliases==&next.plugins)
                );
                assert!(matches!(
                    f.screen.try_recv().unwrap().0,
                    ScreenInstruction::Reconfigure {
                        client_id: ClientId::NONE,
                        ..
                    }
                ));
                assert!(matches!(
                    f.pty.try_recv().unwrap().0,
                    PtyInstruction::Reconfigure {
                        client_id: ClientId::NONE,
                        ..
                    }
                ));
                f.with(|s|{
                    assert!(matches!(&s.default_shell,Some(TerminalAction::RunCommand(c)) if c.command==Path::new("/bin/zsh")));
                    let state=&mut s.session_configuration;
                    assert!(state.detached_runtime_config.is_none() && state.runtime_config.is_empty());
                    assert_eq!(state.saved_config,next);
                    assert_eq!(state.get_client_configuration(&ClientId::NONE),next);
                    assert!(state.change_saved_config(next).is_empty());
                    s.propagate_configuration_changes(vec![],true);
                });
                f.silent();
            }
        }
    }

    // Each origin, failure and target has its own nextest process so the two real
    // watcher settlements per row stay within the per-test deadline.
    macro_rules! managed_cases {
        ($name:ident, $editor:literal, $fault:literal) => {
            mod $name {
                #[test]
                fn plugin_runners_for_one_client() {
                    super::managed_case($editor, $fault, false);
                }
                #[test]
                fn plugin_runners_for_all_clients() {
                    super::managed_case($editor, $fault, true);
                }
            }
        };
    }
    managed_cases!(binding_invalid_overlay, false, "broken.kdl");
    managed_cases!(binding_invalid_layout, false, "default.kdl");
    managed_cases!(binding_overlay_read, false, "directory.kdl");
    managed_cases!(binding_layout_read, false, "default.swap.kdl");
    managed_cases!(binding_output_lock, false, ".yinz-managed.kdl.lock");
    managed_cases!(editor_invalid_overlay, true, "broken.kdl");
    managed_cases!(editor_invalid_layout, true, "default.kdl");
    managed_cases!(editor_overlay_read, true, "directory.kdl");
    managed_cases!(editor_layout_read, true, "default.swap.kdl");
    managed_cases!(editor_output_lock, true, ".yinz-managed.kdl.lock");

    fn managed_case(editor: bool, fault: &str, all: bool) {
        use std::fs;
        use yinz_config::editor::{keybinding_patches, KeybindingChange};
        use yinz_types::configuration::{Destination, Edit};
        let validation = matches!(fault, "broken.kdl" | "default.kdl");
        for mode in ["mixed", "pure", "defer", "departed"] {
            if validation && mode != "mixed" || all && mode == "departed" {
                continue;
            }
            let f = Fixture::new(&[CLIENT]);
            let overlay = f.dir.path().join("config.d");
            let layouts = f.dir.path().join("layouts");
            fs::create_dir(&layouts).unwrap();
            let layout = layouts.join("default.kdl");
            fs::write(&layout, "layout { pane; }").unwrap();
            Config::write_managed_fragment(&overlay, A).unwrap();
            let initial = f.seed("mouse_mode true\ndefault_layout \"default\"");
            if editor {
                f.with(|s| {
                    let snapshot = s.configuration_editor(None).unwrap();
                    let patches = keybinding_patches(&[KeybindingChange {
                        mode: InputMode::Normal,
                        key: key("Ctrl Alt y"),
                        actions: Some(vec![Action::Quit]),
                    }])
                    .unwrap();
                    s.configuration_editor(Some(Edit {
                        destination: Destination::Permanent,
                        revision: snapshot.revision,
                        patches,
                        reset: vec![],
                        preview: false,
                    }))
                    .unwrap();
                });
            } else {
                f.rebind(
                    CLIENT,
                    vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
                    vec![],
                    true,
                )
                .unwrap();
            }
            assert!(f.messages().iter().any(|m| matches!(
                m,
                PluginInstruction::Reconfigure {
                    was_written_to_disk: true,
                    ..
                }
            )));
            let echo = f.observe_save(initial);
            let post = f.dirs().observe(None).unwrap();
            assert_eq!(post.resolved, echo.config);
            let theme = f.with(|s| {
                let state = &s.session_configuration;
                assert_eq!(state.pending_editor_reload.as_ref(), Some(&echo.config));
                assert!(state.startup_axes_save.is_none());
                state.application_theme_source.clone()
            });
            let before = fs::read_to_string(f.managed()).unwrap();
            assert!(
                before.contains("configuration_edits")
                    && before.contains("Ctrl Alt y")
                    && before.contains("sibling")
            );
            f.drain();
            let path = if fault.starts_with("default") {
                layouts.join(fault)
            } else {
                overlay.join(fault)
            };
            if validation {
                fs::write(&path, "invalid {").unwrap();
            } else {
                if path.is_file() {
                    fs::remove_file(&path).unwrap();
                }
                fs::create_dir(&path).unwrap();
            }
            let fragment = match mode {
                "mixed" => format!("{B}\nmouse_mode false"),
                "defer" => format!("{B}\nterminal {{ underline_offset 2; }}"),
                _ => B.to_owned(),
            };
            let writer = if mode == "departed" {
                ClientId::new(9)
            } else {
                CLIENT
            };
            let err = f.apply(writer, &fragment, true, all).unwrap_err();
            assert!(format!("{err:#}").contains(fault), "{mode} {err:#}");
            let live = !validation && matches!(mode, "mixed" | "pure");
            let mut log = f.messages();
            let mut batch = log.iter();
            let Some(PluginInstruction::FailedToWriteConfigToDisk {
                file_path: Some(destination),
                reason: Some(reason),
            }) = batch.next()
            else {
                panic!("missing write failure for {mode} {fault}");
            };
            assert_eq!(destination, &f.managed());
            assert!(reason.contains(fault));
            assert_eq!(&format!("{err:#}"), reason);
            assert!(
                reason.starts_with(if live && mode == "mixed" {
                    "Changes not saved. Settings changed for client 1 (reconfiguration target). Session runners changed (demo)."
                } else if live {
                    "Changes applied to the session but not saved."
                } else {
                    "Changes refused. Session settings unchanged."
                }),
                "{reason}"
            );
            if live {
                assert!(
                    matches!(batch.next(),Some(PluginInstruction::ReplacePluginRunners(r)) if r["demo"].program=="B")
                );
                if mode == "mixed" {
                    assert!(matches!(
                        batch.next(),
                        Some(PluginInstruction::Reconfigure {
                            was_written_to_disk: false,
                            ..
                        })
                    ));
                    assert!(matches!(
                        batch.next(),
                        Some(PluginInstruction::ReconcileBackgroundPlugins { .. })
                    ));
                }
            }
            assert!(batch.next().is_none());
            assert_eq!(
                f.screen_reconfigures().len(),
                usize::from(live && mode == "mixed")
            );
            assert_eq!(
                f.pty.try_iter().count(),
                usize::from(live && mode == "mixed")
            );
            let snapshots = |log: &[PluginInstruction]| {
                log.iter()
                    .filter_map(|m| match m {
                        PluginInstruction::ReplacePluginRunners(r) => {
                            Some(r["demo"].program.clone())
                        },
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let check = |log: &[PluginInstruction]| {
                assert_eq!(fs::read_to_string(f.managed()).unwrap(), before);
                assert_eq!(snapshots(log), if live { vec!["B"] } else { vec![] });
                let expected = if live { "B" } else { "A" };
                f.with(|s| {
                    let state = &s.session_configuration;
                    assert_eq!(
                        state.saved_config.plugin_runners,
                        echo.config.plugin_runners
                    );
                    assert_eq!(state.saved_config.keybinds, echo.config.keybinds);
                    assert_eq!(state.disk_view.as_ref(), Some(&echo.config));
                    assert_eq!(state.pending_editor_reload.as_ref(), Some(&echo.config));
                    assert_eq!(state.application_theme_source, theme);
                    assert_eq!(state.enqueued_runners, state.runners);
                    assert_eq!(state.runners["demo"].program, expected);
                    for (id, c) in &state.editor_effective {
                        assert_eq!(c.plugin_runners, state.runners);
                        assert_eq!(
                            c.options.mouse_mode,
                            Some(!(live && mode == "mixed" && *id == CLIENT))
                        );
                        assert_eq!(c.terminal, echo.config.terminal);
                    }
                });
                assert_eq!(f.inventory().plugin_runners["demo"].program, expected);
            };
            check(&log);
            f.rebind(
                CLIENT,
                vec![(InputMode::Normal, key("Ctrl Alt u"), vec![Action::Copy])],
                vec![],
                false,
            )
            .unwrap();
            log.extend(f.messages());
            check(&log);
            let other = ClientId::new(2);
            f.with(|s| {
                let state = &mut s.session_configuration;
                state.set_client_runtime_configuration(other, state.saved_config.clone());
                let config = state.get_client_configuration(&other);
                s.propagate_configuration_changes(vec![(other, config)], false);
            });
            f.state.write().unwrap().interactive_clients.insert(other);
            log.extend(f.messages());
            check(&log);
            f.drain();
            let views = [f.client_config(CLIENT), f.client_config(other)];
            for count in 1..=2 {
                handle_disk_change(&f.session, echo.clone()).unwrap();
                f.with(|s| {
                    assert_eq!(s.session_configuration.matched_echoes, count);
                });
                f.silent();
                check(&log);
                assert_eq!([f.client_config(CLIENT), f.client_config(other)], views);
            }
            f.state.write().unwrap().interactive_clients.remove(&other);
            f.with(|s| s.session_configuration.remove_client(other));
            log.extend(f.messages());
            check(&log);
            if validation {
                fs::remove_file(&path).unwrap();
            } else {
                fs::remove_dir(&path).unwrap();
            }
            if path == layout {
                fs::write(&path, "layout { pane; }").unwrap();
            }
            f.apply(writer, &fragment, true, all).unwrap();
            log.extend(f.messages());
            assert_eq!(snapshots(&log), ["B"]);
            let bytes = fs::read_to_string(f.managed()).unwrap();
            assert_ne!(before, bytes);
            assert!(bytes.contains("Ctrl Alt y") && bytes.contains("sibling"));
            let recovered = f.observe_save(post);
            assert_eq!(recovered.config.plugin_runners["demo"].program, "B");
            handle_disk_change(&f.session, recovered).unwrap();
            log.extend(f.messages());
            assert_eq!(snapshots(&log), ["B"]);
            assert_eq!(
                log.iter()
                    .filter(|m| matches!(m, PluginInstruction::FailedToWriteConfigToDisk { .. }))
                    .count(),
                1
            );
            assert_eq!(fs::read_to_string(f.managed()).unwrap(), bytes);
            assert_eq!(f.client_config(CLIENT).plugin_runners["demo"].program, "B");
            assert_eq!(
                f.with(
                    |s| s.session_configuration.saved_config.plugin_runners["demo"]
                        .program
                        .clone()
                ),
                "B"
            );
        }
    }

    #[test]
    fn plugin_runners_mixed_save_validation() {
        for all in [false, true] {
            let f = Fixture::new(&[CLIENT]);
            Config::write_managed_fragment(&f.dir.path().join("config.d"), A).unwrap();
            f.seed("");
            let before = std::fs::read(f.managed()).unwrap();
            f.apply(
                CLIENT,
                "plugins { custom location=\"file:custom/plugin.kdl\"; }",
                false,
                false,
            )
            .unwrap();
            f.drain();
            let current = f.client_config(CLIENT);
            let fragment = format!("{B}\noverlay_tab_plugins {{ custom; }}");
            assert!(Config::from_kdl(&fragment, Some(current.clone())).is_ok());
            let error = f.apply(CLIENT, &fragment, true, all).unwrap_err();
            assert!(format!("{error:#}").contains("custom"));
            assert!(f
                .apply(CLIENT, "plugin_runners { exec \"bad\"; }", true, all)
                .is_err());
            f.silent();
            assert_eq!(current, f.client_config(CLIENT));
            assert_eq!(std::fs::read(f.managed()).unwrap(), before);
            f.rebind(
                CLIENT,
                vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
                vec![],
                false,
            )
            .unwrap();
            assert_eq!(f.inventory().plugin_runners["demo"].program, "A");
            assert!(!f
                .messages()
                .iter()
                .any(|m| matches!(m, PluginInstruction::ReplacePluginRunners(_))));
        }
    }

    #[test]
    fn plugin_runners_storage_failure() {
        for (client, extra, live) in [
            (CLIENT, "", true),
            (CLIENT, "\nmouse_mode false", true),
            (CLIENT, "\nterminal { underline_offset 2; }", false),
            (ClientId::new(3), "", false),
        ] {
            let f = Fixture::new(&[CLIENT]);
            f.seed(&format!("{A}\nmouse_mode true"));
            let overlay = f.dir.path().join("config.d");
            std::fs::write(&overlay, "blocked").unwrap();
            let fragment = format!("{B}{extra}");
            let error = f
                .apply(client, &fragment, true, false)
                .unwrap_err()
                .to_string();
            let messages = f.messages();
            assert!(matches!(
                &messages[0],
                PluginInstruction::FailedToWriteConfigToDisk {
                    file_path: Some(destination),
                    reason: Some(reason),
                } if *destination == f.managed() && *reason == error
            ));
            assert!(
                error.contains("failed to create") && error.contains(overlay.to_str().unwrap()),
                "{error}"
            );
            assert!(
                error.contains(if live && !extra.is_empty() {
                    "Settings changed for client 1 (reconfiguration target). Session runners changed (demo)."
                } else if live {
                    "applied to the session but not saved"
                } else {
                    "Session settings unchanged"
                }),
                "{error}"
            );
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| matches!(m, PluginInstruction::ReplacePluginRunners(_)))
                    .count(),
                usize::from(live)
            );
            assert_eq!(
                f.screen_reconfigures().len(),
                usize::from(live && !extra.is_empty())
            );
            assert_eq!(
                f.client_config(CLIENT).plugin_runners["demo"].program,
                if live { "B" } else { "A" }
            );
            assert_eq!(std::fs::read_to_string(&overlay).unwrap(), "blocked");
            std::fs::remove_file(overlay).unwrap();
            f.apply(client, &fragment, true, false).unwrap();
            f.with(|s| s.publish_disk_config(disk(f.dirs().observe(None).unwrap().resolved)));
            assert_eq!(f.client_config(CLIENT).plugin_runners["demo"].program, "B");
        }
    }

    fn key(chord: &str) -> KeyWithModifier {
        KeyWithModifier::from_str(chord).unwrap()
    }

    fn bound(keybinds: &Keybinds, mode: InputMode, chord: &str) -> Option<Vec<Action>> {
        keybinds
            .get_actions_for_key_in_mode(&mode, &key(chord))
            .cloned()
    }

    type Rebind = Vec<(InputMode, KeyWithModifier, Vec<Action>)>;
    type Unbind = Vec<(InputMode, KeyWithModifier)>;

    impl Fixture {
        /// The client's live state as its plugins hold it.
        fn expected(&self, client: ClientId) -> yinz_types::data::ExpectedBindings {
            self.with(|session| {
                let configuration = &session.session_configuration;
                let base_mode = configuration.get_client_default_input_mode(&client);
                yinz_types::data::ExpectedBindings {
                    session_name: Some(session.senders.session.current()),
                    mode: session
                        .current_input_modes
                        .get(&client)
                        .copied()
                        .unwrap_or(base_mode),
                    base_mode: Some(base_mode),
                    kitty_keyboard: None,
                    keybinds: configuration
                        .with_plugin_defaults(configuration.get_client_configuration(&client))
                        .keybinds
                        .to_keybinds_vec(),
                }
            })
        }

        fn guarded(
            &self,
            client: ClientId,
            (rebind, unbind): (Rebind, Unbind),
            save: bool,
            expected: yinz_types::data::ExpectedBindings,
        ) -> RebindOutcome {
            self.guarded_with_projection(client, (rebind, unbind), save, expected, vec![])
        }

        fn guarded_with_projection(
            &self,
            client: ClientId,
            (rebind, unbind): (Rebind, Unbind),
            save: bool,
            expected: yinz_types::data::ExpectedBindings,
            withheld_actions: Vec<yinz_types::input::actions::ActionKind>,
        ) -> RebindOutcome {
            rebind_client_keys_guarded(
                client,
                yinz_bus::server_instruction::GuardedRebind {
                    withheld_actions,
                    keys_to_rebind: rebind,
                    keys_to_unbind: unbind,
                    write_config_to_disk: save,
                    expected,
                },
                &self.state,
                &self.session,
            )
            .unwrap()
        }

        /// Everything a refused rebinding must leave alone.
        fn untouched(&self) -> (String, Option<Vec<u8>>, Vec<u8>) {
            let live = self.with(|session| {
                let state = &session.session_configuration;
                let clients: BTreeMap<_, _> = state.runtime_config.iter().collect();
                format!("{:?}{clients:?}", state.saved_config)
            });
            (
                live,
                std::fs::read(self.managed()).ok(),
                std::fs::read(self.dir.path().join("config.kdl")).unwrap(),
            )
        }
    }

    use yinz_types::data::{BareKey, RebindOutcome};

    /// Move `Ctrl Alt y` from nothing to Quit.
    fn quit_edit() -> (Rebind, Unbind) {
        (
            vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
            vec![],
        )
    }

    fn assert_conflict(outcome: RebindOutcome, expected: &str) {
        match outcome {
            RebindOutcome::Conflict { reason } => {
                assert!(reason.contains(expected), "{reason:?} for {expected:?}")
            },
            other => panic!("expected a conflict about {expected:?}, got {other:?}"),
        }
    }

    #[test]
    fn guarded_rebind_refuses_each_stale_field_and_changes_nothing() {
        let other = ClientId::new(2);
        let f = Fixture::new(&[CLIENT, other]);
        // An existing managed file must stay byte-identical too.
        f.rebind(
            CLIENT,
            vec![(InputMode::Normal, key("Ctrl Alt z"), vec![Action::Quit])],
            vec![],
            true,
        )
        .unwrap();
        f.drain();
        let before = f.untouched();
        assert!(before.1.is_some());
        let current = f.expected(CLIENT);
        let stale = |change: &dyn Fn(&mut yinz_types::data::ExpectedBindings)| {
            let mut expected = current.clone();
            change(&mut expected);
            expected
        };
        let normal = |expected: &mut yinz_types::data::ExpectedBindings| {
            expected
                .keybinds
                .iter()
                .position(|(mode, _)| *mode == InputMode::Normal)
                .unwrap()
        };
        let cases = [
            (stale(&|e| e.session_name = Some("old".into())), "renamed"),
            (stale(&|e| e.session_name = None), "renamed"),
            (stale(&|e| e.mode = InputMode::Scroll), "input mode"),
            (
                stale(&|e| e.base_mode = Some(InputMode::Locked)),
                "default input mode",
            ),
            (stale(&|e| e.kitty_keyboard = Some(true)), "keyboard"),
            (
                stale(&|e| {
                    let i = normal(e);
                    e.keybinds[i].1.pop();
                }),
                "bindings",
            ),
            (
                stale(&|e| {
                    let i = normal(e);
                    e.keybinds[i]
                        .1
                        .push((key("Ctrl Alt x"), vec![Action::Quit]));
                }),
                "bindings",
            ),
            (
                stale(&|e| {
                    let i = normal(e);
                    e.keybinds[i].1[0].1 = vec![Action::Quit, Action::Quit];
                }),
                "bindings",
            ),
        ];
        for (expected, reason) in cases {
            for save in [false, true] {
                assert_conflict(
                    f.guarded(CLIENT, quit_edit(), save, expected.clone()),
                    reason,
                );
                assert_eq!(f.untouched(), before, "{reason}");
                f.silent();
            }
        }
        // Order, empty modes and the spelling of a shifted letter do not matter.
        let mut reordered = current.clone();
        reordered.kitty_keyboard = Some(false);
        reordered.keybinds.reverse();
        reordered.keybinds.push((InputMode::Notifications, vec![]));
        for (_, bindings) in &mut reordered.keybinds {
            bindings.reverse();
            for (key, _) in bindings {
                if let BareKey::Char(c) = key.bare_key
                    && c.is_ascii_uppercase()
                {
                    *key = KeyWithModifier::new_with_modifiers(
                        BareKey::Char(c.to_ascii_lowercase()),
                        key.key_modifiers.clone(),
                    )
                    .with_shift_modifier();
                }
            }
        }
        assert_eq!(
            f.guarded(CLIENT, quit_edit(), false, reordered),
            RebindOutcome::Applied
        );
    }

    #[test]
    fn guarded_rebind_accepts_the_bindings_a_plugin_received_over_the_wire() {
        let f = Fixture::new(&[CLIENT]);
        let expected = f.expected(CLIENT);
        let wire = serde_json::to_value(&expected).unwrap();
        let expected = serde_json::from_value(wire).unwrap();
        assert_eq!(
            f.guarded(CLIENT, quit_edit(), false, expected),
            RebindOutcome::Applied
        );
    }

    #[test]
    fn guarded_rebind_rejects_a_real_noop_replaced_by_a_visible_action() {
        let f = Fixture::new(&[CLIENT]);
        let binding = |action| vec![(InputMode::Normal, key("Alt d"), vec![action])];
        f.rebind(CLIENT, binding(Action::NoOp), vec![], false)
            .unwrap();
        let expected = f.expected(CLIENT);
        f.rebind(CLIENT, binding(Action::OpenSessions), vec![], false)
            .unwrap();
        let before = f.untouched();
        for save in [false, true] {
            assert_conflict(
                f.guarded(
                    CLIENT,
                    (binding(Action::Quit), vec![]),
                    save,
                    expected.clone(),
                ),
                "bindings",
            );
            assert_eq!(f.untouched(), before);
        }
    }

    /// A plugin with an older SDK receives `NoOp` for an action that it does not know.
    #[test]
    fn guarded_rebind_accepts_the_bindings_an_older_sdk_received() {
        let f = Fixture::new(&[CLIENT]);
        let confirmed = |action: Action| Action::SkipConfirm {
            action: Box::new(action),
        };
        let slot = |chord, action| (InputMode::Normal, key(chord), vec![Action::Copy, action]);
        let new = vec![
            slot("Ctrl Alt o", Action::OpenSessions),
            slot("Ctrl Alt u", confirmed(Action::FollowPaneCursor)),
            slot("Ctrl Alt y", confirmed(Action::Detach)),
        ];
        f.rebind(CLIENT, new, vec![], false).unwrap();
        f.drain();
        let received = |withheld: &[&str]| {
            let mut expected = f.expected(CLIENT);
            for (chord, actions) in expected.keybinds.iter_mut().flat_map(|(_, keys)| keys) {
                if withheld.iter().any(|name| *chord == key(name)) {
                    actions[1] = Action::NoOp;
                }
            }
            expected
        };
        // Every SDK knows this one, so `NoOp` in its place means that the binding has changed.
        assert_conflict(
            f.guarded(CLIENT, quit_edit(), false, received(&["Ctrl Alt y"])),
            "bindings",
        );
        let received = received(&["Ctrl Alt o", "Ctrl Alt u"]);
        let before = f.untouched();
        assert_conflict(
            f.guarded_with_projection(
                CLIENT,
                quit_edit(),
                true,
                received.clone(),
                yinz_plugin_protocol::withheld_action_kinds(|version| version == "0.1.2"),
            ),
            "bindings",
        );
        assert_eq!(f.untouched(), before);
        assert_eq!(
            f.guarded_with_projection(
                CLIENT,
                quit_edit(),
                false,
                received,
                yinz_plugin_protocol::withheld_action_kinds(|_| false)
            ),
            RebindOutcome::Applied
        );
        let live = f.client_config(CLIENT).keybinds;
        assert_eq!(
            bound(&live, InputMode::Normal, "Ctrl Alt o"),
            Some(vec![Action::Copy, Action::OpenSessions])
        );
    }

    #[test]
    fn guarded_rebind_accepts_received_bindings_whose_swap_layouts_were_left_out() {
        // `name` loads the default layout, whose swap layouts depend on the pane count.
        let named = Config::from_kdl(
            r#"keybinds { normal { bind "Ctrl Alt o" { NewTab { name "x"; }; }; bind "Ctrl Alt u" { OverrideLayout { layout "compact"; }; }; }; }"#,
            None,
        )
        .unwrap()
        .keybinds;
        let f = Fixture::new(&[CLIENT]);
        let bind = |chord| {
            let slot = (InputMode::Normal, key(chord));
            let actions = bound(&named, InputMode::Normal, chord).unwrap();
            assert!(serde_json::to_value(&actions).is_err(), "{actions:?}");
            (slot.0, slot.1, actions)
        };
        f.rebind(
            CLIENT,
            vec![bind("Ctrl Alt o"), bind("Ctrl Alt u")],
            vec![],
            false,
        )
        .unwrap();
        f.drain();

        // The form that `encode_event` gives them.
        let received = || {
            let mut expected = f.expected(CLIENT);
            let bindings = expected.keybinds.iter_mut().flat_map(|(_, keys)| keys);
            for action in bindings.flat_map(|(_, actions)| actions) {
                match action {
                    Action::NewTab {
                        swap_tiled_layouts,
                        swap_floating_layouts,
                        ..
                    } => (*swap_tiled_layouts, *swap_floating_layouts) = (None, None),
                    Action::OverrideLayout { tabs, .. } => {
                        for tab in tabs {
                            (tab.swap_tiled_layouts, tab.swap_floating_layouts) = (None, None);
                        }
                    },
                    _ => {},
                }
            }
            let wire = serde_json::to_value(expected).unwrap();
            serde_json::from_value::<yinz_types::data::ExpectedBindings>(wire).unwrap()
        };
        let before = f.untouched();
        // A change that the plugin did see is still a conflict.
        for field in 0..3 {
            let mut stale = received();
            let mut bindings = stale.keybinds.iter_mut().flat_map(|(_, keys)| keys);
            let (_, actions) = bindings
                .find(|(chord, _)| *chord == key("Ctrl Alt o"))
                .unwrap();
            let Action::NewTab {
                tab_name,
                cwd,
                tiled_layout,
                ..
            } = &mut actions[0]
            else {
                panic!("{actions:?}")
            };
            match field {
                0 => *tab_name = Some("y".into()),
                1 => *cwd = Some("/elsewhere".into()),
                _ => *tiled_layout = None,
            }
            assert_conflict(f.guarded(CLIENT, quit_edit(), false, stale), "bindings");
            assert_eq!(f.untouched(), before);
        }
        assert_eq!(
            f.guarded(CLIENT, quit_edit(), false, received()),
            RebindOutcome::Applied
        );
        // The bindings that run keep their swap layouts.
        let live = f.client_config(CLIENT).keybinds;
        for chord in ["Ctrl Alt o", "Ctrl Alt u"] {
            assert_eq!(
                bound(&live, InputMode::Normal, chord),
                bound(&named, InputMode::Normal, chord)
            );
        }
    }

    #[test]
    fn moving_a_received_binding_to_another_key_keeps_its_swap_layouts() {
        let slot = |chord| (InputMode::Normal, key(chord));
        let sources = [
            (
                "Ctrl Alt o",
                r#"NewTab { layout "compact"; }"#,
                [false, true].as_slice(),
            ),
            (
                "Ctrl Alt p",
                r#"NewTab { name "x"; }"#,
                [false, true].as_slice(),
            ),
            // Its file form names the layout, which a loaded action does not.
            (
                "Ctrl Alt u",
                r#"OverrideLayout { layout "compact"; }"#,
                [false].as_slice(),
            ),
        ];
        for (chord, action, saves) in sources {
            // Another binding that loads a layout, to be left alone.
            let config = format!(
                r#"keybinds {{ normal {{
                    bind "{chord}" {{ {action}; }};
                    bind "Ctrl Alt i" {{ NewTab {{ layout "strider"; }}; }};
                }}; }}"#
            );
            let config = Config::from_kdl(&config, None).unwrap().keybinds;
            let live = bound(&config, InputMode::Normal, chord).unwrap();
            let other = bound(&config, InputMode::Normal, "Ctrl Alt i").unwrap();
            // The form in which an event carries them.
            let received: Vec<Action> = live
                .iter()
                .map(|action| {
                    let wire = serde_json::to_value(action.for_plugin_event()).unwrap();
                    serde_json::from_value(wire).unwrap()
                })
                .collect();
            assert_ne!(received, live);
            for &save in saves {
                for guarded in [false, true] {
                    let f = Fixture::new(&[CLIENT]);
                    let bind = |chord, actions: &Vec<Action>| {
                        let (mode, key) = slot(chord);
                        (mode, key, actions.clone())
                    };
                    let bindings = vec![bind(chord, &live), bind("Ctrl Alt i", &other)];
                    f.rebind(CLIENT, bindings, vec![], false).unwrap();
                    f.drain();
                    let edit = (vec![bind("Ctrl Alt y", &received)], vec![slot(chord)]);
                    if guarded {
                        let outcome = f.guarded(CLIENT, edit, save, f.expected(CLIENT));
                        let expected = [RebindOutcome::Applied, RebindOutcome::Saved];
                        assert_eq!(outcome, expected[usize::from(save)]);
                    } else {
                        f.rebind(CLIENT, edit.0, edit.1, save).unwrap();
                    }
                    let now = f.client_config(CLIENT).keybinds;
                    let context = format!("{action}, save {save}, guarded {guarded}");
                    assert_eq!(
                        bound(&now, InputMode::Normal, "Ctrl Alt y").as_ref(),
                        Some(&live),
                        "{context}"
                    );
                    assert_eq!(bound(&now, InputMode::Normal, chord), None, "{context}");
                    assert_eq!(
                        bound(&now, InputMode::Normal, "Ctrl Alt i").as_ref(),
                        Some(&other),
                        "{context}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_new_action_that_matches_no_binding_is_bound_as_sent() {
        let config =
            r#"keybinds { normal { bind "Ctrl Alt o" { NewTab { layout "compact"; }; }; }; }"#;
        let config = Config::from_kdl(config, None).unwrap().keybinds;
        let live = bound(&config, InputMode::Normal, "Ctrl Alt o").unwrap();
        let f = Fixture::new(&[CLIENT]);
        let bind = |chord, action| (InputMode::Normal, key(chord), vec![action]);
        f.rebind(
            CLIENT,
            vec![bind("Ctrl Alt o", live[0].clone())],
            vec![],
            false,
        )
        .unwrap();
        let mut renamed = live[0].for_plugin_event().into_owned();
        let Action::NewTab { tab_name, .. } = &mut renamed else {
            panic!("{renamed:?}")
        };
        *tab_name = Some("mine".into());
        for sent in [renamed, Action::NoOp] {
            f.rebind(
                CLIENT,
                vec![bind("Ctrl Alt y", sent.clone())],
                vec![],
                false,
            )
            .unwrap();
            let now = f.client_config(CLIENT).keybinds;
            assert_eq!(
                bound(&now, InputMode::Normal, "Ctrl Alt y"),
                Some(vec![sent])
            );
        }
    }

    #[test]
    fn guarded_rebind_refuses_a_masked_slot() {
        // A plugin default: refills a cleared key, and is hidden by the client's own binding.
        let f = Fixture::new(&[CLIENT]);
        f.with(|session| {
            session
                .session_configuration
                .register_plugin_default_keybinds(
                    PluginId::new(2),
                    normal_mode_keybinds(&[("Ctrl Alt y", Action::NoOp), ("Alt x", Action::NoOp)]),
                )
        });
        let before = f.untouched();
        assert_conflict(
            f.guarded(CLIENT, quit_edit(), false, f.expected(CLIENT)),
            "plugin default",
        );
        assert_eq!(f.untouched(), before);

        // The client binds the key itself, so nothing is masked until the binding is cleared.
        f.rebind(
            CLIENT,
            vec![(InputMode::Normal, key("Alt x"), vec![Action::Quit])],
            vec![],
            false,
        )
        .unwrap();
        let before = f.untouched();
        let clear = || (vec![], vec![(InputMode::Normal, key("Alt x"))]);
        assert_conflict(
            f.guarded(CLIENT, clear(), true, f.expected(CLIENT)),
            "plugin default",
        );
        assert_eq!(f.untouched(), before);

        // A session editor override.
        let f = Fixture::new(&[CLIENT]);
        f.with(|session| {
            let changes = yinz_config::editor::keybinding_changes(
                &Keybinds::default(),
                &normal_mode_keybinds(&[("Ctrl Alt y", Action::NoOp)]),
            );
            let state = &mut session.session_configuration;
            state.editor_overrides = yinz_config::editor::keybinding_patches(&changes).unwrap();
            state.recompute_effective_keybinds();
        });
        let before = f.untouched();
        assert_conflict(
            f.guarded(CLIENT, quit_edit(), true, f.expected(CLIENT)),
            "session override",
        );
        assert_eq!(f.untouched(), before);
    }

    #[test]
    fn guarded_rebind_refuses_a_departed_client_and_an_unwritable_action() {
        let f = Fixture::new(&[CLIENT]);
        let departed = ClientId::new(9);
        let before = f.untouched();
        for save in [false, true] {
            assert_conflict(
                f.guarded(departed, quit_edit(), save, f.expected(departed)),
                "no longer attached",
            );
        }
        let named = Action::NewPane {
            direction: None,
            pane_name: Some("named".into()),
            start_suppressed: false,
        };
        let edit = vec![(InputMode::Normal, key("Ctrl Alt y"), vec![named])];
        assert_conflict(
            f.guarded(CLIENT, (edit, vec![]), true, f.expected(CLIENT)),
            "Ctrl Alt y",
        );
        assert_eq!(f.untouched(), before);
        f.silent();
    }

    #[test]
    fn guarded_rebind_saves_even_when_the_mode_changes_before_the_commit() {
        let f = Fixture::new(&[CLIENT]);
        let session = f.session.clone();
        AFTER_GUARDED_WRITE.set(Some(Box::new(move || {
            // The write holds no session lock, so another thread can change the mode here.
            let mut session = session
                .try_write()
                .expect("the write holds the session lock");
            let session = session.as_mut().unwrap();
            assert_eq!(
                bound(
                    &session
                        .session_configuration
                        .get_client_configuration(&CLIENT)
                        .keybinds,
                    InputMode::Normal,
                    "Ctrl Alt y"
                ),
                Some(vec![Action::Quit])
            );
            session
                .change_input_mode(CLIENT, InputMode::Locked, None)
                .unwrap();
        })));
        assert_eq!(
            f.guarded(CLIENT, quit_edit(), true, f.expected(CLIENT)),
            RebindOutcome::Saved
        );
        assert!(AFTER_GUARDED_WRITE.take().is_none());
        assert_eq!(f.expected(CLIENT).mode, InputMode::Locked);
        let reloaded = f.reload();
        assert_eq!(reloaded.keybinds, f.client_config(CLIENT).keybinds);
        f.with(|session| {
            let saved = &session.session_configuration.saved_config;
            assert_eq!(saved.keybinds, reloaded.keybinds);
        });
        // Nothing is left to save, which is also a successful save.
        assert_eq!(
            f.guarded(CLIENT, (vec![], vec![]), true, f.expected(CLIENT)),
            RebindOutcome::Saved
        );
    }

    #[test]
    fn guarded_rebind_saves_earlier_unsaved_bindings_with_an_empty_draft() {
        let f = Fixture::new(&[CLIENT]);
        assert_eq!(
            f.guarded(CLIENT, quit_edit(), false, f.expected(CLIENT)),
            RebindOutcome::Applied
        );
        assert!(!f.managed().exists());
        assert_eq!(
            f.guarded(CLIENT, (vec![], vec![]), true, f.expected(CLIENT)),
            RebindOutcome::Saved
        );
        assert_eq!(
            bound(&f.reload().keybinds, InputMode::Normal, "Ctrl Alt y"),
            Some(vec![Action::Quit])
        );
    }

    #[test]
    fn guarded_rebind_reports_a_failed_write_with_the_change_live() {
        let f = Fixture::new(&[CLIENT]);
        // A file where the overlay directory belongs.
        std::fs::write(f.dir.path().join("config.d"), "blocked").unwrap();
        let outcome = f.guarded(CLIENT, quit_edit(), true, f.expected(CLIENT));
        let RebindOutcome::AppliedNotSaved { file_path, reason } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(!reason.is_empty());
        assert_eq!(
            bound(
                &f.client_config(CLIENT).keybinds,
                InputMode::Normal,
                "Ctrl Alt y"
            ),
            Some(vec![Action::Quit])
        );
        let (reconfigures, failures) = f.plugin_messages();
        assert_eq!(failures, [(file_path, Some(reason))]);
        assert_eq!(reconfigures.len(), 1);
        assert!(!reconfigures[0].2, "the bindings are not on disk");
        f.with(|session| {
            let saved = &session.session_configuration.saved_config;
            assert_eq!(
                bound(&saved.keybinds, InputMode::Normal, "Ctrl Alt y"),
                None
            );
        });
    }

    #[test]
    fn guarded_rebind_checks_peers_when_saving_an_earlier_local_edit() {
        let peer = ClientId::new(2);
        let f = Fixture::new(&[CLIENT, peer]);
        f.with(|session| session.report_keyboard_support(CLIENT, true));
        let expected = || {
            let mut expected = f.expected(CLIENT);
            expected.kitty_keyboard = Some(true);
            expected
        };
        let exit = |chord| {
            (
                InputMode::Locked,
                key(chord),
                vec![Action::SwitchToMode {
                    input_mode: InputMode::Normal,
                }],
            )
        };
        let edit = (
            vec![exit("Ctrl m")],
            vec![(InputMode::Locked, key("Ctrl g"))],
        );
        assert_eq!(
            f.guarded(CLIENT, edit, false, expected()),
            RebindOutcome::Applied
        );
        let before = f.untouched();
        assert_conflict(
            f.guarded(CLIENT, Default::default(), true, expected()),
            "another client",
        );
        assert_eq!(f.untouched(), before);

        // Even removing every entry cannot cancel a peer's already routed Ctrl+g.
        assert_eq!(f.expected(peer).mode, InputMode::Normal);
        let entries = expected()
            .keybinds
            .into_iter()
            .filter(|(_, keys)| keys.iter().any(|(k, _)| *k == key("Ctrl g")))
            .map(|(mode, _)| (mode, key("Ctrl g")))
            .collect();
        assert_conflict(
            f.guarded(CLIENT, (vec![], entries), true, expected()),
            "another client",
        );
        assert_eq!(f.untouched(), before);

        // A peer's own unsaved exit survives the shared save.
        let alternative = (vec![exit("F6")], vec![]);
        assert_eq!(
            f.guarded(peer, alternative, false, f.expected(peer)),
            RebindOutcome::Applied
        );
        assert_eq!(
            f.guarded(CLIENT, Default::default(), true, expected()),
            RebindOutcome::Saved
        );
        let bindings = f.client_config(peer).keybinds;
        assert_eq!(bound(&bindings, InputMode::Locked, "Ctrl g"), None);
        assert_eq!(
            bound(&bindings, InputMode::Locked, "F6"),
            Some(exit("F6").2)
        );
    }

    #[test]
    fn guarded_rebind_keeps_two_clients_independent() {
        let other = ClientId::new(2);
        let f = Fixture::new(&[CLIENT, other]);
        let (mine, theirs) = (f.expected(CLIENT), f.expected(other));
        assert_eq!(
            f.guarded(CLIENT, quit_edit(), false, mine),
            RebindOutcome::Applied
        );
        assert_eq!(f.screen_reconfigures().len(), 1);
        // The other client's draft is not stale: nothing of its own changed.
        assert_eq!(f.expected(other), theirs);
        let edit = vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::NoOp])];
        assert_eq!(
            f.guarded(other, (edit, vec![]), false, theirs),
            RebindOutcome::Applied
        );
        for (client, action) in [(CLIENT, Action::Quit), (other, Action::NoOp)] {
            let keybinds = f.client_config(client).keybinds;
            assert_eq!(
                bound(&keybinds, InputMode::Normal, "Ctrl Alt y"),
                Some(vec![action])
            );
        }
    }

    #[test]
    fn guarded_rebind_native_client() {
        let f = Fixture::new(&[CLIENT]);
        f.with(|session| session.observe_native_decision(CLIENT, &native_selected()));
        f.drain();
        let legacy = f.expected(CLIENT);
        assert_conflict(f.guarded(CLIENT, quit_edit(), false, legacy), "keyboard");
        for save in [false, true] {
            let mut expected = f.expected(CLIENT);
            expected.kitty_keyboard = Some(true);
            let outcome = f.guarded(CLIENT, quit_edit(), save, expected);
            let wanted = if save {
                RebindOutcome::Saved
            } else {
                RebindOutcome::Applied
            };
            assert_eq!(outcome, wanted);
        }
    }

    #[test]
    fn guarded_rebind_disabled_protocol() {
        let f = Fixture::new(&[CLIENT]);
        f.with(|session| session.report_keyboard_support(CLIENT, true));
        f.apply(
            CLIENT,
            "support_kitty_keyboard_protocol false",
            false,
            false,
        )
        .unwrap();
        let mut capable = f.expected(CLIENT);
        capable.kitty_keyboard = Some(true);
        assert_conflict(f.guarded(CLIENT, quit_edit(), false, capable), "keyboard");
        for legacy in [None, Some(false)] {
            let mut expected = f.expected(CLIENT);
            expected.kitty_keyboard = legacy;
            assert_eq!(
                f.guarded(CLIENT, quit_edit(), false, expected),
                RebindOutcome::Applied
            );
        }
    }

    #[test]
    fn guarded_rebind_legacy_unlock_keys() {
        let toggle = |mode| vec![Action::SwitchToMode { input_mode: mode }];
        // Move every binding of `from` to `to`, as the wizard's plan does.
        let moved = |keybinds: &Keybinds, from: &str, to: &str| -> (Rebind, Unbind) {
            keybinds
                .0
                .iter()
                .filter_map(|(mode, bindings)| {
                    let actions = bindings.get(&key(from))?.clone();
                    Some(((*mode, key(to), actions), (*mode, key(from))))
                })
                .unzip()
        };
        let exit = |f: &Fixture, chord: &str| {
            bound(&f.client_config(CLIENT).keybinds, InputMode::Locked, chord)
        };

        // Unlock First: one key enters and leaves Locked. No client here reported a keyboard.
        let f = Fixture::new(&[CLIENT]);
        f.with(|session| {
            let mut config = session.session_configuration.saved_config.clone();
            config.options.default_mode = Some(InputMode::Locked);
            config.keybinds = Keybinds::default();
            for (mode, target) in [
                (InputMode::Locked, InputMode::Normal),
                (InputMode::Normal, InputMode::Locked),
                (InputMode::Pane, InputMode::Locked),
            ] {
                config
                    .keybinds
                    .0
                    .entry(mode)
                    .or_default()
                    .insert(key("Ctrl g"), toggle(target));
            }
            session
                .session_configuration
                .set_client_runtime_configuration(CLIENT, config);
        });
        let mut current = "Ctrl g";
        for next in ["Alt g", "Alt Esc", "Ctrl Space", "Ctrl g"] {
            let edits = moved(&f.client_config(CLIENT).keybinds, current, next);
            assert_eq!(edits.0.len(), 3);
            assert_eq!(
                f.guarded(CLIENT, edits, false, f.expected(CLIENT)),
                RebindOutcome::Applied,
                "{next}"
            );
            assert_eq!(exit(&f, next), Some(toggle(InputMode::Normal)), "{next}");
            assert_eq!(exit(&f, current), None, "{current}");
            current = next;
        }

        // Default: the primary leader moves from Ctrl to Ctrl Alt.
        let f = Fixture::new(&[CLIENT]);
        let keybinds = f.client_config(CLIENT).keybinds;
        let mut edits: (Rebind, Unbind) = Default::default();
        for letter in ["g", "t", "n", "h", "s", "o", "q"] {
            let (rebind, unbind) = moved(
                &keybinds,
                &format!("Ctrl {letter}"),
                &format!("Ctrl Alt {letter}"),
            );
            edits.0.extend(rebind);
            edits.1.extend(unbind);
        }
        assert_eq!(
            f.guarded(CLIENT, edits, false, f.expected(CLIENT)),
            RebindOutcome::Applied
        );
        assert_eq!(exit(&f, "Ctrl Alt g"), Some(toggle(InputMode::Normal)));
        assert_eq!(exit(&f, "Ctrl g"), None);
    }

    #[test]
    fn named_first_run_with_only_system_layers_saves_the_wizard_preset_per_user() {
        use std::fs;
        use yinz_runtime::session_checkpoint::NamedStartup;
        use yinz_types::data::LayoutInfo;

        let fixture = Fixture::new(&[CLIENT]);
        let root = fixture.dir.path();
        let home = root.join("home");
        let system = root.join("etc/yinz");
        let search = yinz_runtime::ConfigSearch::new(
            Some(home.clone()),
            root.join("platform"),
            system.clone(),
        );
        let site = system.join("config.d/site.kdl");
        fs::create_dir_all(site.parent().unwrap()).unwrap();
        fs::write(&site, "mouse_mode false").unwrap();

        let open = || {
            let (config, choice) = Config::select_named_config(None, None, &search).unwrap();
            let message = yinz_client::native_first_message(
                crate::test_context().paths(),
                &Default::default(),
                &config.options,
                &config.env,
                Some(LayoutInfo::BuiltIn("default".into())),
                None,
                Some(&choice),
                Default::default(),
                true,
                false,
                false,
                None,
            );
            let yinz_ipc::ipc::ClientToServerMsg::FirstClientConnected { cli_assets: assets } =
                message
            else {
                panic!("expected named opening");
            };
            let selection = NamedStartup {
                config: choice,
                name: "wizard".into(),
                session_info_dir: root.join("sessions"),
                checkpoint: None,
                force: false,
            };
            let (config, _, eligible) =
                yinz_config::cli_assets::load_named_startup(&assets, &selection).unwrap();
            (assets, config, eligible)
        };
        let (assets, config, eligible) = open();
        let main = home.join("config.kdl");
        assert!(eligible);
        assert!(!home.exists());
        assert_eq!(config.options.mouse_mode, Some(false));
        assert_eq!(assets.config_file_path.as_ref(), Some(&main));
        fs::create_dir(&home).unwrap();
        assert!(write_first_run_config(&assets));

        fixture.with(|session| {
            session.config_file_path = assets.config_file_path;
            session.config_dir = assets.config_dir;
            session
                .session_configuration
                .set_saved_configuration(config.clone());
            session
                .session_configuration
                .set_client_runtime_configuration(CLIENT, config);
        });
        // Exercise the wizard's saved Reconfigure with the unlock-first mode and binding.
        let preset = r#"default_mode "locked"
keybinds clear-defaults=true { locked { bind "Ctrl g" { SwitchToMode "Normal"; }; }; }"#;
        reconfigure_client(
            CLIENT,
            preset.into(),
            true,
            &fixture.state,
            &fixture.session,
        )
        .unwrap();

        assert!(home
            .join("config.d")
            .join(MANAGED_CONFIG_FILE_NAME)
            .is_file());
        assert!(!system
            .join("config.d")
            .join(MANAGED_CONFIG_FILE_NAME)
            .exists());
        assert_eq!(fs::read_to_string(&site).unwrap(), "mouse_mode false");
        assert!(!system.join("config.kdl").exists());
        assert_eq!(fs::read_to_string(&main).unwrap(), FIRST_RUN_CONFIG);

        let (_, restarted, eligible) = open();
        assert!(!eligible);
        assert_eq!(restarted.options.default_mode, Some(InputMode::Locked));
        assert_eq!(
            bound(&restarted.keybinds, InputMode::Locked, "Ctrl g"),
            Some(vec![Action::SwitchToMode {
                input_mode: InputMode::Normal
            }])
        );
    }

    #[test]
    fn a_saved_rebind_writes_only_binding_edits_and_reaches_the_client() {
        let client = ClientId::new(1);
        let fixture = Fixture::new(&[client]);
        let config_file = fixture.dir.path().join("config.kdl");
        fixture
            .rebind(
                client,
                vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
                vec![],
                true,
            )
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(&config_file).unwrap(),
            FIRST_RUN_CONFIG
        );
        // One edits block holding the one binding: no defaults or other settings.
        let managed = std::fs::read_to_string(fixture.managed()).unwrap();
        assert!(
            managed
                .trim_start()
                .starts_with(yinz_config::editor::EDITS_BLOCK),
            "{managed}"
        );
        assert_eq!(managed.matches(yinz_config::editor::EDITS_BLOCK).count(), 1);
        assert_eq!(managed.matches("set ").count(), 1, "{managed}");
        assert_eq!(managed.matches("bind ").count(), 1, "{managed}");
        assert!(managed.contains("\"Ctrl Alt y\""), "{managed}");

        let reloaded = fixture.reload();
        assert_eq!(
            bound(&reloaded.keybinds, InputMode::Normal, "Ctrl Alt y"),
            Some(vec![Action::Quit])
        );
        assert_eq!(
            Config::load(
                None,
                Some(fixture.dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty()
            )
            .unwrap()
            .keybinds,
            reloaded.keybinds
        );
        // The client's screen and plugins hear of the binding, and that it was saved.
        let screen = fixture.screen_reconfigures();
        assert!(
            screen.iter().any(|(id, keybinds)| *id == client
                && bound(keybinds, InputMode::Normal, "Ctrl Alt y").is_some()),
            "{screen:?}"
        );
        let (plugin, failures) = fixture.plugin_messages();
        assert!(failures.is_empty(), "{failures:?}");
        assert!(
            plugin.iter().any(|(id, keybinds, written)| *id == client
                && *written
                && keybinds
                    .as_ref()
                    .is_some_and(|k| bound(k, InputMode::Normal, "Ctrl Alt y").is_some())),
            "{plugin:?}"
        );
        // The config marked saved is the one on disk, so the watcher's reload changes nothing.
        let echo = fixture.with(|session| {
            assert_eq!(
                session.session_configuration.saved_config.keybinds,
                reloaded.keybinds
            );
            session.session_configuration.change_saved_config(reloaded)
        });
        assert!(echo.is_empty(), "{echo:?}");
    }

    /// The rebind screen applies new leader keys with Enter, unsaved, then saves with Ctrl+A a
    /// request built from the keymap it now sees. The save must record the keys the first
    /// apply unbound, or the watcher's reload brings them back.
    #[test]
    fn saving_after_an_unsaved_rebind_persists_the_whole_keybinding_difference() {
        let client = ClientId::new(1);
        let fixture = Fixture::new(&[client]);
        let defaults = fixture.reload().keybinds;
        let moved: Vec<_> = defaults
            .0
            .iter()
            .filter_map(|(mode, bindings)| {
                bindings
                    .get(&key("Ctrl g"))
                    .map(|actions| (*mode, actions.clone()))
            })
            .collect();
        assert!(moved.len() > 1, "Ctrl g is bound in several modes");
        fixture
            .rebind(
                client,
                moved
                    .iter()
                    .map(|(mode, actions)| (*mode, key("Ctrl Alt g"), actions.clone()))
                    .collect(),
                moved
                    .iter()
                    .map(|(mode, _)| (*mode, key("Ctrl g")))
                    .collect(),
                false,
            )
            .unwrap();
        reconfigure_client(
            client,
            "pane_frames false".into(),
            false,
            &fixture.state,
            &fixture.session,
        )
        .unwrap();
        assert!(!fixture.managed().exists(), "nothing was saved yet");
        fixture.drain();

        fixture
            .rebind(
                client,
                moved
                    .iter()
                    .map(|(mode, actions)| (*mode, key("Ctrl Alt g"), actions.clone()))
                    .collect(),
                moved
                    .iter()
                    .map(|(mode, _)| (*mode, key("Ctrl Alt g")))
                    .collect(),
                true,
            )
            .unwrap();

        let running = fixture.client_config(client);
        let reloaded = fixture.reload();
        assert_eq!(reloaded.keybinds, running.keybinds);
        for (mode, actions) in &moved {
            assert_eq!(bound(&reloaded.keybinds, *mode, "Ctrl g"), None);
            assert_eq!(
                bound(&reloaded.keybinds, *mode, "Ctrl Alt g"),
                Some(actions.clone())
            );
        }
        // The unsaved option stays applied, and unsaved.
        assert_eq!(running.options.pane_frames, Some(false));
        assert_ne!(reloaded.options.pane_frames, Some(false));
        assert!(!std::fs::read_to_string(fixture.managed())
            .unwrap()
            .contains("pane_frames"));
        let (plugin, _) = fixture.plugin_messages();
        assert!(
            plugin
                .iter()
                .any(|(id, _, written)| *id == client && *written),
            "{plugin:?}"
        );

        let echo = fixture.with(|session| {
            assert_eq!(
                session.session_configuration.saved_config.keybinds,
                running.keybinds
            );
            session.session_configuration.change_saved_config(reloaded)
        });
        assert!(echo.is_empty(), "the reload restored saved keys: {echo:?}");
        assert_eq!(fixture.client_config(client), running);
    }

    #[test]
    fn an_unwritable_action_refuses_the_save_and_changes_nothing() {
        let client = ClientId::new(1);
        let fixture = Fixture::new(&[client]);
        let before = fixture.with(|session| session.session_configuration.clone());
        let unwritable = Action::NewPane {
            direction: None,
            pane_name: Some("named".into()),
            start_suppressed: false,
        };
        let saved = fixture.rebind(
            client,
            vec![(InputMode::Normal, key("Ctrl Alt y"), vec![unwritable])],
            vec![],
            true,
        );
        assert!(saved.is_err());
        let (plugin, failures) = fixture.plugin_messages();
        assert!(plugin.is_empty(), "{plugin:?}");
        match failures.as_slice() {
            [(None, Some(reason))] => assert!(reason.contains("Ctrl Alt y"), "{reason}"),
            other => panic!("expected one reported failure, got {other:?}"),
        }
        assert!(fixture.screen_reconfigures().is_empty());
        assert!(!fixture.dir.path().join("config.d").exists());
        assert_eq!(
            std::fs::read_to_string(fixture.dir.path().join("config.kdl")).unwrap(),
            FIRST_RUN_CONFIG
        );
        fixture.with(|session| {
            let after = &session.session_configuration;
            assert_eq!(after.saved_config, before.saved_config);
            assert_eq!(after.runtime_config, before.runtime_config);
            assert_eq!(after.pending_editor_reload, None);
        });
    }

    /// As with any failed fragment save, the rebinding stays applied, unsaved.
    #[test]
    fn a_failed_write_keeps_the_rebinding_applied_and_unsaved() {
        let client = ClientId::new(1);
        let fixture = Fixture::new(&[client]);
        std::fs::create_dir(fixture.dir.path().join("config.d")).unwrap();
        std::fs::write(fixture.managed(), "configuration_edits {\n").unwrap();
        let saved_before =
            fixture.with(|session| session.session_configuration.saved_config.clone());

        let saved = fixture.rebind(
            client,
            vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
            vec![],
            true,
        );
        assert!(saved.is_err());
        let (plugin, failures) = fixture.plugin_messages();
        match failures.as_slice() {
            [(Some(path), Some(reason))] => {
                assert_eq!(path, &fixture.managed());
                assert!(reason.contains("not valid KDL"), "{reason}");
            },
            other => panic!("expected one reported failure, got {other:?}"),
        }
        assert!(
            plugin.iter().any(|(id, keybinds, written)| *id == client
                && !*written
                && keybinds
                    .as_ref()
                    .is_some_and(|k| bound(k, InputMode::Normal, "Ctrl Alt y").is_some())),
            "{plugin:?}"
        );
        assert!(plugin.iter().all(|(_, _, written)| !*written));
        assert_eq!(
            std::fs::read_to_string(fixture.managed()).unwrap(),
            "configuration_edits {\n"
        );
        assert_eq!(
            bound(
                &fixture.client_config(client).keybinds,
                InputMode::Normal,
                "Ctrl Alt y"
            ),
            Some(vec![Action::Quit])
        );
        fixture.with(|session| {
            assert_eq!(session.session_configuration.saved_config, saved_before);
            assert_eq!(session.session_configuration.pending_editor_reload, None);
        });
    }

    /// A departed client's save while another client is attached writes the edits and gives
    /// the attached client the saved bindings, keeping its other runtime settings.
    #[test]
    fn a_departed_clients_saved_rebind_updates_the_attached_clients_bindings() {
        let attached = ClientId::new(1);
        let departed = ClientId::new(2);
        let fixture = Fixture::new(&[attached]);
        reconfigure_client(
            attached,
            "pane_frames false".into(),
            false,
            &fixture.state,
            &fixture.session,
        )
        .unwrap();
        fixture.drain();

        fixture
            .rebind(
                departed,
                vec![(InputMode::Normal, key("Ctrl Alt y"), vec![Action::Quit])],
                vec![],
                true,
            )
            .unwrap();

        assert_eq!(
            bound(&fixture.reload().keybinds, InputMode::Normal, "Ctrl Alt y"),
            Some(vec![Action::Quit])
        );
        let running = fixture.client_config(attached);
        assert_eq!(
            bound(&running.keybinds, InputMode::Normal, "Ctrl Alt y"),
            Some(vec![Action::Quit])
        );
        assert_eq!(running.options.pane_frames, Some(false));
        let screen = fixture.screen_reconfigures();
        assert!(
            screen.iter().all(|(id, _)| *id == attached),
            "only the attached client hears of it: {screen:?}"
        );
        assert!(!screen.is_empty());
        fixture.with(|session| {
            let configured: Vec<_> = session
                .session_configuration
                .runtime_config
                .keys()
                .copied()
                .collect();
            assert_eq!(configured, vec![attached]);
            assert_eq!(session.session_configuration.detached_runtime_config, None);
        });
    }

    fn binding_edit() -> String {
        yinz_config::editor::keybinding_edits(&[yinz_config::editor::KeybindingChange {
            mode: InputMode::Normal,
            key: key("Ctrl Alt y"),
            actions: Some(vec![Action::Quit]),
        }])
        .unwrap()
    }

    /// A session's own config dir is the target; the default dir is not even looked up.
    #[test]
    fn a_fragment_goes_to_the_sessions_config_dir() {
        let dir = tempfile::tempdir().unwrap();
        write_fragment_in_config_dir(
            Some(dir.path().to_path_buf()),
            || panic!("the default config dir was looked up"),
            &binding_edit(),
        )
        .unwrap();
        let managed = dir.path().join("config.d").join(MANAGED_CONFIG_FILE_NAME);
        assert!(std::fs::read_to_string(managed)
            .unwrap()
            .contains("\"Ctrl Alt y\""));
    }

    /// A `--config <file>` session has no config dir: the save goes to the (created) default
    /// one, which is where its next start and the watcher read `config.d` from, and the
    /// explicit file is left alone.
    #[test]
    fn an_explicit_config_sessions_fragment_goes_to_the_default_config_dir() {
        let explicit_dir = tempfile::tempdir().unwrap();
        let explicit = explicit_dir.path().join("my.kdl");
        std::fs::write(&explicit, "mouse_mode false\n").unwrap();
        let home = tempfile::tempdir().unwrap();
        let created = home.path().join("yinz");

        write_fragment_in_config_dir(
            None,
            || {
                std::fs::create_dir(&created).unwrap();
                Some(created.clone())
            },
            &binding_edit(),
        )
        .unwrap();

        assert!(created
            .join("config.d")
            .join(MANAGED_CONFIG_FILE_NAME)
            .exists());
        assert!(!explicit_dir.path().join("config.d").exists());
        assert_eq!(
            std::fs::read_to_string(&explicit).unwrap(),
            "mouse_mode false\n"
        );
        let next_start = Config::load(
            Some(&explicit),
            Some(&created),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(
            bound(&next_start.keybinds, InputMode::Normal, "Ctrl Alt y"),
            Some(vec![Action::Quit])
        );
        assert_eq!(next_start.options.mouse_mode, Some(false));
    }

    /// With no config dir to be found or made, the reason says what to do, and fits.
    #[test]
    fn a_fragment_with_no_config_dir_fails_with_an_actionable_reason() {
        let result = write_fragment_in_config_dir(None, || None, &binding_edit());
        assert_eq!(
            result,
            Err((
                None,
                NO_CONFIG_DIR_REASON.to_owned(),
                WriteFailureKind::OutputIo
            ))
        );
        assert!(NO_CONFIG_DIR_REASON.contains("--config-dir"));
    }
}

mod ligature_reconfigure {
    use super::*;

    pub(super) struct Fixture {
        pub(super) dir: tempfile::TempDir,
        pub(super) data: Arc<RwLock<Option<SessionMetaData>>>,
        pub(super) state: Arc<RwLock<SessionState>>,
        pub(super) screen:
            channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
        pub(super) plugin:
            channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
        pub(super) pty: channels::Receiver<(PtyInstruction, yinz_types::diagnostics::ErrorContext)>,
    }

    impl Fixture {
        pub(super) fn new(clients: &[ClientId], enabled: Option<bool>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let main = dir.path().join("config.kdl");
            std::fs::write(&main, "// unchanged main\n").unwrap();
            let (screen_tx, screen) = channels::unbounded();
            let (plugin_tx, plugin) = channels::unbounded();
            let (pty_tx, pty) = channels::unbounded();
            let mut session = reconfiguration_session(
                ThreadSenders {
                    context: Some(crate::test_context()),
                    to_screen: Some(SenderWithContext::new(screen_tx)),
                    to_plugin: Some(SenderWithContext::new(plugin_tx)),
                    to_pty: Some(SenderWithContext::new(pty_tx)),
                    ..Default::default()
                }
                .or_sink(),
            );
            session.config_dir = Some(dir.path().to_path_buf());
            session.config_file_path = Some(main);
            let mut saved = Config::default();
            saved.terminal.font_ligatures = enabled;
            session
                .session_configuration
                .set_saved_configuration(saved.clone());
            let mut state = SessionState::new();
            for client in clients {
                state.clients.insert(*client);
                state.interactive_clients.insert(*client);
                session
                    .session_configuration
                    .set_client_runtime_configuration(*client, saved.clone());
            }
            session.session_configuration.pending_editor_reload = Some(saved);
            session.pending_mouse_updates.push((CLIENT, true));
            Self {
                dir,
                data: Arc::new(RwLock::new(Some(session))),
                state: Arc::new(RwLock::new(state)),
                screen,
                plugin,
                pty,
            }
        }

        pub(super) fn with<R>(&self, f: impl FnOnce(&mut SessionMetaData) -> R) -> R {
            with_session_mut(&self.data, f).unwrap().unwrap()
        }

        pub(super) fn snapshot(&self) -> String {
            self.with(|session| {
                let mut runtime = session.session_configuration.clone();
                runtime.startup_axes_save = None;
                format!("{runtime:?} {:?}", session.pending_mouse_updates)
            })
        }

        pub(super) fn all(
            &self,
            fragment: &str,
            write: bool,
        ) -> yinz_bus::route::ActionCompletionResult {
            let (tx, mut rx) = tokio::sync::oneshot::channel();
            reconfigure_all_clients(
                fragment.into(),
                write,
                Some(NotificationEnd::new(tx)),
                &self.state,
                &self.data,
            );
            rx.try_recv().unwrap()
        }

        pub(super) fn assert_no_propagation(&self) {
            self.assert_no_instructions();
            assert!(!self.dir.path().join("config.d").exists());
        }

        pub(super) fn assert_no_instructions(&self) {
            assert!(self.screen.is_empty());
            assert!(self.plugin.is_empty());
            assert!(self.pty.is_empty());
        }

        pub(super) fn assert_only_write_failure(&self, managed: &Path, error: &str) {
            assert!(self.screen.is_empty());
            assert!(self.pty.is_empty());
            let plugin: Vec<_> = self
                .plugin
                .try_iter()
                .map(|(instruction, _)| instruction)
                .collect();
            assert!(
                matches!(
                    plugin.as_slice(),
                    [PluginInstruction::FailedToWriteConfigToDisk {
                        file_path: Some(path),
                        reason: Some(reason),
                        ..
                    }] if path == managed && error.contains(reason)
                ),
                "{plugin:?}"
            );
        }

        pub(super) fn drain_instructions(
            &self,
        ) -> (Vec<ScreenInstruction>, Vec<PluginInstruction>) {
            self.pty.try_iter().for_each(drop);
            (
                self.screen
                    .try_iter()
                    .map(|(instruction, _)| instruction)
                    .collect(),
                self.plugin
                    .try_iter()
                    .map(|(instruction, _)| instruction)
                    .collect(),
            )
        }
    }

    fn guidance(error: &str) {
        for word in [
            "ligatures/font_ligatures",
            "--write",
            "configuration/drop-in",
            "entire fragment",
        ] {
            assert!(error.contains(word), "{error}");
        }
    }

    #[test]
    fn unsaved_changes_refuse_both_aliases_atomically_at_both_entry_points() {
        for clients in [vec![CLIENT], vec![]] {
            for enabled in [true, false] {
                for alias in ["ligatures", "font_ligatures"] {
                    let fixture = Fixture::new(&clients, Some(enabled));
                    let before = fixture.snapshot();
                    let fragment = format!(
                        "terminal {{ {alias} {}; }}\nmouse_mode false\nkeybinds {{ normal {{ bind \"Ctrl y\" {{ NewPane; }}; }}; }}\nplugins {{ background location=\"yinz:tab-bar\"; }}\nload_plugins {{ background; }}", !enabled
                    );
                    for _ in 0..2 {
                        let result = fixture.all(&fragment, false);
                        assert_eq!(result.exit_status, Some(1));
                        guidance(result.error_message.as_deref().unwrap());
                        assert_eq!(fixture.snapshot(), before);
                        fixture.assert_no_propagation();
                        let error = reconfigure_client(
                            CLIENT,
                            fragment.clone(),
                            false,
                            &fixture.state,
                            &fixture.data,
                        )
                        .unwrap_err();
                        guidance(&format!("{error:#}"));
                        assert_eq!(fixture.snapshot(), before);
                        fixture.assert_no_propagation();
                    }
                }
            }
        }
    }

    #[test]
    fn differing_client_later_in_batch_refuses_without_installing_earlier_changes() {
        let fixture = Fixture::new(&[CLIENT, ClientId::new(2)], Some(true));
        let order = fixture.state.read().unwrap().interactive_client_ids();
        fixture.with(|session| {
            let mut first = session
                .session_configuration
                .get_client_configuration(&order[0]);
            first.terminal.font_ligatures = Some(false);
            session
                .session_configuration
                .set_client_runtime_configuration(order[0], first);
        });
        let before = fixture.snapshot();
        let result = fixture.all("terminal { ligatures false; }\nmouse_mode false", false);
        assert_eq!(result.exit_status, Some(1));
        guidance(result.error_message.as_deref().unwrap());
        assert_eq!(fixture.snapshot(), before);
        fixture.assert_no_propagation();
    }

    #[test]
    fn equivalent_defaults_aliases_and_omissions_keep_runtime_changes_available() {
        for clients in [vec![CLIENT], vec![]] {
            for (enabled, fragment) in [
                (None, "terminal { ligatures true; }"),
                (None, "terminal { font_ligatures true; }"),
                (Some(false), "terminal { ligatures false; }"),
                (Some(false), "terminal { font_ligatures false; }"),
                (Some(false), "terminal { padding 0; }"),
                (Some(true), "pane_frames false"),
            ] {
                for all_clients in [true, false] {
                    let fixture = Fixture::new(&clients, enabled);
                    let fragment = format!("{fragment}\nmouse_mode false");
                    if all_clients {
                        let result = fixture.all(&fragment, false);
                        assert_eq!(result.exit_status, None, "{result:?}");
                        assert_eq!(result.error_message, None);
                    } else {
                        reconfigure_client(CLIENT, fragment, false, &fixture.state, &fixture.data)
                            .unwrap();
                    }
                    let client = if clients.is_empty() {
                        ClientId::NONE
                    } else {
                        CLIENT
                    };
                    fixture.with(|session| {
                        let config = session
                            .session_configuration
                            .get_client_configuration(&client);
                        assert_eq!(config.options.mouse_mode, Some(false));
                        assert_eq!(
                            config.terminal.font_ligatures.unwrap_or(true),
                            enabled.unwrap_or(true)
                        );
                    });
                    assert!(!fixture.dir.path().join("config.d").exists());
                }
            }
        }
    }

    #[test]
    fn parse_failures_leave_full_session_unchanged_and_saved_changes_report_write_outcomes() {
        for alias in ["ligatures", "font_ligatures"] {
            for all_clients in [true, false] {
                let fixture = Fixture::new(&[CLIENT], None);
                let before = fixture.snapshot();
                let invalid = format!("terminal {{ {alias} \"false\"; }}\nmouse_mode false");
                if all_clients {
                    let result = fixture.all(&invalid, false);
                    assert_eq!(result.exit_status, Some(1));
                } else {
                    assert!(reconfigure_client(
                        CLIENT,
                        invalid,
                        false,
                        &fixture.state,
                        &fixture.data
                    )
                    .is_err());
                }
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_propagation();
                let fragment = format!("terminal {{ {alias} false; }}");
                if all_clients {
                    assert_eq!(fixture.all(&fragment, true).exit_status, None);
                } else {
                    reconfigure_client(CLIENT, fragment, true, &fixture.state, &fixture.data)
                        .unwrap();
                }
                let managed = fixture.dir.path().join("config.d/yinz-managed.kdl");
                let text = std::fs::read_to_string(managed).unwrap();
                assert_eq!(
                    Config::from_kdl(&text, None)
                        .unwrap()
                        .terminal
                        .font_ligatures,
                    Some(false)
                );
                assert_eq!(
                    std::fs::read_to_string(fixture.dir.path().join("config.kdl")).unwrap(),
                    "// unchanged main\n"
                );

                let failed = Fixture::new(&[CLIENT], None);
                std::fs::write(failed.dir.path().join("config.d"), "not a directory").unwrap();
                let fragment = format!("terminal {{ {alias} false; }}");
                if all_clients {
                    let result = failed.all(&fragment, true);
                    assert_eq!(result.exit_status, Some(1));
                    assert!(result.error_message.is_some());
                } else {
                    assert!(reconfigure_client(
                        CLIENT,
                        fragment,
                        true,
                        &failed.state,
                        &failed.data
                    )
                    .is_err());
                }
                assert_eq!(
                    std::fs::read_to_string(failed.dir.path().join("config.d")).unwrap(),
                    "not a directory"
                );
            }
        }
    }

    #[test]
    fn departed_client_unsaved_requests_keep_existing_drop_policy() {
        let fixture = Fixture::new(&[ClientId::new(2)], None);
        let before = fixture.snapshot();
        reconfigure_client(
            CLIENT,
            "terminal { ligatures false; }".into(),
            false,
            &fixture.state,
            &fixture.data,
        )
        .unwrap();
        assert_eq!(fixture.snapshot(), before);
        fixture.assert_no_propagation();
    }
}

mod baseline_offset_reconfigure {
    use super::ligature_reconfigure::Fixture;
    use super::*;

    fn guidance(error: &str, settings: &[&str]) {
        for word in
            settings
                .iter()
                .copied()
                .chain(["--write", "configuration/drop-in", "entire fragment"])
        {
            assert!(error.contains(word), "{error}");
        }
    }

    #[test]
    fn unsaved_metrics_and_combined_ligatures_refuse_whole_fragment_at_both_entry_points() {
        for clients in [vec![CLIENT], vec![]] {
            for (settings, names) in [
                ("cell_width 1.5;", vec!["cell_width"]),
                ("line_height 1.5;", vec!["line_height"]),
                ("baseline_offset 2;", vec!["baseline_offset"]),
                ("baseline_offset -2;", vec!["baseline_offset"]),
                (
                    "cell_width 1.5; line_height 0.75; baseline_offset 2; ligatures false;",
                    vec![
                        "cell_width",
                        "line_height",
                        "baseline_offset",
                        "ligatures/font_ligatures",
                    ],
                ),
            ] {
                let fixture = Fixture::new(&clients, None);
                let before = fixture.snapshot();
                let fragment = format!("terminal {{ {settings} }}\nmouse_mode false\nkeybinds {{ normal {{ bind \"Ctrl y\" {{ NewPane; }}; }}; }}\nplugins {{ background location=\"yinz:tab-bar\"; }}\nload_plugins {{ background; }}");
                let result = fixture.all(&fragment, false);
                assert_eq!(result.exit_status, Some(1));
                guidance(result.error_message.as_deref().unwrap(), &names);
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_propagation();
                let error =
                    reconfigure_client(CLIENT, fragment, false, &fixture.state, &fixture.data)
                        .unwrap_err();
                guidance(&format!("{error:#}"), &names);
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_propagation();
            }
        }
    }

    #[test]
    fn all_clients_use_each_current_override_and_reject_without_partial_mutation() {
        for (metric, value) in [
            ("cell_width", "1.5"),
            ("line_height", "1.5"),
            ("baseline_offset", "-2"),
        ] {
            let fixture = Fixture::new(&[CLIENT, ClientId::new(2)], None);
            let order = fixture.state.read().unwrap().interactive_client_ids();
            fixture.with(|session| {
                let config = session
                    .session_configuration
                    .get_client_configuration(&order[0]);
                let config =
                    Config::from_kdl(&format!("terminal {{ {metric} {value}; }}"), Some(config))
                        .unwrap();
                session
                    .session_configuration
                    .set_client_runtime_configuration(order[0], config);
            });
            let before = fixture.snapshot();
            let result = fixture.all(
                &format!("terminal {{ {metric} {value}; }}\nmouse_mode false"),
                false,
            );
            assert_eq!(result.exit_status, Some(1));
            guidance(result.error_message.as_deref().unwrap(), &[metric]);
            assert_eq!(fixture.snapshot(), before);
            fixture.assert_no_propagation();
        }
    }

    #[test]
    fn omitted_equivalent_and_explicit_default_metrics_allow_unrelated_runtime_changes() {
        for clients in [vec![CLIENT], vec![]] {
            for current in ["", "cell_width 1.5; line_height 0.75; baseline_offset -2;"] {
                for all in [false, true] {
                    for requested in [
                        "",
                        current,
                        if current.is_empty() {
                            "cell_width 1; line_height 1; baseline_offset 0;"
                        } else {
                            current
                        },
                    ] {
                        let fixture = Fixture::new(&clients, None);
                        fixture.with(|session| {
                            let config =
                                Config::from_kdl(&format!("terminal {{ {current} }}"), None)
                                    .unwrap();
                            session
                                .session_configuration
                                .set_saved_configuration(config.clone());
                            if !clients.is_empty() {
                                session
                                    .session_configuration
                                    .set_client_runtime_configuration(CLIENT, config);
                            }
                        });
                        let fragment = format!("terminal {{ {requested} }}\nmouse_mode false");
                        if all {
                            let result = fixture.all(&fragment, false);
                            assert_eq!(result.exit_status, None, "{result:?}");
                        } else {
                            reconfigure_client(
                                CLIENT,
                                fragment,
                                false,
                                &fixture.state,
                                &fixture.data,
                            )
                            .unwrap();
                        }
                        fixture.with(|session| {
                            let config =
                                session
                                    .session_configuration
                                    .get_client_configuration(&if clients.is_empty() {
                                        ClientId::NONE
                                    } else {
                                        CLIENT
                                    });
                            assert_eq!(config.options.mouse_mode, Some(false));
                            assert_eq!(
                                config.terminal.baseline_offset.unwrap_or(0),
                                if current.is_empty() { 0 } else { -2 }
                            );
                            assert_eq!(
                                config.terminal.cell_width.unwrap_or(1.0),
                                if current.is_empty() { 1.0 } else { 1.5 }
                            );
                            assert_eq!(
                                config.terminal.line_height.unwrap_or(1.0),
                                if current.is_empty() { 1.0 } else { 0.75 }
                            );
                        });
                    }
                }
            }
        }
    }

    #[test]
    fn saved_metrics_persist_reload_and_surface_parse_and_write_failures() {
        for all in [false, true] {
            for (metric, value) in [
                ("cell_width", "1.5"),
                ("line_height", "1.5"),
                ("baseline_offset", "-2"),
            ] {
                let fixture = Fixture::new(&[CLIENT], None);
                let before = fixture.snapshot();
                let bad = if metric == "baseline_offset" {
                    "65"
                } else {
                    "4"
                };
                let invalid = format!("terminal {{ {metric} {bad}; }}\nmouse_mode false");
                assert_eq!(fixture.all(&invalid, false).exit_status, Some(1));
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_propagation();
                let fragment = format!("terminal {{ {metric} {value}; }}");
                if all {
                    assert_eq!(fixture.all(&fragment, true).exit_status, None);
                } else {
                    reconfigure_client(
                        CLIENT,
                        fragment.clone(),
                        true,
                        &fixture.state,
                        &fixture.data,
                    )
                    .unwrap();
                }
                let path = fixture.dir.path().join("config.d/yinz-managed.kdl");
                let saved =
                    Config::from_kdl(&std::fs::read_to_string(path).unwrap(), None).unwrap();
                let loaded =
                    Config::default().with_overlay_dir(Some(&fixture.dir.path().join("config.d")));
                assert_eq!(loaded.terminal, saved.terminal);
                assert_eq!(
                    serde_json::to_value(&loaded.terminal).unwrap()[metric],
                    value.parse::<f64>().unwrap()
                );
                assert_eq!(
                    std::fs::read_to_string(fixture.dir.path().join("config.kdl")).unwrap(),
                    "// unchanged main\n"
                );
                fixture.with(|session| {
                    session
                        .session_configuration
                        .change_saved_config(loaded.clone());
                    assert_eq!(
                        session
                            .session_configuration
                            .get_client_configuration(&CLIENT)
                            .terminal,
                        loaded.terminal
                    );
                });
                let failed = Fixture::new(&[CLIENT], None);
                std::fs::write(failed.dir.path().join("config.d"), "not a directory").unwrap();
                if all {
                    let result = failed.all(&fragment, true);
                    assert_eq!(result.exit_status, Some(1));
                    assert!(result.error_message.is_some());
                } else {
                    assert!(reconfigure_client(
                        CLIENT,
                        fragment,
                        true,
                        &failed.state,
                        &failed.data
                    )
                    .is_err());
                }
                assert_eq!(
                    std::fs::read_to_string(failed.dir.path().join("config.d")).unwrap(),
                    "not a directory"
                );
            }
        }
    }
    #[test]
    fn baseline_offset_unsaved_reset_and_clamped_values_still_require_saving() {
        for current in [-64, -2, 2, 64] {
            for clients in [vec![CLIENT], vec![]] {
                let fixture = Fixture::new(&clients, None);
                fixture.with(|session| {
                    let config = Config::from_kdl(
                        &format!("terminal {{ baseline_offset {current}; }}"),
                        None,
                    )
                    .unwrap();
                    session
                        .session_configuration
                        .set_saved_configuration(config.clone());
                    if !clients.is_empty() {
                        session
                            .session_configuration
                            .set_client_runtime_configuration(CLIENT, config);
                    }
                });
                let before = fixture.snapshot();
                for requested in [0, -current] {
                    let fragment =
                        format!("terminal {{ baseline_offset {requested}; }}\nmouse_mode false");
                    assert_eq!(fixture.all(&fragment, false).exit_status, Some(1));
                    assert!(reconfigure_client(
                        CLIENT,
                        fragment,
                        false,
                        &fixture.state,
                        &fixture.data
                    )
                    .is_err());
                    assert_eq!(fixture.snapshot(), before);
                    fixture.assert_no_propagation();
                }
            }
        }
    }

    #[test]
    fn baseline_offset_saved_sign_zero_and_invalid_fragments_at_both_entry_points() {
        for all in [false, true] {
            let fixture = Fixture::new(&[CLIENT], None);
            let request = |fragment: &str, write| {
                if all {
                    fixture.all(fragment, write).exit_status != Some(1)
                } else {
                    reconfigure_client(
                        CLIENT,
                        fragment.to_owned(),
                        write,
                        &fixture.state,
                        &fixture.data,
                    )
                    .is_ok()
                }
            };
            for bad in ["65", "-65", "2.0", "true", "(int)2"] {
                for write in [false, true] {
                    let before = fixture.snapshot();
                    assert!(!request(
                        &format!("terminal {{ baseline_offset {bad}; }}\nmouse_mode false"),
                        write
                    ));
                    assert_eq!(fixture.snapshot(), before);
                    fixture.assert_no_propagation();
                    assert!(!fixture
                        .dir
                        .path()
                        .join("config.d/yinz-managed.kdl")
                        .exists());
                }
            }
            for offset in [2, -2, 0] {
                assert!(request(
                    &format!("terminal {{ baseline_offset {offset}; }}"),
                    true
                ));
                let loaded =
                    Config::default().with_overlay_dir(Some(&fixture.dir.path().join("config.d")));
                assert_eq!(loaded.terminal.baseline_offset, Some(offset));
                fixture.with(|session| {
                    session
                        .session_configuration
                        .change_saved_config(loaded.clone());
                    assert_eq!(
                        session
                            .session_configuration
                            .get_client_configuration(&CLIENT)
                            .terminal
                            .baseline_offset,
                        Some(offset)
                    );
                });
            }
            assert_eq!(
                std::fs::read_to_string(fixture.dir.path().join("config.kdl")).unwrap(),
                "// unchanged main\n"
            );
        }
    }
}

mod padding_reconfigure {
    use super::ligature_reconfigure::Fixture;
    use super::*;

    fn with_saved(clients: &[ClientId], current: &str) -> Fixture {
        let fixture = with_current(clients, current);
        std::fs::write(
            fixture.dir.path().join("config.kdl"),
            format!("terminal {{ {current} }}"),
        )
        .unwrap();
        fixture
    }

    fn with_current(clients: &[ClientId], current: &str) -> Fixture {
        let fixture = Fixture::new(clients, None);
        fixture.with(|session| {
            let config = Config::from_kdl(
                &format!("terminal {{ {current} }}"),
                Some(Config::default()),
            )
            .unwrap();
            session
                .session_configuration
                .set_saved_configuration(config.clone());
            for client in clients {
                session
                    .session_configuration
                    .set_client_runtime_configuration(*client, config.clone());
            }
            session.session_configuration.pending_editor_reload = Some(config);
        });
        fixture
    }

    /// The refused names, in order, from the save guidance.
    fn refused(error: &str) -> Vec<String> {
        for word in ["--write", "configuration/drop-in", "entire fragment"] {
            assert!(error.contains(word), "{error}");
        }
        let names = error
            .split("changing terminal ")
            .nth(1)
            .and_then(|rest| rest.split(" requires a saved configuration").next())
            .unwrap_or_else(|| panic!("{error}"));
        names.split(", ").map(str::to_owned).collect()
    }

    #[test]
    fn failed_background_image_save_refuses_unsaved_retry_until_saved() {
        for (current, setting, name) in [
            ("", r#"background_image "/a.png";"#, "background_image"),
            (
                r#"background_image "/a.png";"#,
                r#"background_image "";"#,
                "background_image",
            ),
            (
                "",
                r#"remote_background_images { mimir "/a.png"; };"#,
                "remote_background_images",
            ),
            (
                r#"remote_background_images { mimir "/a.png"; };"#,
                "remote_background_images {};",
                "remote_background_images",
            ),
        ] {
            let fixture = with_saved(&[CLIENT], current);
            let before = fixture.snapshot();
            let drop_ins = fixture.dir.path().join("config.d");
            std::fs::write(&drop_ins, "blocked").unwrap();
            let fragment = format!("terminal {{ {setting} }}");
            let failed = fixture.all(&fragment, true);
            assert_eq!(failed.exit_status, Some(1));
            let error = failed.error_message.unwrap();
            assert!(error.contains("Session settings unchanged"), "{error}");
            fixture.assert_only_write_failure(&drop_ins.join("yinz-managed.kdl"), &error);
            assert_eq!(fixture.snapshot(), before);

            let retry = format!("{fragment}\nmouse_mode false");
            if name == "remote_background_images" {
                let error = fixture.all(&retry, false).error_message.unwrap();
                assert!(
                    error.contains("cannot compare terminal remote_background_images"),
                    "{error}"
                );
            }
            std::fs::remove_file(drop_ins).unwrap();
            let refused_retry = fixture.all(&retry, false);
            assert_eq!(refused_retry.exit_status, Some(1));
            assert_eq!(
                refused(refused_retry.error_message.as_deref().unwrap()),
                [name]
            );
            fixture.assert_no_propagation();
            assert_eq!(fixture.snapshot(), before);

            assert_eq!(fixture.all(&fragment, true).exit_status, None);
            let saved = Config::load_saved(
                None,
                Some(fixture.dir.path()),
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            assert_eq!(
                saved.terminal,
                Config::from_kdl(&fragment, None).unwrap().terminal
            );
            assert_eq!(fixture.all(&retry, false).exit_status, None);
        }
    }

    #[test]
    fn remote_picture_reconfigure_uses_winning_files_at_both_entry_points() {
        use yinz_types::data::LayoutInfo;

        let saved =
            r#"background_image "/default.png"; remote_background_images { mimir "/a.png"; };"#;
        let masked = r#"terminal { remote_background_images { mimir "/b.png"; }; }"#;
        for all in [false, true] {
            let fixture = with_saved(&[CLIENT], saved);
            let layout = LayoutInfo::Stringified(
                r#"layout { pane; }
terminal { background_image "/session.png"; remote_background_images { mimir "/b.png"; }; }"#
                    .into(),
            );
            let (_, runtime) = yinz_config::layout::from_layout_info_with_config(
                &None,
                &layout,
                Some(Config::from_kdl(&format!("terminal {{ {saved} }}"), None).unwrap()),
            )
            .unwrap();
            assert_eq!(
                runtime.terminal.background_image_for(Some("mimir")),
                Some("/b.png")
            );
            fixture.with(|session| {
                session
                    .session_configuration
                    .set_client_runtime_configuration(CLIENT, runtime);
            });
            let request = |fragment: &str| {
                let fragment = format!("{fragment}\nmouse_mode false");
                if all {
                    fixture.all(&fragment, false).error_message
                } else {
                    reconfigure_client(CLIENT, fragment, false, &fixture.state, &fixture.data)
                        .err()
                        .map(|error| format!("{error:#}"))
                }
            };
            let before = fixture.snapshot();
            for fragment in [
                masked,
                "terminal { remote_background_images {}; }",
                r#"configuration_edits { remove "terminal" "remote_background_images"; }"#,
            ] {
                assert_eq!(
                    refused(&request(fragment).unwrap()),
                    ["remote_background_images"]
                );
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_instructions();
            }
            // The same mismatch can last until the watcher sees a later drop-in.
            let overlays = fixture.dir.path().join("config.d");
            std::fs::create_dir(&overlays).unwrap();
            std::fs::write(
                overlays.join("zz-winning.kdl"),
                format!("terminal {{ {saved} }}"),
            )
            .unwrap();
            assert_eq!(fixture.all(masked, true).exit_status, None);
            fixture.drain_instructions();
            let before = fixture.snapshot();
            assert_eq!(
                refused(&request(masked).unwrap()),
                ["remote_background_images"]
            );
            assert_eq!(fixture.snapshot(), before);
            fixture.assert_no_instructions();
            // The additional host repeats the file default, so the sibling can apply.
            assert_eq!(
                request(
                    r#"terminal { remote_background_images { mimir "/a.png"; zeus "/default.png"; }; }"#
                ),
                None
            );
            fixture.with(|session| {
                let runtime = session
                    .session_configuration
                    .get_client_configuration(&CLIENT);
                assert_eq!(runtime.options.mouse_mode, Some(false));
            });
        }
    }

    #[test]
    fn unsaved_padding_changes_refuse_whole_fragment_at_both_entry_points() {
        for clients in [vec![CLIENT], vec![]] {
            for (current, settings, names) in [
                ("", "padding 3;", vec!["padding"]),
                ("", "padding_left 2;", vec!["padding_left"]),
                ("padding 4;", "padding_top 1;", vec!["padding_top"]),
                // Sides from the shorthand change; the explicit left side does not.
                ("padding_left 2;", "padding 5;", vec!["padding"]),
                (
                    "padding 4; padding_left 6;",
                    "padding_left 0;",
                    vec!["padding_left"],
                ),
                ("", "padding_balance true;", vec!["padding_balance"]),
                (
                    "padding_balance true;",
                    "padding_balance false;",
                    vec!["padding_balance"],
                ),
                (
                    "",
                    "padding 2; padding_right 1; padding_balance true;",
                    vec!["padding", "padding_right", "padding_balance"],
                ),
                ("", "padding_color \"extend\";", vec!["padding_color"]),
                (
                    "padding_color \"extend\";",
                    "padding_color \"background\";",
                    vec!["padding_color"],
                ),
                (
                    "padding_color \"extend\";",
                    "padding_color \"Background\";",
                    vec!["padding_color"],
                ),
                (
                    "",
                    "padding 2; padding_color \"extend\";",
                    vec!["padding", "padding_color"],
                ),
                ("", "minimum_contrast 4.5;", vec!["minimum_contrast"]),
                (
                    "minimum_contrast 4.5;",
                    "minimum_contrast 7;",
                    vec!["minimum_contrast"],
                ),
                (
                    "minimum_contrast 4.5;",
                    "minimum_contrast 1;",
                    vec!["minimum_contrast"],
                ),
                (
                    "",
                    "padding 2; minimum_contrast 4.5;",
                    vec!["padding", "minimum_contrast"],
                ),
                ("", "opacity 0.5;", vec!["opacity"]),
                ("opacity 0.5;", "opacity 0.6;", vec!["opacity"]),
                ("opacity 0.5;", "opacity 1;", vec!["opacity"]),
                ("", "opacity_mode \"everything\";", vec!["opacity_mode"]),
                (
                    "opacity_mode \"everything\";",
                    "opacity_mode \"Background\";",
                    vec!["opacity_mode"],
                ),
                (
                    "",
                    "opacity 0.5; opacity_mode \"everything\";",
                    vec!["opacity", "opacity_mode"],
                ),
                (
                    "",
                    "padding 2; opacity_mode \"everything\";",
                    vec!["padding", "opacity_mode"],
                ),
                ("", "blur true;", vec!["blur"]),
                ("blur true;", "blur false;", vec!["blur"]),
                ("", "opacity 0.5; blur true;", vec!["opacity", "blur"]),
                (
                    "",
                    "opacity 0.5; background_image \"/a.png\";",
                    vec!["opacity", "background_image"],
                ),
                (
                    "background_image \"/a.png\";",
                    "background_image \"\";",
                    vec!["background_image"],
                ),
                (
                    r#"background_image "/a.png";"#,
                    r#"remote_background_images { mimir ""; };"#,
                    vec!["remote_background_images"],
                ),
                (
                    r#"remote_background_images { mimir "/a.png"; };"#,
                    r#"remote_background_images { zeus "/b.png"; };"#,
                    vec!["remote_background_images"],
                ),
                ("", "notch_mode true;", vec!["notch_mode"]),
                ("notch_mode true;", "notch_mode false;", vec!["notch_mode"]),
                ("", "tall_tabs true;", vec!["tall_tabs"]),
                (
                    "tall_tabs true;",
                    "notch_height 30; tall_tabs false;",
                    vec!["notch_height", "tall_tabs"],
                ),
                ("", "notch_width 200;", vec!["notch_width"]),
                ("notch_height 30;", "notch_height 32;", vec!["notch_height"]),
                (
                    "",
                    "padding 2; notch_mode true; notch_height 30; opacity 0.5;",
                    vec!["padding", "notch_mode", "notch_height", "opacity"],
                ),
            ] {
                let fixture = with_saved(&clients, current);
                let before = fixture.snapshot();
                let fragment = format!("terminal {{ {settings} }}\nmouse_mode false\nkeybinds {{ normal {{ bind \"Ctrl y\" {{ NewPane; }}; }}; }}");
                let result = fixture.all(&fragment, false);
                assert_eq!(result.exit_status, Some(1), "{current} -> {settings}");
                assert_eq!(refused(result.error_message.as_deref().unwrap()), names);
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_propagation();
                let error =
                    reconfigure_client(CLIENT, fragment, false, &fixture.state, &fixture.data)
                        .unwrap_err();
                assert_eq!(refused(&format!("{error:#}")), names);
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_propagation();
            }
        }
    }

    #[test]
    fn unsaved_equivalent_or_omitted_padding_keeps_runtime_changes_available() {
        for clients in [vec![CLIENT], vec![]] {
            for (current, requested) in [
                ("", ""),
                ("", "padding 0;"),
                ("", "padding_top 0; padding_balance false;"),
                ("padding 4;", "padding_left 4;"),
                ("padding 4;", "padding 4; padding_balance false;"),
                (
                    "padding_left 2; padding_balance true;",
                    "padding_left 2; padding_balance true;",
                ),
                ("padding 4; padding_left 6;", "padding 4;"),
                ("", "padding_color \"background\";"),
                ("padding_color \"extend\";", "padding_color \"extend\";"),
                ("padding_color \"extend\";", "padding_color \"EXTEND\";"),
                ("padding_color \"extend\";", "padding 0;"),
                ("", "notch_mode false;"),
                ("", "tall_tabs false;"),
                ("tall_tabs true;", "padding 0;"),
                ("notch_mode true; notch_width 200;", "padding 0;"),
                ("notch_mode true; notch_width 200;", "notch_width 200;"),
                ("", "minimum_contrast 1;"),
                ("", "minimum_contrast 1.0;"),
                ("minimum_contrast 4.5;", "minimum_contrast 4.5;"),
                ("minimum_contrast 4.5;", "padding 0;"),
                ("", "opacity 1;"),
                ("", "opacity 1.0;"),
                ("opacity 0.5;", "opacity 0.5;"),
                ("opacity 0.5;", "padding 0;"),
                ("", "opacity_mode \"background\";"),
                ("", "opacity_mode \"Background\";"),
                (
                    "opacity_mode \"everything\";",
                    "opacity_mode \"EVERYTHING\";",
                ),
                ("opacity_mode \"everything\";", "padding 0;"),
                ("", "blur false;"),
                ("blur true;", "blur true;"),
                ("blur true;", "padding 0;"),
                ("", "background_image \"\";"),
                (
                    "background_image \"/a.png\";",
                    "background_image \"/a.png\";",
                ),
                ("background_image \"/a.png\";", "padding 0;"),
                ("", "remote_background_images {};"),
                (
                    r#"background_image "/a.png";"#,
                    r#"remote_background_images { mimir "/a.png"; };"#,
                ),
                (
                    r#"remote_background_images { zeus "/b.png"; };"#,
                    "padding 0;",
                ),
            ] {
                for all in [true, false] {
                    let fixture = with_saved(&clients, current);
                    let fragment = format!("terminal {{ {requested} }}\nmouse_mode false");
                    if all {
                        let result = fixture.all(&fragment, false);
                        assert_eq!(
                            result.exit_status, None,
                            "{current} -> {requested}: {result:?}"
                        );
                    } else {
                        reconfigure_client(CLIENT, fragment, false, &fixture.state, &fixture.data)
                            .unwrap();
                    }
                    let client = if clients.is_empty() {
                        ClientId::NONE
                    } else {
                        CLIENT
                    };
                    fixture.with(|session| {
                        let config = session
                            .session_configuration
                            .get_client_configuration(&client);
                        assert_eq!(config.options.mouse_mode, Some(false));
                    });
                    assert!(!fixture.dir.path().join("config.d").exists());
                }
            }
        }
    }

    #[test]
    fn written_padding_changes_save_instead_of_unsaved_refusal() {
        for all in [true, false] {
            let fixture = with_current(&[CLIENT], "padding 4;");
            let fragment = "terminal { padding_left 6; padding_balance true; \
                            padding_color \"extend\"; minimum_contrast 4.5; \
                            opacity 0.6; opacity_mode \"everything\"; blur true; }";
            if all {
                assert_eq!(fixture.all(fragment, true).exit_status, None);
            } else {
                reconfigure_client(CLIENT, fragment.into(), true, &fixture.state, &fixture.data)
                    .unwrap();
            }
            let managed = fixture.dir.path().join("config.d/yinz-managed.kdl");
            let saved = Config::from_kdl(&std::fs::read_to_string(managed).unwrap(), None).unwrap();
            assert_eq!(saved.terminal.padding_left, Some(6.0));
            assert_eq!(saved.terminal.padding_balance, Some(true));
            assert_eq!(
                saved.terminal.padding_color,
                Some(yinz_types::input::native_terminal::PaddingColor::Extend)
            );
            assert_eq!(saved.terminal.minimum_contrast, Some(4.5));
            assert_eq!(saved.terminal.opacity, Some(0.6));
            assert_eq!(
                saved.terminal.opacity_mode,
                Some(yinz_types::input::native_terminal::OpacityMode::Everything)
            );
            assert_eq!(saved.terminal.blur, Some(true));
            assert_eq!(
                std::fs::read_to_string(fixture.dir.path().join("config.kdl")).unwrap(),
                "// unchanged main\n"
            );
        }
    }
}

mod font_features_reconfigure {
    use super::ligature_reconfigure::Fixture;
    use super::*;

    const SIBLINGS: &str = "mouse_mode false\nkeybinds { normal { bind \"Ctrl y\" { NewPane; }; }; }\nplugins { background location=\"yinz:tab-bar\"; }\nload_plugins { background; }";

    fn guidance(error: &str) {
        for word in [
            "font_features",
            "--write",
            "configuration/drop-in",
            "entire fragment",
        ] {
            assert!(error.contains(word), "{error}");
        }
    }

    fn with_current(clients: &[ClientId], current: &str) -> Fixture {
        let fixture = Fixture::new(clients, None);
        fixture.with(|session| {
            let config = Config::from_kdl(&format!("terminal {{ {current} }}"), None).unwrap();
            session
                .session_configuration
                .set_saved_configuration(config.clone());
            for client in clients {
                session
                    .session_configuration
                    .set_client_runtime_configuration(*client, config.clone());
            }
        });
        fixture
    }

    fn client_of(clients: &[ClientId]) -> ClientId {
        if clients.is_empty() {
            ClientId::NONE
        } else {
            CLIENT
        }
    }

    #[test]
    fn unsaved_feature_changes_refuse_whole_fragment_at_both_entry_points() {
        for clients in [vec![CLIENT], vec![]] {
            for (current, requested) in [
                ("", "font_features \"ss01\";"),
                ("font_features;", "font_features \"-calt\";"),
                ("font_features \"ss01\";", "font_features;"),
                ("font_features \"ss01\";", "font_features \"ss02\";"),
                (
                    "font_features \"ss01\" \"zero\";",
                    "font_features \"zero\" \"ss01\";",
                ),
                ("font_features \"calt\";", "font_features \"-calt\";"),
                (
                    "font_features \"ss01\";",
                    "font_features \"ss01\" \"ss01\";",
                ),
            ] {
                let fixture = with_current(&clients, current);
                let before = fixture.snapshot();
                let fragment = format!("terminal {{ {requested} }}\n{SIBLINGS}");
                for _ in 0..2 {
                    let result = fixture.all(&fragment, false);
                    assert_eq!(result.exit_status, Some(1), "{current} -> {requested}");
                    guidance(result.error_message.as_deref().unwrap());
                    assert_eq!(fixture.snapshot(), before);
                    fixture.assert_no_propagation();
                    let error = reconfigure_client(
                        CLIENT,
                        fragment.clone(),
                        false,
                        &fixture.state,
                        &fixture.data,
                    )
                    .unwrap_err();
                    guidance(&format!("{error:#}"));
                    assert_eq!(fixture.snapshot(), before);
                    fixture.assert_no_propagation();
                }
            }
        }
        // Combined native changes name every refused setting.
        let fixture = with_current(&[CLIENT], "");
        let result = fixture.all(
            "terminal { ligatures false; cell_width 1.5; font_features \"ss01\"; }",
            false,
        );
        let error = result.error_message.unwrap();
        for word in ["ligatures/font_ligatures", "cell_width", "font_features"] {
            assert!(error.contains(word), "{error}");
        }
    }

    #[test]
    fn omitted_and_equivalent_feature_lists_keep_runtime_changes_available() {
        for clients in [vec![CLIENT], vec![]] {
            for (current, requested) in [
                ("", ""),
                ("", "font_features;"),
                ("font_features;", ""),
                ("font_features \"ss01\";", ""),
                ("font_features \"ss01\";", "font_features \"ss01\";"),
                ("font_features \"ss01\";", "font_features \"+ss01\";"),
                (
                    "font_features \"+calt\" \"-zero\";",
                    "font_features \"calt\" \"-zero\";",
                ),
                ("font_features \"ss01\";", "padding 0;"),
            ] {
                for all in [true, false] {
                    let fixture = with_current(&clients, current);
                    let fragment = format!("terminal {{ {requested} }}\nmouse_mode false");
                    if all {
                        let result = fixture.all(&fragment, false);
                        assert_eq!(
                            result.exit_status, None,
                            "{current} -> {requested}: {result:?}"
                        );
                    } else {
                        reconfigure_client(CLIENT, fragment, false, &fixture.state, &fixture.data)
                            .unwrap();
                    }
                    fixture.with(|session| {
                        let config = session
                            .session_configuration
                            .get_client_configuration(&client_of(&clients));
                        assert_eq!(config.options.mouse_mode, Some(false));
                    });
                    assert!(!fixture.dir.path().join("config.d").exists());
                }
            }
        }
    }

    #[test]
    fn saved_feature_lists_persist_and_invalid_lists_change_nothing() {
        for all in [false, true] {
            let fixture = Fixture::new(&[CLIENT], None);
            let before = fixture.snapshot();
            let invalid = "terminal { font_features \"ss1\"; }\nmouse_mode false";
            let result = fixture.all(invalid, false);
            assert_eq!(result.exit_status, Some(1));
            let message = result.error_message.unwrap();
            assert!(
                message.contains("\"ss1\" is not a font feature"),
                "{message}"
            );
            let error =
                reconfigure_client(CLIENT, invalid.into(), true, &fixture.state, &fixture.data)
                    .unwrap_err();
            let error = format!("{error:#}");
            assert!(error.contains("\"ss1\" is not a font feature"), "{error}");
            assert_eq!(fixture.snapshot(), before);
            fixture.assert_no_propagation();
            let path = fixture.dir.path().join("config.d/yinz-managed.kdl");
            for (fragment, expected) in [
                (
                    "terminal { font_features \"ss01\" \"zero\" \"-calt\"; padding 2; }",
                    vec!["ss01", "zero", "-calt"],
                ),
                ("terminal { font_features; }", vec![]),
            ] {
                if all {
                    assert_eq!(fixture.all(fragment, true).exit_status, None);
                } else {
                    reconfigure_client(
                        CLIENT,
                        fragment.into(),
                        true,
                        &fixture.state,
                        &fixture.data,
                    )
                    .unwrap();
                }
                let text = std::fs::read_to_string(&path).unwrap();
                assert_eq!(text.matches("font_features").count(), 1, "{text}");
                let saved = Config::from_kdl(&text, None).unwrap();
                let expected: Vec<String> = expected.iter().map(|tag| tag.to_string()).collect();
                assert_eq!(saved.terminal.font_features, Some(expected));
                assert_eq!(saved.terminal.padding, Some(2.0));
                let loaded =
                    Config::default().with_overlay_dir(Some(&fixture.dir.path().join("config.d")));
                assert_eq!(loaded.terminal, saved.terminal);
            }
            assert_eq!(
                std::fs::read_to_string(fixture.dir.path().join("config.kdl")).unwrap(),
                "// unchanged main\n"
            );
        }
    }
}

/// The session theme source behind shared application color answers changes only on
/// session-wide paths. See `docs/TERMINAL_COLORS.md`.
mod application_theme {
    use super::*;
    use yinz_config::screen_config::ApplicationThemeConfig;

    struct Fixture {
        dir: tempfile::TempDir,
        data: Arc<RwLock<Option<SessionMetaData>>>,
        state: Arc<RwLock<SessionState>>,
        screen: channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
    }

    fn load(dir: &Path) -> Config {
        yinz_config::cli_assets::load_config_and_layout(
            &yinz_types::input::cli_assets::CliAssets {
                config_file_path: Some(dir.join("config.kdl")),
                config_dir: Some(dir.into()),
                ..Default::default()
            },
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap()
        .0
    }

    fn theme(config: &Config, kdl: &str) -> ApplicationThemeConfig {
        ApplicationThemeConfig::from_config(&Config::from_kdl(kdl, Some(config.clone())).unwrap())
    }

    impl Fixture {
        /// A session created with `theme "nightfox"`. Every attached client brings its own
        /// `theme "dayfox"` and light hue, merged the way the attach path merges them, so
        /// whichever client a batch picks first holds those options.
        fn new(attached: &[ClientId]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("config.kdl"), "theme \"nightfox\"\n").unwrap();
            let (to_screen, screen) = channels::unbounded();
            let mut session = reconfiguration_session(
                ThreadSenders {
                    context: Some(crate::test_context()),
                    to_screen: Some(SenderWithContext::new(to_screen)),
                    ..Default::default()
                }
                .or_sink(),
            );
            session.config_dir = Some(dir.path().to_path_buf());
            session.config_file_path = Some(dir.path().join("config.kdl"));
            let saved = load(dir.path());
            session
                .session_configuration
                .set_saved_configuration(saved.clone());
            session
                .session_configuration
                .initialize_application_theme(saved.clone());
            let mut state = SessionState::new();
            for client in attached {
                state.clients.insert(*client);
                state.interactive_clients.insert(*client);
                let mut runtime = saved.clone();
                runtime.options = saved.options.merge(yinz_types::input::options::Options {
                    theme: Some("dayfox".into()),
                    explicit_theme_hue: Some(yinz_types::style::ThemeHue::Light),
                    ..Default::default()
                });
                session
                    .session_configuration
                    .set_client_runtime_configuration(*client, runtime);
                let effective = session
                    .session_configuration
                    .get_client_configuration(client);
                session.propagate_configuration_changes(vec![(*client, effective)], false);
            }
            let fixture = Fixture {
                dir,
                data: Arc::new(RwLock::new(Some(session))),
                state: Arc::new(RwLock::new(state)),
                screen,
            };
            assert!(
                fixture.published().is_empty(),
                "attaching with its own theme options must not change the session theme"
            );
            fixture
        }

        fn with<R>(&self, f: impl FnOnce(&mut SessionMetaData) -> R) -> R {
            with_session_mut(&self.data, f).unwrap().unwrap()
        }

        fn instructions(&self) -> Vec<ScreenInstruction> {
            self.screen
                .try_iter()
                .map(|(instruction, _)| instruction)
                .collect()
        }

        fn published(&self) -> Vec<ApplicationThemeConfig> {
            self.instructions()
                .into_iter()
                .filter_map(|instruction| match instruction {
                    ScreenInstruction::SetApplicationThemeConfig(config) => Some(config),
                    _ => None,
                })
                .collect()
        }

        /// The session theme is published exactly once, ahead of every `Reconfigure`.
        fn assert_published_once_ahead_of_reconfigure(&self, expected: &ApplicationThemeConfig) {
            let instructions = self.instructions();
            let published: Vec<_> = instructions
                .iter()
                .enumerate()
                .filter_map(|(index, instruction)| match instruction {
                    ScreenInstruction::SetApplicationThemeConfig(config) => Some((index, config)),
                    _ => None,
                })
                .collect();
            assert_eq!(published.len(), 1, "{instructions:?}");
            assert_eq!(published[0].1, expected);
            assert!(instructions[..published[0].0]
                .iter()
                .all(|instruction| !matches!(instruction, ScreenInstruction::Reconfigure { .. })));
        }

        fn all(&self, fragment: &str, write: bool) -> yinz_bus::route::ActionCompletionResult {
            let (tx, mut rx) = tokio::sync::oneshot::channel();
            reconfigure_all_clients(
                fragment.into(),
                write,
                Some(NotificationEnd::new(tx)),
                &self.state,
                &self.data,
            );
            rx.try_recv().unwrap()
        }

        fn source(&self) -> ApplicationThemeConfig {
            self.with(|session| {
                session
                    .session_configuration
                    .application_theme_configuration()
            })
        }

        /// What `ServerInstruction::ConfigWrittenToDisk` does with the watcher's load.
        fn disk_reload(&self) {
            let disk = load(self.dir.path());
            self.with(|session| {
                let changes = session.session_configuration.reload_saved_config(disk);
                session.propagate_configuration_changes(changes, true);
            });
        }
    }

    #[test]
    fn application_theme_ignores_attach_and_unsaved_per_client_reconfigure() {
        let fixture = Fixture::new(&[CLIENT, ClientId::new(2)]);
        let before = fixture.source();
        reconfigure_client(
            ClientId::new(2),
            "theme \"dracula\"".into(),
            false,
            &fixture.state,
            &fixture.data,
        )
        .unwrap();
        let instructions = fixture.instructions();
        assert!(instructions
            .iter()
            .any(|instruction| matches!(instruction, ScreenInstruction::Reconfigure { .. })));
        assert!(!instructions
            .iter()
            .any(|i| matches!(i, ScreenInstruction::SetApplicationThemeConfig(_))));
        assert_eq!(fixture.source(), before);
    }

    #[test]
    fn application_theme_follows_session_wide_unsaved_reconfigure() {
        let fixture = Fixture::new(&[CLIENT, ClientId::new(2)]);
        let saved = load(fixture.dir.path());
        assert_eq!(fixture.all("theme \"dayfox\"", false).exit_status, None);
        fixture.assert_published_once_ahead_of_reconfigure(&theme(&saved, "theme \"dayfox\""));
        // Repeating it changes nothing.
        fixture.all("theme \"dayfox\"", false);
        assert!(fixture.published().is_empty());

        // With nobody attached, a client's unsaved change is session-wide.
        let fixture = Fixture::new(&[]);
        reconfigure_client(
            CLIENT,
            "theme \"dracula\"".into(),
            false,
            &fixture.state,
            &fixture.data,
        )
        .unwrap();
        fixture.assert_published_once_ahead_of_reconfigure(&theme(&saved, "theme \"dracula\""));
    }

    /// The rest of the fragment applies and all of it is saved, so that the theme takes effect
    /// once its file is repaired.
    #[test]
    fn a_reconfigure_that_selects_a_broken_theme_keeps_the_theme_in_use() {
        let other = ClientId::new(2);
        for (write, clients) in [
            (false, &[CLIENT, other][..]),
            (true, &[CLIENT, other]),
            (false, &[]),
            (true, &[]),
        ] {
            let fixture = Fixture::new(clients);
            let themes = fixture.dir.path().join("themes");
            std::fs::create_dir(&themes).unwrap();
            std::fs::write(themes.join("mine.kdl"), "themes {\n    mine {\n").unwrap();
            let client = clients.first().copied().unwrap_or(ClientId::NONE);
            let options = || {
                fixture.with(|session| {
                    let state = &session.session_configuration;
                    state.get_client_configuration(&client).options
                })
            };
            let (before, in_use) = (fixture.source(), options().theme);
            let fragment = "theme \"mine\"\ntheme_dark \"mine\"\nmouse_mode false";
            assert_eq!(fixture.all(fragment, write).exit_status, None);
            assert_eq!(options().theme, in_use, "write={write} {clients:?}");
            assert_eq!(options().theme_dark, None);
            assert_eq!(options().mouse_mode, Some(false));
            assert_eq!(fixture.source(), before);
            assert!(fixture.published().is_empty());
            let managed = fixture.dir.path().join("config.d/yinz-managed.kdl");
            assert_eq!(managed.exists(), write);
            if write {
                let text = std::fs::read_to_string(managed).unwrap();
                assert!(text.contains("theme \"mine\""), "{text}");
            }

            // A good theme still applies beside the broken file.
            fixture.all("theme \"dracula\"", false);
            assert_eq!(options().theme.as_deref(), Some("dracula"));
        }
    }

    #[test]
    fn application_theme_takes_only_saved_fragments_and_disk_reloads() {
        let fixture = Fixture::new(&[CLIENT, ClientId::new(2)]);
        let saved = load(fixture.dir.path());
        let before = fixture.source();
        // A saved unrelated change from a client holding its own theme options.
        assert_eq!(fixture.all("pane_frames false", true).exit_status, None);
        assert!(fixture.published().is_empty());
        reconfigure_client(
            ClientId::new(2),
            "mouse_mode false".into(),
            true,
            &fixture.state,
            &fixture.data,
        )
        .unwrap();
        assert!(fixture.published().is_empty());
        assert_eq!(fixture.source(), before);
        // The watcher's reload of those writes still has the session's theme.
        fixture.disk_reload();
        assert!(fixture.published().is_empty());
        assert_eq!(fixture.source(), before);

        // A saved theme fragment is session-wide.
        assert_eq!(fixture.all("theme \"dayfox\"", true).exit_status, None);
        fixture.assert_published_once_ahead_of_reconfigure(&theme(&saved, "theme \"dayfox\""));
        fixture.disk_reload();
        assert!(fixture.published().is_empty());
    }

    #[test]
    fn application_theme_disk_reload_replaces_the_creators_options_once() {
        let fixture = Fixture::new(&[CLIENT]);
        let saved = load(fixture.dir.path());
        // The creating client started the session with its own theme option.
        fixture.with(|session| {
            session.session_configuration.initialize_application_theme(
                Config::from_kdl("theme \"dracula\"", Some(saved.clone())).unwrap(),
            )
        });
        std::fs::write(fixture.dir.path().join("config.kdl"), "theme \"dayfox\"\n").unwrap();
        fixture.disk_reload();
        fixture.assert_published_once_ahead_of_reconfigure(&theme(&saved, "theme \"dayfox\""));
        fixture.disk_reload();
        assert!(fixture.published().is_empty());
    }

    #[test]
    fn application_theme_failed_write_leaves_the_source_unchanged() {
        let fixture = Fixture::new(&[CLIENT]);
        let before = fixture.source();
        // A config dir that is a file cannot hold `config.d`.
        let blocked = fixture.dir.path().join("not-a-directory");
        std::fs::write(&blocked, "").unwrap();
        fixture.with(|session| session.config_dir = Some(blocked));
        let result = fixture.all("theme \"dayfox\"", true);
        assert_eq!(result.exit_status, Some(1));
        assert!(fixture.published().is_empty());
        assert_eq!(fixture.source(), before);
    }

    #[test]
    fn underline_metrics_deferred_save_publishes_theme_only_after_success() {
        for all in [false, true] {
            let fixture = Fixture::new(&[CLIENT]);
            let saved = load(fixture.dir.path());
            let before = fixture.source();
            let drop_ins = fixture.dir.path().join("config.d");
            std::fs::write(&drop_ins, "blocked").unwrap();
            let fragment = "theme \"dayfox\"\nterminal { underline_offset -2; }";
            let try_save = || {
                if all {
                    fixture.all(fragment, true).exit_status.is_none()
                } else {
                    reconfigure_client(CLIENT, fragment.into(), true, &fixture.state, &fixture.data)
                        .is_ok()
                }
            };
            assert!(!try_save());
            assert_eq!(fixture.source(), before);
            assert!(fixture.instructions().is_empty());
            std::fs::remove_file(drop_ins).unwrap();
            assert!(try_save());
            fixture.assert_published_once_ahead_of_reconfigure(&theme(&saved, "theme \"dayfox\""));
        }
    }
}

mod underline_metrics_reconfigure {
    use super::ligature_reconfigure::Fixture;
    use super::*;
    use yinz_types::data::LayoutInfo;

    fn request(
        fixture: &Fixture,
        client: ClientId,
        all: bool,
        fragment: &str,
        write: bool,
    ) -> std::result::Result<(), String> {
        if all {
            let result = fixture.all(fragment, write);
            match result.exit_status {
                None => Ok(()),
                Some(1) => Err(result.error_message.unwrap()),
                status => panic!("unexpected exit status {status:?}"),
            }
        } else {
            reconfigure_client(
                client,
                fragment.into(),
                write,
                &fixture.state,
                &fixture.data,
            )
            .map(|_| ())
            .map_err(|error| format!("{error:#}"))
        }
    }

    fn load(fixture: &Fixture) -> Config {
        Config::load(
            Some(&fixture.dir.path().join("config.kdl")),
            Some(fixture.dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap()
    }

    fn managed(fixture: &Fixture) -> PathBuf {
        fixture.dir.path().join("config.d/yinz-managed.kdl")
    }

    fn assert_refused(fixture: &Fixture, all: bool, fragment: &str, names: &[&str]) {
        let before = fixture.snapshot();
        let error = request(fixture, CLIENT, all, fragment, false).unwrap_err();
        for word in names.iter().copied().chain(["--write", "entire fragment"]) {
            assert!(error.contains(word), "{error}");
        }
        assert_eq!(fixture.snapshot(), before);
        fixture.assert_no_instructions();
    }

    #[cfg(unix)]
    #[test]
    fn underline_metrics_reconfigure_ignores_unused_switch_swap() {
        use std::{fs, process::Command};

        let clients = [CLIENT, ClientId::new(2)];
        for all in [false, true] {
            for input in ["regular", "absent", "fifo"] {
                let fixture = Fixture::new(&clients, None);
                let layouts = fixture.dir.path().join("layouts");
                fs::create_dir(&layouts).unwrap();
                let layout = layouts.join("switch.kdl");
                let swap = layout.with_extension("swap.kdl");
                fs::write(&layout, r#"layout { tab name="Primary" { pane; }; }"#).unwrap();
                match input {
                    "regular" => fs::write(&swap, "swap_tiled_layout { tab { pane; }; }").unwrap(),
                    "fifo" => assert!(Command::new("mkfifo")
                        .arg(&swap)
                        .status()
                        .unwrap()
                        .success()),
                    _ => {},
                }
                let fragment = format!(
                    "layout_dir {:?}\ntheme \"dayfox\"\nterminal {{ underline_thickness 3; }}\n\
                     keybinds {{ normal {{ bind \"Ctrl y\" {{ SwitchSession {{ name \"other\"; layout \"switch\"; }}; }}; }}; }}",
                    layouts.to_str().unwrap(),
                );
                let assert_config = |config: &Config| {
                    assert_eq!(config.terminal.underline_thickness, Some(3));
                    assert_eq!(config.options.theme.as_deref(), Some("dayfox"));
                    let actions =
                        &config.keybinds.0[&InputMode::Normal][&"Ctrl y".parse().unwrap()];
                    let [Action::SwitchSession {
                        name,
                        layout: Some(LayoutInfo::File(path, metadata)),
                        ..
                    }] = actions.as_slice()
                    else {
                        panic!("expected an on-disk SwitchSession binding, got {actions:?}");
                    };
                    assert_eq!(name.as_str(), "other");
                    assert_eq!(Path::new(path), layout);
                    assert_eq!(metadata.tabs.len(), 1);
                    assert_eq!(metadata.tabs[0].name.as_deref(), Some("Primary"));
                };

                assert_refused(&fixture, all, &fragment, &["underline_thickness"]);
                assert!(!managed(&fixture).exists());
                request(&fixture, CLIENT, all, &fragment, true).unwrap();
                assert_config(&load(&fixture));
                fixture.with(|session| {
                    let config = &session.session_configuration;
                    assert_config(config.application_theme_source());
                    assert_config(&config.get_client_configuration(&CLIENT));
                    if all {
                        assert_config(&config.get_client_configuration(&clients[1]));
                    }
                });
                request(&fixture, CLIENT, all, "mouse_mode false", false).unwrap();
            }
        }
    }

    #[test]
    fn layout_values_cannot_authorize_unsaved_underline_metrics_at_either_entry_point() {
        let fixture = Fixture::new(&[CLIENT, ClientId::new(2)], None);
        let saved = load(&fixture);
        let (_, layout) = yinz_config::layout::from_layout_info_with_config(
            &None,
            &LayoutInfo::Stringified(
                "layout { pane; }\nterminal { underline_offset -2; underline_thickness 3; }".into(),
            ),
            Some(saved.clone()),
        )
        .unwrap();
        assert_eq!(
            (
                saved.terminal.underline_offset,
                saved.terminal.underline_thickness
            ),
            (None, None)
        );
        assert_eq!(
            (
                layout.terminal.underline_offset,
                layout.terminal.underline_thickness
            ),
            (Some(-2), Some(3))
        );
        fixture.with(|session| {
            session
                .session_configuration
                .set_saved_configuration(layout.clone());
            for client in [CLIENT, ClientId::new(2)] {
                session
                    .session_configuration
                    .set_client_runtime_configuration(client, layout.clone());
            }
        });
        for all in [false, true] {
            for (settings, names) in [
                ("underline_offset -2;", &["underline_offset"][..]),
                ("underline_thickness 3;", &["underline_thickness"][..]),
                (
                    "underline_offset -2; underline_thickness 3;",
                    &["underline_offset", "underline_thickness"][..],
                ),
            ] {
                assert_refused(&fixture, all, &format!(
                    "terminal {{ {settings} }}\nmouse_mode false\nkeybinds {{ normal {{ bind \"Ctrl y\" {{ NewPane; }}; }}; }}\nplugins {{ background location=\"yinz:tab-bar\"; }}\nload_plugins {{ background; }}"
                ), names);
            }
        }
        assert!(!managed(&fixture).exists());
        // A successful saved comparison authorizes the explicitly supplied zero only.
        request(
            &fixture,
            CLIENT,
            true,
            "terminal { underline_offset 0; }\nmouse_mode false",
            false,
        )
        .unwrap();
        fixture.with(|session| {
            for client in [CLIENT, ClientId::new(2)] {
                let terminal = session
                    .session_configuration
                    .get_client_configuration(&client)
                    .terminal;
                assert_eq!(
                    (terminal.underline_offset, terminal.underline_thickness),
                    (Some(0), Some(3))
                );
            }
        });
    }

    #[test]
    fn masked_managed_underline_metrics_compare_against_winning_disk_values() {
        for all in [false, true] {
            let fixture = Fixture::new(&[CLIENT], None);
            let overlays = fixture.dir.path().join("config.d");
            std::fs::create_dir(&overlays).unwrap();
            std::fs::write(
                overlays.join("zz-winning.kdl"),
                "terminal { underline_offset -64; underline_thickness 0; }",
            )
            .unwrap();
            let fragment = "terminal { underline_offset -63; underline_thickness 1; }";
            request(&fixture, CLIENT, all, fragment, true).unwrap();
            let before = std::fs::read_to_string(managed(&fixture)).unwrap();
            let managed_terminal = Config::from_kdl(&before, None).unwrap().terminal;
            assert_eq!(
                (
                    managed_terminal.underline_offset,
                    managed_terminal.underline_thickness
                ),
                (Some(-63), Some(1))
            );
            let disk = load(&fixture).terminal;
            assert_eq!(
                (disk.underline_offset, disk.underline_thickness),
                (Some(-64), Some(0))
            );
            fixture.with(|session| {
                let runtime = session
                    .session_configuration
                    .get_client_configuration(&CLIENT);
                assert_eq!(runtime.terminal, managed_terminal);
            });
            fixture.drain_instructions();
            assert_refused(
                &fixture,
                all,
                &format!("{fragment}\nmouse_mode false"),
                &["underline_offset", "underline_thickness"],
            );
            assert_refused(
                &fixture,
                all,
                "terminal { underline_offset 0; }",
                &["underline_offset"],
            );
            assert_eq!(std::fs::read_to_string(managed(&fixture)).unwrap(), before);
            request(
                &fixture,
                CLIENT,
                all,
                "terminal { underline_offset -64; }\nmouse_mode false",
                false,
            )
            .unwrap();
        }
    }

    #[test]
    fn failed_underline_metrics_save_is_atomic_even_when_runtime_already_matches() {
        for all in [false, true] {
            for existing_runtime in [false, true] {
                let fixture = Fixture::new(&[CLIENT], None);
                let fragment = "terminal { underline_thickness 2; }\nmouse_mode false";
                if existing_runtime {
                    fixture.with(|session| {
                        let mut config = session
                            .session_configuration
                            .get_client_configuration(&CLIENT);
                        config.terminal.underline_thickness = Some(2);
                        session
                            .session_configuration
                            .set_client_runtime_configuration(CLIENT, config);
                    });
                }
                let path = fixture.dir.path().join("config.d");
                std::fs::write(&path, "not a directory").unwrap();
                let before = fixture.snapshot();
                request(&fixture, CLIENT, all, fragment, true).unwrap_err();
                assert_eq!(fixture.snapshot(), before);
                assert_eq!(std::fs::read_to_string(&path).unwrap(), "not a directory");
                let (screen, plugin) = fixture.drain_instructions();
                assert!(screen.is_empty());
                assert!(matches!(
                    plugin.as_slice(),
                    [PluginInstruction::FailedToWriteConfigToDisk {
                        reason: Some(_),
                        ..
                    }]
                ));
                assert_refused(&fixture, all, fragment, &["underline_thickness"]);

                std::fs::remove_file(path).unwrap();
                request(&fixture, CLIENT, all, fragment, true).unwrap();
                assert_eq!(load(&fixture).terminal.underline_thickness, Some(2));
                let (screen, _) = fixture.drain_instructions();
                assert!(screen.iter().any(|instruction| matches!(instruction, ScreenInstruction::Reconfigure { client_id, .. } if *client_id == CLIENT)));
                request(&fixture, CLIENT, all, fragment, false).unwrap();
            }
        }
    }

    #[test]
    fn underline_metrics_saved_layer_errors_and_invalid_fragments_preserve_working_state() {
        for all in [false, true] {
            let fixture = Fixture::new(&[], None);
            let main = fixture.dir.path().join("config.kdl");
            std::fs::write(&main, "terminal { underline_offset 65; }").unwrap();
            let before = fixture.snapshot();
            let good = "terminal { underline_thickness 1; }";
            let error = request(&fixture, CLIENT, all, good, false).unwrap_err();
            for expected in [
                "underline_thickness",
                "underline_offset",
                "Repair or restore",
                "--write",
                "entire fragment",
            ] {
                assert!(error.contains(expected), "{error}");
            }
            let invalid = "terminal { underline_thickness 2.0; }\nmouse_mode false";
            for write in [false, true] {
                assert!(request(&fixture, CLIENT, all, invalid, write)
                    .unwrap_err()
                    .contains("underline_thickness"));
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_propagation();
            }
            // Requests with no underline keys don't consult the broken file.
            request(&fixture, CLIENT, all, "mouse_mode false", false).unwrap();
            request(&fixture, CLIENT, all, good, true).unwrap();
            assert!(managed(&fixture).exists());
            assert!(Config::load(
                Some(&main),
                Some(fixture.dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty()
            )
            .is_err());
            std::fs::write(&main, "// restored").unwrap();
            assert_eq!(load(&fixture).terminal.underline_thickness, Some(1));
            request(&fixture, CLIENT, all, good, false).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn underline_metrics_managed_save_rejects_fifo_atomically() {
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
        use std::sync::mpsc;

        for all in [false, true] {
            for fifo_lock in [false, true] {
                let fixture = Fixture::new(&[CLIENT, ClientId::new(2)], None);
                let managed = managed(&fixture);
                let lock = managed.with_file_name(".yinz-managed.kdl.lock");
                let fifo = if fifo_lock { &lock } else { &managed };
                let main = fixture.dir.path().join("config.kdl");
                let main_before = std::fs::read(&main).unwrap();
                let original = "terminal { underline_thickness 3; }";
                std::fs::create_dir(managed.parent().unwrap()).unwrap();
                if fifo_lock {
                    std::fs::write(&managed, original).unwrap();
                }
                nix::unistd::mkfifo(fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
                let before = fixture.snapshot();
                let fragment =
                    "theme \"dayfox\"\nterminal { underline_offset -2; }\nmouse_mode false";
                let fixture_ref = &fixture;
                let error = std::thread::scope(|scope| {
                    let (send, result) = mpsc::channel();
                    let worker = scope.spawn(move || {
                        send.send(request(fixture_ref, CLIENT, all, fragment, true))
                            .unwrap();
                    });
                    let outcome = result.recv_timeout(yinz_test_support::default_timeout());
                    let mut lock_reader = None;
                    if matches!(outcome, Err(mpsc::RecvTimeoutError::Timeout)) {
                        eprintln!("saved reconfigure blocked on {fifo:?}, all clients: {all}");
                        let mut options = std::fs::OpenOptions::new();
                        options.custom_flags(libc::O_NONBLOCK);
                        if fifo_lock {
                            // Keep the reader through join, including if the worker
                            // has yet to enter the write-only open.
                            lock_reader = Some(options.read(true).open(fifo).unwrap());
                        } else {
                            // A blocked read needs a writer that immediately sends EOF.
                            let _ = options.write(true).open(fifo);
                        }
                    }
                    worker.join().unwrap();
                    drop(lock_reader);
                    outcome
                        .expect("saved reconfigure must return promptly")
                        .unwrap_err()
                });
                let detail = if fifo_lock {
                    "regular lock file"
                } else {
                    "not a regular file"
                };
                for expected in [fifo.to_str().unwrap(), detail, "then retry"] {
                    assert!(error.contains(expected), "{error}");
                }
                assert_eq!(fixture.snapshot(), before);
                assert_eq!(std::fs::read(&main).unwrap(), main_before);
                assert!(fifo.symlink_metadata().unwrap().file_type().is_fifo());
                if fifo_lock {
                    assert_eq!(std::fs::read_to_string(&managed).unwrap(), original);
                }
                fixture.assert_only_write_failure(&managed, &error);

                std::fs::remove_file(fifo).unwrap();
                if !fifo_lock {
                    std::fs::write(&managed, original).unwrap();
                }
                request(&fixture, CLIENT, all, fragment, true).unwrap();
                let saved = load(&fixture);
                assert_eq!(saved.terminal.underline_offset, Some(-2));
                assert_eq!(saved.terminal.underline_thickness, Some(3));
                assert_eq!(saved.options.mouse_mode, Some(false));
                assert_eq!(saved.options.theme.as_deref(), Some("dayfox"));
                assert!(lock.symlink_metadata().unwrap().is_file());
            }
        }
    }

    #[test]
    fn underline_metrics_saved_reconfigure_identifies_invalid_saved_file_and_key() {
        let fragment = "terminal { underline_offset -2; }\nmouse_mode false";
        for all in [false, true] {
            for (write, edits) in [(false, false), (true, false), (true, true)] {
                let fixture = Fixture::new(&[CLIENT], None);
                let main = fixture.dir.path().join("config.kdl");
                let managed = managed(&fixture);
                let bad_path = if write { &managed } else { &main };
                if write {
                    std::fs::create_dir(managed.parent().unwrap()).unwrap();
                }
                let mut bad = "terminal { underline_thickness 65; padding 4; }\n".to_owned();
                if edits {
                    bad.push_str(r#"configuration_edits { remove "themes" "unused"; }"#);
                }
                std::fs::write(bad_path, &bad).unwrap();
                let before = fixture.snapshot();
                let error = request(&fixture, CLIENT, all, fragment, write).unwrap_err();
                for expected in [
                    bad_path.to_str().unwrap(),
                    "underline_thickness",
                    "between -64 and 64",
                ] {
                    assert!(error.contains(expected), "{error}");
                }
                assert_eq!(fixture.snapshot(), before);
                assert_eq!(std::fs::read_to_string(bad_path).unwrap(), bad);
                if write {
                    assert!(error.contains("then retry"), "{error}");
                    fixture.assert_only_write_failure(&managed, &error);
                } else {
                    for expected in [
                        "underline_offset",
                        "Repair or restore",
                        "--write",
                        "attempt",
                        "entire fragment",
                    ] {
                        assert!(error.contains(expected), "{error}");
                    }
                    fixture.assert_no_propagation();
                }

                std::fs::write(bad_path, bad.replace("65", "3")).unwrap();
                request(&fixture, CLIENT, all, fragment, true).unwrap();
                let saved = load(&fixture);
                assert_eq!(saved.terminal.underline_offset, Some(-2));
                assert_eq!(saved.terminal.underline_thickness, Some(3));
                assert_eq!(saved.terminal.padding, Some(4.0));
                assert_eq!(saved.options.mouse_mode, Some(false));
            }
        }
    }

    #[test]
    fn departed_client_underline_metrics_can_only_be_saved() {
        let fixture = Fixture::new(&[CLIENT], None);
        let before = fixture.snapshot();
        let fragment = "terminal { underline_offset -2; }\nmouse_mode false";
        let departed = ClientId::new(9);
        request(&fixture, departed, false, fragment, false).unwrap();
        assert_eq!(fixture.snapshot(), before);
        fixture.assert_no_propagation();
        request(&fixture, departed, false, fragment, true).unwrap();
        assert_eq!(load(&fixture).terminal.underline_offset, Some(-2));
    }

    #[cfg(unix)]
    #[test]
    fn underline_metrics_reject_a_saved_main_replaced_by_a_symlink_to_a_fifo() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new(&[CLIENT], None);
        let dir = fixture.dir.path();
        let fifo = dir.join("pipe");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let main = dir.join("config.kdl");
        std::fs::remove_file(&main).unwrap();
        symlink(&fifo, &main).unwrap();
        for all in [false, true] {
            let before = fixture.snapshot();
            let error = request(
                &fixture,
                CLIENT,
                all,
                "terminal { underline_offset 0; }",
                false,
            )
            .unwrap_err();
            assert!(
                error.contains("not a regular file") && error.contains("--write"),
                "{error}"
            );
            assert_eq!(fixture.snapshot(), before);
            fixture.assert_no_propagation();
            request(&fixture, CLIENT, all, "mouse_mode false", false).unwrap();
            fixture.drain_instructions();
        }
    }

    #[cfg(unix)]
    #[test]
    fn underline_metrics_refuse_an_unsaved_reset_when_theme_preload_is_indeterminate() {
        for all in [false, true] {
            let fixture = Fixture::new(&[CLIENT], None);
            let root = fixture.dir.path();
            let main = root.join("config.kdl");
            let themes = root.join("themes");
            let overlays = root.join("config.d");
            std::fs::create_dir(&themes).unwrap();
            std::fs::create_dir(&overlays).unwrap();
            let theme = themes.join("fixture.kdl");
            let theme_text = include_str!("../../../yinz-config/assets/themes/adwaita.kdl");
            std::fs::write(&theme, theme_text).unwrap();
            let managed = managed(&fixture);
            let managed_text = "terminal { padding 4; }";
            std::fs::write(&managed, managed_text).unwrap();
            let winning = overlays.join("zz-theme-edit.kdl");
            let winning_text = r#"
                configuration_edits { remove "themes" "unrelated"; }
                terminal { underline_thickness 2; }
            "#;
            std::fs::write(&winning, winning_text).unwrap();
            let main_text = std::fs::read_to_string(&main).unwrap();
            let saved = load(&fixture);
            assert_eq!(saved.terminal.underline_thickness, Some(2));
            fixture.with(|session| {
                session
                    .session_configuration
                    .set_client_runtime_configuration(CLIENT, saved);
            });

            std::fs::remove_file(&theme).unwrap();
            nix::unistd::mkfifo(&theme, nix::sys::stat::Mode::S_IRWXU).unwrap();
            assert_refused(
                &fixture,
                all,
                "terminal { underline_thickness 0; }\nmouse_mode false",
                &[
                    "underline_thickness",
                    "Repair or restore",
                    theme.to_str().unwrap(),
                ],
            );
            assert_eq!(std::fs::read_to_string(&main).unwrap(), main_text);
            assert_eq!(std::fs::read_to_string(&managed).unwrap(), managed_text);
            assert_eq!(std::fs::read_to_string(&winning).unwrap(), winning_text);

            std::fs::remove_file(&theme).unwrap();
            std::fs::write(&theme, theme_text).unwrap();
            request(
                &fixture,
                CLIENT,
                all,
                "terminal { underline_thickness 2; }\nmouse_mode false",
                false,
            )
            .unwrap();
        }
    }
}

#[test]
fn native_startup_dimensions_unsaved_requires_write() {
    use ligature_reconfigure::Fixture;

    for clients in [&[CLIENT][..], &[][..]] {
        for all in [false, true] {
            let fixture = Fixture::new(clients, None);
            let main = fixture.dir.path().join("config.kdl");
            std::fs::write(&main, "terminal { initial_columns 80; }").unwrap();
            let active = clients.first().copied().unwrap_or(ClientId::NONE);
            fixture.with(|session| {
                let mut layout_config = session
                    .session_configuration
                    .get_client_configuration(&active);
                layout_config.terminal.initial_columns = Some(100);
                session
                    .session_configuration
                    .set_client_runtime_configuration(active, layout_config);
            });
            let apply = |fragment: &str, write| {
                if all {
                    fixture
                        .all(fragment, write)
                        .error_message
                        .map_or(Ok(()), Err)
                } else {
                    reconfigure_client(
                        CLIENT,
                        fragment.into(),
                        write,
                        &fixture.state,
                        &fixture.data,
                    )
                    .map(|_| ())
                    .map_err(|error| format!("{error:#}"))
                }
            };
            let before = fixture.snapshot();
            let equivalent = "terminal { initial_columns 100; }\nmouse_mode false";
            for (fragment, keys) in [
                (equivalent, &["initial_columns"][..]),
                ("terminal { initial_rows 40; }", &["initial_rows"][..]),
                (
                    "terminal { initial_columns 120; initial_rows 40; }",
                    &["initial_columns", "initial_rows"][..],
                ),
            ] {
                let error = apply(fragment, false).unwrap_err();
                for key in keys.iter().copied().chain([
                    "--write",
                    "configuration/drop-in",
                    "entire fragment",
                ]) {
                    assert!(error.contains(key), "{error}");
                }
                assert_eq!(fixture.snapshot(), before);
                fixture.assert_no_propagation();
            }
            let error =
                apply("terminal { initial_rows 1001; }\nmouse_mode false", false).unwrap_err();
            assert!(error.contains("between 2 and 1000"), "{error}");
            let blocked = fixture.dir.path().join("config.d");
            std::fs::write(&blocked, "not a directory").unwrap();
            assert!(apply("terminal { initial_columns 100; }", true).is_err());
            assert!(apply(equivalent, false).is_err());
            assert_eq!(fixture.snapshot(), before);
            assert!(matches!(
                fixture.plugin.try_recv().unwrap().0,
                PluginInstruction::FailedToWriteConfigToDisk { .. }
            ));
            std::fs::remove_file(&blocked).unwrap();

            apply("terminal { initial_columns 100; }", true).unwrap();
            let loaded = Config::load(
                Some(&main),
                Some(fixture.dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            assert_eq!(loaded.terminal.initial_columns, Some(100));
            assert_eq!(fixture.snapshot(), before);
            apply("terminal { ligatures true; }\nmouse_mode false", false).unwrap();
            fixture.with(|session| {
                assert_eq!(
                    session
                        .session_configuration
                        .get_client_configuration(&active)
                        .options
                        .mouse_mode,
                    Some(false)
                )
            });
        }
    }
}

#[test]
fn native_startup_dimensions_disk_publication() {
    use ligature_reconfigure::Fixture;
    use yinz_config::config::DiskConfigChange;

    for clients in [&[CLIENT][..], &[][..]] {
        let fixture = Fixture::new(clients, None);
        let before = fixture.snapshot();
        let mut disk = fixture.with(|session| session.session_configuration.saved_config.clone());
        disk.terminal.initial_columns = Some(100);
        assert_eq!(
            fixture
                .all("terminal { initial_columns 100; }", true)
                .exit_status,
            None
        );
        for _ in 0..2 {
            fixture.with(|session| {
                session.publish_disk_config(DiskConfigChange {
                    read_started: std::time::Instant::now(),
                    main_revision: Default::default(),
                    config: disk.clone(),
                    requires_live_reload: false,
                    unchanged_managed_revision: None,
                })
            });
            // A startup-only observation preserves live config, theme preview, and the pending editor echo.
            assert_eq!(fixture.snapshot(), before);
            assert!(
                fixture.screen.is_empty() && fixture.plugin.is_empty() && fixture.pty.is_empty()
            );
        }
        fixture.with(|session| {
            let revision = session.session_configuration.startup_axes_save.clone();
            assert!(revision.is_some());
            for _ in 0..2 {
                session.publish_disk_config(DiskConfigChange {
                    read_started: std::time::Instant::now(),
                    main_revision: Default::default(),
                    config: disk.clone(),
                    requires_live_reload: true,
                    unchanged_managed_revision: revision.clone(),
                });
            }
        });
        assert_eq!(fixture.snapshot(), before);
        assert!(fixture.screen.is_empty() && fixture.plugin.is_empty() && fixture.pty.is_empty());
        fixture.with(|session| {
            let ConfigurationTarget { client_id, .. } =
                configuration_target(CLIENT, true, "test", &fixture.state)
                    .unwrap()
                    .unwrap();
            let mut writer = session
                .session_configuration
                .get_client_configuration(&client_id);
            writer.options.mouse_mode = Some(true);
            session
                .session_configuration
                .set_client_runtime_configuration(client_id, writer);
        });
        // A coalesced rebind/editor echo may include new host axes. It still
        // matches the previously applied live remainder, including repeated delivery.
        let mut editor = disk.clone();
        editor.options.default_cwd = Some(fixture.dir.path().into());
        fixture.with(|session| {
            let mut expected = editor.clone();
            expected.terminal.initial_columns = None;
            session.session_configuration.pending_editor_reload = Some(expected.clone());
            for _ in 0..2 {
                session.publish_disk_config(DiskConfigChange {
                    read_started: std::time::Instant::now(),
                    main_revision: Default::default(),
                    config: editor.clone(),
                    requires_live_reload: true,
                    unchanged_managed_revision: None,
                });
            }
            assert_eq!(
                session.session_configuration.pending_editor_reload,
                Some(expected)
            );
        });
        assert!(fixture.screen.is_empty() && fixture.plugin.is_empty() && fixture.pty.is_empty());
        disk.options.mouse_mode = Some(false);
        fixture.with(|session| {
            session.publish_disk_config(DiskConfigChange {
                read_started: std::time::Instant::now(),
                main_revision: Default::default(),
                config: disk.clone(),
                requires_live_reload: true,
                unchanged_managed_revision: None,
            })
        });
        assert!(matches!(
            fixture.screen.try_recv().unwrap().0,
            ScreenInstruction::Reconfigure { .. }
        ));
        let client = clients.first().copied().unwrap_or(ClientId::NONE);
        fixture.with(|session| {
            assert_eq!(
                session
                    .session_configuration
                    .get_client_configuration(&client)
                    .options
                    .mouse_mode,
                Some(false)
            )
        });
        let mixed = fixture.all("terminal { initial_rows 33; }\nmouse_mode true", true);
        assert_eq!(mixed.exit_status, None);
        fixture.with(|session| {
            assert_eq!(
                session
                    .session_configuration
                    .get_client_configuration(&client)
                    .options
                    .mouse_mode,
                Some(true)
            )
        });
    }
}

mod cursor_trail_reconfigure {
    use super::ligature_reconfigure::Fixture;
    use super::*;
    use yinz_types::input::native_terminal::TerminalConfig;

    /// A saved-only boolean terminal setting whose omitted value means true.
    #[derive(Clone, Copy)]
    pub(super) struct SavedBoolean {
        pub(super) name: &'static str,
        pub(super) get: fn(&TerminalConfig) -> Option<bool>,
        pub(super) set: fn(&mut TerminalConfig, bool),
    }

    pub(super) const CURSOR_TRAIL: SavedBoolean = SavedBoolean {
        name: "cursor_trail",
        get: |terminal| terminal.cursor_trail,
        set: |terminal, value| terminal.cursor_trail = Some(value),
    };

    pub(super) fn failed_save_leaves_runtime_intact_and_unsaved_retry_is_refused(
        setting: SavedBoolean,
    ) {
        let name = setting.name;
        for all in [false, true] {
            for runtime_matches in [false, true] {
                let fixture = Fixture::new(&[CLIENT], None);
                if runtime_matches {
                    fixture.with(|session| {
                        let configuration = &mut session.session_configuration;
                        let mut runtime = configuration.get_client_configuration(&CLIENT);
                        (setting.set)(&mut runtime.terminal, false);
                        configuration.set_client_runtime_configuration(CLIENT, runtime);
                    });
                }
                let fragment = format!("terminal {{ {name} false; }}\nmouse_mode false");
                let request = |fragment: &str, write| {
                    if all {
                        let result = fixture.all(fragment, write);
                        match result.exit_status {
                            None => Ok(()),
                            Some(1) => Err(result.error_message.unwrap()),
                            status => panic!("unexpected exit status {status:?}"),
                        }
                    } else {
                        reconfigure_client(
                            CLIENT,
                            fragment.into(),
                            write,
                            &fixture.state,
                            &fixture.data,
                        )
                        .map(|_| ())
                        .map_err(|error| format!("{error:#}"))
                    }
                };
                let drop_ins = fixture.dir.path().join("config.d");
                std::fs::write(&drop_ins, "blocked").unwrap();
                let before = fixture.snapshot();
                let failure = request(&fragment, true).unwrap_err();
                fixture.assert_only_write_failure(&drop_ins.join("yinz-managed.kdl"), &failure);
                assert_eq!(fixture.snapshot(), before);

                std::fs::remove_file(drop_ins).unwrap();
                let refusal = request(&fragment, false).unwrap_err();
                assert!(
                    refusal.contains(name) && refusal.contains("--write"),
                    "{refusal}"
                );
                fixture.assert_no_propagation();
                assert_eq!(fixture.snapshot(), before);

                request(&fragment, true).unwrap();
                let saved = Config::load_saved(
                    None,
                    Some(fixture.dir.path()),
                    &yinz_runtime::ConfigSearch::empty(),
                )
                .unwrap();
                assert_eq!((setting.get)(&saved.terminal), Some(false));
                assert_eq!(saved.options.mouse_mode, Some(false));
                request(
                    &format!("terminal {{ {name} false; }}\nmouse_mode true"),
                    false,
                )
                .unwrap();
                fixture.with(|session| {
                    let runtime = session
                        .session_configuration
                        .get_client_configuration(&CLIENT);
                    assert_eq!((setting.get)(&runtime.terminal), Some(false));
                    assert_eq!(runtime.options.mouse_mode, Some(true));
                });
            }
        }
    }

    pub(super) fn unsaved_changes_refuse_whole_fragment_and_write_persists(setting: SavedBoolean) {
        let name = setting.name;
        for clients in [vec![CLIENT], vec![]] {
            let fixture = Fixture::new(&clients, None);
            let before = fixture.snapshot();
            let fragment = format!("terminal {{ {name} false; }}\nmouse_mode false");
            let result = fixture.all(&fragment, false);
            assert_eq!(result.exit_status, Some(1));
            let error = result.error_message.as_deref().unwrap();
            for word in [name, "--write", "configuration/drop-in", "entire fragment"] {
                assert!(error.contains(word), "{error}");
            }
            assert_eq!(fixture.snapshot(), before);
            fixture.assert_no_propagation();

            let err = reconfigure_client(
                CLIENT,
                fragment.clone(),
                false,
                &fixture.state,
                &fixture.data,
            )
            .unwrap_err();
            let msg = format!("{err:#}");
            assert!(msg.contains(name), "{msg}");
            assert_eq!(fixture.snapshot(), before);
            fixture.assert_no_propagation();

            // Equivalent unsaved value (true matches default true) is accepted.
            let equivalent = fixture.all(
                &format!("terminal {{ {name} true; }}\nmouse_mode false"),
                false,
            );
            assert_eq!(equivalent.exit_status, None);

            // Persisting with --write succeeds and saves the setting to the managed drop-in.
            let saved = fixture.all(&format!("terminal {{ {name} false; }}"), true);
            assert_eq!(saved.exit_status, None);
            let loaded = Config::load_saved(
                None,
                Some(fixture.dir.path()),
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            assert_eq!((setting.get)(&loaded.terminal), Some(false));

            // Now toggling back to true without --write is also refused.
            let revert_refused = fixture.all(
                &format!("terminal {{ {name} true; }}\nmouse_mode true"),
                false,
            );
            assert_eq!(revert_refused.exit_status, Some(1));
            assert!(revert_refused
                .error_message
                .as_deref()
                .unwrap()
                .contains(name));
        }
    }

    #[test]
    fn failed_cursor_trail_save_leaves_runtime_intact_and_unsaved_retry_is_refused() {
        failed_save_leaves_runtime_intact_and_unsaved_retry_is_refused(CURSOR_TRAIL);
    }

    #[test]
    fn unsaved_cursor_trail_changes_refuse_whole_fragment_and_write_persists() {
        unsaved_changes_refuse_whole_fragment_and_write_persists(CURSOR_TRAIL);
    }
}

mod cursor_unfocused_hollow_reconfigure {
    use super::cursor_trail_reconfigure::{self as shared, SavedBoolean};

    const CURSOR_UNFOCUSED_HOLLOW: SavedBoolean = SavedBoolean {
        name: "cursor_unfocused_hollow",
        get: |terminal| terminal.cursor_unfocused_hollow,
        set: |terminal, value| terminal.cursor_unfocused_hollow = Some(value),
    };

    #[test]
    fn failed_save_leaves_runtime_intact_and_unsaved_retry_is_refused() {
        shared::failed_save_leaves_runtime_intact_and_unsaved_retry_is_refused(
            CURSOR_UNFOCUSED_HOLLOW,
        );
    }

    #[test]
    fn unsaved_changes_refuse_whole_fragment_and_write_persists() {
        shared::unsaved_changes_refuse_whole_fragment_and_write_persists(CURSOR_UNFOCUSED_HOLLOW);
    }
}

mod smooth_scrolling_reconfigure {
    use super::cursor_trail_reconfigure::{self as shared, SavedBoolean};

    const SMOOTH_SCROLLING: SavedBoolean = SavedBoolean {
        name: "smooth_scrolling",
        get: |terminal| terminal.smooth_scrolling,
        set: |terminal, value| terminal.smooth_scrolling = Some(value),
    };

    #[test]
    fn failed_save_leaves_runtime_intact_and_unsaved_retry_is_refused() {
        shared::failed_save_leaves_runtime_intact_and_unsaved_retry_is_refused(SMOOTH_SCROLLING);
    }

    #[test]
    fn unsaved_changes_refuse_whole_fragment_and_write_persists() {
        shared::unsaved_changes_refuse_whole_fragment_and_write_persists(SMOOTH_SCROLLING);
    }
}

mod button_depth_reconfigure {
    use super::cursor_trail_reconfigure::{self as shared, SavedBoolean};
    use super::ligature_reconfigure::Fixture;
    use super::*;
    use yinz_types::input::native_terminal::ButtonDepth;

    const BUTTON_DEPTH: SavedBoolean = SavedBoolean {
        name: "button_depth",
        get: |terminal| match terminal.button_depth {
            Some(ButtonDepth::Lines(lines)) => Some(lines),
            _ => None,
        },
        set: |terminal, value| terminal.button_depth = Some(ButtonDepth::Lines(value)),
    };

    #[test]
    fn failed_save_leaves_runtime_intact_and_unsaved_retry_is_refused() {
        shared::failed_save_leaves_runtime_intact_and_unsaved_retry_is_refused(BUTTON_DEPTH);
    }

    #[test]
    fn unsaved_changes_refuse_whole_fragment_and_write_persists() {
        shared::unsaved_changes_refuse_whole_fragment_and_write_persists(BUTTON_DEPTH);
    }

    #[test]
    fn unsaved_button_swipe_and_momentum_settings_are_refused_by_name_and_accepted_once_saved() {
        for (name, value, equivalent) in [
            ("button_depth", "3", "button_depth true"),
            ("button_pressed_depth", "-2", "button_pressed_depth true"),
            ("button_edge", "\"soft\"", "button_edge \"solid\""),
            ("button_font", "\"Inter\"", "button_font \"\""),
            ("button_font_weight", "600", ""),
            ("button_font_italic", "true", ""),
            ("button_font_size", "11.5", "button_font_size 12"),
            ("title_font", "\"Lora\"", "title_font \" \""),
            ("title_font_weight", "300", ""),
            ("title_font_italic", "false", ""),
            ("title_font_size", "10", "title_font_size 12.0"),
            ("scroll_momentum", "false", "scroll_momentum true"),
            (
                "scroll_momentum_friction",
                "4.5",
                "scroll_momentum_friction 2",
            ),
            ("bookmark_swipe", "false", "bookmark_swipe true"),
            (
                "bookmark_swipe_duration",
                "350",
                "bookmark_swipe_duration 200",
            ),
        ] {
            let fixture = Fixture::new(&[CLIENT], None);
            let before = fixture.snapshot();
            let fragment = format!("terminal {{ {name} {value}; }}\nmouse_mode false");
            let refused = fixture.all(&fragment, false);
            assert_eq!(refused.exit_status, Some(1), "{name}");
            let error = refused.error_message.unwrap();
            assert!(error.contains(name) && error.contains("--write"), "{error}");
            assert_eq!(fixture.snapshot(), before, "{name}");

            if !equivalent.is_empty() {
                let equivalent = format!("terminal {{ {equivalent}; }}\nmouse_mode false");
                assert_eq!(fixture.all(&equivalent, false).exit_status, None, "{name}");
            }
            assert_eq!(fixture.all(&fragment, true).exit_status, None, "{name}");
            assert_eq!(fixture.all(&fragment, false).exit_status, None, "{name}");
        }
    }

    #[test]
    fn an_unsaved_label_size_is_compared_with_the_saved_size_it_inherits() {
        let accepts = |fixture: &Fixture, setting: &str| {
            let fragment = format!("terminal {{ {setting}; }}\nmouse_mode false");
            fixture.all(&fragment, false).exit_status.is_none()
        };
        let fixture = Fixture::new(&[CLIENT], None);
        let saved = fixture.all(r#"terminal { font_size 14; button_font "Inter"; }"#, true);
        assert_eq!(saved.exit_status, None);
        for name in ["button_font_size", "title_font_size"] {
            assert!(accepts(&fixture, &format!("{name} 14")), "{name}");
            assert!(!accepts(&fixture, &format!("{name} 12")), "{name}");
            // The window reads the font size from the files too.
            let both = format!("font_size 12; {name} 12");
            assert!(!accepts(&fixture, &both), "{name}");
        }
        let saved = fixture.all("terminal { button_font_size 10; }", true);
        assert_eq!(saved.exit_status, None);
        assert!(accepts(&fixture, "title_font_size 10"));
        assert!(!accepts(&fixture, "title_font_size 14"));
    }
}

mod scroll_animation_duration_reconfigure {
    use super::ligature_reconfigure::Fixture;
    use super::*;

    #[test]
    fn unsaved_changes_refuse_whole_fragment_at_both_entry_points_and_write_persists() {
        for clients in [vec![CLIENT], vec![]] {
            let fixture = Fixture::new(&clients, None);
            let before = fixture.snapshot();
            let fragment = "terminal { scroll_animation_duration 250; }\nmouse_mode false";
            let result = fixture.all(fragment, false);
            assert_eq!(result.exit_status, Some(1));
            let error = result.error_message.as_deref().unwrap();
            for word in [
                "scroll_animation_duration",
                "--write",
                "configuration/drop-in",
                "entire fragment",
            ] {
                assert!(error.contains(word), "{error}");
            }
            assert_eq!(fixture.snapshot(), before);
            fixture.assert_no_propagation();

            let err = reconfigure_client(
                CLIENT,
                fragment.into(),
                false,
                &fixture.state,
                &fixture.data,
            )
            .unwrap_err();
            let message = format!("{err:#}");
            assert!(message.contains("scroll_animation_duration"), "{message}");
            assert_eq!(fixture.snapshot(), before);
            fixture.assert_no_propagation();

            // An explicit 100 equals the unset saved value, so nothing needs saving.
            let equivalent = fixture.all(
                "terminal { scroll_animation_duration 100; }\nmouse_mode false",
                false,
            );
            assert_eq!(equivalent.exit_status, None);

            let saved = fixture.all("terminal { scroll_animation_duration 250; }", true);
            assert_eq!(saved.exit_status, None);
            let loaded = Config::load_saved(
                None,
                Some(fixture.dir.path()),
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            assert_eq!(loaded.terminal.scroll_animation_duration, Some(250));

            // The saved value is now what a change is compared with.
            let unchanged = fixture.all(
                "terminal { scroll_animation_duration 250; }\nmouse_mode true",
                false,
            );
            assert_eq!(unchanged.exit_status, None);
            let reverted = fixture.all(
                "terminal { scroll_animation_duration 100; }\nmouse_mode true",
                false,
            );
            assert_eq!(reverted.exit_status, Some(1));
            assert!(reverted
                .error_message
                .as_deref()
                .unwrap()
                .contains("scroll_animation_duration"));
        }
    }
}

/// Every session-wide reconfigure parses the whole fragment for the session theme too, so
/// that parse names layouts in the session's layout dir like the runtime one.
mod named_layout_reconfigure {
    use super::ligature_reconfigure::Fixture;
    use super::*;

    const FRAGMENT: &str =
        r#"keybinds { normal { bind "Alt y" { NewTab { layout "dev"; }; }; }; }"#;

    fn with_dev_layout(clients: &[ClientId]) -> Fixture {
        let fixture = Fixture::new(clients, None);
        let layouts = fixture.dir.path().join("layouts");
        std::fs::create_dir_all(&layouts).unwrap();
        std::fs::write(layouts.join("dev.kdl"), "layout { pane; }\n").unwrap();
        fixture
    }

    fn assert_bound(fixture: &Fixture, client: ClientId) {
        let key = KeyWithModifier::from_str("Alt y").unwrap();
        fixture.with(|session| {
            let config = session
                .session_configuration
                .get_client_configuration(&client);
            assert!(
                matches!(
                    config
                        .keybinds
                        .get_actions_for_key_in_mode(&InputMode::Normal, &key)
                        .map(Vec::as_slice),
                    Some([Action::NewTab { .. }])
                ),
                "{:?}",
                config.keybinds
            );
        });
    }

    fn assert_saved(fixture: &Fixture) {
        let managed = fixture.dir.path().join("config.d/yinz-managed.kdl");
        let text = std::fs::read_to_string(managed).unwrap();
        assert!(text.contains(r#"layout "dev""#), "{text}");
    }

    #[test]
    fn session_wide_reconfigure_resolves_a_named_user_layout_saved_or_not() {
        for clients in [vec![CLIENT], vec![]] {
            let client = clients.first().copied().unwrap_or(ClientId::NONE);
            for write in [false, true] {
                // `yinz action reconfigure [--write]`.
                let fixture = with_dev_layout(&clients);
                let result = fixture.all(FRAGMENT, write);
                assert_eq!(result.exit_status, None, "{result:?}");
                assert_eq!(result.error_message, None);
                assert_bound(&fixture, client);
                if write {
                    assert_saved(&fixture);
                }
            }
        }
        // A departed client's change with nobody attached applies session-wide unsaved.
        let fixture = with_dev_layout(&[]);
        reconfigure_client(
            ClientId::new(9),
            FRAGMENT.into(),
            false,
            &fixture.state,
            &fixture.data,
        )
        .unwrap();
        assert_bound(&fixture, ClientId::NONE);
        // With clients attached, a departed client's saved change is save-only.
        let fixture = with_dev_layout(&[CLIENT]);
        reconfigure_client(
            ClientId::new(9),
            FRAGMENT.into(),
            true,
            &fixture.state,
            &fixture.data,
        )
        .unwrap();
        assert_saved(&fixture);
    }
}

#[test]
fn manifest_location_background_search_and_atomic_rejection() {
    for name in ["tools", "tools/plugin.kdl"] {
        for site in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut session = SessionConfiguration::default();
            let dir = if site {
                session.site_plugin_dir = Some(root.path().join("site"));
                root.path().join("site/tools")
            } else {
                root.path().join("plugins/tools")
            };
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("plugin.kdl"),
                "runner \"exec\"\ncommand \"demo\"\n",
            )
            .unwrap();
            let apply = |session: &mut SessionConfiguration, fragment: String| {
                session.reconfigure_runtime_config(
                    &CLIENT,
                    fragment,
                    None,
                    Some(root.path()),
                    &yinz_runtime::ConfigSearch::empty(),
                )
            };
            apply(
                &mut session,
                format!(
                    r#"plugins {{ panel location="file:{name}"; }}
load_plugins {{ panel; }}"#
                ),
            )
            .unwrap();
            apply(&mut session, r#"plugin_runners { demo "ok"; }"#.into()).unwrap();
            let before = session.get_client_configuration(&CLIENT);
            assert_eq!(before.plugin_runners["demo"].program, "ok");
            assert_eq!(before.background_plugins.len(), 1);
            let error = apply(
                &mut session,
                format!(
                    r#"user_plugin_dir "{}/empty"
plugin_runners {{ demo "changed"; }}"#,
                    root.path().display()
                ),
            )
            .unwrap_err();
            assert!(
                format!("{error:#}").contains("Failed to resolve plugin"),
                "{error:#}"
            );
            assert_eq!(session.get_client_configuration(&CLIENT), before);
        }
    }
}
