#![forbid(unsafe_code)]
#![cfg(unix)]

use yinz_cli::args::CliAction;
use yinz_integration_tests::{TestRunner, TERMINAL_SIZE};

#[test]
fn load_plugins_in_background_on_startup() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_path =
        yinz_test_support::stage_sdk_peer(dir.path(), "watch", "pane").join("plugin.kdl");
    let plugin_url = url::Url::from_file_path(plugin_path).unwrap().to_string();
    let config = format!(
        "plugins {{\n  watcher location=\"{plugin_url}\"\n}}\nload_plugins clear-defaults=true {{\n  \"watcher\"\n}}\n",
    );
    let mut yinz = TestRunner::new(TERMINAL_SIZE).with_config(&config).start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"$ ");

    yinz.wait_until("layout ready", |grid| {
        grid.tab_bar_appears() && grid.status_bar_appears()
    });
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    let (panes, watcher_id) = loop {
        let (code, panes) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: false,
            all: true,
            json: true,
        });
        assert_eq!(code, 0, "{panes}");
        let panes: Vec<serde_json::Value> = serde_json::from_str(&panes).unwrap();
        if let Some(watcher) = panes.iter().find(|pane| {
            pane["is_plugin"] == true
                && pane["plugin_url"] == plugin_url
                && pane["is_suppressed"] == true
        }) {
            let id = watcher["id"].clone();
            break (panes, id);
        }
        assert!(std::time::Instant::now() < deadline, "{panes:?}");
        std::thread::park_timeout(std::time::Duration::from_millis(20));
    };
    yinz_integration_tests::wait_for_plugins(&yinz, "suppressed watcher running", |plugins| {
        plugins.iter().any(|plugin| {
            watcher_id == plugin.id.get() && plugin.state == yinz_types::cli::PluginState::Running
        })
    });
    assert_eq!(
        panes
            .iter()
            .filter(|pane| pane["is_plugin"] == false)
            .count(),
        1
    );
    yinz.quit();
}

/// Resolve the relative manifest against the user plugin directory despite the caller cwd.
#[test]
fn a_relatively_named_manifest_plugin_is_launched_from_the_user_plugin_dir() {
    let plugin_dir = tempfile::tempdir().expect("a temp dir");
    yinz_test_support::stage_sdk_peer(plugin_dir.path(), "watch", "pane");
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "user_plugin_dir \"{}\"\n",
            plugin_dir.path().display()
        ))
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"$ ");

    yinz.run_cli_action(CliAction::NewPane {
        direction: None,
        command: vec![],
        remote_host: None,

        plugin: Some("file:watch/plugin.kdl".to_string()),
        cwd: None,
        floating: false,
        in_place: false,
        close_replaced_pane: false,
        pane_id: None,
        name: None,
        close_on_exit: false,
        start_suspended: false,
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        x: None,
        y: None,
        width: None,
        height: None,
        pinned: None,
        overlay: None,
        modal: None,
        stacked: false,
        blocking: false,
        block_until_exit_success: false,
        block_until_exit_failure: false,
        block_until_exit: false,
        unblock_condition: None,
        near_current_pane: false,
        no_focus: false,
        borderless: None,
        tab_id: None,
    });

    yinz.wait_until("the plugin is found and renders", |grid_snapshot| {
        grid_snapshot.contains("before departure")
    });
    yinz.quit();
}
