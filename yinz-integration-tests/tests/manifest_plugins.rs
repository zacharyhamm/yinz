#![cfg(unix)]

//! Manifest and builtin lifecycle, events and reload.

use std::fs;
use std::io::Write;
use yinz_cli::args::CliAction;
use yinz_integration_tests::{LayoutInfo, TestRunner, TERMINAL_SIZE};

fn lifecycle(
    session: &yinz_integration_tests::TestSession,
    operation: yinz_types::cli::PluginOperation,
    plugin: &std::path::Path,
    configuration: Option<std::collections::BTreeMap<String, String>>,
) -> yinz_types::cli::PluginResponse {
    yinz_client::store_client::plugin_request(
        &session.session_target(),
        yinz_types::cli::PluginRequest {
            operation,
            target: Some(plugin.display().to_string()),
            configuration,
            fallback: Some(yinz_types::input::layout::RunPlugin {
                location: yinz_types::input::layout::RunPluginLocation::File(plugin.to_owned()),
                ..Default::default()
            }),
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap()
}

fn wait_for_plugin_state(
    session: &yinz_integration_tests::TestSession,
    plugin: &std::path::Path,
    state: yinz_types::cli::PluginState,
) -> yinz_types::cli::PluginStatus {
    wait_for_status(state, || {
        lifecycle(
            session,
            yinz_types::cli::PluginOperation::Inspect,
            plugin,
            None,
        )
    })
}

fn wait_for_status(
    state: yinz_types::cli::PluginState,
    inspect: impl Fn() -> yinz_types::cli::PluginResponse,
) -> yinz_types::cli::PluginStatus {
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        // Each correlated IPC reply observes the plugin thread after its preceding work.
        let response = inspect();
        if let Some(status) = response
            .plugins
            .first()
            .filter(|status| status.state == state)
        {
            return status.clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "waiting for {state:?}: {response:?}"
        );
        std::thread::yield_now();
    }
}

fn action_pane(
    root: &std::path::Path,
    name: &str,
    label: &str,
    grants: &str,
) -> std::path::PathBuf {
    let dir = yinz_test_support::stage_sdk_peer(root, name, "");
    fs::write(
        dir.join("plugin.kdl"),
        format!("runner \"exec\"\ncommand \"./peer\" \"key-action\" {label:?}\npane\n{grants}\n"),
    )
    .unwrap();
    dir
}

#[test]
fn launch_or_focus_retains_the_pane_after_symlink_reload_by_id_and_url() {
    for (by_id, floating, alias) in [(true, false, false), (false, true, true)] {
        let directory = tempfile::tempdir().unwrap();
        let first = action_pane(
            directory.path(),
            "v1",
            "symlink version one ready",
            r#"permissions "ChangeApplicationState""#,
        );
        let second = action_pane(directory.path(), "v2", "symlink version two ready", "");
        let current = directory.path().join("current");
        std::os::unix::fs::symlink(&first, &current).unwrap();
        let url = format!("file:{}/plugin.kdl", current.display());
        let binding_url = if alias { "current" } else { &url };
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(directory.path().to_owned())
            .with_config(&format!(
                r#"
load_plugins clear-defaults=true {{}}
plugins {{ current location="{url}"; }}
keybinds {{ normal {{ bind "Ctrl o" {{
    LaunchOrFocusPlugin "{binding_url}" {{ floating {floating}; }}
}}; }}; }}
"#
            ))
            .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
            .start();
        let terminal = yinz.expect_pty_spawn();
        terminal.output(b"TERMINAL READY\r\n");
        yinz.wait_until("terminal ready", |grid| grid.contains("TERMINAL READY"));
        let launch = |url: String| CliAction::LaunchOrFocusPlugin {
            floating,
            in_place: false,
            close_replaced_pane: false,
            move_to_focused_tab: false,
            url,
            configuration: None,
            configuration_json: None,
            skip_plugin_cache: false,
            tab_id: None,
        };
        let (code, original_pane) = yinz.run_cli_action_reporting(launch(url.clone()));
        assert_eq!(code, 0, "{original_pane}");
        assert!(
            original_pane.trim().starts_with("plugin_"),
            "{original_pane}"
        );
        yinz.wait_until("original plugin ready", |grid| {
            grid.contains("symlink version one ready")
        });
        fs::remove_file(&current).unwrap();
        std::os::unix::fs::symlink(&second, &current).unwrap();
        if by_id {
            yinz.send_stdin(b"r");
        } else {
            let (code, output) = yinz.run_cli_action_reporting(CliAction::StartOrReloadPlugin {
                url: format!("file:{}/plugin.kdl", first.display()),
                configuration: None,
                configuration_json: None,
            });
            assert_eq!(code, 0, "{output}");
        }
        yinz.wait_until("replacement plugin ready", |grid| {
            grid.contains("symlink version two ready")
        });
        let (code, output) = yinz.run_cli_action_reporting(CliAction::FocusPaneId {
            pane_id: format!("terminal_{}", terminal.terminal_id()),
        });
        assert_eq!(code, 0, "{output}");
        // This action was parsed while current still pointed at version one.
        yinz.send_stdin(b"\x0fv");
        yinz.wait_until("stored binding focuses the replacement", |grid| {
            grid.contains("stored binding focused replacement")
        });
        let (code, focused_pane) = yinz.run_cli_action_reporting(launch(url.clone()));
        assert_eq!(code, 0, "{focused_pane}");
        assert_eq!(focused_pane.trim(), original_pane.trim(), "by id={by_id}");
        let second_url = format!("file:{}/plugin.kdl", second.display());
        let (code, focused_pane) = yinz.run_cli_action_reporting(launch(second_url.clone()));
        assert_eq!(code, 0, "{focused_pane}");
        assert_eq!(focused_pane.trim(), original_pane.trim());
        // The host's URL reload lookup must agree with the screen's focus lookup.
        let (code, output) = yinz.run_cli_action_reporting(CliAction::StartOrReloadPlugin {
            url: second_url,
            configuration: None,
            configuration_json: None,
        });
        assert_eq!(code, 0, "{output}");
        let (code, output) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: false,
            all: true,
            json: true,
        });
        assert_eq!(code, 0, "{output}");
        let panes: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
        let plugins: Vec<_> = panes
            .iter()
            .filter(|pane| {
                pane["plugin_url"]
                    .as_str()
                    .is_some_and(|url| url.starts_with("file:"))
            })
            .collect();
        assert_eq!(plugins.len(), 1, "{output}");
        assert_eq!(plugins[0]["is_focused"], true, "{output}");
        let (code, old_target_pane) =
            yinz.run_cli_action_reporting(launch(format!("file:{}", first.display())));
        assert_eq!(code, 0, "{old_target_pane}");
        assert_ne!(old_target_pane.trim(), original_pane.trim());
        yinz.quit();
    }
}

#[test]
fn launch_or_focus_retains_plugin_directory_fallback_after_reload() {
    let directory = tempfile::tempdir().unwrap();
    let plugin = action_pane(directory.path(), "probe", "fallback version one", "");
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config(&format!(
            "load_plugins clear-defaults=true {{}}\nuser_plugin_dir \"{}\"",
            directory.path().display()
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    assert!(!std::env::current_dir()
        .unwrap()
        .join("probe/plugin.kdl")
        .exists());
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"TERMINAL READY\r\n");
    yinz.wait_until("terminal ready", |grid| grid.contains("TERMINAL READY"));
    let launch = || CliAction::LaunchOrFocusPlugin {
        floating: false,
        in_place: false,
        close_replaced_pane: false,
        move_to_focused_tab: false,
        url: "file:probe/plugin.kdl".into(),
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        tab_id: None,
    };
    let (code, original_pane) = yinz.run_cli_action_reporting(launch());
    assert_eq!(code, 0, "{original_pane}");
    assert!(
        original_pane.trim().starts_with("plugin_"),
        "{original_pane}"
    );
    yinz.wait_until("fallback plugin loaded", |grid| {
        grid.contains("fallback version one")
    });
    let path = plugin.join("plugin.kdl");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("version one", "version two"),
    )
    .unwrap();
    let (code, output) = yinz.run_cli_action_reporting(CliAction::StartOrReloadPlugin {
        url: "file:probe/plugin.kdl".into(),
        configuration: None,
        configuration_json: None,
    });
    assert_eq!(code, 0, "{output}");
    yinz.wait_until("fallback plugin reloaded", |grid| {
        grid.contains("fallback version two")
    });
    let (code, focused_pane) = yinz.run_cli_action_reporting(launch());
    assert_eq!(code, 0, "{focused_pane}");
    assert_eq!(focused_pane.trim(), original_pane.trim());
    let (code, output) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(code, 0, "{output}");
    let panes: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
    assert_eq!(
        panes
            .iter()
            .filter(|pane| {
                pane["plugin_url"]
                    .as_str()
                    .is_some_and(|url| url.starts_with("file:"))
            })
            .count(),
        1,
        "{output}"
    );
    yinz.quit();
}

