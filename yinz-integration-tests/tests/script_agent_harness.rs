#![forbid(unsafe_code)]
#![cfg(unix)]
//! An external plugin drives the agent lifecycle.
use yinz_cli::args::CliAction;
use yinz_integration_tests::{LayoutInfo, TestRunner, TERMINAL_SIZE};

/// The agent's source and state as one `pane_update` event reports them for `terminal_id`.
fn agent_in(
    event_json: &str,
    terminal_id: yinz_types::internal_ids::TerminalId,
) -> Option<(String, String)> {
    let event: serde_json::Value = serde_json::from_str(event_json).ok()?;
    let agent = event
        .get("PaneUpdate")?
        .get("panes")?
        .as_object()?
        .values()
        .filter_map(|panes| panes.as_array())
        .flatten()
        .find(|pane| pane["id"] == terminal_id.get() && pane["is_plugin"] == false)?
        .get("agent")?;
    Some((
        agent.get("source")?.as_str()?.to_owned(),
        agent.get("state")?.as_str()?.to_owned(),
    ))
}

fn start_agent_peer(
    grants: &str,
) -> (
    tempfile::TempDir,
    String,
    yinz_integration_tests::TestSession,
) {
    let root = tempfile::tempdir().unwrap();
    let dir = yinz_test_support::stage_sdk_peer(
        root.path(),
        "agent-harness",
        &format!("pane\npermissions \"ReadApplicationState\" {grants}"),
    );
    let url = format!("file:{}", dir.display());
    let session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            r#"layout {{ pane {{ plugin location="{url}"; }}; }}"#
        )))
        .start();
    session.wait_until("fixed read grant at load", |grid| grid.contains("ready"));
    (root, url, session)
}

#[test]
fn external_fixture_agent_harness_denied() {
    let (_root, _, mut session) = start_agent_peer("");
    session.send_stdin(b"x");
    session.wait_until("RunCommands denied", |grid| grid.contains("spawn denied"));
    session.quit();
}

#[test]
fn external_fixture_agent_harness() {
    let (_root, url, mut session) = start_agent_peer("\"RunCommands\" \"WriteToStdin\"");
    let events = session.stream_events(&["pane_update"]);
    events.wait_for_event("PaneUpdate");
    session.send_stdin(b"x");
    let agent = session.expect_pty_spawn();
    let id = agent.terminal_id();
    let observed = |source: &str, state: &str| {
        events
            .streamed_events()
            .iter()
            .any(|(_, json)| agent_in(json, id) == Some((source.into(), state.into())))
    };
    session.wait_until("spawned busy agent", |grid| {
        grid.contains(&format!("spawned {id}")) && observed("Spawned", "Busy")
    });
    assert!(agent.stdin_bytes().is_empty());
    let (code, output) = session.run_cli_action_reporting(CliAction::AgentReport {
        pane_id: Some(format!("terminal_{id}")),
        kind: Some("claude".into()),
        state: Some("waiting".into()),
        detail: Some("y/n".into()),
        cwd: None,
        hook_json: false,
        clear: false,
        run_id: None,
    });
    assert_eq!(code, 0, "{output}");
    let prompt = b"\x1b[200~go\x1b[201~\r";
    assert_eq!(
        agent.wait_for_stdin("paste and Enter", |bytes| bytes.ends_with(b"\r")),
        prompt
    );
    session.wait_until("waiting report", |grid| {
        grid.contains("waiting") && observed("Reported", "Waiting")
    });
    agent.exit(Some(0));
    session.wait_until("ordered completion", |grid| {
        grid.contains(&format!("spawned {id} waiting exited 0"))
    });
    assert_eq!(agent.stdin_bytes(), prompt);
    let (code, output) = session.run_cli_action_reporting(CliAction::StartOrReloadPlugin {
        url,
        configuration: None,
        configuration_json: None,
    });
    assert_eq!(code, 0, "{output}");
    session.wait_until("fixed read grant on reload", |grid| {
        grid.contains("ready") && !grid.contains("exited 0")
    });
    session.quit();
}
