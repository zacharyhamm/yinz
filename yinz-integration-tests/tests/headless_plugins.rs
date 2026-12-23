#![cfg(unix)]

//! A plugin gets a pane only when it declares one in `plugin.kdl`. One that does not
//! runs headless for its whole life: no pane record in any tab, the floating layer, a layout
//! slot or a multipane, however it was started.
//!
//! Every test here pairs the absence of a pane with positive evidence that the plugin did what
//! it was started for (a pipe answered, a reload took effect), so none of them can pass because
//! nothing happened.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;
use yinz_cli::args::CliAction;
use yinz_integration_tests::{keys, LayoutInfo, TestRunner, TestSession, TERMINAL_SIZE};
use yinz_types::cli::{PluginOperation, PluginState, PluginStatus};
use yinz_types::data::PaneListEntry;
use yinz_types::internal_ids::TerminalId;

fn recipient_manifest(version: &str, declared: bool) -> String {
    let (mode, pane) = if declared {
        ("declared", "pane")
    } else {
        ("recipient", "")
    };
    format!("runner \"exec\"\ncommand \"./peer\" \"{mode}\" \"{version}\"\npermissions \"ReadCliPipes\"\n{pane}\n")
}

/// A short directory for plugin sources: the location is part of the toasts the tests read,
/// and a long one wraps.
fn plugin_dir() -> tempfile::TempDir {
    yinz_integration_tests::test_env::init();
    tempfile::Builder::new().prefix("h").tempdir().unwrap()
}

fn write_recipient(dir: &Path, version: &str, declared: bool) -> (PathBuf, String) {
    let path = yinz_test_support::stage_sdk_peer(dir, "recipient", "").join("plugin.kdl");
    std::fs::write(&path, recipient_manifest(version, declared)).unwrap();
    let url = format!("file:{}", path.display());
    (path, url)
}

/// A session of one terminal and no plugins at all, so any plugin pane is the one under test.
fn bare_session(extra_config: &str, layout: &str) -> TestSession {
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{}}\n{extra_config}"
        ))
        .with_layout(LayoutInfo::Stringified(layout.into()))
        .start();
    yinz.expect_pty_spawn()
        .output(b"HEADLESS SESSION READY\r\n");
    yinz.wait_until("the session's terminal is ready", |grid| {
        grid.contains("HEADLESS SESSION READY")
    });
    yinz
}

fn cli_pipe(plugin: &str, payload: &str) -> CliAction {
    CliAction::Pipe {
        focus_plugin: false,
        name: Some("headless-pipe".into()),
        payload: Some(payload.into()),
        args: None,
        plugin: Some(plugin.into()),
        plugin_configuration: None,
        configuration_json: None,
        force_launch_plugin: false,
        skip_plugin_cache: false,
        floating_plugin: None,
        in_place_plugin: None,
        plugin_cwd: None,
        plugin_title: None,
    }
}

/// Pipe `payload` to `plugin` and return the plugin id and version it answered with.
fn pipe(yinz: &TestSession, plugin: &str, payload: &str) -> (u32, String) {
    let (status, output) = yinz.run_cli_action_reporting(cli_pipe(plugin, payload));
    assert_eq!(status, 0, "pipe to {plugin} failed: {output}");
    let words: Vec<_> = output.split_whitespace().collect();
    assert!(
        words.len() == 4 && words[0] == "ANSWER" && words[3] == payload,
        "the plugin did not answer the pipe: {output:?}"
    );
    (words[1].parse().unwrap(), words[2].to_owned())
}

/// Every pane in the session, suppressed ones included.
fn panes(yinz: &TestSession) -> Vec<PaneListEntry> {
    let (status, json) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(status, 0, "{json}");
    serde_json::from_str(&json).unwrap()
}

fn plugin_panes(yinz: &TestSession) -> Vec<PaneListEntry> {
    panes(yinz)
        .into_iter()
        .filter(|pane| pane.pane_info.is_plugin())
        .collect()
}

fn assert_no_plugin_pane(yinz: &TestSession, when: &str) {
    let plugin_panes = plugin_panes(yinz);
    assert!(
        plugin_panes.is_empty(),
        "{when}: a plugin pane exists: {plugin_panes:#?}"
    );
}

fn plugin_request(
    yinz: &TestSession,
    operation: PluginOperation,
    plugin: &Path,
) -> yinz_types::cli::PluginResponse {
    plugin_request_with(yinz, operation, plugin, Default::default())
}