#[test]
fn background_palette_permission_lifecycle() {
    use yinz_types::cli::{PluginOperation as Op, PluginState};
    const TOGGLE: &[u8] = b"\x1b[112;7u";
    for shared in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let plugin = yinz_test_support::stage_sdk_peer(directory.path(), "palette-version", "")
            .join("plugin.kdl");
        let install = |version: &str| {
            let source = if version == "broken" {
                "runner \"exec\"\ncommand \"./peer\" \"marker\" \"fail:palette replacement\"\n"
                    .into()
            } else {
                let grant = if version == "denied" {
                    ""
                } else {
                    r#" "ReadApplicationState""#
                };
                format!(
                    r#"runner "exec"
command "./peer" "palette-version" "{version}"
permissions "ReadCliPipes"{grant}
"#
                )
            };
            fs::write(&plugin, source).unwrap();
        };
        install("denied");
        let configuration =
            std::collections::BTreeMap::from([("shared".into(), shared.to_string())]);
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(directory.path().to_owned())
            .with_config("load_plugins clear-defaults=true {}")
            .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
            .start();
        let terminal = yinz.expect_pty_spawn();
        terminal.output(b"TERMINAL AVAILABLE\r\n");
        yinz.wait_until("initial terminal", |grid| {
            grid.contains("TERMINAL AVAILABLE")
        });
        let other = yinz.attach_client(TERMINAL_SIZE);
        other.wait_until("peer terminal", |grid| grid.contains("TERMINAL AVAILABLE"));
        let started = lifecycle(&yinz, Op::Start, &plugin, Some(configuration.clone()));
        let id = started.plugins[0].id;
        assert_eq!(lifecycle(&yinz, Op::Start, &plugin, None).plugins[0].id, id);
        wait_for_plugin_state(&yinz, &plugin, PluginState::Running);
        yinz.send_stdin(TOGGLE);
        yinz.send_stdin(b"zzbgpermissionaction");
        yinz.wait_until("denied provider is absent", |grid| {
            grid.contains("No matches")
        });
        yinz.send_stdin(TOGGLE);
        assert!(other.snapshot().contains("TERMINAL AVAILABLE"));
        assert!(!other.snapshot().contains("Plugin permissions"));
        install("first");
        assert_eq!(
            lifecycle(&yinz, Op::Reload, &plugin, None).plugins[0].id,
            id
        );
        let status = wait_for_plugin_state(&yinz, &plugin, PluginState::Running);
        assert_eq!(status.shared, shared);
        assert_eq!(status.clients.len(), if shared { 1 } else { 2 });

        for version in ["first", "second"] {
            if version == "second" {
                install(version);
                assert_eq!(
                    lifecycle(&yinz, Op::Reload, &plugin, None).plugins[0].id,
                    id
                );
            }
            yinz.send_stdin(TOGGLE);
            yinz.send_stdin(b"zzbgpermissionaction");
            let label = format!("zzbgpermissionaction {version}");
            yinz.wait_until("exactly one current provider", |grid| {
                grid.to_string().matches(&label).count() == 1
                    && (version == "first" || !grid.contains("zzbgpermissionaction first"))
            });
            yinz.send_stdin(TOGGLE);
            let mut pipe =
                yinz_cli::projects::pipe_action("background-version", serde_json::Value::Null);
            if let yinz_types::input::actions::Action::CliPipe {
                plugin: target,
                configuration: config,
                ..
            } = &mut pipe
            {
                *target = Some(format!("file:{}", plugin.display()));
                *config = Some(configuration.clone());
            }
            let (code, output) = yinz.run_actions_reporting(vec![pipe]);
            assert_eq!(code, 0, "{output}");
            assert!(output.contains(version), "{output}");
        }
        // A broken replacement stays inspectable and can recover with the same ID.
        install("broken");
        lifecycle(&yinz, Op::Reload, &plugin, None);
        assert!(wait_for_plugin_state(&yinz, &plugin, PluginState::Failed)
            .latest_error
            .is_some());
        install("recovered");
        assert_eq!(
            lifecycle(&yinz, Op::Reload, &plugin, None).plugins[0].id,
            id
        );
        wait_for_plugin_state(&yinz, &plugin, PluginState::Running);
        let (code, output) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: true,
            all: true,
            json: true,
        });
        assert_eq!(code, 0, "{output}");
        let panes: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
        assert_eq!(
            panes
                .iter()
                .filter(|pane| pane["is_plugin"] == false)
                .count(),
            1,
            "{output}"
        );
        // The plugin declares no pane, so it runs headless and has no pane record at all.
        assert!(
            !panes.iter().any(|pane| pane["is_plugin"] == true
                && (pane["id"] == id.get()
                    || pane["plugin_url"]
                        .as_str()
                        .is_some_and(|url| url.ends_with("palette-version/plugin.kdl")))),
            "{output}"
        );
        // Source removal must not make the loaded identity unaddressable.
        fs::remove_file(&plugin).unwrap();
        let target: std::path::PathBuf = format!("plugin_{}", id.get()).into();
        assert_eq!(
            lifecycle(&yinz, Op::Stop, &target, None).plugins[0].state,
            PluginState::Stopped
        );
        assert!(lifecycle(&yinz, Op::Inspect, &target, None)
            .plugins
            .is_empty());
        yinz.send_stdin(TOGGLE);
        yinz.send_stdin(b"zzbgpermissionaction");
        yinz.wait_until("stop unregisters provider", |grid| {
            grid.contains("No matches")
        });
        yinz.send_stdin(TOGGLE);
        yinz.send_stdin(b"terminal input");
        terminal.wait_for_stdin("focus remains on terminal", |bytes| {
            bytes.ends_with(b"terminal input")
        });
        other.quit();
        yinz.quit();
    }
}

#[test]
fn background_live_configuration_reconciles_and_preserves_explicit_launches() {
    use yinz_types::cli::PluginOperation as Op;
    let directory = tempfile::tempdir().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(directory.path(), "idle", "").join("plugin.kdl");
    let data = directory.path().join("data");
    let stale = data.join("plugins/builtins/agent-opencode.scm");
    fs::create_dir_all(stale.parent().unwrap()).unwrap();
    fs::write(&stale,r#"(define (load config) (yinz-agent-register-provider (hash "kind" "opencode" "executable" "opencode")))"#).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(data)
        .with_config_dir(directory.path().to_owned())
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let _terminal = yinz.expect_pty_spawn();
    assert!(!lifecycle(&yinz, Op::List, &plugin, None)
        .plugins
        .iter()
        .any(|p| p.location == "yinz:agent-opencode"));
    let configure = |kdl: String| {
        let (code, output) = yinz.run_cli_action_reporting(CliAction::Reconfigure {
            kdl: Some(kdl),
            file: None,
            write: false,
        });
        assert_eq!(code, 0, "{output}");
    };
    let fragment = format!(
        "load_plugins {{ \"file:{}\" {{ shared true; }}; }}",
        plugin.display()
    );
    configure(fragment.clone());
    let id = lifecycle(&yinz, Op::Inspect, &plugin, None).plugins[0].id;
    configure(fragment.clone());
    assert_eq!(
        lifecycle(&yinz, Op::Inspect, &plugin, None).plugins[0].id,
        id
    );
    lifecycle(&yinz, Op::Stop, &plugin, None);
    configure(fragment.clone());
    assert!(lifecycle(&yinz, Op::Inspect, &plugin, None)
        .plugins
        .is_empty());
    configure("load_plugins clear-defaults=true {}".into());
    configure(fragment.clone());
    assert_ne!(
        lifecycle(&yinz, Op::Inspect, &plugin, None).plugins[0].id,
        id
    );
    configure("load_plugins clear-defaults=true {}".into());
    assert!(lifecycle(&yinz, Op::Inspect, &plugin, None)
        .plugins
        .is_empty());
    configure(fragment);
    let id = lifecycle(&yinz, Op::Start, &plugin, None).plugins[0].id;
    configure("load_plugins clear-defaults=true {}".into());
    assert_eq!(
        lifecycle(&yinz, Op::Inspect, &plugin, None).plugins[0].id,
        id
    );
    assert!(!lifecycle(&yinz, Op::List, &plugin, None)
        .plugins
        .iter()
        .any(|plugin| plugin.location == "yinz:agent-opencode"));
    std::fs::write(directory.path().join("config.d"), "not a directory").unwrap();
    let (code, error) = yinz.run_cli_action_reporting(CliAction::Reconfigure {
        kdl: Some("mouse_mode false".into()),
        file: None,
        write: true,
    });
    assert_ne!(code, 0, "persistence failure must reach the CLI: {error}");
    assert!(!error.trim().is_empty());
    yinz.quit();
}

#[test]
fn optional_providers_do_not_block_startup_and_can_register_later() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing/plugin.kdl");
    let failed =
        yinz_test_support::stage_sdk_peer(directory.path(), "failed", "").join("plugin.kdl");
    fs::write(
        &failed,
        "runner \"exec\"\ncommand \"./peer\" \"marker\" \"fail:optional provider failed\"\n",
    )
    .unwrap();
    let unregistered = yinz_test_support::stage_sdk_peer(directory.path(), "idle", "");
    let late = yinz_test_support::stage_sdk_peer(
        directory.path(),
        "late",
        "pane\npermissions \"RunCommands\"",
    );
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config(&format!(
            "load_plugins clear-defaults=true {{ \"file:{}\"; \"file:{}\"; \"file:{}\"; }}",
            missing.display(),
            failed.display(),
            unregistered.display(),
        ))
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane {{ plugin location=\"file:{}\" {{ shared true; }}; }}; }}",
            late.display()
        )))
        .start();
    yinz.wait_until("session starts without provider registration", |grid| {
        grid.contains("session ready before optional provider")
    });
    let failure = wait_for_plugin_state(&yinz, &failed, yinz_types::cli::PluginState::Failed);
    assert!(
        failure
            .latest_error
            .as_deref()
            .is_some_and(|error| error.contains("optional provider failed")),
        "{failure:?}"
    );
    wait_for_plugin_state(&yinz, &unregistered, yinz_types::cli::PluginState::Running);
    yinz.send_stdin(b"r");
    yinz.wait_until("provider registration refreshes the consumer", |grid| {
        grid.contains("late provider available")
    });
    yinz.quit();
}

