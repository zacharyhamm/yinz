#![forbid(unsafe_code)]
#![cfg(unix)]

use insta::assert_snapshot;
use std::{fs, path::Path};
use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    keys, normalized, GridSnapshot, TestRunner, TestSession, TERMINAL_SIZE,
};
use yinz_types::data::InputMode;
use yinz_types::input::{actions::Action, options::Options};

const ARROW_DOWN: &[u8] = b"\x1b[B";
const UNLOCK_FIRST_SNAPSHOT: &str =
    "switching_keybind_presets_updates_the_status_bar_without_a_new_tab";
const DEFAULT_SNAPSHOT: &str =
    "switching_keybind_presets_updates_the_status_bar_without_a_new_tab-2";

#[path = "unit/preset_snapshots.rs"]
mod preset_snapshots;

fn open_presets_screen(yinz: &TestSession) {
    yinz.wait_until("configuration plugin opened", |grid_snapshot| {
        grid_snapshot.contains("Configuration")
    });
    yinz.send_stdin(&keys::TAB);
    yinz.wait_until("presets screen opened", |grid_snapshot| {
        grid_snapshot.contains("1. Default") && grid_snapshot.contains("2. Unlock First")
    });
}

fn apply_selected_preset_and_close(
    yinz: &TestSession,
    times_to_move_down: usize,
    applied_marker: &str,
) {
    for _ in 0..times_to_move_down {
        yinz.send_stdin(ARROW_DOWN);
    }
    yinz.send_stdin(&keys::ENTER);
    let applied_marker = applied_marker.to_owned();
    yinz.wait_until("preset applied to the running session", |grid_snapshot| {
        grid_snapshot.contains(&applied_marker)
    });
    yinz.send_stdin(&keys::ctrl('c'));
    yinz.send_stdin(&keys::ctrl('c'));
    yinz.wait_until("configuration plugin closed", |grid_snapshot| {
        !grid_snapshot.contains("Configuration")
    });
}

fn wait_for_unlock_first_status_bar(yinz: &TestSession) -> GridSnapshot {
    yinz.wait_until(
        "status bar groups keys the unlock-first way",
        |grid_snapshot| grid_snapshot.contains("PANE") && !grid_snapshot.contains("Ctrl +"),
    )
}

fn wait_for_default_status_bar(yinz: &TestSession) -> GridSnapshot {
    yinz.wait_until("status bar groups keys the default way", |grid_snapshot| {
        grid_snapshot.contains("PANE") && grid_snapshot.contains("Ctrl +")
    })
}

#[track_caller]
fn assert_status_bar_snapshot(name: &str, grid_snapshot: GridSnapshot) {
    // Cargo Insta needs its reference bookkeeping even when checking snapshots in place.
    if std::env::var("INSTA_UPDATE").as_deref() != Ok("no")
        || std::env::var("INSTA_CARGO_INSTA").as_deref() == Ok("1")
    {
        assert_snapshot!(name, normalized(&grid_snapshot));
        return;
    }

    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("keybind_presets__{name}.snap"));
    let snapshot = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .replace("\r\n", "\n");
    let (_, expected) = snapshot
        .strip_prefix("---\n")
        .and_then(|snapshot| snapshot.split_once("\n---\n"))
        .unwrap_or_else(|| panic!("missing snapshot header in {}", path.display()));
    let actual = normalized(&grid_snapshot);
    assert!(
        actual.trim_end() == expected.trim_end(),
        "{name}\n--- expected grid ---\n{expected}\n--- actual grid ---\n{actual}"
    );
}