fn plugin_request_with(
    yinz: &TestSession,
    operation: PluginOperation,
    plugin: &Path,
    configuration: BTreeMap<String, String>,
) -> yinz_types::cli::PluginResponse {
    yinz_client::store_client::plugin_request(
        &yinz_client::session_target::SessionTarget::local(
            &yinz_integration_tests::test_env::paths(),
            &yinz.session_name().into(),
        ),
        yinz_types::cli::PluginRequest {
            operation,
            target: Some(plugin.display().to_string()),
            configuration: None,
            fallback: Some(
                yinz_types::input::layout::RunPlugin {
                    location: yinz_types::input::layout::RunPluginLocation::File(plugin.to_owned()),
                    ..Default::default()
                }
                .with_configuration(configuration),
            ),
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap()
}

/// `yinz plugins list`: every instance the session runs.
fn plugins_list(yinz: &TestSession) -> Vec<PluginStatus> {
    yinz_client::store_client::plugin_request(
        &yinz_client::session_target::SessionTarget::local(
            &yinz_integration_tests::test_env::paths(),
            &yinz.session_name().into(),
        ),
        yinz_types::cli::PluginRequest {
            operation: PluginOperation::List,
            target: None,
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap()
    .plugins
}

fn instances_of(yinz: &TestSession, location_part: &str) -> Vec<PluginStatus> {
    plugins_list(yinz)
        .into_iter()
        .filter(|status| status.location.contains(location_part))
        .collect()
}

/// Wait for `predicate` over the plugin list, polling the session: every reply is correlated,
/// so each one observes the plugin thread after its preceding work.
fn wait_for_plugins(
    yinz: &TestSession,
    what: &str,
    predicate: impl Fn(&[PluginStatus]) -> bool,
) -> Vec<PluginStatus> {
    let deadline = Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let list = plugins_list(yinz);
        if predicate(&list) {
            return list;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; plugins list: {list:#?}\n{}",
            yinz_integration_tests::test_env::log_tail(80)
        );
        std::thread::yield_now();
    }
}

/// Wait until `predicate` holds for the session's panes.
fn wait_for_panes(
    yinz: &TestSession,
    what: &str,
    predicate: impl Fn(&[PaneListEntry]) -> bool,
) -> Vec<PaneListEntry> {
    let deadline = Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let panes = panes(yinz);
        if predicate(&panes) {
            return panes;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; panes: {panes:#?}\n{}",
            yinz_integration_tests::test_env::log_tail(80)
        );
        std::thread::yield_now();
    }
}

#[test]
fn a_cold_pipe_to_an_undeclared_plugin_delivers_without_a_pane() {
    let dir = plugin_dir();
    let (_path, url) = write_recipient(dir.path(), "v1", false);
    let mut yinz = bare_session(
        &format!("plugins {{ recipient location=\"{url}\"; }}"),
        "layout { pane; }",
    );
    assert_no_plugin_pane(&yinz, "before the pipe");
    assert!(instances_of(&yinz, "recipient/plugin.kdl").is_empty());

    let (id, _) = pipe(&yinz, "recipient", "cold");
    assert_no_plugin_pane(&yinz, "after the cold pipe started the plugin");
    let instances = instances_of(&yinz, "recipient/plugin.kdl");
    assert_eq!(instances.len(), 1, "{instances:#?}");
    assert_eq!(instances[0].id.get(), id);
    assert_eq!(instances[0].state, PluginState::Running);
    assert_eq!(instances[0].pane, Some(false));

    // The headless instance is the one later pipes find, by alias, URL and id alike.
    for destination in ["recipient".to_owned(), url.clone(), format!("plugin_{id}")] {
        assert_eq!(pipe(&yinz, &destination, "warm").0, id, "{destination}");
    }
    assert_no_plugin_pane(&yinz, "after the warm pipes");
    assert_eq!(instances_of(&yinz, "recipient/plugin.kdl").len(), 1);
    // Exactly the layout's terminal: no floating pane was opened for the recipient either.
    let all = panes(&yinz);
    assert_eq!(all.len(), 1, "{all:#?}");
    assert!(!all[0].pane_info.focus.is_floating);
    yinz.quit();
}

#[test]
fn closing_a_headless_plugin_by_id_unloads_it_and_returns() {
    let dir = plugin_dir();
    let (path, url) = write_recipient(dir.path(), "v1", false);
    let mut yinz = bare_session(
        &format!("plugins {{ recipient location=\"{url}\"; }}"),
        "layout { pane; }",
    );
    let (id, _) = pipe(&yinz, "recipient", "start");
    assert_eq!(
        plugin_request(&yinz, PluginOperation::Inspect, &path).plugins[0].state,
        PluginState::Running
    );
    // Before this was answered, a close of a headless id waited forever for a pane to close.
    let (status, output) = yinz.run_cli_action_reporting(CliAction::ClosePane {
        pane_ref: None,
        pane_id: Some(format!("plugin_{id}")),
    });
    assert_eq!(status, 0, "{output}");
    wait_for_plugins(&yinz, "the closed plugin to unload", |list| {
        !list.iter().any(|status| status.id.get() == id)
    });
    assert_no_plugin_pane(&yinz, "after the close");
    // A fresh pipe starts a new instance rather than finding the closed one.
    let (new_id, _) = pipe(&yinz, "recipient", "again");
    assert_ne!(new_id, id);
    assert_no_plugin_pane(&yinz, "after the restart");
    yinz.quit();
}

/// The layout this session starts with names an undeclared plugin: the slot closes, the user is
/// told why, and the plugin never runs.
#[test]
fn a_startup_layout_slot_of_an_undeclared_plugin_is_removed_with_a_toast() {
    let dir = plugin_dir();
    let (path, url) = write_recipient(dir.path(), "v1", false);
    // By alias: the toast names the location, and a short one keeps it on few rows.
    let mut yinz = bare_session(
        &format!("plugins {{ undeclared location=\"{url}\"; }}"),
        UNDECLARED_SLOT_LAYOUT,
    );
    let panes = wait_for_panes(&yinz, "the slot to be removed", |panes| {
        panes.len() == 1 && !panes[0].pane_info.is_plugin()
    });
    // The remaining terminal takes the whole tab.
    assert!(!panes[0].pane_info.focus.is_floating);
    assert!(
        plugin_request(&yinz, PluginOperation::Inspect, &path)
            .plugins
            .is_empty(),
        "the aborted plugin must not be running"
    );
    assert!(instances_of(&yinz, "recipient/plugin.kdl").is_empty());
    yinz.wait_until("the toast explains the removed slot", |grid| {
        grid.contains("undeclared declares no pane") && grid.contains("was removed")
    });
    yinz.quit();
}

const UNDECLARED_SLOT_LAYOUT: &str = "layout { pane; pane { plugin location=\"undeclared\"; }; }";

/// Each new tab from a layout naming an undeclared plugin drops its slot, without leaking an
/// instance per tab, explaining it more than once, or holding the tab's first render back.
#[test]
fn new_tabs_drop_undeclared_slots_without_holding_back_their_first_render() {
    let dir = plugin_dir();
    let (path, url) = write_recipient(dir.path(), "v1", false);
    let mut yinz = bare_session(
        &format!("plugins {{ undeclared location=\"{url}\"; }}"),
        "layout { pane; }",
    );
    // The render blocker holds a new tab's renders until its plugins render once or 100 ms pass.
    // The plugin thread reports the slot's plugin headless before the tab's layout lands, so the
    // slot is dropped and no blocker is ever registered for it. That is asserted on the screen's
    // state rather than timed here, in yinz-screen's `paneless_plugins` unit tests: one for this
    // order, and one for a report that trails the layout and must release the blocker.
    for tab in 0..4 {
        assert_eq!(
            yinz.run_cli_action(CliAction::NewTab {
                name: Some(format!("headless-{tab}")),
                layout: None,
                layout_string: Some(UNDECLARED_SLOT_LAYOUT.into()),
                layout_dir: None,
                cwd: None,
                initial_command: vec![],
                initial_plugin: None,
                close_on_exit: false,
                start_suspended: false,
                block_until_exit_success: false,
                block_until_exit_failure: false,
                block_until_exit: false,
                no_focus: false,
            }),
            0
        );
        let terminal = yinz.expect_pty_spawn();
        let marker = format!("TAB {tab} TERMINAL READY");
        terminal.output(format!("{marker}\r\n").as_bytes());
        yinz.wait_until("the new tab's terminal renders", |grid| {
            grid.contains(&marker)
        });
        wait_for_panes(&yinz, "the new tab's slot to be removed", |panes| {
            panes.len() == tab + 2 && panes.iter().all(|pane| !pane.pane_info.is_plugin())
        });
        yinz.wait_until("the toast explains the removed slot", |grid| {
            grid.contains("undeclared declares no pane") && grid.contains("was removed")
        });
    }
    assert!(
        plugin_request(&yinz, PluginOperation::Inspect, &path)
            .plugins
            .is_empty(),
        "an aborted plugin must not be running"
    );
    assert!(instances_of(&yinz, "recipient/plugin.kdl").is_empty());
    // The toast waits to be dismissed, so a second one for the same location would be on screen.
    let grid = yinz.snapshot();
    assert_eq!(
        grid.text.matches("declares no pane").count(),
        1,
        "the slot must be explained once per location:\n{}",
        grid.text
    );
    yinz.quit();
}

#[test]
fn a_reload_flips_between_a_pane_and_headless_both_ways() {
    let dir = plugin_dir();
    let (path, url) = write_recipient(dir.path(), "v1", true);
    let mut yinz = bare_session(
        &format!("plugins {{ recipient location=\"{url}\"; }}"),
        "layout { pane; }",
    );
    let (status, output) = yinz.run_cli_action_reporting(CliAction::LaunchPlugin {
        floating: true,
        in_place: false,
        close_replaced_pane: false,
        url: url.parse().unwrap(),
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        no_focus: false,
        tab_id: None,
    });
    assert_eq!(status, 0, "{output}");
    yinz.wait_until("the declared plugin renders in its pane", |grid| {
        grid.contains("RECIPIENT PANE v1")
    });
    let plugin_pane = plugin_panes(&yinz);
    assert_eq!(plugin_pane.len(), 1, "{plugin_pane:#?}");
    let (id, _) = plugin_pane[0].pane_info.id.legacy_parts();
    assert_eq!(pipe(&yinz, "recipient", "declared"), (id, "v1".into()));

    // Declared to undeclared: the pane closes and the plugin keeps running without it.
    std::fs::write(&path, recipient_manifest("v2", false)).unwrap();
    let reloaded = plugin_request(&yinz, PluginOperation::Reload, &path);
    assert_eq!(reloaded.plugins[0].id.get(), id, "{reloaded:?}");
    wait_for_panes(&yinz, "the pane to close after the reload", |panes| {
        panes.iter().all(|pane| !pane.pane_info.is_plugin())
    });
    wait_for_plugins(&yinz, "the reloaded plugin to run headless", |list| {
        list.iter().any(|status| {
            status.id.get() == id
                && status.state == PluginState::Running
                && status.pane == Some(false)
        })
    });
    assert_eq!(pipe(&yinz, "recipient", "headless"), (id, "v2".into()));
    assert_no_plugin_pane(&yinz, "while headless");
    yinz.wait_until("the closed pane is gone from the screen", |grid| {
        !grid.contains("RECIPIENT PANE")
    });

    // Undeclared to declared: a pane comes back, floating and unfocused.
    std::fs::write(&path, recipient_manifest("v3", true)).unwrap();
    plugin_request(&yinz, PluginOperation::Reload, &path);
    let panes = wait_for_panes(&yinz, "the pane to return after the reload", |panes| {
        panes
            .iter()
            .any(|pane| pane.pane_info.id == yinz_types::pane_id::PaneId::from_legacy(id, true))
    });
    let returned = panes
        .iter()
        .find(|pane| pane.pane_info.is_plugin())
        .unwrap();
    assert!(returned.pane_info.focus.is_floating, "{returned:#?}");
    assert!(!returned.pane_info.focus.is_focused, "{returned:#?}");
    assert_eq!(
        panes
            .iter()
            .filter(|pane| pane.pane_info.is_plugin())
            .count(),
        1
    );
    assert_eq!(
        pipe(&yinz, "recipient", "declared-again"),
        (id, "v3".into())
    );
    let status = plugin_request(&yinz, PluginOperation::Inspect, &path);
    assert_eq!(status.plugins[0].pane, Some(true), "{status:?}");
    yinz.quit();
}

#[test]
fn start_or_reload_headless_plugin_restores_its_requested_tab_without_a_client_id() {
    let dir = plugin_dir();
    let (path, url) = write_recipient(dir.path(), "v1", false);
    let mut yinz = bare_session("", "layout { pane; }");
    let destination = panes(&yinz)[0].tab_id;
    assert_eq!(
        yinz.run_cli_action(CliAction::StartOrReloadPlugin {
            url: url.clone(),
            configuration: None,
            configuration_json: None,
        }),
        0
    );
    let (id, version) = pipe(&yinz, &url, "headless");
    assert_eq!(version, "v1");
    assert_no_plugin_pane(&yinz, "after start-or-reload starts a headless plugin");

    std::fs::write(&path, recipient_manifest("v2", true)).unwrap();
    assert_eq!(
        yinz.run_cli_action(CliAction::StartOrReloadPlugin {
            url: url.clone(),
            configuration: None,
            configuration_json: None,
        }),
        0
    );
    let panes = wait_for_panes(&yinz, "a pane in the requested tab", |panes| {
        panes
            .iter()
            .any(|pane| pane.pane_info.id == yinz_types::pane_id::PaneId::from_legacy(id, true))
    });
    let restored: Vec<_> = panes
        .iter()
        .filter(|pane| pane.pane_info.is_plugin())
        .collect();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].tab_id, destination);
    assert!(restored[0].pane_info.focus.is_floating);
    assert_eq!(pipe(&yinz, &url, "restored"), (id, "v2".into()));
    yinz.quit();
}

#[test]
fn plugins_list_reports_each_instances_pane_declaration() {
    let dir = plugin_dir();
    let declared_dir = dir.path().join("d");
    std::fs::create_dir(&declared_dir).unwrap();
    let (declared, _) = write_recipient(&declared_dir, "v1", true);
    let (undeclared, _) = write_recipient(dir.path(), "v1", false);
    let mut yinz = bare_session("", "layout { pane; }");
    for path in [&declared, &undeclared] {
        let started = plugin_request(&yinz, PluginOperation::Start, path);
        assert_eq!(started.plugins.len(), 1, "{started:?}");
    }
    // Other services (the session's agent provider) may be listed too; count only these two.
    let list = wait_for_plugins(&yinz, "both plugins to run", |list| {
        list.iter()
            .filter(|status| {
                status.location.ends_with("recipient/plugin.kdl")
                    && status.state == PluginState::Running
            })
            .count()
            == 2
    });
    let pane_of = |path: &Path| {
        list.iter()
            .find(|status| status.location.ends_with(&path.display().to_string()))
            .unwrap_or_else(|| panic!("{} is not listed: {list:#?}", path.display()))
            .pane
    };
    assert_eq!(pane_of(&declared), Some(true));
    assert_eq!(pane_of(&undeclared), Some(false));
    // The declared background start is parked as a suppressed pane; the undeclared one has none.
    let plugin_panes = plugin_panes(&yinz);
    assert_eq!(plugin_panes.len(), 1, "{plugin_panes:#?}");
    assert!(plugin_panes[0].pane_info.focus.is_suppressed);
    assert!(
        plugin_panes[0]
            .pane_info
            .process
            .plugin_url
            .as_deref()
            .is_some_and(|url| url.ends_with(&declared.display().to_string())),
        "{plugin_panes:#?}"
    );
    yinz.quit();
}

/// Start the peer that registers `pr.open` and wait until the list shows it.
fn start_named_command(yinz: &TestSession, dir: &Path) -> (PathBuf, PluginStatus) {
    let path = yinz_test_support::stage_sdk_peer(
        dir,
        "named-command",
        r#"permissions "ChangeApplicationState" "ReadCliPipes" "MessageAndLaunchOtherPlugins""#,
    )
    .join("plugin.kdl");
    plugin_request_with(
        yinz,
        PluginOperation::Start,
        &path,
        [("shared".to_owned(), "true".to_owned())].into(),
    );
    let list = wait_for_plugins(yinz, "the command to be registered", |list| {
        list.iter().any(|status| !status.commands.is_empty())
    });
    let owner = list.into_iter().find(|s| !s.commands.is_empty()).unwrap();
    (path, owner)
}

/// The key binding the documentation shows. Each press must move only the client that pressed it.
#[test]
fn named_command_key_acts_for_the_pressing_client() {
    let dir = plugin_dir();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"load_plugins clear-defaults=true {}
mirror_session false
keybinds { normal { bind "Alt p" { MessagePlugin { name "pr.open"; payload "{}"; }; }; }; }"#,
        )
        .with_layout(LayoutInfo::Stringified(
            r#"layout { tab focus=true { pane; }; tab { pane; }; }"#.into(),
        ))
        .start();
    let first_tab = yinz.expect_pty_spawn_for(TerminalId::new(0));
    let second_tab = yinz.expect_pty_spawn_for(TerminalId::new(1));
    first_tab.output(b"ALPHA TAB\r\n");
    second_tab.output(b"BETA TAB\r\n");
    yinz.wait_until("the first client shows the first tab", |grid| {
        grid.contains("ALPHA TAB")
    });
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("the second client shows the first tab", |grid| {
        grid.contains("ALPHA TAB")
    });
    start_named_command(&yinz, dir.path());

    // The first client created the plugin's instance; the second one presses the key.
    other.send_stdin(&keys::alt('p'));
    other.wait_until("the pressing client moves to the second tab", |grid| {
        grid.contains("BETA TAB") && !grid.contains("ALPHA TAB")
    });
    // Output written after the move shows that the first client is still on its tab.
    first_tab.output(b"ALPHA LATER\r\n");
    let grid = yinz.wait_until("the first client stays on the first tab", |grid| {
        grid.contains("ALPHA LATER")
    });
    assert!(!grid.contains("BETA TAB"), "{}", grid.text);

    yinz.send_stdin(&keys::alt('p'));
    yinz.wait_until("the first client's own press moves it", |grid| {
        grid.contains("BETA TAB") && !grid.contains("ALPHA TAB")
    });
    yinz.quit();
}

#[test]
fn named_command_appears_in_the_running_list_until_unload() {
    let dir = plugin_dir();
    let (_, url) = write_recipient(dir.path(), "v1", false);
    let mut yinz = bare_session(
        &format!("plugins {{ recipient location=\"{url}\"; }}"),
        "layout { pane; }",
    );
    // Another listener that answers every CLI pipe it receives.
    pipe(&yinz, "recipient", "ready");
    let (path, owner) = start_named_command(&yinz, dir.path());
    assert!(owner.location.ends_with("named-command/plugin.kdl"));
    assert_eq!(
        owner.commands,
        [yinz_types::plugin_commands::CommandInfo {
            name: "pr.open".into(),
            description: "Opens the pull request. Payload: {}".into(),
        }]
    );
    let recipient = &instances_of(&yinz, "recipient/plugin.kdl")[0];
    assert!(recipient.commands.is_empty());

    let open = || {
        let mut action = cli_pipe("unused", "{}");
        let CliAction::Pipe { name, plugin, .. } = &mut action else {
            unreachable!()
        };
        *name = Some("pr.open".into());
        *plugin = None;
        yinz.run_cli_action_reporting(action).1.trim().to_owned()
    };
    // Only the owner answers.
    assert_eq!(open(), format!("pr.open from plugin_{}", owner.id));

    plugin_request(&yinz, PluginOperation::Stop, &path);
    wait_for_plugins(&yinz, "the owner to unload", |list| {
        list.iter()
            .all(|s| s.id != owner.id && s.commands.is_empty())
    });
    // The instance releases the name when it is disposed, shortly after it leaves the list.
    // Until then the owner is reported as unavailable, so retry until the broadcast is answered.
    let deadline = Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let output = open();
        if output == format!("ANSWER {} v1 {{}}", recipient.id) {
            break;
        }
        assert!(Instant::now() < deadline, "no broadcast answer: {output}");
        std::thread::yield_now();
    }
    yinz.quit();
}