#[test]
fn configured_overlay_tabs_launch_from_plugins_and_keep_permission_failures_in_their_slot() {
    let directory = tempfile::tempdir().unwrap();
    let launcher = action_pane(
        directory.path(),
        "launcher",
        "OVERLAY LAUNCHER READY",
        r#"permissions "OpenTerminalsOrPlugins""#,
    );
    let content = action_pane(directory.path(), "content", "OVERLAY CONTENT READY", "");
    let denied = action_pane(directory.path(), "denied", "denied", "");
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config(&format!(
            r#"
load_plugins clear-defaults=true {{}}
plugins {{
    launcher location="file:{}"
    content location="file:{}"
    denied location="file:{}"
}}
overlay_tab_plugins {{ launcher label="Launch"; content label="Content"; denied label="Denied"; }}
"#,
            launcher.display(),
            content.display(),
            denied.display()
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"TERMINAL READY\r\n");
    yinz.wait_until("terminal ready", |grid| grid.contains("TERMINAL READY"));
    let launch = |alias: &str| CliAction::LaunchOrFocusPlugin {
        floating: false,
        in_place: false,
        close_replaced_pane: false,
        move_to_focused_tab: false,
        url: alias.into(),
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        tab_id: None,
    };
    let (code, original) = yinz.run_cli_action_reporting(launch("content"));
    assert_eq!(code, 0, "{original}");
    yinz.wait_until("cold launch selects the second custom tab", |grid| {
        grid.contains("OVERLAY CONTENT READY")
            && grid.contains("Launch")
            && grid.contains("Content")
    });
    let (code, lazy) = yinz.run_cli_action_reporting(launch("launcher"));
    assert_eq!(code, 0, "{lazy}");
    assert_ne!(
        original.trim(),
        lazy.trim(),
        "lazy launch returns its own plugin ID"
    );
    yinz.wait_until("launcher is ready", |grid| {
        grid.contains("OVERLAY LAUNCHER READY")
    });
    let (code, focused_launcher) = yinz.run_cli_action_reporting(launch("launcher"));
    assert_eq!(code, 0, "{focused_launcher}");
    assert_eq!(lazy.trim(), focused_launcher.trim());
    yinz.send_stdin(b"x");
    yinz.wait_until("a plugin launch selects its sibling", |grid| {
        grid.contains("OVERLAY CONTENT READY")
    });
    let (code, focused) = yinz.run_cli_action_reporting(launch("content"));
    assert_eq!(code, 0, "{focused}");
    assert_eq!(original.trim(), focused.trim());
    let (code, refused) = yinz.run_cli_action_reporting(launch("denied"));
    assert_eq!(code, 0, "{refused}");
    assert_ne!(refused.trim(), original.trim());
    assert_ne!(refused.trim(), lazy.trim());
    yinz.wait_until("permission denial stays inside the group", |grid| {
        grid.contains("OVERLAY DENIED") && grid.contains("Content")
    });
    yinz.run_cli_action(launch("content"));
    yinz.wait_until("denial leaves other tabs usable", |grid| {
        grid.contains("OVERLAY CONTENT READY")
    });
    yinz.quit();
}

#[test]
fn a_plugin_closes_a_terminal_and_its_process_ends() {
    let directory = tempfile::tempdir().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(directory.path(), "closer", "");
    fs::write(
        plugin.join("plugin.kdl"),
        r#"runner "exec"
command "./peer" "key-action" "opener" "{\"CloseTerminalPane\":0}"
pane
permissions "ChangeApplicationState"
"#,
    )
    .unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane; pane focus=true {{ plugin location=\"file:{}\"; }}; }}",
            plugin.display()
        )))
        .start();
    let terminal = yinz.expect_pty_spawn();
    assert_eq!(
        terminal.terminal_id(),
        yinz_types::internal_ids::TerminalId::new(0),
        "the manifest names this terminal"
    );
    terminal.output(b"TERMINAL READY\r\n");
    yinz.wait_until("both panes are ready", |grid| {
        grid.contains("opener") && grid.contains("TERMINAL READY")
    });
    assert!(!terminal.is_exited());

    yinz.send_stdin(b"x");

    terminal.wait_for_exit();
    yinz.wait_until("only the plugin pane remains", |grid| {
        grid.contains("opener") && !grid.contains("TERMINAL READY")
    });
    yinz.quit();
}

#[test]
fn a_guarded_terminal_survives_a_plugins_close() {
    let directory = tempfile::tempdir().unwrap();
    let pane = |name: &str, mode: &str| {
        let plugin = yinz_test_support::stage_sdk_peer(directory.path(), name, "");
        fs::write(
            plugin.join("plugin.kdl"),
            format!(
                r#"runner "exec"
command "./peer" "{mode}"
pane
permissions "ReadApplicationState" "ChangeApplicationState"
"#
            ),
        )
        .unwrap();
        plugin.display().to_string()
    };
    let guard = pane("guard", "close-guard");
    let closer = pane("closer", "guarded-closer");
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            r#"layout {{ pane; pane {{ plugin location="file:{guard}"; }}; pane focus=true {{ plugin location="file:{closer}"; }}; }}"#
        )))
        .start();
    let terminal = yinz.expect_pty_spawn();
    assert_eq!(
        terminal.terminal_id(),
        yinz_types::internal_ids::TerminalId::new(0),
        "the peers name this terminal"
    );
    terminal.output(b"TERMINAL READY\r\n");
    yinz.wait_until("the guard is set and the closer is ready", |grid| {
        grid.contains("GUARD SET")
            && grid.contains("CLOSER READY")
            && grid.contains("TERMINAL READY")
    });

    yinz.send_stdin(b"x");

    // Both host calls wait for the screen's answer, so both closes were handled by now.
    yinz.wait_until("both closes were answered", |grid| {
        grid.contains("CLOSES ANSWERED")
    });
    // The reason is drawn for a second only, so look for it in everything received.
    yinz.wait_until_raw_output("the reason is drawn on the frame", |bytes| {
        String::from_utf8_lossy(bytes).contains("Still working (plugin_")
    });
    assert!(!terminal.is_exited());
    yinz.wait_until("the terminal is still shown", |grid| {
        grid.contains("TERMINAL READY")
    });
    yinz.quit();
}

/// The close key has no caller to answer, so its refusal has to be visible without a title too.
#[test]
fn a_guarded_terminal_without_a_title_explains_a_refused_close_key() {
    for no_ui_fullscreen in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let guard = yinz_test_support::stage_sdk_peer(directory.path(), "guard", "");
        fs::write(
            guard.join("plugin.kdl"),
            r#"runner "exec"
command "./peer" "close-guard"
pane
permissions "ReadApplicationState" "ChangeApplicationState"
"#,
        )
        .unwrap();
        let style = if no_ui_fullscreen { "titles" } else { "none" };
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(directory.path().to_owned())
            .with_config(&format!(
                r#"load_plugins clear-defaults=true {{}}
pane_frame_style "{style}"
keybinds {{
    shared {{
        bind "F1" {{ CloseFocus; }}
        bind "F2" {{ ToggleFocusNoUiFullscreen; }}
    }}
}}"#
            ))
            .with_layout(LayoutInfo::Stringified(format!(
                r#"layout {{ pane focus=true; pane {{ plugin location="file:{}"; }}; }}"#,
                guard.display()
            )))
            .start();
        let terminal = yinz.expect_pty_spawn();
        terminal.output(b"TERMINAL READY\r\n");
        yinz.wait_until("the guard is set", |grid| {
            grid.contains("GUARD SET") && grid.contains("TERMINAL READY")
        });
        if no_ui_fullscreen {
            yinz.send_stdin(b"\x1bOQ");
            yinz.wait_until("the terminal covers the screen", |grid| {
                !grid.contains("GUARD SET") && grid.contains("TERMINAL READY")
            });
        }

        yinz.send_stdin(b"\x1bOP");

        yinz.wait_until("the reason is notified", |grid| {
            grid.contains("Still working (plugin_")
        });
        assert!(!terminal.is_exited());
        yinz.quit();
    }
}

/// The staged example guards a pane while its agent is busy, again after a reload, and not once
/// it is stopped. It logs a guard only after the host queued it for the screen, so a close that
/// follows the log line meets the guard.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn external_fixture_busy_agent_guard() {
    use yinz_types::cli::{PluginOperation, PluginState};
    let directory = tempfile::tempdir().unwrap();
    let plugin =
        yinz_integration_tests::test_env::stage_example(directory.path(), "busy-agent-guard");
    // The third pane keeps the session open once the other two are closed.
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            r#"load_plugins clear-defaults=true {{ "file:{}" {{ shared true; }}; }}"#,
            plugin.display()
        ))
        .with_layout(LayoutInfo::Stringified(
            "layout { pane; pane; pane; }".to_owned(),
        ))
        .start();
    let first = yinz.expect_pty_spawn();
    let second = yinz.expect_pty_spawn();
    let _survivor = yinz.expect_pty_spawn();
    let shared = std::collections::BTreeMap::from([("shared".to_owned(), "true".to_owned())]);
    let running = || {
        wait_for_status(PluginState::Running, || {
            lifecycle(
                &yinz,
                PluginOperation::Inspect,
                &plugin,
                Some(shared.clone()),
            )
        })
    };
    let id = running().id;
    let target = format!("plugin_{id}");
    let refusal = format!("Agent is still working ({target})");

    let report = |pane: &str, state: &str| {
        let (code, output) = yinz.run_cli_action_reporting(CliAction::AgentReport {
            pane_id: Some(pane.to_owned()),
            kind: Some("codex".to_owned()),
            state: Some(state.to_owned()),
            detail: None,
            cwd: None,
            hook_json: false,
            clear: false,
            run_id: None,
        });
        assert_eq!(code, 0, "{output}");
    };
    let close = |pane: &str| {
        yinz.run_cli_action_reporting(CliAction::ClosePane {
            pane_ref: None,
            pane_id: Some(pane.to_owned()),
        })
    };
    let assert_refused = |(code, output): (i32, String)| {
        assert_eq!(code, 2, "{output}");
        assert!(output.contains(&refusal), "{output}");
    };
    // The log keeps the lines of earlier generations, so wait for a number of them.
    let wait_for_log = |line: &str, count: usize| {
        let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
        loop {
            let output =
                manifest_command(&yinz, &["plugins", "log", &target, "--lines", "1000"]).stdout;
            let log = String::from_utf8(output).unwrap();
            // The log format ends every line with a space.
            let logged = log.lines().filter(|l| l.trim_end().ends_with(line));
            if logged.count() >= count {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "waiting for {count} of {line:?}: {log}"
            );
            std::thread::yield_now();
        }
    };

    let pane = format!("terminal_{}", first.terminal_id());
    report(&pane, "busy");
    wait_for_log(&format!("Guarding {pane}"), 1);
    assert_refused(close(&pane));
    assert!(!first.is_exited());
    report(&pane, "idle");
    wait_for_log(&format!("Stopped guarding {pane}"), 1);
    let (code, output) = close(&pane);
    assert_eq!(code, 0, "{output}");
    first.wait_for_exit();

    let pane = format!("terminal_{}", second.terminal_id());
    let guarding = format!("Guarding {pane}");
    report(&pane, "busy");
    wait_for_log(&guarding, 1);
    manifest_cli(&yinz, "reload", &target, id);
    // The old instance's guards are gone before its replacement can write this.
    wait_for_log(&guarding, 2);
    assert_eq!(running().id, id);
    assert_refused(close(&pane));
    assert!(!second.is_exited());

    assert_eq!(
        manifest_cli(&yinz, "stop", &target, id),
        PluginState::Stopped
    );
    // The stop reply is not ordered after the screen drops the guards. A refused close changes
    // nothing, so asking again is safe.
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let (code, output) = close(&pane);
        if code == 0 {
            break;
        }
        assert_refused((code, output));
        assert!(
            std::time::Instant::now() < deadline,
            "the stopped plugin still guards {pane}"
        );
        std::thread::yield_now();
    }
    second.wait_for_exit();
    yinz.quit();
}

