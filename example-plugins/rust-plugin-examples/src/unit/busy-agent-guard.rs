use super::*;
#[path = "load.rs"]
mod harness;
use yinz_plugin_sdk::{
    json,
    testing::Harness,
    types::{
        agent::{AgentInfo, AgentSource},
        data::{PaneInfo, PaneInfoProcess},
        internal_ids::{PluginId, TabPosition},
    },
    Actor, Json,
};

const PANE: TerminalId = TerminalId::new(3);

fn agent(state: AgentState, detail: &str) -> Option<AgentInfo> {
    Some(AgentInfo {
        kind: "codex".into(),
        state,
        source: AgentSource::Reported,
        detail: Some(detail.into()),
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: None,
        session_id: None,
        run_id: None,
    })
}

fn pane(id: PaneId, agent: Option<AgentInfo>) -> PaneInfo {
    PaneInfo {
        id,
        process: PaneInfoProcess {
            agent,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// `panes` on the second tab, beside panes that must never be guarded.
fn update(test: &mut Harness<Guard>, panes: Vec<PaneInfo>) {
    let bystanders = vec![
        pane(
            PaneId::Plugin(PluginId::new(3)),
            agent(AgentState::Busy, "a plugin pane"),
        ),
        pane(PaneId::Terminal(TerminalId::new(4)), None),
        pane(
            PaneId::Terminal(TerminalId::new(5)),
            agent(AgentState::Idle, ""),
        ),
    ];
    let mut manifest = PaneManifest::default();
    for (tab, panes) in [bystanders, panes].into_iter().enumerate() {
        manifest.panes.insert(TabPosition::new(tab), panes);
    }
    let finished = test
        .update(
            Actor {
                id: 1,
                generation: None,
            },
            Event::PaneUpdate(manifest),
        )
        .unwrap();
    assert!(!finished.render_requested);
}

fn sent(test: &Harness<Guard>) -> Vec<Json> {
    // The first command is the subscription.
    test.commands()[1..]
        .iter()
        .map(|call| json!(call.decoded))
        .collect()
}

fn guard(reason: Option<&str>) -> Json {
    json!({"SetPaneCloseGuard":{"pane_id":PANE,"reason":reason}})
}

#[test]
fn external_fixture_guards_only_while_busy() {
    let terminal = |agent| vec![pane(PaneId::Terminal(PANE), agent)];
    for (name, ended) in [
        ("idle", terminal(agent(AgentState::Idle, ""))),
        ("waiting", terminal(agent(AgentState::Waiting, ""))),
        ("exited", terminal(agent(AgentState::Exited, ""))),
        ("no agent", terminal(None)),
        ("pane gone", vec![]),
    ] {
        let mut test = harness::load(Guard::default(), &["Subscribe"]);
        let mut expected = vec![];
        update(&mut test, terminal(None));
        assert_eq!(sent(&test), expected, "{name}: before the agent");

        expected.push(guard(Some("Agent is still working")));
        for detail in ["Bash", "Bash", "Edit"] {
            update(&mut test, terminal(agent(AgentState::Busy, detail)));
            assert_eq!(sent(&test), expected, "{name}: busy with {detail}");
        }

        expected.push(guard(None));
        for _ in 0..2 {
            update(&mut test, ended.clone());
            assert_eq!(sent(&test), expected, "{name}: ended");
        }
        test.verify().unwrap();
    }
}

#[test]
fn external_fixture_retries_a_refused_command() {
    let mut test = harness::load(Guard::default(), &["Subscribe"]);
    let busy = vec![pane(
        PaneId::Terminal(PANE),
        agent(AgentState::Busy, "Bash"),
    )];
    test.expect_refused(
        C::SetPaneCloseGuard {
            pane_id: PANE,
            reason: Some(REASON.into()),
        },
        "refused",
    )
    .unwrap();
    for sends in [1, 2, 2] {
        update(&mut test, busy.clone());
        assert_eq!(sent(&test), vec![guard(Some(REASON)); sends]);
    }
    test.verify().unwrap();
}