/// Run `yinz plugins call` as a user would, and wait for it.
fn plugins_call(session: &str, args: &[&str]) -> std::process::Output {
    plugins_cli(session, &[&["call"], args].concat())
}

/// Run a `yinz plugins` subcommand as a user would, and wait for it.
fn plugins_cli(session: &str, args: &[&str]) -> std::process::Output {
    use std::process::{Command, Stdio};
    let mut child = Command::new(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap())
        .args(["--session", session, "plugins"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + yinz_integration_tests::default_timeout();
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("{args:?} timed out: {:?}", child.wait_with_output());
        }
        std::thread::yield_now();
    }
    child.wait_with_output().unwrap()
}

/// The reply a successful call printed.
fn call_reply(session: &str, args: &[&str]) -> String {
    let output = plugins_call(session, args);
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{args:?}: {output:?}"
    );
    String::from_utf8(output.stdout).unwrap()
}

/// What a failed call printed on stderr.
fn call_error(session: &str, args: &[&str]) -> String {
    let output = plugins_call(session, args);
    assert!(
        output.status.code() == Some(1) && output.stdout.is_empty(),
        "{args:?}: {output:?}"
    );
    String::from_utf8(output.stderr).unwrap()
}

/// Wait until the peer holds the call that another process is making.
fn wait_for_held_call(session: &str) {
    let deadline = Instant::now() + yinz_integration_tests::default_timeout();
    while call_reply(session, &["pr.open", "held"]) != "true\n" {
        assert!(Instant::now() < deadline, "the call was not held");
    }
}