/// The staged example arranges a tab once for each change of its groups, for two clients too, and
/// costs a running program at most two size changes when a shell opens.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn external_fixture_agent_stack() {
    // The manifest reports the closed members of a stack differently in the two modes.
    for stacked_pane_list in [true, false] {
        check_agent_stack(stacked_pane_list);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_agent_stack(stacked_pane_list: bool) {
    use yinz_integration_tests::{keys, FakePtyHandle, GridSnapshot};
    use yinz_types::cli::{PluginOperation, PluginState};
    let directory = tempfile::tempdir().unwrap();
    let plugin = yinz_integration_tests::test_env::stage_example(directory.path(), "agent-stack");
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            r#"stacked_pane_list {stacked_pane_list}
load_plugins clear-defaults=true {{ "file:{}" {{ shared true; }}; }}"#,
            plugin.display()
        ))
        .with_layout(LayoutInfo::Stringified(
            r#"layout {
    pane size=1 borderless=true { plugin location="tab-bar"; }
    pane
    pane size=1 borderless=true { plugin location="status-bar"; }
}"#
            .to_owned(),
        ))
        .start();
    let instances = || {
        lifecycle(
            &yinz,
            PluginOperation::Inspect,
            &plugin,
            Some([("shared".to_owned(), "true".to_owned())].into()),
        )
    };
    let target = format!(
        "plugin_{}",
        wait_for_status(PluginState::Running, instances).id
    );
    let arrangements = || {
        let output =
            manifest_command(&yinz, &["plugins", "log", &target, "--lines", "1000"]).stdout;
        let log = String::from_utf8(output).unwrap();
        // The log format ends every line with a space.
        log.lines()
            .filter_map(|line| Some(line[line.find("Arranged ")?..].trim_end().to_owned()))
            .collect::<Vec<_>>()
    };
    let pane_infos = || {
        let (code, json) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: true,
            all: true,
            json: true,
        });
        assert_eq!(code, 0, "{json}");
        let panes: yinz_types::data::ListPanesResponse = serde_json::from_str(&json).unwrap();
        panes.into_iter().map(|pane| pane.pane_info)
    };
    let name = |pane: &FakePtyHandle| format!("terminal_{}", pane.terminal_id());
    let markers = std::cell::Cell::new(0);
    // Wait until the plugin's latest arrangement is the expected one and every resize it caused
    // has reached the programs.
    //
    // The log line shows that the host accepted the command. The ListPanes reply follows the
    // screen's request to apply that command's resizes. The marker then passes through the same
    // PTY writer queue behind them. Comparing sizes would not do: a pane that native placement
    // shrinks and the arrangement restores has its final size before either resize is applied.
    let settle = |shells: &[&FakePtyHandle], agents: &[&FakePtyHandle]| {
        let line = format!(
            "Arranged {} panes beside {} agents",
            shells.len(),
            agents.len()
        );
        let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
        while arrangements().last() != Some(&line) {
            assert!(
                std::time::Instant::now() < deadline,
                "waiting for {line:?}: {:?}",
                arrangements()
            );
            std::thread::yield_now();
        }
        let is_arranged = |panes: &[yinz_types::data::PaneInfo]| {
            let in_place = |handle: &FakePtyHandle, x: usize, columns: usize| {
                panes.iter().any(|pane| {
                    let outer = pane.geometry.outer;
                    pane.id.to_string() == name(handle)
                        && (pane.focus.is_suppressed
                            || (outer.x.get(), outer.columns.get()) == (x, columns))
                })
            };
            shells.iter().all(|shell| in_place(shell, 0, 80))
                && agents.iter().all(|agent| in_place(agent, 80, 40))
        };
        loop {
            let panes: Vec<_> = pane_infos().collect();
            if is_arranged(&panes) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "waiting for the geometry of {line:?}: {panes:?}"
            );
            std::thread::yield_now();
        }
        markers.set(markers.get() + 1);
        let marker = format!("<settled {}>", markers.get());
        let (code, output) = yinz.run_cli_action_reporting(CliAction::WriteChars {
            chars: marker.clone(),
            pane_id: Some(name(shells[0])),
        });
        assert_eq!(code, 0, "{output}");
        shells[0].wait_for_stdin("the resizes are applied", |stdin| {
            stdin
                .windows(marker.len())
                .any(|window| window == marker.as_bytes())
        });
    };
    let open_shell = || {
        yinz.send_stdin(&keys::ctrl('p'));
        yinz.send_stdin(&keys::key('n'));
        yinz.expect_pty_spawn()
    };
    let start_agent = |pane: &FakePtyHandle| {
        let (code, output) = yinz.run_cli_action_reporting(CliAction::AgentReport {
            pane_id: Some(name(pane)),
            kind: Some("codex".to_owned()),
            state: Some("idle".to_owned()),
            detail: None,
            cwd: None,
            hook_json: false,
            clear: false,
            run_id: None,
        });
        assert_eq!(code, 0, "{output}");
    };

    let shell = yinz.expect_pty_spawn();
    shell.output(b"LEFT");
    yinz.wait_until("the shell is ready", |grid| {
        grid.contains("LEFT") && grid.status_bar_appears()
    });
    let first_agent = open_shell();
    first_agent.output(b"RIGHT");
    start_agent(&first_agent);
    settle(&[&shell], &[&first_agent]);

    let sizes = [shell.size_history(), first_agent.size_history()];
    let side_by_side = |grid: &GridSnapshot| {
        let column = |marker: &str| {
            grid.lines().iter().find_map(|line| {
                let before = &line[..line.find(marker)?];
                Some(before.chars().count())
            })
        };
        column("LEFT").is_some_and(|x| x < 80) && column("RIGHT").is_some_and(|x| x >= 80)
    };
    yinz.wait_until("the first client shows the arrangement", side_by_side);
    let second_client = yinz.attach_client(TERMINAL_SIZE);
    second_client.wait_until("the second client shows the arrangement", side_by_side);
    settle(&[&shell], &[&first_agent]);
    let plugins = instances().plugins;
    assert_eq!(plugins.len(), 1, "{plugins:?}");
    assert_eq!(plugins[0].state, PluginState::Running);
    assert_eq!(
        [shell.size_history(), first_agent.size_history()],
        sizes,
        "attaching a client of the same size resizes nothing"
    );

    // Native placement may resize a program once, and the arrangement once more.
    let second_agent = open_shell();
    settle(&[&shell, &second_agent], &[&first_agent]);
    for (pane, before) in [&shell, &first_agent].into_iter().zip(&sizes) {
        let history = pane.size_history();
        assert!(
            history.len() <= before.len() + 2,
            "{} was resized more than twice, from {:?}: {:?}",
            name(pane),
            before.last(),
            &history[before.len()..]
        );
    }

    start_agent(&second_agent);
    settle(&[&shell], &[&first_agent, &second_agent]);
    // Opening the other member of the stack changes the manifest, but not the groups.
    for agent in [&first_agent, &second_agent] {
        yinz.run_cli_action(CliAction::FocusPaneId {
            pane_id: name(agent),
        });
        let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
        while !pane_infos().any(|pane| {
            pane.id.to_string() == name(agent) && pane.focus.is_focused && !pane.focus.is_suppressed
        }) {
            assert!(
                std::time::Instant::now() < deadline,
                "waiting for the focus of {}",
                name(agent)
            );
            std::thread::yield_now();
        }
    }

    // A loop or a second instance would have logged more lines before this last change.
    let last_shell = open_shell();
    settle(&[&shell, &last_shell], &[&first_agent, &second_agent]);
    assert_eq!(
        arrangements(),
        [
            "Arranged 1 panes beside 1 agents",
            "Arranged 2 panes beside 1 agents",
            "Arranged 1 panes beside 2 agents",
            "Arranged 2 panes beside 2 agents",
        ]
    );
    second_client.quit();
    yinz.quit();
}

