#![cfg(unix)]

//! Session lifecycle, composition, and asynchronous palette behavior.

use std::fs;
use std::io::{Read, Write};
use yinz_cli::args::CliAction;
use yinz_integration_tests::{LayoutInfo, TestRunner, TERMINAL_SIZE};

fn lifecycle(
    session: &yinz_integration_tests::TestSession,
    operation: yinz_types::cli::PluginOperation,
    plugin: &std::path::Path,
    configuration: Option<std::collections::BTreeMap<String, String>>,
) -> yinz_types::cli::PluginResponse {
    yinz_client::store_client::plugin_request(
        &yinz_client::session_target::SessionTarget::local(
            &yinz_integration_tests::test_env::paths(),
            &session.session_name().into(),
        ),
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
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        // Each correlated IPC reply observes the plugin thread after its preceding work.
        let response = lifecycle(
            session,
            yinz_types::cli::PluginOperation::Inspect,
            plugin,
            None,
        );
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

fn receive_http(listener: &std::net::TcpListener) -> std::net::TcpStream {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "HTTP guest did not connect"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            },
            Err(error) => panic!("HTTP accept: {error}"),
        }
    };
    // macOS inherits the listener's nonblocking mode.
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    socket
        .set_write_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        request.push(byte[0]);
        assert!(request.len() < 8192);
    }
    socket
}

#[test]
fn native_pane_tabs_retain_hidden_state() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = yinz_test_support::stage_sdk_peer(directory.path(), "watch", "pane");
    let plugin = yinz_test_support::stage_sdk_peer(
        directory.path(),
        "tab-child",
        "pane\npermissions \"ReadApplicationState\"",
    );
    let failing = directory.path().join("retry/plugin.kdl");
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            r#"
layout {{
    pane tabbed=true {{
        pane name="Fixture" {{ plugin location="file:{}"; }}
        pane name="SDK" {{ plugin location="file:{}"; }}
        pane name="Retry" {{ plugin location="file:{}"; }}
    }}
}}
"#,
            fixture.display(),
            plugin.display(),
            failing.display()
        )))
        .start();
    yinz.wait_until("native bar over Fixture content", |grid| {
        grid.contains(" Fixture │") && grid.contains("before departure")
    });
    yinz.run_cli_action(CliAction::NextPaneTab);
    yinz.wait_until("SDK loaded in the selected slot", |grid| {
        grid.contains("SDK keys=0")
    });
    yinz.send_stdin(b"x");
    yinz.wait_until("content input reaches SDK", |grid| {
        grid.contains("SDK keys=1")
    });
    yinz.run_cli_action(CliAction::PreviousPaneTab);
    yinz.wait_until("Fixture retained", |grid| {
        grid.contains(" Fixture │") && grid.contains("before departure")
    });
    yinz.run_cli_action(CliAction::NextPaneTab);
    yinz.wait_until(
        "hidden child retained its state and received visibility",
        |grid| grid.contains("SDK keys=1 hides=1") && !grid.contains("hidden_updates=0"),
    );
    yinz.run_cli_action(CliAction::FocusPaneTabs);
    yinz.send_stdin(b"\x1b[Dj?\x1b[C\rx");
    yinz.wait_until("only the key after Enter reaches content", |grid| {
        grid.contains("SDK keys=2 hides=1")
    });
    yinz.send_stdin(b"c");
    yinz.wait_until(
        "a child can close without removing its fixed slot",
        |grid| grid.contains(" SDK │") && grid.contains("Closed (r: reopen)"),
    );
    yinz.send_stdin(b"r");
    yinz.wait_until("closed child reopens as a fresh instance", |grid| {
        grid.contains("SDK keys=0")
    });
    yinz.run_cli_action(CliAction::NextPaneTab);
    yinz.wait_until(
        "a failed child exposes retry without losing the bar",
        |grid| grid.contains(" Retry │") && grid.contains("r: retry"),
    );
    yinz_test_support::stage_sdk_peer(directory.path(), "retry", "");
    fs::write(
        &failing,
        "runner \"exec\"\ncommand \"./peer\" \"declared\" \"RETRY SUCCEEDED\"\npane\n",
    )
    .unwrap();
    yinz.send_stdin(b"r");
    yinz.wait_until("retry replaces the failed load attempt", |grid| {
        grid.contains("RETRY SUCCEEDED")
    });
    yinz.run_cli_action(CliAction::PreviousPaneTab);
    let peer = yinz.attach_client(TERMINAL_SIZE);
    peer.wait_until("new client sees the shared selection", |grid| {
        grid.contains(" SDK │") && grid.contains("SDK keys=0")
    });
    yinz.run_cli_action(CliAction::PreviousPaneTab);
    peer.wait_until("selection changes for both clients", |grid| {
        grid.contains(" Fixture │") && grid.contains("before departure")
    });
    peer.quit();
    yinz.quit();
}