#[test]
fn named_command_call_prints_the_reply_or_the_reason() {
    let dir = plugin_dir();
    let mut yinz = bare_session("", "layout { pane; }");
    let session = yinz.session_name().to_owned();
    let missing = call_error(&session, &["pr.open"]);
    assert!(missing.starts_with("Error: not_found: "), "{missing}");
    let (_, owner) = start_named_command(&yinz, dir.path());
    let answer = format!("pr.open from plugin_{}\n", owner.id);
    assert_eq!(call_reply(&session, &["pr.open"]), answer);
    assert_eq!(call_reply(&session, &["pr.open", "{}"]), answer);
    assert_eq!(
        call_error(&session, &["pr.open", "fail"]),
        "Error: failed: no such request\n"
    );
    // The peer holds the first call until the second arrives, and answers the second one first.
    std::thread::scope(|scope| {
        let first = scope.spawn(|| call_reply(&session, &["pr.open", "hold"]));
        wait_for_held_call(&session);
        assert_eq!(call_reply(&session, &["pr.open", "release"]), "second\n");
        assert_eq!(first.join().unwrap(), "first\n");
    });
    yinz.quit();
}

/// The plugin holds the CLI's call while it calls its own command, and answers from the result.
#[test]
fn named_command_call_from_a_plugin_returns_through_the_cli() {
    let dir = plugin_dir();
    let mut yinz = bare_session("", "layout { pane; }");
    let session = yinz.session_name().to_owned();
    let (_, owner) = start_named_command(&yinz, dir.path());
    let reply = call_reply(&session, &["pr.open", "relay"]);
    let result: serde_json::Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(
        result,
        serde_json::json!({
            "id": "relayed",
            "result": {"Ok": format!("pr.open from plugin_{}", owner.id)},
        })
    );
    yinz.quit();
}