#[path = "unit/manifest_plugins/client_timezone.rs"]
mod client_timezone;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn write_manifest_pane(root: &std::path::Path, label: &str) {
    fs::write(
        root.join("plugin.kdl"),
        format!(
            r#"runner "exec"
command "./peer" "manifest-pane" "{label}"
pane
permissions "ReadApplicationState"
"#
        ),
    )
    .unwrap()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn manifest_cli(
    session: &yinz_integration_tests::TestSession,
    operation: &str,
    target: &str,
    id: yinz_types::internal_ids::PluginId,
) -> yinz_types::cli::PluginState {
    use yinz_types::cli::PluginResponse;
    let output = manifest_command(session, &["plugins", operation, target, "--json"]);
    let response: PluginResponse =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}: {output:?}"));
    assert_eq!(response.plugins.len(), 1, "{output:?}");
    assert_eq!(response.plugins[0].id, id, "{output:?}");
    response.plugins[0].state
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn manifest_command(
    session: &yinz_integration_tests::TestSession,
    args: &[&str],
) -> std::process::Output {
    use std::process::{Command, Stdio};
    let mut child = Command::new(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap())
        .args(["--session", session.session_name()])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            panic!("{args:?} timed out: {:?}", child.wait_with_output());
        }
        std::thread::yield_now();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    output
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_build_session_in_place_keeps_original_target() {
    use yinz_types::cli::PluginState;
    use yinz_types::internal_ids::TerminalId;
    for (message, remove_target) in [(false, false), (false, true), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::copy(
            std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
            root.join("peer"),
        )
        .unwrap();
        let action = if message {
            fs::write(
                root.join("plugin.kdl"),
                r#"runner "exec"
command "./peer" "manifest-pipe" "BUILT"
pane
permissions "ReadApplicationState"
"#,
            )
            .unwrap();
            format!(
                r#"MessagePlugin "file:{}" {{ name "refresh"; payload "queued"; in_place true; }}"#,
                root.display()
            )
        } else {
            write_manifest_pane(&root, "BUILT");
            format!(
                r#"LaunchPlugin "file:{}" {{ in_place true; close_replaced_pane true; }}"#,
                root.display()
            )
        };
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .open(root.join("plugin.kdl"))
                .unwrap(),
            "build \"./make\""
        )
        .unwrap();
        yinz_test_support::write_manifest_build(&root, "wait_for_file release");
        let mut session = TestRunner::new(TERMINAL_SIZE)
            .with_config(&format!(
                r#"
load_plugins clear-defaults=true {{}}
keybinds {{
    normal {{
        bind "Ctrl d" {{ {action}; }}
        bind "Ctrl e" {{ FocusNextPane; }}
    }}
}}
"#
            ))
            .with_layout(LayoutInfo::Stringified(
                "layout { pane focus=true; pane; }".into(),
            ))
            .start();
        let first = session.expect_pty_spawn_for(TerminalId::new(0));
        let second = session.expect_pty_spawn_for(TerminalId::new(1));
        first.output(b"ORIGINAL\r\n");
        second.output(b"SURVIVOR\r\n");
        session.wait_until("both terminals", |s| {
            s.contains("ORIGINAL") && s.contains("SURVIVOR")
        });
        session.send_stdin(b"a");
        first.wait_for_stdin("initial focus", |b| b.contains(&b'a'));
        session.send_stdin(b"\x04");
        let mut pending = wait_for_plugin_state(&session, &root, PluginState::Loading);
        if !message {
            let target = format!("plugin_{}", pending.id);
            session.wait_until("queued keyboard launch and cancellation command", |s| {
                s.contains(&format!("Build queued for {target}"))
                    && s.contains(&format!("yinz plugins stop {target}"))
            });
            if !remove_target {
                manifest_command(&session, &["plugins", "stop", &target]);
                session.wait_until("cancelled build leaves both terminals intact", |s| {
                    !s.contains("Build queued") && s.contains("ORIGINAL") && s.contains("SURVIVOR")
                });
                assert!(!first.is_exited());
                session.send_stdin(b"\x04");
                pending = wait_for_plugin_state(&session, &root, PluginState::Loading);
                assert_ne!(target, format!("plugin_{}", pending.id));
            }
        }
        session.send_stdin(b"\x05");
        session.send_stdin(b"b");
        second.wait_for_stdin("changed focus during build", |b| b.contains(&b'b'));
        if remove_target {
            first.exit(Some(0));
            session.wait_until("original target closed", |s| {
                !s.contains("ORIGINAL") && s.contains("SURVIVOR")
            });
        }
        fs::write(root.join("release"), "").unwrap();
        if remove_target {
            session.wait_until("placement declined", |s| {
                s.contains(&format!("Cannot open plugin_{}", pending.id))
            });
        } else {
            let frame = if message {
                "size BUILT;queued"
            } else {
                "size BUILT;"
            };
            session.wait_until("only original replaced", |s| {
                s.contains(frame) && s.contains("SURVIVOR") && !s.contains("ORIGINAL")
            });
        }
        let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
        while (!message && !first.is_exited())
            || (remove_target
                && !lifecycle(
                    &session,
                    yinz_types::cli::PluginOperation::Inspect,
                    &root,
                    None,
                )
                .plugins
                .is_empty())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "replacement did not settle"
            );
            std::thread::yield_now();
        }
        if message && !remove_target {
            // MessagePlugin suppresses the original pane instead of closing it.
            assert!(!first.is_exited());
            let calls = fs::read_to_string(root.join("calls")).unwrap();
            assert_eq!(calls.lines().filter(|line| *line == "pipe").count(), 1);
        }
        assert!(!second.is_exited());
        session.quit();
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_build_session_foreground_acknowledges_before_headless_or_failure() {
    use yinz_types::cli::PluginState;
    let dir = tempfile::tempdir().unwrap();
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    session.expect_pty_spawn().output(b"READY\r\n");
    session.wait_until("terminal ready", |s| s.contains("READY"));
    for fail in [false, true] {
        let root = dir
            .path()
            .canonicalize()
            .unwrap()
            .join(format!("headless-{fail}"));
        fs::create_dir(&root).unwrap();
        fs::copy(
            std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
            root.join("peer"),
        )
        .unwrap();
        fs::write(
            root.join("plugin.kdl"),
            r#"runner "exec"
command "./peer" "manifest-pipe" "headless"
build "./make"
permissions "ReadApplicationState"
"#,
        )
        .unwrap();
        let exit = if fail { 38 } else { 0 };
        yinz_test_support::write_manifest_build(
            &root,
            &format!("wait_for_file release\nexit {exit}"),
        );
        let output = manifest_command(
            &session,
            &["plugin", "--", &format!("file:{}", root.display())],
        );
        let pending = wait_for_plugin_state(&session, &root, PluginState::Loading);
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            format!("plugin_{}", pending.id)
        );
        assert_eq!(pending.pane, None);
        fs::write(root.join("release"), "").unwrap();
        let state = if fail {
            PluginState::Failed
        } else {
            PluginState::Running
        };
        let settled = wait_for_plugin_state(&session, &root, state);
        assert_eq!(settled.id, pending.id);
        if fail {
            assert!(settled.latest_error.unwrap().contains("38"));
        } else {
            assert_eq!(settled.pane, Some(false));
        }
    }
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_runner_session_crash_releases_terminal_input() {
    use yinz_types::cli::{PluginOperation, PluginState};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::copy(
        std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
        root.join("peer"),
    )
    .unwrap();
    fs::write(
        root.join("plugin.kdl"),
        r#"runner "exec"
command "./peer" "manifest-key-crash" "headless"
permissions "InterceptInput"
"#,
    )
    .unwrap();
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let terminal = session.expect_pty_spawn();
    terminal.output(b"READY\r\n");
    session.wait_until("terminal ready", |s| s.contains("READY"));
    lifecycle(&session, PluginOperation::Start, &root, None);
    let id = wait_for_plugin_state(&session, &root, PluginState::Running).id;
    // Only delivery of an intercepted key makes this runner exit.
    session.send_stdin(b"x");
    assert_eq!(
        wait_for_plugin_state(&session, &root, PluginState::Failed).id,
        id
    );
    session.send_stdin(b"y");
    terminal.wait_for_stdin("first key after the crash reaches the shell", |bytes| {
        bytes.ends_with(b"y")
    });
    session.quit();
}

