#![cfg(unix)]

use yinz_cli::args::CliAction;
use yinz_integration_tests::{keys, Size, TestRunner, TestSession, PROMPT, TERMINAL_SIZE};
use yinz_types::cli::{PluginState, PluginStatus};

const PIN_MARKER: &str = "PIN [ ]";

#[test]
fn hidden_configuration_stays_hidden_after_terminal_resize() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"
keybinds {
    normal {
        bind "Ctrl b" {
            LaunchOrFocusPlugin "yinz:configuration" { floating true; }
        }
    }
}
"#,
        )
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(PROMPT);
    yinz.wait_until("terminal ready", |grid| grid.contains("$ "));
    yinz.send_stdin(&keys::ctrl('b'));
    yinz.wait_until("Configuration floating pane shown", |grid_snapshot| {
        grid_snapshot.contains(PIN_MARKER) && grid_snapshot.contains("Configuration")
    });
    yinz.send_stdin(&keys::alt('f'));
    yinz.wait_until("floating panes hidden", |grid_snapshot| {
        !grid_snapshot.contains(PIN_MARKER) && grid_snapshot.status_bar_appears()
    });

    yinz.resize(Size {
        cols: 140,
        rows: 30,
    });
    terminal.wait_for_size(
        "terminal pane resized to the larger display",
        |cols, _rows| cols > 120,
    );
    yinz.wait_until("display settled at the new size", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
    });

    yinz.send_stdin(&keys::ctrl('p'));
    yinz.wait_until("pane mode entered after the resize", |grid_snapshot| {
        grid_snapshot
            .lines()
            .last()
            .is_some_and(|last_line| last_line.contains("Fullscreen"))
    });
    yinz.send_stdin(&keys::ESC);
    let settled = yinz.wait_until("normal mode restored after the resize", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
    });

    assert!(
        !settled.contains(PIN_MARKER),
        "hidden Configuration floating pane must stay hidden after a terminal resize\n{}",
        settled.text,
    );
    yinz.quit();
}

#[test]
fn startup_has_no_unexpected_floating_pane() {
    assert_startup_has_no_floating_pane("");
}

#[test]
fn legacy_startup_options_cannot_enable_a_floating_pane() {
    for config in [
        "show_startup_tips true",
        "show_release_notes true",
        "show_release_notes false",
    ] {
        assert_startup_has_no_floating_pane(config);
    }
}

fn assert_startup_has_no_floating_pane(config: &str) {
    let mut yinz = TestRunner::new(TERMINAL_SIZE).with_config(config).start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(PROMPT);
    let ready = yinz.wait_until("startup ready", |grid| {
        grid.contains("$ ") && grid.status_bar_appears()
    });
    assert!(!ready.contains(PIN_MARKER), "{}", ready.text);
    yinz.quit();
}

fn wait_for_plugins(
    yinz: &TestSession,
    what: &str,
    ready: impl Fn(&[PluginStatus]) -> bool,
) -> Vec<PluginStatus> {
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let plugins = yinz_client::store_client::plugin_request(
            &yinz_client::session_target::SessionTarget::local(
                &yinz_integration_tests::test_env::paths(),
                &yinz.session_name().into(),
            ),
            yinz_types::cli::PluginRequest {
                operation: yinz_types::cli::PluginOperation::List,
                target: None,
                configuration: None,
                fallback: None,
                candidates: vec![],
                caller: None,
            },
        )
        .unwrap()
        .plugins;
        if ready(&plugins) {
            return plugins;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}: {plugins:#?}"
        );
        std::thread::yield_now();
    }
}

/// The layout bars are the only plugin panes, and both are tiled and visible.
fn assert_only_bars_have_plugin_panes(yinz: &TestSession) {
    let (code, json) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(code, 0, "{json}");
    let panes: Vec<yinz_types::data::PaneListEntry> = serde_json::from_str(&json).unwrap();
    let plugins: Vec<_> = panes
        .iter()
        .map(|pane| &pane.pane_info)
        .filter(|pane| pane.is_plugin())
        .collect();
    let mut urls: Vec<_> = plugins
        .iter()
        .map(|pane| pane.process.plugin_url.clone().unwrap_or_default())
        .collect();
    urls.sort();
    assert_eq!(
        urls,
        ["status-bar", "tab-bar"],
        "only the layout bars may have plugin panes: {panes:#?}"
    );
    assert!(plugins
        .iter()
        .all(|pane| !pane.focus.is_floating && !pane.focus.is_suppressed));
}

/// The default configuration starts a dozen plugins in the background, and only the layout's
/// bars declare a pane: everything else runs headless, so the session's panes are the terminal
/// and the bars. The wait is for those background plugins to be running, so the pane list is
/// read after they had every chance to add a pane.
#[test]
fn default_background_plugins_add_no_pane_beside_the_layout_bars() {
    const BACKGROUND: [&str; 7] = [
        "agent-service",
        "project-store",
        "session-palette",
        "layout-palette",
        "plugin-palette",
        "configuration-palette",
        "link",
    ];
    // SDK builtins run from the server's own binary, which in-process servers do not have.
    let mut yinz = TestRunner::new(TERMINAL_SIZE).start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_until("terminal ready", |grid| grid.contains("$ "));
    yinz.wait_for_app_load();
    let running = wait_for_plugins(&yinz, "the default background plugins to run", |plugins| {
        BACKGROUND.iter().all(|name| {
            plugins.iter().any(|status| {
                status.location.ends_with(name) && status.state == PluginState::Running
            })
        })
    });
    for status in &running {
        let is_bar = ["tab-bar", "status-bar", "compact-bar"]
            .iter()
            .any(|bar| status.location.ends_with(bar));
        assert_eq!(status.pane, Some(is_bar), "{status:#?}");
    }
    assert_only_bars_have_plugin_panes(&yinz);
    yinz.quit();
}

/// An in-process server has no verified image to run SDK builtins from. The user sees the
/// failure in the plugin's status, not as a pane or a toast in every default session.
#[test]
fn default_sdk_builtin_that_cannot_start_adds_no_pane_or_toast() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE).start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(PROMPT);
    yinz.wait_for_app_load();
    let plugins = wait_for_plugins(&yinz, "plugin-palette to fail", |plugins| {
        plugins.iter().any(|status| {
            status.location == "yinz:plugin-palette" && status.state == PluginState::Failed
        })
    });
    let palette = plugins
        .iter()
        .find(|status| status.location == "yinz:plugin-palette")
        .unwrap();
    assert!(palette.latest_error.is_some(), "{palette:#?}");
    // The screen answers this after it handled the failure, and renders the marker later still.
    assert_only_bars_have_plugin_panes(&yinz);
    terminal.output(b"AFTER THE FAILURE");
    let settled = yinz.wait_until("output after the failure", |grid| {
        grid.contains("AFTER THE FAILURE")
    });
    assert!(!settled.contains("failed to load"), "{}", settled.text);
    yinz.quit();
}