#[test]
fn named_command_call_reports_a_provider_that_exits_while_idle() {
    let dir = plugin_dir();
    let mut yinz = bare_session("", "layout { pane; }");
    let session = yinz.session_name().to_owned();
    start_named_command(&yinz, dir.path());
    let pid = call_reply(&session, &["pr.open", "pid"]);
    std::thread::scope(|scope| {
        let held = scope.spawn(|| call_error(&session, &["pr.open", "hold"]));
        wait_for_held_call(&session);
        let killed = std::process::Command::new("kill")
            .args(["-KILL", pid.trim()])
            .status()
            .unwrap();
        assert!(killed.success());
        let error = held.join().unwrap();
        assert!(
            error.starts_with("Error: stopped: ") && error.ends_with("the outcome is unknown\n"),
            "{error}"
        );
    });
    yinz.quit();
}

/// `yinz plugins keys KEY`: the effective bindings of the last active client.
fn plugin_keys(yinz: &TestSession, key: &str) -> yinz_types::cli::KeyBindings {
    yinz_client::store_client::plugin_request(
        &yinz_client::session_target::SessionTarget::local(
            &yinz_integration_tests::test_env::paths(),
            &yinz.session_name().into(),
        ),
        yinz_types::cli::PluginRequest {
            operation: PluginOperation::Keys,
            target: Some(key.into()),
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap()
    .key_bindings
    .unwrap()
}

/// Registrations reach the server thread after the plugin thread, so poll for `predicate`.
fn wait_for_plugin_keys(
    yinz: &TestSession,
    what: &str,
    key: &str,
    predicate: impl Fn(&yinz_types::cli::KeyBindings) -> bool,
) -> yinz_types::cli::KeyBindings {
    let deadline = Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let report = plugin_keys(yinz, key);
        if predicate(&report) {
            return report;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {report:?}\n{}",
            yinz_integration_tests::test_env::log_tail(80)
        );
        std::thread::yield_now();
    }
}

#[test]
fn plugin_keys_name_the_default_key_owner_until_it_stops() {
    const KEY: &str = "Ctrl Alt F11";
    let dir = plugin_dir();
    let mut yinz = bare_session("", "layout { pane; }");
    let (status, clients) = yinz.run_cli_action_reporting(CliAction::ListClients);
    assert_eq!(status, 0, "{clients}");
    let attached: Vec<u32> = clients
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect();
    assert_eq!(attached.len(), 1, "{clients}");
    let client = Some(yinz_types::internal_ids::ClientId::new(attached[0]));

    // A key the configuration binds would hide the plugin's default.
    let before = plugin_keys(&yinz, KEY);
    assert_eq!((before.client, before.keys), (client, vec![]));

    let path = yinz_test_support::stage_sdk_peer(
        dir.path(),
        "default-key",
        r#"permissions "Reconfigure""#,
    )
    .join("plugin.kdl");
    plugin_request(&yinz, PluginOperation::Start, &path);
    let bound = wait_for_plugin_keys(&yinz, "the default key", KEY, |report| {
        !report.keys.is_empty()
    });
    let owner = &instances_of(&yinz, "default-key/plugin.kdl")[0];
    assert_eq!(
        bound,
        yinz_types::cli::KeyBindings {
            client,
            keys: vec![yinz_types::cli::KeyBinding {
                mode: "normal".into(),
                key: KEY.into(),
                actions: vec![serde_json::json!("NoOp")],
                plugin: Some(owner.id),
            }],
        }
    );

    plugin_request(&yinz, PluginOperation::Stop, &path);
    let after = wait_for_plugin_keys(&yinz, "the default key to go", KEY, |report| {
        report.keys.is_empty()
    });
    assert_eq!(after.client, client);
    yinz.quit();
}

/// Start the builtin by its default alias and wait until its command is listed.
fn start_host_command(yinz: &TestSession) {
    let output = plugins_cli(yinz.session_name(), &["start", "host-command"]);
    assert!(output.status.success(), "{output:?}");
    wait_for_plugins(yinz, "yinz.host to be registered", |list| {
        list.iter()
            .any(|status| status.commands.iter().any(|c| c.name == "yinz.host"))
    });
}

#[test]
fn host_command_runs_from_the_cli() {
    let mut yinz = bare_session("", "layout { pane; }");
    let session = yinz.session_name().to_owned();
    let get_pane = &["yinz.host", r#"{"GetPaneInfo":{"Terminal":0}}"#];
    let missing = call_error(&session, get_pane);
    assert!(missing.starts_with("Error: not_found: "), "{missing}");
    start_host_command(&yinz);

    // The host answers null when the screen takes over 100 ms, so ask until `ready` holds.
    let wait_for_pane = |what: &str, ready: &dyn Fn(&serde_json::Value) -> bool| {
        let deadline = Instant::now() + yinz_integration_tests::default_timeout();
        loop {
            let pane = serde_json::from_str(&call_reply(&session, get_pane)).unwrap();
            if ready(&pane) {
                return;
            }
            assert!(Instant::now() < deadline, "no {what}: {pane}");
        }
    };
    wait_for_pane("terminal 0", &|pane| {
        pane["id"] == 0 && pane["is_plugin"] == false
    });
    let rename = r#"{"RenameTerminalPane":[0,"RENAMED BY HOST"]}"#;
    assert_eq!(call_reply(&session, &["yinz.host", rename]), "null\n");
    wait_for_pane("new title", &|pane| pane["title"] == "RENAMED BY HOST");

    let refused = call_error(&session, &["yinz.host", "\"GetYinzVersion\""]);
    assert!(
        refused.starts_with("Error: failed: yinz.host does not run GetYinzVersion: "),
        "{refused}"
    );

    let output = plugins_cli(&session, &["stop", "host-command"]);
    assert!(output.status.success(), "{output:?}");
    wait_for_plugins(&yinz, "yinz.host to be removed", |list| {
        list.iter().all(|status| status.commands.is_empty())
    });
    let missing = call_error(&session, get_pane);
    assert!(missing.starts_with("Error: not_found: "), "{missing}");
    yinz.quit();
}

/// The bare location starts an unshared instance, which cannot register a command. It must stop
/// by itself, or the documented start would select it again.
#[test]
fn host_command_started_by_location_stops_and_leaves_the_alias_usable() {
    let mut yinz = bare_session("", "layout { pane; }");
    let session = yinz.session_name().to_owned();
    let output = plugins_cli(&session, &["start", "yinz:host-command"]);
    assert!(output.status.success(), "{output:?}");
    wait_for_plugins(&yinz, "the unshared instance to stop", |list| {
        list.iter()
            .all(|status| status.location != "yinz:host-command")
    });
    let log = plugins_cli(&session, &["log", "yinz:host-command"]);
    assert!(log.status.success(), "{log:?}");
    let log = String::from_utf8(log.stdout).unwrap();
    assert!(
        log.contains("cannot register yinz.host, so this instance stops: ")
            && log.contains("require shared true"),
        "{log}"
    );

    start_host_command(&yinz);
    assert_eq!(
        call_reply(&session, &["yinz.host", "\"SaveSession\""]),
        "true\n"
    );
    let exec = r#"{"ExecCmd":["true"]}"#;
    let refused = call_error(&session, &["yinz.host", exec]);
    assert!(
        refused.starts_with("Error: failed: yinz.host does not run ExecCmd: "),
        "{refused}"
    );
    yinz.quit();
}

/// A save waits for the PTY thread, which the test holds. This cannot show that the call had
/// reached the host when the list ran. The plugin host's
/// `host_command_in_flight_leaves_the_list_free_and_ends_as_stopped` does.
#[test]
fn host_command_in_progress_leaves_the_running_list_free() {
    let mut yinz = bare_session("", "layout { pane; }");
    let session = yinz.session_name().to_owned();
    start_host_command(&yinz);
    let (entered, release) = yinz.hold_next_metadata_collection();
    let dump = yinz.run_cli_action_async(CliAction::DumpLayout);
    entered
        .recv_timeout(yinz_integration_tests::default_timeout())
        .unwrap();
    // The PTY thread panics if it is held for 10 s, so do nothing else before the release.
    std::thread::scope(|scope| {
        let save = scope.spawn(|| call_reply(&session, &["yinz.host", "\"SaveSession\""]));
        let list = plugins_cli(&session, &["list", "--running"]);
        let finished_early = save.is_finished();
        release.send(()).unwrap();
        assert!(list.status.success(), "{list:?}");
        let list = String::from_utf8(list.stdout).unwrap();
        assert!(list.contains("running yinz:host-command"), "{list}");
        assert!(!finished_early, "the save did not wait for the PTY thread");
        assert_eq!(save.join().unwrap(), "true\n");
    });
    assert_eq!(dump.wait_for_exit(), 0);
    yinz.quit();
}

/// A multipane's owner loads an undeclared plugin into one of its slots. The plugin is never
/// run, the user is told, and the slot goes away: it must not linger as an empty or exited
/// member beside the owner.
#[test]
fn an_undeclared_multipane_child_closes_its_slot() {
    let dir = plugin_dir();
    let (child, _) = write_recipient(dir.path(), "child", false);
    let owner = yinz_test_support::stage_sdk_peer(
        dir.path(),
        "owner",
        r#"pane
permissions "ChangeApplicationState" "RunCommands" "OpenTerminalsOrPlugins" "ReadApplicationState""#,
    );
    let owner_url = format!("file:{}", owner.display());
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{}}\nplugins {{ child location=\"file:{}\"; }}",
            child.display()
        ))
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{\n pane\n pane focus=true {{plugin location=\"{owner_url}\";}}\n}}"
        )))
        .start();
    yinz.expect_pty_spawn().output(b"BASE SHELL");
    let command = yinz.expect_pty_spawn();
    command.wait_for_command("multipane-command");
    command.output(b"LAUNCHED IN SLOT");
    yinz.wait_until("both slots of the composition render", |grid| {
        grid.contains("COMPOSITION OWNER") && grid.contains("LAUNCHED IN SLOT")
    });
    let list = || -> Vec<serde_json::Value> {
        let (code, output) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: true,
            all: true,
            json: true,
        });
        assert_eq!(code, 0, "{output}");
        serde_json::from_str(&output).unwrap()
    };
    let members: Vec<_> = list()
        .into_iter()
        .filter(|pane| pane.get("multipane").is_some())
        .collect();
    assert_eq!(members.len(), 2, "{members:#?}");
    let container = members[0]["multipane"]["id"].clone();
    let owner_id = members
        .iter()
        .find(|pane| pane["is_plugin"] == true)
        .unwrap()["id"]
        .clone();

    yinz.send_stdin(b"u");
    yinz.wait_until(
        "the owner placed the child and the toast explains it",
        |grid| grid.contains("OWNER AFTER CHILD") && grid.contains("child declares no pane"),
    );
    let deadline = Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let panes = list();
        let slot_gone = !panes.iter().any(|pane| {
            pane["multipane"]["id"] == container && pane["id"] != owner_id
                || pane["is_plugin"] == false && (pane["exited"] == true || pane["is_held"] == true)
        });
        if slot_gone {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the undeclared child's slot was left behind beside its owner: {panes:#?}"
        );
        std::thread::yield_now();
    }
    let panes = list();
    assert!(
        panes
            .iter()
            .any(|pane| pane["is_plugin"] == true && pane["id"] == owner_id),
        "the owner must survive its child's removal: {panes:#?}"
    );
    assert!(!panes.iter().any(|pane| pane["plugin_url"]
        .as_str()
        .is_some_and(|url| url.ends_with("recipient/plugin.kdl"))));
    assert!(
        instances_of(&yinz, "recipient/plugin.kdl").is_empty(),
        "the aborted child must not be running"
    );
    yinz.wait_until("the owner still renders", |grid| {
        grid.contains("OWNER AFTER CHILD") && !grid.contains("LAUNCHED IN SLOT")
    });
    yinz.quit();
}

