use super::*;
use serde_json::json;
use yinz_tile::prelude::{PaneId, PaneInfoProcess, TerminalId};

fn record(process: PaneInfoProcess) -> PaneInfo {
    PaneInfo {
        id: PaneId::Terminal(TerminalId::new(7)),
        title: "work".into(),
        process,
        ..Default::default()
    }
}

fn running(command: &str) -> PaneInfoProcess {
    PaneInfoProcess {
        terminal_command: Some(command.into()),
        ..Default::default()
    }
}

/// `agent_snapshot` carries these panes between plugins, and older services are still read.
#[test]
fn agent_pane_keeps_its_wire_shape() {
    let pane = agent_pane(
        &record(PaneInfoProcess {
            cwd: Some("/work/topic".into()),
            host: Some("build-box".into()),
            ..running("codex")
        }),
        Some((TabId::new(1), "work".into())),
    );
    let wire = json!({
        "pane_id": 7, "title": "work", "command": "codex", "cwd": "/work/topic",
        "host": "build-box", "status": "Running", "tab": [1, "work"],
        "detected": null, "agent": null, "provider_agent": null,
    });
    assert_eq!(serde_json::to_value(&pane).unwrap(), wire);
    let minimal = json!({
        "pane_id": 7, "title": "work", "command": null, "cwd": null, "status": "Held", "tab": null,
    });
    let pane: AgentPane = serde_json::from_value(minimal).unwrap();
    assert_eq!(pane.status, AgentStatus::Held);
    assert_eq!(pane.bubblewrap, None);
}

#[test]
fn agent_pane_reports_a_held_pane_before_its_exit() {
    let status = |is_held, exited| {
        agent_pane(
            &record(PaneInfoProcess {
                is_held,
                exited,
                ..Default::default()
            }),
            None,
        )
        .status
    };
    assert_eq!(status(true, true), AgentStatus::Held);
    assert_eq!(status(false, true), AgentStatus::Exited);
    assert_eq!(status(false, false), AgentStatus::Running);
}

#[test]
fn agent_pane_classification_prefers_manual_then_current_then_latched_kinds() {
    let manual = BTreeMap::from([(7, "reviewer".to_owned())]);
    let none = BTreeMap::new();
    let kind = |pane: &AgentPane, manual| classify(pane, manual).map(|(kind, _)| kind);
    let codex = agent_pane(&record(running("codex")), None);
    assert_eq!(
        classify(&codex, &manual),
        Some(("reviewer".into(), "manual"))
    );
    assert_eq!(classify(&codex, &none), Some(("codex".into(), "auto")));
    let mut shell = agent_pane(&record(running("git status")), None);
    assert_eq!(kind(&shell, &none), None);
    shell.detected = Some("claude".into());
    assert_eq!(kind(&shell, &none).as_deref(), Some("claude"));
    // A prompt outranks the title the last program left behind.
    let mut prompt = agent_pane(&record(running("-zsh")), None);
    prompt.title = "claude".into();
    assert_eq!(kind(&prompt, &none), None);
}

#[test]
fn agent_pane_checkout_follows_the_agent_then_the_pane() {
    let mut pane = agent_pane(
        &record(PaneInfoProcess {
            cwd: Some("/pane".into()),
            host: Some("build-box".into()),
            ..running("codex")
        }),
        None,
    );
    assert_eq!(
        pane.checkout_location(),
        Some(Location::new(Some("build-box"), "/pane"))
    );
    let agent = |cwd: &str| {
        Some(AgentInfo {
            kind: "codex".into(),
            state: AgentState::Idle,
            source: AgentSource::Spawned,
            detail: None,
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: Some(cwd.into()),
            session_id: None,
            run_id: None,
        })
    };
    pane.agent = agent("/agent");
    assert_eq!(
        pane.checkout_location(),
        Some(Location::new(Some("build-box"), "/agent"))
    );
    pane.agent = agent("");
    assert_eq!(
        pane.checkout_location(),
        Some(Location::new(Some("build-box"), "/pane"))
    );
}