#[test]
fn external_fixture_palette_network_discovery_is_async_and_obsolete_replies_are_ignored() {
    use yinz_integration_tests::keys;
    const TOGGLE: &[u8] = b"\x1b[112;7u";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(
        directory.path(),
        "network",
        r#"pane
permissions "ReadApplicationState" "WebAccess""#,
    );
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane {{ plugin location=\"file:{}\" {{ address \"{address}\"; }}; }}; }}",
            plugin.display()
        )))
        .start();
    yinz.wait_until("provider registered", |grid| grid.contains("palette ready"));
    yinz.send_stdin(TOGGLE);
    yinz.send_stdin(b"Rename pane");
    yinz.wait_until("delayed provider leaves native match usable", |grid| {
        grid.contains("request:Rename pane") && grid.contains("Rename pane")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("native form while discovery awaits", |grid| {
        grid.contains("Name:")
    });
    yinz.send_stdin(b"native rename");
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("native action completes", |grid| {
        !grid.contains("Do · Project")
    });

    yinz.send_stdin(TOGGLE);
    yinz.send_stdin(b"http old");
    let mut old = receive_http(&listener);
    yinz.send_stdin(&[21]); // Ctrl+u replaces the query.
    yinz.send_stdin(b"http new");
    let mut new = receive_http(&listener);
    new.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\nRemote result",
    )
    .unwrap();
    yinz.wait_until("semantic result survives host matching", |grid| {
        grid.contains("Remote result")
    });
    let _ = old.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nStale result",
    );
    yinz.wait_until("old host reply has been dispatched", |grid| {
        grid.contains("received:2")
            && grid.contains("Remote result")
            && !grid.contains("Stale result")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("nested action list", |grid| {
        grid.contains("Nested") && grid.contains("Form")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("plugin form", |grid| {
        grid.contains("Input") && grid.contains("Name:")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("inline validation error", |grid| {
        grid.contains("Name required")
    });
    yinz.send_stdin(b"\x1b[A");
    yinz.send_stdin(b"retained value");
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("text output", |grid| {
        grid.contains("Output") && grid.contains("retained value")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("back retains form values", |grid| {
        grid.contains("Input") && grid.contains("retained value")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("back to nested actions", |grid| {
        grid.contains("Nested") && grid.contains("Close now")
    });
    yinz.send_stdin(b"\x1b[B");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("callback continues after immediate close", |grid| {
        grid.contains("closed operation finished") && !grid.contains("Do · Project")
    });
    yinz.quit();
}

#[test]
fn external_fixture_palette_shared_clients_reload_and_unload_keep_separate_views() {
    shared_palette_views(true);
}

#[test]
fn actor_call_stationary_shared_palette() {
    shared_palette_views(false);
}

fn shared_palette_views(reload: bool) {
    use yinz_integration_tests::keys;
    const TOGGLE: &[u8] = b"\x1b[112;7u";
    let directory = tempfile::tempdir().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(
        directory.path(),
        "original",
        r#"pane
permissions "ReadApplicationState""#,
    )
    .join("plugin.kdl");
    let source = fs::read_to_string(&plugin).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_frames false")
        .with_layout(LayoutInfo::Stringified(format!("layout {{ pane; pane focus=true {{ plugin location=\"file:{}\" {{ shared true; }}; }}; }}", plugin.display())))
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"terminal ready\r\n");
    yinz.wait_until("shared provider ready", |grid| {
        grid.contains("original ready")
    });
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("second client ready", |grid| {
        grid.contains("terminal ready")
    });
    yinz.send_stdin(TOGGLE);
    yinz.send_stdin(b"alpha");
    other.send_stdin(TOGGLE);
    other.send_stdin(b"beta");
    yinz.wait_until("first client results", |grid| {
        grid.contains("original:alpha") && !grid.contains("original:beta")
    });
    other.wait_until("second client results", |grid| {
        grid.contains("original:beta") && !grid.contains("original:alpha")
    });
    // A native pane title/path can also fuzzy-match alpha. Select our provider's action.
    let mut selection = yinz.snapshot();
    while !selection.contains("› original:alpha") {
        yinz.send_stdin(&keys::ctrl('n'));
        selection = yinz.wait_until("palette selection moves to the plugin action", |grid| {
            grid.text != selection.text
        });
    }
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("first private view", |grid| grid.contains("Private alpha"));
    other.wait_until("second remains at root", |grid| {
        grid.contains("original:beta") && !grid.contains("Private alpha")
    });
    if !reload {
        yinz.quit();
        return;
    }
    fs::write(&plugin, source.replace("\"original\"", "\"replacement\"")).unwrap();
    assert_eq!(
        yinz.run_cli_action(CliAction::StartOrReloadPlugin {
            url: format!("file:{}", plugin.display()),
            configuration: None,
            configuration_json: None,
        }),
        0
    );
    yinz.wait_until("reload returns nested client to root", |grid| {
        grid.contains("replacement:alpha")
            && grid.contains("removed or reloaded")
            && !grid.contains("Private alpha")
    });
    other.wait_until("reload refreshes second client", |grid| {
        grid.contains("replacement:beta") && !grid.contains("original:beta")
    });
    // Closing the focused plugin leaves the terminal and both clients' palettes alive.
    assert_eq!(
        yinz.run_cli_action(CliAction::ClosePane {
            pane_ref: None,
            pane_id: None
        }),
        0
    );
    yinz.wait_until("unload removes first client's provider entries", |grid| {
        grid.contains("terminal ready") && !grid.contains("replacement:alpha")
    });
    other.wait_until("unload removes second client's provider entries", |grid| {
        !grid.contains("replacement:beta")
    });
    yinz.quit();
}

#[test]
fn background_startup_rejections_leave_lifecycle_commands_usable() {
    use yinz_types::cli::{PluginOperation as Op, PluginState};
    let directory = tempfile::tempdir().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(directory.path(), "idle", "").join("plugin.kdl");
    // A retired builtin's source can outlive the upgrade. It must never be evaluated.
    let data = tempfile::tempdir().unwrap();
    yinz_runtime::builtin_generation::install(data.path()).unwrap();
    let stale = data.path().join("plugins/builtins/repl.scm");
    assert!(!stale.exists());
    fs::write(&stale, "(void)").unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_data_dir(data.path().to_owned())
        .with_config(&format!(
            "load_plugins clear-defaults=true {{\n  \"unknown-alias\"\n  \"yinz:unknown-builtin\"\n  \"yinz:repl\"\n  \"file:{}\"\n}}",
            plugin.display()
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"STARTUP SURVIVED\r\n");
    yinz.wait_until("terminal after rejected background entries", |grid| {
        grid.contains("STARTUP SURVIVED")
    });
    let first = wait_for_plugin_state(&yinz, &plugin, PluginState::Running);
    let list = lifecycle(&yinz, Op::List, &plugin, None).plugins;
    assert!(list.iter().any(|status| status.id == first.id));
    assert!(
        list.iter().all(|status| !status.location.contains("repl")),
        "{list:?}"
    );
    assert_eq!(fs::read_to_string(&stale).unwrap(), "(void)");
    assert_eq!(
        lifecycle(&yinz, Op::Start, &plugin, None).plugins[0].id,
        first.id
    );
    assert_eq!(
        lifecycle(&yinz, Op::Reload, &plugin, None).plugins[0].id,
        first.id
    );
    wait_for_plugin_state(&yinz, &plugin, PluginState::Running);
    assert_eq!(
        lifecycle(&yinz, Op::Stop, &plugin, None).plugins[0].state,
        PluginState::Stopped
    );
    assert!(lifecycle(&yinz, Op::Inspect, &plugin, None)
        .plugins
        .is_empty());
    lifecycle(&yinz, Op::Start, &plugin, None);
    wait_for_plugin_state(&yinz, &plugin, PluginState::Running);
    yinz.quit();
}

fn live_new_tab(kind: &str, permission: &str) {
    use serde_json::json;
    use yinz_types::data::{PaneId, PaneListEntry};
    for granted in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let target = yinz_test_support::stage_sdk_peer(root.path(), "target", "");
        let loaded = root.path().join("target-loaded");
        fs::write(
            target.join("plugin.kdl"),
            format!(
                r#"runner "exec"
command "./peer" "declared" "NEW TARGET READY" {loaded:?}
pane
"#
            ),
        )
        .unwrap();
        let command = match kind {
            "OpenCommandPaneInNewTab" => json!({(kind):[{"path":"/usr/bin/true"},{}]}),
            "OpenEditorPaneInNewTab" => json!({(kind):[{"path":"/host/notes.txt"},{}]}),
            "OpenPluginPaneInNewTab" => {
                json!({(kind):{"plugin_url":format!("file:{}",target.display()),"configuration":{},"context":{}}})
            },
            _ => unreachable!(),
        };
        let source = yinz_test_support::stage_sdk_peer(root.path(), "opener", "");
        let extra = if granted {
            format!(" {permission:?}")
        } else {
            String::new()
        };
        fs::write(source.join("plugin.kdl"),format!("runner \"exec\"\ncommand \"./peer\" \"key-action\" \"opener\" {}\npane\npermissions \"ChangeApplicationState\"{extra}\n",json!(command.to_string()))).unwrap();
        let mut session = TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(root.path().to_owned())
            .with_config("load_plugins clear-defaults=true {}")
            .with_layout(LayoutInfo::Stringified(format!(
                "layout {{ tab {{ pane {{ plugin location=\"file:{}\"; }}; }}; }}",
                source.display()
            )))
            .start();
        let inventory = || {
            let (status, raw) = session.run_cli_action_reporting(CliAction::ListPanes {
                tab: true,
                command: false,
                state: true,
                geometry: false,
                all: true,
                json: true,
            });
            assert_eq!(status, 0, "{raw}");
            serde_json::from_str::<Vec<PaneListEntry>>(&raw).unwrap()
        };
        session.wait_until("opener ready", |s| s.contains("opener"));
        let initial = inventory();
        assert_eq!(initial.len(), 1);
        session.send_stdin(b"x");
        let pty = if !granted {
            None
        } else if kind == "OpenPluginPaneInNewTab" {
            session.wait_until("loaded plugin in new tab", |s| {
                s.contains("NEW TARGET READY")
            });
            None
        } else {
            let pane = session.expect_pty_spawn();
            if kind == "OpenCommandPaneInNewTab" {
                pane.wait_for_command("/usr/bin/true");
            } else {
                assert!(
                    matches!(pane.terminal_action(),Some(yinz_types::input::command::TerminalAction::OpenFile(file)) if file.path.ends_with("notes.txt"))
                );
            }
            Some(pane)
        };
        // The new tab owns focus. Observe the original caller via correlated CLI
        // snapshots so this doesn't depend on it receiving another render.
        let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
        loop {
            let panes = inventory();
            let caller = panes
                .iter()
                .find(|p| p.pane_info.id == initial[0].pane_info.id)
                .unwrap();
            if let Some(outcome) = caller.pane_info.metadata.get("test.launch") {
                if !granted {
                    let error = outcome.as_str().unwrap();
                    assert!(
                        error.contains(kind) && error.contains(permission),
                        "{error}"
                    );
                    assert_eq!(panes.len(), 1);
                    assert_eq!(caller.tab_id, initial[0].tab_id);
                    assert!(
                        !error.contains("pane_id") && !error.contains("tab_id"),
                        "{error}"
                    );
                    session.assert_no_pty_spawn();
                    assert!(!loaded.exists());
                    break;
                }
                assert_eq!(panes.len(), 2);
                let created = panes.iter().find(|p| p.tab_id != caller.tab_id).unwrap();
                let pane_id = if let Some(handle) = &pty {
                    assert_eq!(created.pane_info.id, PaneId::Terminal(handle.terminal_id()));
                    json!({"Terminal":handle.terminal_id()})
                } else {
                    assert_eq!(fs::read_to_string(&loaded).unwrap(), "NEW TARGET READY");
                    let PaneId::Plugin(id) = created.pane_info.id else {
                        panic!()
                    };
                    json!({"Plugin":id})
                };
                assert_eq!(*outcome, json!({"pane_id":pane_id,"tab_id":created.tab_id}));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing launch outcome: {panes:?}"
            );
        }
        session.quit();
    }
}

#[test]
fn manifest_command_new_tab_returns_created_terminal_and_tab() {
    live_new_tab("OpenCommandPaneInNewTab", "RunCommands");
}
#[test]
fn manifest_plugin_new_tab_returns_created_plugin_and_tab() {
    live_new_tab("OpenPluginPaneInNewTab", "OpenTerminalsOrPlugins");
}
#[test]
fn manifest_editor_new_tab_returns_created_terminal_and_tab() {
    live_new_tab("OpenEditorPaneInNewTab", "OpenFiles");
}

#[test]
fn actor_call_stationary_shared_redraw() {
    let directory = tempfile::tempdir().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(directory.path(), "redraw", "pane");
    let mut yinz=TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_frames false")
        .with_layout(LayoutInfo::Stringified(format!("layout {{ pane; pane focus=true {{ plugin location=\"file:{}\" {{ shared true; }}; }}; }}",plugin.display())))
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"companion ready\r\n");
    yinz.wait_until("shared pane ready", |grid| grid.contains("GRID-READY!"));
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("second client attached", |grid| {
        grid.contains("companion ready")
    });
    other.send_stdin(b"x");
    yinz.wait_until("first client redraw", |grid| {
        grid.contains("GRID-R1-C1!")
            && !grid.contains("GRID-R1-C2!")
            && !grid.contains("GRID-READY!")
    });
    other.wait_until("second client redraw", |grid| {
        grid.contains("GRID-R1-C2!")
            && !grid.contains("GRID-R1-C1!")
            && !grid.contains("GRID-READY!")
    });
    other.quit();
    yinz.quit();
}