/// Polls the running list until `ready` accepts it. Unloading reaches the screen asynchronously.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait_for_running_list(
    session: &yinz_integration_tests::TestSession,
    what: &str,
    ready: impl Fn(&yinz_types::cli::PluginResponse) -> bool,
) -> yinz_types::cli::PluginResponse {
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let list = yinz_client::store_client::plugin_request(
            &session.session_target(),
            yinz_types::cli::PluginRequest {
                operation: yinz_types::cli::PluginOperation::List,
                target: None,
                configuration: None,
                fallback: None,
                candidates: vec![],
                caller: None,
            },
        )
        .unwrap();
        if ready(&list) {
            return list;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "waiting for {what}: {list:?}"
        );
        std::thread::yield_now();
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn running_list_follows_registrations_through_reload_and_stop() {
    use yinz_types::cli::{PluginOperation, PluginResponse, PluginState};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::copy(
        std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
        root.join("peer"),
    )
    .unwrap();
    let write = |mode: &str, permission: &str| {
        fs::write(
            root.join("plugin.kdl"),
            format!(
                "runner \"exec\"\ncommand \"./peer\" {mode:?} \"headless\"\npermissions {permission:?}\n"
            ),
        )
        .unwrap();
    };
    write("manifest-key-crash", "InterceptInput");
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let terminal = session.expect_pty_spawn();
    terminal.output(b"READY\r\n");
    session.wait_until("terminal ready", |s| s.contains("READY"));
    lifecycle(&session, PluginOperation::Start, &root, None);
    let id = wait_for_plugin_state(&session, &root, PluginState::Running).id;

    // This mode exits on an intercepted key, so the test types none while it is loaded.
    // Every mode also subscribes to a few common events.
    let registered = |list: &PluginResponse, event: &str, permission: &str| {
        list.plugins.iter().any(|plugin| {
            plugin.id == id
                && plugin.state == PluginState::Running
                && plugin
                    .subscriptions
                    .iter()
                    .filter(|name| ["Hook", "InterceptedKeyPress"].contains(&name.as_str()))
                    .eq([event])
                && plugin.permissions == Some(vec![permission.to_owned()])
        })
    };
    let intercepts = |list: &PluginResponse| {
        let interceptors = list.key_interceptors.as_ref();
        interceptors.map(|clients| clients.values().any(|plugin| *plugin == id))
    };
    let intercepting = |list: &PluginResponse| {
        registered(list, "InterceptedKeyPress", "InterceptInput") && intercepts(list) == Some(true)
    };
    let list = wait_for_running_list(&session, "the interceptor", intercepting);
    assert_eq!(list.key_interceptors.unwrap().len(), 1);
    assert!(list.hooks.is_some());

    write("manifest-hook", "ReadApplicationState");
    lifecycle(&session, PluginOperation::Reload, &root, None);
    wait_for_running_list(&session, "only the new registrations", |list| {
        registered(list, "Hook", "ReadApplicationState") && intercepts(list) == Some(false)
    });

    write("manifest-key-crash", "InterceptInput");
    lifecycle(&session, PluginOperation::Reload, &root, None);
    wait_for_running_list(&session, "the interceptor again", intercepting);
    lifecycle(&session, PluginOperation::Stop, &root, None);
    wait_for_running_list(&session, "the plugin to be gone", |list| {
        list.plugins.iter().all(|plugin| plugin.id != id) && intercepts(list) == Some(false)
    });
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_runner_session() {
    use yinz_types::cli::{PluginOperation, PluginState};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::copy(
        std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
        root.join("peer"),
    )
    .unwrap();
    write_manifest_pane(&root, "ORIGINAL");
    let url = format!("file:{}", root.display());
    action_pane(&root, "companion", "Companion ready", "");
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            r#"layout {{
        pane {{plugin location="file:{}/companion/plugin.kdl";}}
        pane focus=true {{plugin location="{url}";}}
    }}"#,
            root.display()
        )))
        .start();
    session.wait_until("manifest first render", |s| {
        s.contains("size ORIGINAL;") && s.contains("Companion ready")
    });
    let id = wait_for_plugin_state(&session, &root, PluginState::Running).id;
    session.send_stdin(b"x");
    session.wait_until("manifest key update", |s| {
        s.contains("size ORIGINAL edited;")
    });
    let focus_layout = || {
        let (status, output) = session.run_cli_action_reporting(CliAction::LaunchOrFocusPlugin {
            floating: false,
            in_place: false,
            close_replaced_pane: false,
            move_to_focused_tab: false,
            url: format!("{url}/plugin.kdl"),
            configuration: None,
            configuration_json: None,
            skip_plugin_cache: false,
            tab_id: None,
        });
        assert_eq!(status, 0, "{output}");
        assert_eq!(output.trim(), format!("plugin_{id}"));
    };
    focus_layout();
    write_manifest_pane(&root, "REPLACEMENT");
    manifest_cli(&session, "reload", &url, id);
    session.wait_until("manifest reloaded", |s| {
        s.contains("size REPLACEMENT;") && !s.contains("ORIGINAL")
    });
    assert_eq!(
        wait_for_plugin_state(&session, &root, PluginState::Running).id,
        id
    );
    focus_layout();
    assert_eq!(
        manifest_cli(&session, "stop", &url, id),
        PluginState::Stopped
    );
    session.wait_until("manifest stopped", |s| {
        s.contains("Companion ready") && !s.contains("REPLACEMENT") && !s.contains("ORIGINAL")
    });
    assert!(lifecycle(&session, PluginOperation::Inspect, &root, None)
        .plugins
        .iter()
        .all(|p| p.id != id || p.state == PluginState::Stopped));
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_launch_or_focus_reuses_both_spellings() {
    check_manifest_focus(false);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_launch_or_focus_reuses_fallback_both_spellings() {
    check_manifest_focus(true);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn file_pane_urls(session: &yinz_integration_tests::TestSession) -> Vec<String> {
    let (code, output) = session.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(code, 0, "{output}");
    let panes: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
    panes
        .iter()
        .filter_map(|p| p["plugin_url"].as_str())
        .filter(|url| url.starts_with("file:"))
        .map(str::to_owned)
        .collect::<Vec<_>>()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_manifest_focus(fallback: bool) {
    use yinz_types::cli::{PluginOperation, PluginState};

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let plugins = if fallback {
        // An unescaped fragment would direct focus to this other installation.
        let other = base.join("plugins");
        fs::create_dir(&other).unwrap();
        fs::copy(
            std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
            other.join("peer"),
        )
        .unwrap();
        write_manifest_pane(&other, "OTHER");
        let plugins = base.join("plugins#dev ?%23");
        fs::create_dir(&plugins).unwrap();
        plugins
    } else {
        base
    };
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{}}\nuser_plugin_dir \"{}\"",
            plugins.display()
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    session.expect_pty_spawn().output(b"READY\r\n");
    session.wait_until("terminal ready", |s| s.contains("READY"));
    for (label, file_first) in [("DIR", false), ("FILE", true)] {
        let root = plugins.join(label);
        fs::create_dir(&root).unwrap();
        fs::copy(
            std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
            root.join("peer"),
        )
        .unwrap();
        fs::write(
            root.join("plugin.kdl"),
            format!(
                r#"runner "exec"
command "./peer" "manifest-pipe" "{label}"
pane unless="view" value="headless"
permissions "ReadApplicationState"
"#
            ),
        )
        .unwrap();
        let directory = if fallback {
            assert!(!std::env::current_dir().unwrap().join(label).exists());
            format!("file:{label}")
        } else {
            format!("file:{}", root.display())
        };
        let file = format!("{directory}/plugin.kdl");
        let (first, second) = if file_first {
            (&file, &directory)
        } else {
            (&directory, &file)
        };
        let launch = |url: &str, view: &str| {
            let (status, output) =
                session.run_cli_action_reporting(CliAction::LaunchOrFocusPlugin {
                    floating: true,
                    in_place: false,
                    close_replaced_pane: false,
                    move_to_focused_tab: false,
                    url: url.into(),
                    configuration: Some(format!("view={view}").parse().unwrap()),
                    configuration_json: None,
                    skip_plugin_cache: false,
                    tab_id: None,
                });
            assert_eq!(status, 0, "{output}");
            output.lines().last().unwrap().to_owned()
        };
        for view in ["pane", "headless"] {
            let id = launch(first, view);
            let inspect = || {
                lifecycle(
                    &session,
                    PluginOperation::Inspect,
                    &root,
                    Some([("view".into(), view.into())].into()),
                )
            };
            let original = wait_for_status(PluginState::Running, inspect);
            assert_eq!(format!("plugin_{}", original.id), id);
            assert_eq!(original.pane, Some(view == "pane"));
            let edited = format!("size {label} edited;");
            if view == "pane" {
                session.wait_until("first frame", |s| s.contains(&format!("size {label};")));
                session.send_stdin(b"x");
                session.wait_until("edited frame", |s| s.contains(&edited));
            }
            if fallback && !file_first && view == "pane" {
                for payload in ["one", "two"] {
                    let (status, output) = session.run_cli_action_reporting(CliAction::Pipe {
                        focus_plugin: false,
                        name: Some("refresh".into()),
                        payload: Some(payload.into()),
                        args: None,
                        plugin: Some(directory.clone()),
                        plugin_configuration: Some("view=pane".parse().unwrap()),
                        configuration_json: None,
                        force_launch_plugin: false,
                        skip_plugin_cache: false,
                        floating_plugin: None,
                        in_place_plugin: None,
                        plugin_cwd: None,
                        plugin_title: None,
                    });
                    assert_eq!(status, 0, "{output}");
                    session.wait_until("edited pane handled refresh", |s| {
                        s.contains(&format!("{edited}{payload}"))
                    });
                    let response = inspect();
                    assert_eq!(response.plugins.len(), 1, "{response:?}");
                    assert_eq!(response.plugins[0].id, original.id);
                }
                let urls = file_pane_urls(&session);
                assert_eq!(urls.len(), 1, "{urls:?}");
                let reported = &urls[0];
                let url = url::Url::parse(reported).unwrap();
                assert_eq!(url.to_file_path().unwrap(), root.join("plugin.kdl"));
                assert_eq!(launch(reported, view), id);
                session.wait_until("reported URL preserved edits", |s| s.contains(&edited));
            }
            if !file_first && view == "pane" {
                session.run_cli_action(CliAction::ToggleFloatingPanes { tab_id: None });
                session.wait_until("edited pane hidden", |s| !s.contains(&edited));
                let manifest = root.join("plugin.kdl");
                let saved = root.join("plugin.kdl.saved");
                fs::rename(&manifest, &saved).unwrap();
                assert_eq!(launch(first, view), id);
                session.wait_until("refocused during rename", |s| s.contains(&edited));
                fs::rename(saved, manifest).unwrap();
            }
            assert_eq!(launch(second, view), id);
            let response = inspect();
            assert_eq!(response.plugins.len(), 1, "{response:?}");
            let plugin = &response.plugins[0];
            assert_eq!(plugin.id, original.id);
            assert_eq!(plugin.state, PluginState::Running);
            assert_eq!(plugin.pane, Some(view == "pane"));
            if view == "pane" {
                session.wait_until("preserved frame", |s| s.contains(&edited));
            }
        }
    }
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_runner_session_retargets_pane_url_on_reload_by_id() {
    use std::os::unix::fs::symlink;
    use yinz_types::cli::{PluginOperation, PluginRequest, PluginState};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let current = root.join("current");
    for label in ["FIRST", "SECOND"] {
        let plugin = root.join(label);
        fs::create_dir(&plugin).unwrap();
        fs::copy(
            std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
            plugin.join("peer"),
        )
        .unwrap();
        write_manifest_pane(&plugin, label);
    }
    symlink(root.join("FIRST"), &current).unwrap();
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    session.expect_pty_spawn().output(b"READY\r\n");
    session.wait_until("terminal ready", |s| s.contains("READY"));
    let focus = |url: String| {
        let (code, output) = session.run_cli_action_reporting(CliAction::LaunchOrFocusPlugin {
            floating: true,
            in_place: false,
            close_replaced_pane: false,
            move_to_focused_tab: false,
            url,
            configuration: None,
            configuration_json: None,
            skip_plugin_cache: false,
            tab_id: None,
        });
        assert_eq!(code, 0, "{output}");
        output.trim().to_owned()
    };
    let target = focus(format!("file:{}/plugin.kdl", current.display()));
    session.wait_until("original pane", |s| s.contains("size FIRST;"));
    let file_plugins = || {
        let mut response = yinz_client::store_client::plugin_request(
            &session.session_target(),
            PluginRequest {
                operation: PluginOperation::List,
                target: None,
                configuration: None,
                fallback: None,
                candidates: vec![],
                caller: None,
            },
        )
        .unwrap();
        response
            .plugins
            .retain(|plugin| plugin.location.starts_with("file:"));
        response
    };
    let id = wait_for_status(PluginState::Running, file_plugins).id;
    assert_eq!(target, format!("plugin_{id}"));
    // Keep both installations. Switch back through the original declaration
    // after both a retained pane and a pane recreated at an unchanged identity.
    for (label, headless) in [
        ("SECOND", false),
        ("FIRST", false),
        ("SECOND", true),
        ("FIRST", false),
    ] {
        fs::remove_file(&current).unwrap();
        symlink(root.join(label), &current).unwrap();
        if headless {
            fs::write(
                current.join("plugin.kdl"),
                r#"runner "exec"
command "./peer" "manifest-pane" "HEADLESS"
permissions "ReadApplicationState"
"#,
            )
            .unwrap();
            manifest_cli(&session, "reload", &target, id);
            let running = wait_for_status(PluginState::Running, || {
                let mut response = file_plugins();
                response.plugins.retain(|p| p.pane == Some(false));
                response
            });
            assert_eq!(running.id, id);
            session.wait_until("pane removed", |s| {
                s.contains("READY") && !s.contains("size FIRST")
            });
            assert!(file_pane_urls(&session).is_empty());
            write_manifest_pane(&current, label);
        }
        manifest_cli(&session, "reload", &target, id);
        let replacement = format!("size {label};");
        if !headless {
            session.wait_until("replacement pane", |s| s.contains(&replacement));
        }
        let running = wait_for_status(PluginState::Running, || {
            let mut response = file_plugins();
            response.plugins.retain(|p| p.pane == Some(true));
            response
        });
        assert_eq!(running.id, id);
        let urls = file_pane_urls(&session);
        assert_eq!(
            urls,
            [
                url::Url::from_file_path(root.join(label).join("plugin.kdl"))
                    .unwrap()
                    .to_string()
            ]
        );
        if headless {
            // The restored floating pane starts unfocused.
            assert_eq!(focus(urls[0].clone()), target);
            session.wait_until("restored pane", |s| s.contains(&replacement));
        }
        session.send_stdin(b"x");
        let edited = format!("size {label} edited;");
        session.wait_until("edited replacement", |s| s.contains(&edited));
        assert_eq!(focus(urls[0].clone()), target);
        session.wait_until("focus preserved edits", |s| s.contains(&edited));
        let after = file_plugins();
        assert_eq!(after.plugins.len(), 1, "{after:?}");
        assert_eq!(after.plugins[0].id, id);
        assert_eq!(after.plugins[0].state, PluginState::Running);
    }
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_build_session_retarget_log_and_recovery() {
    use std::{os::unix::fs::symlink, process::Command};
    use yinz_types::cli::{PluginOperation, PluginResponse, PluginState};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let current = root.join("active");
    let first = root.join("first");
    // On Linux, the path and its escaped URL together exceed the status budget.
    // Keep the full CLI round trip on platforms with shorter filesystem limits.
    #[cfg(target_os = "linux")]
    let second = {
        let component = format!("{}{}", "x".repeat(100), " ".repeat(149));
        let parent = (0..12).fold(root.clone(), |path, _| path.join(&component));
        fs::create_dir_all(&parent).unwrap();
        parent.join("second")
    };
    #[cfg(not(target_os = "linux"))]
    let second = root.join("second");
    for (plugin, label) in [(&first, "FIRST"), (&second, "SECOND")] {
        fs::create_dir(plugin).unwrap();
        fs::copy(
            std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
            plugin.join("peer"),
        )
        .unwrap();
        write_manifest_pane(plugin, label);
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .open(plugin.join("plugin.kdl"))
                .unwrap(),
            "build \"./make\""
        )
        .unwrap();
    }
    yinz_test_support::write_warm_script(
        &first.join("make"),
        "echo original-build >> count; echo original-output",
    );
    yinz_test_support::write_warm_script(
        &second.join("make"),
        "echo attempted-output >&2; exit 23",
    );
    symlink(&first, &current).unwrap();
    let url = format!("file:{}", current.display());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            r#"layout {{ pane focus=true {{plugin location="{url}";}}; }}"#
        )))
        .start();
    session.wait_until("original built pane", |s| s.contains("size FIRST;"));
    let id = wait_for_plugin_state(&session, &first, PluginState::Running).id;
    let target = format!("plugin_{id}");
    let (code, output) = session.run_cli_action_reporting(CliAction::LaunchOrFocusPlugin {
        floating: false,
        in_place: false,
        close_replaced_pane: false,
        move_to_focused_tab: false,
        url: format!("{url}/plugin.kdl"),
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        tab_id: None,
    });
    assert_eq!(code, 0, "{output}");
    assert_eq!(output.trim(), target);
    assert_eq!(
        fs::read_to_string(first.join("count")).unwrap(),
        "original-build\n"
    );
    fs::remove_file(&current).unwrap();
    symlink(&second, &current).unwrap();
    fs::rename(second.join("make"), second.join("saved-make")).unwrap();
    manifest_command(&session, &["plugins", "reload", &target]);
    let log = manifest_command(&session, &["plugins", "log", &target]);
    let log = String::from_utf8(log.stdout).unwrap();
    assert!(
        log.contains(&format!("{target} reload build #"))
            && log.contains("failed before starting the build program")
            && log.contains("yinz plugins list --running --json"),
        "{log}"
    );
    assert!(
        !log.contains("second/plugin.kdl") && !log.contains("./make"),
        "{log}"
    );
    let rejected = wait_for_plugin_state(&session, &first, PluginState::Running);
    assert_eq!(rejected.id, id);
    let reason = rejected.latest_error.unwrap();
    assert!(
        reason.contains("second/plugin.kdl") && reason.contains("make"),
        "{reason}"
    );
    fs::rename(second.join("saved-make"), second.join("make")).unwrap();
    manifest_cli(&session, "reload", &target, id);
    wait_for_status(PluginState::Running, || {
        let mut response = lifecycle(&session, PluginOperation::Inspect, &first, None);
        response.plugins.retain(|p| {
            p.latest_error
                .as_ref()
                .is_some_and(|e| e.contains("23") && !e.contains("Reload build pending"))
        });
        response
    });
    let cli = |args: &[&str]| {
        let output = Command::new(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap())
            .args(["--session", session.session_name(), "plugins"])
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let status: PluginResponse = serde_json::from_value(cli(&["list", "--running"])).unwrap();
    let live = status.plugins.iter().find(|p| p.id == id).unwrap();
    assert_eq!(live.state, PluginState::Running);
    assert!(live.location.contains("first/plugin.kdl"));
    let error = live.latest_error.as_ref().unwrap();
    assert!(
        error.contains("second/plugin.kdl") && error.contains("23"),
        "{error}"
    );
    let hint = error
        .split_once("yinz plugins log '")
        .unwrap()
        .1
        .split_once('\'')
        .unwrap()
        .0;
    let attempted = cli(&["log", hint]);
    let original = cli(&["log", &target]);
    assert!(
        attempted["output"]
            .as_str()
            .unwrap()
            .contains("attempted-output"),
        "{attempted}"
    );
    assert!(!attempted["output"]
        .as_str()
        .unwrap()
        .contains("original-output"));
    assert!(original["output"]
        .as_str()
        .unwrap()
        .contains("original-output"));
    assert!(!original["output"]
        .as_str()
        .unwrap()
        .contains("attempted-output"));
    session.send_stdin(b"x");
    session.wait_until("old plugin still reacts", |s| {
        s.contains("size FIRST edited;")
    });
    yinz_test_support::write_manifest_build(&second, "wait_for_file release");
    assert_eq!(
        manifest_cli(&session, "reload", &target, id),
        PluginState::Running
    );
    let status: PluginResponse = serde_json::from_value(cli(&["list", "--running"])).unwrap();
    let retry = status.plugins.iter().find(|p| p.id == id).unwrap();
    assert_eq!(retry.state, PluginState::Running);
    assert_eq!(retry.location, live.location);
    let previous = retry.latest_error.as_deref().unwrap();
    assert!(
        previous.contains("Reload build pending")
            && previous.contains("Previous error")
            && previous.contains("23"),
        "{previous}"
    );
    let progress = cli(&["log", &target]);
    let progress = progress["output"].as_str().unwrap();
    assert!(
        progress.contains("failed, see latest_error") && progress.matches(" queued").count() >= 2,
        "{progress}"
    );
    assert!(!progress.contains("attempted-output"));
    fs::write(second.join("release"), "").unwrap();
    session.wait_until("successful retry", |s| s.contains("size SECOND;"));
    let replacement = wait_for_plugin_state(&session, &second, PluginState::Running);
    assert_eq!(replacement.id, id);
    assert!(replacement.location.contains("second/plugin.kdl"));
    assert!(replacement.latest_error.is_none());
    let history = cli(&["log", first.join("plugin.kdl").to_str().unwrap()]);
    let current_log = cli(&["log", &target]);
    let outcome = "succeeded, starting replacement";
    assert!(
        history["output"].as_str().unwrap().contains(outcome),
        "{history}"
    );
    let output = current_log["output"].as_str().unwrap();
    assert!(
        output.contains("attempted-output") && !output.contains(outcome),
        "{current_log}"
    );
    session.quit();
}

/// The session goes on without a client, and the plugin that ran for it has saved its state.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_detach_lets_a_plugin_save_and_a_reattach_starts_it_again() {
    use yinz_types::cli::PluginState;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(&root, "saver", "workers \"disk\"");
    let saved = plugin.join("saved");
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{\n\"file:{}\"\n}}",
            plugin.display()
        ))
        .start();
    wait_for_plugin_state(&session, &plugin, PluginState::Running);
    assert!(!saved.exists());
    session.detach_main_client();
    let hooks = "worker saves\nparent hears it while unloading\nworker loops\n";
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    while fs::read_to_string(&saved).unwrap_or_default() != hooks {
        assert!(
            std::time::Instant::now() < deadline,
            "the plugin saved {:?}",
            fs::read_to_string(&saved)
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let second = session.attach_client(TERMINAL_SIZE);
    wait_for_plugin_state(&session, &plugin, PluginState::Running);
    second.quit();
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn status_segment_session() {
    use yinz_integration_tests::{test_env::stage_example, TestClient};
    use yinz_types::cli::{PluginOperation, PluginState};
    let directory = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let low = stage_example(directory.path(), "status-publisher");
    let high = stage_example(second.path(), "status-publisher");
    let renderer = stage_example(directory.path(), "status-renderer");
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            r#"load_plugins clear-defaults=true {{
            "file:{}" {{ shared true; label "Low"; priority "1"; }}
            "file:{}" {{ shared true; label "High"; priority "5"; }}
        }}"#,
            low.display(),
            high.display()
        ))
        .with_layout(LayoutInfo::Stringified(format!(
            r#"layout {{ pane focus=true {{ plugin location="file:{}"; }}; }}"#,
            renderer.display()
        )))
        .start();
    for publisher in [&low, &high] {
        wait_for_plugin_state(&session, publisher, PluginState::Running);
    }
    let subscribe = |client: &TestClient, expected: &str| {
        client.wait_until("renderer loaded", |grid| {
            grid.contains("Press s to subscribe")
        });
        client.send_stdin(b"s");
        client.wait_until("late subscription", |grid| grid.contains(expected));
    };
    let first = session.main_client();
    subscribe(first, "View 1 [High | Low]");
    let peer = session.attach_client(TERMINAL_SIZE);
    subscribe(&peer, "View 1 [High | Low]");
    // The first click changes only the actor's count. The second renews
    // the shared handle, the only change visible to the other attachment.
    peer.send_stdin(b"a");
    peer.wait_until("private action", |grid| {
        grid.contains("[High | Low | High=1]")
    });
    peer.send_stdin(b"a");
    peer.wait_until("repeated activation", |grid| {
        grid.contains("[High | Low | High=2]")
    });
    first.wait_until("same text with a new handle", |grid| {
        grid.contains("View 2 [High | Low]")
    });
    first.send_stdin(b"p");
    first.wait_until("stale handle refused", |grid| grid.contains("Refused"));
    first.send_stdin(b"a");
    first.wait_until("withdrawn by its publisher", |grid| {
        grid.contains("[Low | High=3]")
    });
    peer.wait_until("private counts stay with their actors", |grid| {
        grid.contains("[Low | High=2]")
    });
    session.detach_main_client();
    let replacement = session.attach_client(TERMINAL_SIZE);
    subscribe(&replacement, "View 1 [Low]");
    lifecycle(&session, PluginOperation::Stop, &high, None);
    peer.wait_until("unload withdraws private segments", |grid| {
        grid.contains("[Low]")
    });
    lifecycle(&session, PluginOperation::Stop, &low, None);
    replacement.wait_until("last segment withdrawn", |grid| grid.contains("View 2 []"));
    peer.quit();
    replacement.quit();
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn status_segment_manifest_grants_and_empty_snapshot() {
    use yinz_integration_tests::test_env::stage_example;
    for (view, publish) in [(false, false), (true, false), (true, true)] {
        let directory = tempfile::tempdir().unwrap();
        let renderer = stage_example(directory.path(), "status-renderer");
        let permissions = if view {
            "permissions \"ViewStatusSegments\""
        } else {
            ""
        };
        fs::write(
            renderer.join("plugin.kdl"),
            format!("runner \"exec\"\ncommand \"./status-renderer\"\npane\n{permissions}\n"),
        )
        .unwrap();
        let config = if publish {
            let publisher = stage_example(directory.path(), "status-publisher");
            format!(
                "load_plugins clear-defaults=true {{\n\"file:{}\" {{ shared true; }}\n}}",
                publisher.display()
            )
        } else {
            "load_plugins clear-defaults=true {}".into()
        };
        let mut session = TestRunner::new(TERMINAL_SIZE)
            .with_config(&config)
            .with_layout(LayoutInfo::Stringified(format!(
                r#"layout {{ pane focus=true {{ plugin location="file:{}"; }}; }}"#,
                renderer.display()
            )))
            .start();
        session.wait_until("renderer ready", |grid| {
            grid.contains("Press s to subscribe")
        });
        session.send_stdin(b"s");
        if publish {
            session.wait_until("real button visible", |grid| {
                grid.contains("a activates #1 (Clicks)")
            });
            session.send_stdin(b"a");
            session.wait_until("activation requires a separate grant", |grid| {
                grid.contains("Refused") && grid.contains("ActivateStatusSegments")
            });
        } else if view {
            session.wait_until("initial empty snapshot", |grid| {
                grid.contains("View 1 []") && grid.contains("No button available")
            });
        } else {
            session.wait_until("view requires a grant", |grid| {
                grid.contains("Refused") && grid.contains("ViewStatusSegments")
            });
        }
        session.quit();
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn builtin_status_bar_build_indicator() {
    use yinz_integration_tests::{
        client_screen::palette_choice_ready, test_env::stage_example, Size, TestClient,
    };
    use yinz_types::cli::{PluginOperation, PluginState};

    let directory = tempfile::tempdir().unwrap();
    let publisher = stage_example(directory.path(), "status-publisher");
    let size = Size {
        cols: 220,
        rows: 30,
    };
    let mut session = TestRunner::new(size)
        .with_config(&format!(
            r#"mouse_mode true
            load_plugins clear-defaults=true {{
                "file:{}" {{ shared true; label "Build CI"; }}
            }}"#,
            publisher.display()
        ))
        .with_layout(LayoutInfo::Stringified(
            r#"layout {
            pane
            pane size=1 borderless=true { plugin location="yinz:status-bar" { shared true; } }
        }"#
            .into(),
        ))
        .start();
    let terminal = session.expect_pty_spawn();
    terminal.output(b"BUILD SHELL");
    wait_for_plugin_state(&session, &publisher, PluginState::Running);
    let click = |client: &TestClient, label: &str| {
        let grid = client.wait_until(label, |g| {
            g.text.lines().last().is_some_and(|row| row.contains(label))
        });
        let row = grid.text.lines().last().unwrap();
        let column = row[..row.find(label).unwrap()].chars().count() + 1;
        let line = size.rows;
        client.send_stdin(format!("\x1b[<0;{column};{line}M\x1b[<0;{column};{line}m").as_bytes());
    };
    let first = session.main_client();
    let peer = session.attach_client(size);
    peer.wait_until("build indicator on peer", |g| g.contains("Build CI"));
    click(first, "Build CI");
    first.wait_until("pointer action on first client", |g| {
        g.contains("Build CI=1")
    });
    peer.send_stdin(b"\x1b[112;7u");
    peer.wait_until("palette opened", |g| g.contains("Do · Project:"));
    peer.send_stdin(b"Build CI");
    peer.wait_until("visible button in palette", |g| {
        palette_choice_ready(&g.text, "Build CI", "Status bar: Build CI")
    });
    peer.send_stdin(b"\r");
    peer.wait_until("keyboard activation renews the button", |g| {
        !g.contains("Do · Project:") && g.contains("Build CI=2") && !g.contains("Build CI=1")
    });
    click(&peer, "Build CI");
    for (client, count) in [(first, 1), (&peer, 3)] {
        client.wait_until("withdrawal leaves only the viewer's private count", |g| {
            g.contains(&format!("Build CI={count}")) && g.text.matches("Build CI").count() == 1
        });
    }
    lifecycle(&session, PluginOperation::Stop, &publisher, None);
    first.wait_until("publisher stopped", |g| {
        g.contains("BUILD SHELL") && !g.contains("Build CI")
    });
    first.send_stdin(format!("\x1b[<35;1;{}M", size.rows).as_bytes());
    click(first, "New Pane");
    let next = session.expect_pty_spawn();
    next.output(b"NEW PANE WORKS");
    first.wait_until("existing action after withdrawal", |g| {
        g.contains("NEW PANE WORKS")
    });
    peer.quit();
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn status_bar_session(
    directory: &std::path::Path,
    cols: usize,
    label: &str,
    layout: &str,
) -> yinz_integration_tests::TestSession {
    let publisher = yinz_integration_tests::test_env::stage_example(directory, "status-publisher");
    let session = TestRunner::new(yinz_integration_tests::Size { cols, rows: 30 })
        .with_config(&format!(
            r#"simplified_ui false
            load_plugins clear-defaults=true {{
                "file:{}" {{ shared true; label "{label}"; }}
            }}"#,
            publisher.display()
        ))
        .with_layout(LayoutInfo::Stringified(layout.into()))
        .start();
    wait_for_plugin_state(&session, &publisher, yinz_types::cli::PluginState::Running);
    session.wait_until("status button published", |g| g.contains(label));
    session
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn search_status_bar(session: &yinz_integration_tests::TestSession, query: &str) {
    session.send_stdin(b"\x1b[112;7u");
    session.wait_until("palette open", |g| g.contains("Do · Project:"));
    session.send_stdin(query.as_bytes());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn classic_status_bar_palette_keeps_action_through_input_lock() {
    use yinz_integration_tests::client_screen::palette_choice_ready;
    let directory = tempfile::tempdir().unwrap();
    let mut session = status_bar_session(
        directory.path(),
        50,
        "Build CI",
        r#"layout {
            pane
            pane size=2 borderless=true { plugin location="status-bar" { classic true; }; }
        }"#,
    );
    let select = || {
        search_status_bar(&session, "Build CI");
        session.wait_until("classic button selected", |g| {
            palette_choice_ready(&g.text, "Build CI", "Status bar: Build CI")
        });
    };
    select();
    // At 54 columns the Normal strip fits again and displaces the button.
    session.resize(yinz_integration_tests::Size { cols: 54, rows: 30 });
    session.wait_until("resize removes the clipped action", |g| {
        g.contains("No matches for \"Build CI\"") && g.contains("Ctrl +")
    });
    session.resize(yinz_integration_tests::Size { cols: 50, rows: 30 });
    session.wait_until("button returns in the open palette", |g| {
        palette_choice_ready(&g.text, "Build CI", "Status bar: Build CI")
    });
    session.send_stdin(b"\x1b");
    session.wait_until("cancel keeps the original button", |g| {
        !g.contains("Do · Project:") && g.contains("Build CI") && !g.contains("Build CI=")
    });

    // At 50 columns only the Locked strip fits. A genuine lock after
    // cancellation must still replace the button with that strip.
    session.send_stdin(b"\x07");
    session.wait_until("manual lock clips the button", |g| {
        g.contains("INTERFACE LOCKED") && !g.contains("Build CI")
    });
    session.send_stdin(b"\x07");
    session.wait_until("unlock restores the button", |g| g.contains("Build CI"));
    select();
    session.send_stdin(b"\r");
    session.wait_until("classic action executed once", |g| {
        !g.contains("Do · Project:") && g.contains("Build CI=1")
    });
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn status_bar_palette_requires_visible_ui_and_matches_literal_label() {
    use yinz_integration_tests::client_screen::palette_choice_ready;
    let directory = tempfile::tempdir().unwrap();
    let mut session = status_bar_session(
        directory.path(),
        220,
        "**Build**",
        r#"layout {
            pane focus=true
            pane
            pane size=1 borderless=true { plugin location="yinz:status-bar" { shared true; }; }
        }"#,
    );
    for _ in 0..2 {
        session.expect_pty_spawn().output(b"BUILD SHELL");
    }
    // The two panes each print this marker once. Either may be the focused shell.
    session.wait_until("both terminals visible", |g| {
        g.text.matches("BUILD SHELL").count() == 2
    });
    session.send_stdin(b"\x10F");
    session.wait_until("fullscreen hides UI", |g| {
        g.text.matches("BUILD SHELL").count() == 1 && !g.contains("**Build**")
    });
    // A plain query would also find an incorrectly unescaped button.
    search_status_bar(&session, "Build");
    session.wait_until("hidden bar has no actions", |g| {
        g.contains("No matches for \"Build\"")
    });
    session.send_stdin(b"\x1b");
    session.wait_until("palette dismissed", |g| !g.contains("Do · Project:"));
    session.send_stdin(b"\x10f");
    session.wait_until("ordinary fullscreen restores UI", |g| {
        g.text.matches("BUILD SHELL").count() == 1 && g.contains("**Build**")
    });
    search_status_bar(&session, "**Build**");
    session.wait_until("literal button selected", |g| {
        palette_choice_ready(&g.text, "**Build**", "Status bar: **Build**")
    });
    session.send_stdin(b"\r");
    session.wait_until("visible button activated", |g| {
        !g.contains("Do · Project:") && g.contains("**Build**=1")
    });

    // The palette owns the keyboard. Hide the UI from the CLI after discovery.
    search_status_bar(&session, "**Build**");
    session.wait_until("button selected again", |g| {
        palette_choice_ready(&g.text, "**Build**", "Status bar: **Build**")
    });
    let (code, output) = session.run_actions_reporting(vec![
        yinz_types::input::actions::Action::ToggleFocusNoUiFullscreen,
    ]);
    assert_eq!(code, 0, "{output}");
    // Discovery can remove the selection before either render or Enter.
    // The screen test exercises Enter before refresh with controlled replies.
    let removed = r#"No matches for "**Build**""#;
    session.wait_until("bar hidden with palette open", |g| {
        !g.contains("**Build**=1")
            && (palette_choice_ready(&g.text, "**Build**", "Status bar: **Build**")
                || g.contains(removed))
    });
    session.send_stdin(b"\r");
    session.wait_until("hidden button rejected", |g| {
        g.contains("This status action is no longer available") || g.contains(removed)
    });
    session.send_stdin(b"\x1b");
    session.wait_until("palette closes after rejection", |g| {
        !g.contains("Do · Project:")
    });
    session.send_stdin(b"\x10F");
    session.wait_until("count unchanged on return", |g| {
        g.text.matches("BUILD SHELL").count() == 2 && g.contains("**Build**=1")
    });
    session.quit();
}