/// Switching keybinding presets reconfigures the running session: the status bar must pick up
/// the new base mode and keybinds in the existing tab, without a new tab being opened to force a
/// fresh ModeUpdate.
///
/// This guards two races in the plugin host: the InitialKeybinds sent on reconfiguration used to
/// read the keybinds back from the plugin's env before the executor had updated it, and a
/// ModeUpdate that already named the new base mode used to have it overwritten with the plugin's
/// stale default mode.
#[test]
fn switching_keybind_presets_updates_the_status_bar_without_a_new_tab() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE).start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_until("the shell's prompt", |grid| grid.contains("$ "));
    yinz.wait_for_app_load();
    // Without names of their own, the tab and the pane take the name of the shell's process once
    // it is found.
    for name in [
        CliAction::RenameTab {
            name: "Tab #1".into(),
            tab_id: None,
        },
        CliAction::RenamePane {
            name: "Pane #1".into(),
            pane_id: None,
        },
    ] {
        assert_eq!(yinz.run_cli_action(name), 0);
    }

    yinz.send_stdin(&keys::ctrl('o'));
    yinz.send_stdin(&keys::key('c'));
    open_presets_screen(&yinz);
    apply_selected_preset_and_close(&yinz, 2, "UNLOCK");

    // Ctrl+g starts a timed prefix in Locked mode, and reconfiguration updates client
    // bindings asynchronously. Closing the configuration pane also updates passthrough
    // state, which can clear a pending prefix before it expires. This test observes preset
    // delivery: reach its view with an acknowledged mode change instead of the toggle.
    let (code, output) = yinz.run_cli_action_reporting(CliAction::SwitchMode {
        input_mode: InputMode::Normal,
    });
    assert_eq!(code, 0, "{output}");
    let grid_snapshot = wait_for_unlock_first_status_bar(&yinz);
    assert_status_bar_snapshot(UNLOCK_FIRST_SNAPSHOT, grid_snapshot);

    yinz.send_stdin(&keys::key('o'));
    yinz.send_stdin(&keys::key('c'));
    open_presets_screen(&yinz);
    apply_selected_preset_and_close(&yinz, 1, "Ctrl +");

    let grid_snapshot = wait_for_default_status_bar(&yinz);
    assert_status_bar_snapshot(DEFAULT_SNAPSHOT, grid_snapshot);

    let peer = yinz.attach_client_with_config_options(
        TERMINAL_SIZE,
        Options {
            default_mode: Some(InputMode::Locked),
            ..Default::default()
        },
    );
    peer.wait_until("peer's locked status bar", |grid| grid.contains(" UNLOCK "));
    let (code, output) = yinz.run_actions_reporting(vec![Action::SwitchModeForAllClients {
        input_mode: InputMode::Locked,
    }]);
    assert_eq!(code, 0, "{output}");
    yinz.wait_until("owner entered the shared locked mode", |grid| {
        grid.contains(" LOCK ") && !grid.contains(" PANE ")
    });
    let (code, output) = yinz.run_actions_reporting(vec![Action::SwitchModeForAllClients {
        input_mode: InputMode::Normal,
    }]);
    assert_eq!(code, 0, "{output}");
    yinz.wait_until(
        "owner's Normal bar still labels the shortcut Lock",
        |grid| grid.contains(" PANE ") && grid.contains(" LOCK "),
    );
    peer.wait_until(
        "peer's Normal bar still labels the shortcut Unlock",
        |grid| grid.contains(" PANE ") && grid.contains(" UNLOCK "),
    );

    drop(peer);
    yinz.quit();
}

/// The bars receive every binding. A tab binding that names a layout, or anything that loads the
/// default one, also holds swap layouts whose pane counts have no JSON form.
#[test]
fn bindings_that_load_a_layout_leave_the_bars_working() {
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"keybinds { normal {
                bind "Alt o" { NewTab { name "bound-tab"; }; }
                bind "Alt u" { OverrideLayout { layout "compact"; }; }
            }; }"#,
        )
        .start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_until("the shell's prompt", |grid| grid.contains("$ "));
    wait_for_default_status_bar(&yinz);
    yinz.send_stdin(b"\x1bo");
    let grid = yinz.wait_until("both bars show the bound tab", |grid| {
        grid.contains("bound-tab") && grid.contains("PANE") && grid.contains("Ctrl +")
    });
    assert!(!grid.contains("ERROR IN PLUGIN"), "{grid:?}");
}
