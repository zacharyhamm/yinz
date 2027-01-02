#![forbid(unsafe_code)]
#![cfg(unix)]
//! A plugin's agent takes its model, effort and permission mode from the environment.
use std::{fs, path::Path, time::Instant};
use yinz_cli::args::CliAction;
use yinz_integration_tests::harness::agent_response;
use yinz_integration_tests::{
    default_timeout, keys, LayoutInfo, TestRunner, TestSession, TERMINAL_SIZE,
};
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_test_support::{write_warm_script, PROVIDER_PEER};
use yinz_types::agent::{
    control::{AgentOutcome, AgentPlacement, AgentRequest, AgentResponse, AgentRestartSession},
    provider::{register, AgentProvider},
    AgentSpawnSpec,
};

fn definition(executable: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "env-agent", "executable": executable,
        "launch": {
            "prompt_args": ["--prompt", "{value}"],
            "resume_args": ["--session", "{value}"],
            "model_env": {"AGENT_MODEL": "m/{value}"},
            "effort_env": {
                "high": {"AGENT_EFFORT": "high", "AGENT_BUDGET": "9"},
                "low": {"AGENT_EFFORT": "low"}
            },
            "permission_env": {"skip": {"AGENT_ASK": "0"}}
        },
        "restart": {"remove_values": ["--prompt", "--session"]}
    })
}

fn ask(yinz: &TestSession, request: AgentRequest) -> AgentResponse {
    let (mut sender, mut receiver) = yinz.agent_connection();
    sender
        .send_client_msg(ClientToServerMsg::AgentControl(request))
        .unwrap();
    agent_response(&mut receiver)
}

/// Low effort, with request values that belong to the model and to another effort.
fn spec() -> AgentSpawnSpec {
    AgentSpawnSpec {
        kind: Some("env-agent".into()),
        model: Some("large one".into()),
        effort: Some("low".into()),
        permission_mode: Some("skip".into()),
        env: ["AGENT_MODEL", "AGENT_BUDGET", "OTHER"]
            .map(|name| (name.to_owned(), "request".to_owned()))
            .into(),
        allow_outside_worktree: Some(true),
        ..Default::default()
    }
}

fn spawn(yinz: &TestSession, spec: AgentSpawnSpec, cwd: &Path) -> AgentResponse {
    ask(
        yinz,
        AgentRequest::Spawn {
            placement: AgentPlacement::Automatic,
            spec,
            cwd: Some(cwd.into()),
            project: None,
            remote_host: None,
        },
    )
}