/// `yinz plugin -- <undeclared>` succeeds headless and says so, and still prints the id that
/// addresses the plugin, last, where a script reading the launch's id finds it.
#[test]
fn launching_an_undeclared_plugin_prints_the_headless_note_and_its_id() {
    let dir = plugin_dir();
    let (_path, url) = write_recipient(dir.path(), "v1", false);
    let mut yinz = bare_session("", "layout { pane; }");
    let launch = || CliAction::LaunchPlugin {
        floating: true,
        in_place: false,
        close_replaced_pane: false,
        url: url.parse().unwrap(),
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        no_focus: false,
        tab_id: None,
    };
    let (status, output) = yinz.run_cli_action_reporting(launch());
    assert_eq!(status, 0, "{output}");
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.len(), 2, "{output:?}");
    assert!(
        lines[0].ends_with("runs headless: it declares no pane"),
        "{output:?}"
    );
    let id: u32 = lines[1]
        .strip_prefix("plugin_")
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("the last line is not a plugin id: {output:?}"));
    // The id is the running headless instance's, and it has no pane.
    assert_eq!(pipe(&yinz, &format!("plugin_{id}"), "launched").0, id);
    assert_no_plugin_pane(&yinz, "after the launch");
    yinz.quit();
}

#[test]
fn headless_symlink_reload_keeps_launch_or_focus_on_the_existing_instance() {
    let dir = plugin_dir();
    let (first, _) = write_recipient(dir.path(), "v1", false);
    let current = dir.path().join("current");
    std::os::unix::fs::symlink(first.parent().unwrap(), &current).unwrap();
    let url = format!("file:{}", current.join("plugin.kdl").display());
    let mut yinz = bare_session("", "layout { pane; }");
    let launch = || CliAction::LaunchOrFocusPlugin {
        floating: true,
        in_place: false,
        close_replaced_pane: false,
        move_to_focused_tab: false,
        url: url.clone(),
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        tab_id: None,
    };
    let (status, output) = yinz.run_cli_action_reporting(launch());
    assert_eq!(status, 0, "{output}");
    let (id, version) = pipe(&yinz, &url, "initial");
    assert_eq!(version, "v1");
    let target = format!("plugin_{id}");
    assert_eq!(output.lines().last(), Some(target.as_str()));

    let next = dir.path().join("v2");
    std::fs::create_dir(&next).unwrap();
    let (second, _) = write_recipient(&next, "v2", false);
    std::fs::remove_file(&current).unwrap();
    std::os::unix::fs::symlink(second.parent().unwrap(), &current).unwrap();
    let reloaded = plugin_request(&yinz, PluginOperation::Reload, Path::new(&target));
    assert_eq!(reloaded.plugins.len(), 1, "{reloaded:?}");
    assert_eq!(reloaded.plugins[0].id.get(), id, "{reloaded:?}");
    assert_eq!(pipe(&yinz, &target, "reloaded"), (id, "v2".into()));

    let (status, output) = yinz.run_cli_action_reporting(launch());
    assert_eq!(status, 0, "{output}");
    assert_eq!(output.lines().last(), Some(target.as_str()), "{output}");
    let instances = instances_of(&yinz, "v2/recipient/plugin.kdl");
    assert_eq!(instances.len(), 1, "{instances:?}");
    assert_eq!(instances[0].id.get(), id);
    assert_no_plugin_pane(&yinz, "after the symlink reload and relaunch");
    yinz.quit();
}