/// Wait for a file that another process writes.
fn wait_for_lines(path: &Path, count: usize) -> Vec<String> {
    let deadline = Instant::now() + default_timeout();
    loop {
        let text = fs::read_to_string(path).unwrap_or_default();
        let lines: Vec<_> = text.lines().map(str::to_owned).collect();
        if lines.len() >= count && text.ends_with('\n') {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} lines in {}: {text:?}",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// End the agent with a line of input, and wait until its pane is held for a restart.
fn end_agent(yinz: &TestSession, pane_id: &str) {
    let (code, output) = yinz.run_cli_action_reporting(CliAction::WriteChars {
        chars: "\n".into(),
        pane_id: Some(pane_id.to_owned()),
    });
    assert_eq!(code, 0, "{output}");
    let deadline = Instant::now() + default_timeout();
    loop {
        let (code, listed) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: false,
            all: true,
            json: true,
        });
        assert_eq!(code, 0, "{listed}");
        let panes: Vec<serde_json::Value> = serde_json::from_str(&listed).unwrap();
        if panes.iter().any(|pane| {
            pane["is_plugin"] == false
                && format!("terminal_{}", pane["id"]) == pane_id
                && pane["exit_status"] == 0
                && pane["is_held"] == true
        }) {
            return;
        }
        assert!(Instant::now() < deadline, "the agent is not held: {listed}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A real plugin registers the agent, and real processes report what they received.
#[test]
fn provider_environment_reaches_launched_resumed_and_restarted_agents() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let runs = root.join("runs");
    let agent = root.join("env-agent");
    write_warm_script(
        &agent,
        &format!(
            r#"count() {{ tr '\0' '\n' < /proc/$$/environ | grep -c "^$1="; }}
if [ -r /proc/$$/environ ]; then once=$(count AGENT_MODEL)$(count AGENT_EFFORT)$(count AGENT_ASK); else once=111; fi
printf '%s|%s|%s|%s|%s|%s|%s\n' "$AGENT_MODEL" "$AGENT_EFFORT" "${{AGENT_BUDGET-unset}}" "$AGENT_ASK" "$OTHER" "$once" "$*" >> '{}'
read -r _"#,
            runs.display()
        ),
    );
    let plugin = root.join("plugin");
    fs::create_dir(&plugin).unwrap();
    fs::write(plugin.join("peer.py"), PROVIDER_PEER).unwrap();
    let log = root.join("log");
    let words = [
        "-I",
        plugin.join("peer.py").to_str().unwrap(),
        log.to_str().unwrap(),
        &definition(agent.to_str().unwrap()).to_string(),
    ]
    .map(|word| format!("{word:?}"))
    .join(" ");
    fs::write(
        plugin.join("plugin.kdl"),
        format!("runner \"exec\"\ncommand \"python3\" {words}\npermissions \"RunCommands\"\n"),
    )
    .unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "agent_pane_min_columns 0\nhooks {{ agent_exit \"\"; }}\nload_plugins clear-defaults=true {{ \"file:{}\" {{ shared true; }}; }}",
            plugin.display()
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server("printf 'SHELL READY '\nexec cat");
    yinz.wait_until("the shell runs", |screen| screen.contains("SHELL READY"));
    let registered = wait_for_lines(&log, 2);
    assert!(registered[1].contains(r#"{"Ok":"#) || registered[1].contains(r#"{"Ok": "#));

    let launched = spawn(&yinz, spec(), &root);
    assert_eq!(launched.outcome, AgentOutcome::Ok, "{launched:?}");
    let pane_id = launched.spawned.unwrap().pane_id;
    let expected = |args: &str| format!("m/large one|low|unset|0|request|111|{args}");
    assert_eq!(wait_for_lines(&runs, 1)[0], expected(""));
    end_agent(&yinz, &pane_id.to_string());

    let restarted = ask(
        &yinz,
        AgentRequest::Restart {
            pane_id,
            prompt: Some("again".into()),
            session: AgentRestartSession::Fresh,
        },
    );
    assert_eq!(restarted.outcome, AgentOutcome::Ok, "{restarted:?}");
    assert_eq!(wait_for_lines(&runs, 2)[1], expected("--prompt again"));

    let resumed = AgentSpawnSpec {
        resume: Some("sid".into()),
        ..spec()
    };
    let resumed = spawn(&yinz, resumed, &root);
    assert_eq!(resumed.outcome, AgentOutcome::Ok, "{resumed:?}");
    assert_eq!(wait_for_lines(&runs, 3)[2], expected("--session sid"));

    let refused = AgentSpawnSpec {
        effort: Some("max".into()),
        ..spec()
    };
    let refused = spawn(&yinz, refused, &root);
    assert_eq!(refused.outcome, AgentOutcome::Rejected, "{refused:?}");
    assert!(refused.message.unwrap().contains("accepted: high, low"));
    yinz.quit();
}

#[test]
fn provider_environment_survives_saving_and_restoring_a_session() {
    let provider: AgentProvider = serde_json::from_value(definition("env-agent")).unwrap();
    register(u64::MAX, provider).unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "agent_pane_min_columns 0\nload_plugins clear-defaults=true {}\nsession_serialization true",
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    yinz.expect_pty_spawn().output(b"shell$ ");
    yinz.wait_until("the shell is rendered", |screen| screen.contains("shell$"));
    let launched = spawn(&yinz, spec(), cwd.path());
    assert_eq!(launched.outcome, AgentOutcome::Ok, "{launched:?}");
    let mut agent = yinz.expect_pty_spawn();
    assert_eq!(
        agent.run_command().args,
        [
            "AGENT_ASK=0",
            "AGENT_EFFORT=low",
            "AGENT_MODEL=m/large one",
            "OTHER=request",
            "YINZ_AGENT_PANE=1",
            "env-agent"
        ]
    );
    // Restored commands wait to be run, so keep the agent in focus.
    yinz.run_cli_action(CliAction::FocusPaneId {
        pane_id: launched.spawned.unwrap().pane_id.to_string(),
    });
    for generation in 0..2 {
        let marker = format!("AGENT_{generation}");
        agent.output(marker.as_bytes());
        yinz.wait_until("the agent is rendered", |screen| screen.contains(&marker));
        // `env` becomes the agent, which is all that process discovery sees.
        agent.run_foreground(&["/bin/env-agent", "--session", "sid"]);
        yinz.save_session();
        yinz.wait_for_serialized_layout("the agent's options are saved", |layout| {
            layout.contains("AGENT_MODEL=m/large one") && !layout.contains("OTHER=")
        });
        yinz.quit();
        yinz.resurrect(TERMINAL_SIZE);
        yinz.wait_until("the restored agent waits to be run", |screen| {
            screen.contains("<ENTER>")
        });
        yinz.send_stdin(&keys::ENTER);
        agent = loop {
            let pane = yinz.expect_pty_spawn();
            if pane.run_command().command == Path::new("env") {
                break pane;
            }
        };
        assert_eq!(
            agent.run_command().args,
            [
                "AGENT_ASK=0",
                "AGENT_EFFORT=low",
                "AGENT_MODEL=m/large one",
                "/bin/env-agent",
                "--session",
                "sid"
            ]
        );
    }
    yinz.quit();
}
