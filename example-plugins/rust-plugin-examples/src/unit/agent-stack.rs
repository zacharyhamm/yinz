use super::*;
#[path = "load.rs"]
mod harness;
use yinz_plugin_sdk::{
    json,
    testing::Harness,
    types::{
        agent::{AgentInfo, AgentSource, AgentState},
        data::{PaneInfoFocus, PaneInfoProcess, PaneManifest},
        internal_ids::{PluginId, TabPosition, TerminalId},
    },
    Actor, Json,
};

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn shell(id: u32) -> PaneInfo {
    PaneInfo {
        id: terminal(id),
        focus: PaneInfoFocus {
            is_selectable: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn agent_in(id: u32, state: AgentState) -> PaneInfo {
    PaneInfo {
        process: PaneInfoProcess {
            agent: Some(AgentInfo {
                kind: "codex".into(),
                state,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: None,
                run_id: None,
            }),
            ..Default::default()
        },
        ..shell(id)
    }
}

fn agent(id: u32) -> PaneInfo {
    agent_in(id, AgentState::Idle)
}

/// A hidden member of a stack list.
fn hidden(mut pane: PaneInfo) -> PaneInfo {
    pane.focus.is_suppressed = true;
    pane.focus.is_stack_list_member = true;
    pane
}

/// The open member of a stack list.
fn open(mut pane: PaneInfo) -> PaneInfo {
    pane.focus.is_stack_list_member = true;
    pane
}

fn start() -> Harness<AgentStack> {
    harness::load(AgentStack::default(), &["Subscribe"])
}

fn update(test: &mut Harness<AgentStack>, tabs: &[Vec<PaneInfo>]) {
    let mut manifest = PaneManifest::default();
    for (position, panes) in tabs.iter().enumerate() {
        manifest
            .panes
            .insert(TabPosition::new(position), panes.clone());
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

fn sent(test: &Harness<AgentStack>) -> Vec<Json> {
    // The first command is the subscription.
    test.commands()[1..]
        .iter()
        .map(|call| json!(call.decoded))
        .collect()
}

fn command(column: &[u32], stack: &[u32]) -> C {
    let column = column.iter().map(|id| (1, PaneTree::Pane(terminal(*id))));
    C::ArrangePanes(PaneTree::Row(vec![
        (2, PaneTree::Column(column.collect())),
        (
            1,
            PaneTree::Stack(stack.iter().map(|id| terminal(*id)).collect()),
        ),
    ]))
}

fn arranged(column: &[u32], stack: &[u32]) -> Json {
    json!(command(column, stack))
}

#[test]
fn external_fixture_arranges_each_tab_around_its_agents() {
    let mut bar = shell(0);
    bar.id = PaneId::Plugin(PluginId::new(1));
    bar.focus.is_selectable = false;
    let mut floating = agent(20);
    floating.focus.is_floating = true;
    let mut suppressed = shell(21);
    suppressed.focus.is_suppressed = true;
    let mut test = start();
    update(
        &mut test,
        &[
            vec![
                bar,
                shell(9),
                open(agent_in(7, AgentState::Exited)),
                shell(2),
                floating,
                suppressed,
                hidden(agent_in(8, AgentState::Busy)),
                hidden(shell(4)),
                hidden(agent(3)),
            ],
            vec![agent(11), shell(10)],
        ],
    );
    assert_eq!(
        sent(&test),
        [arranged(&[9, 2, 4], &[3, 7, 8]), arranged(&[10], &[11])]
    );
    test.verify().unwrap();
}

#[test]
fn external_fixture_sends_arrangements_in_tab_position_order() {
    // Two tabs can easily arrive in position order by chance. Give the
    // earlier tabs higher pane IDs so sorting by pane also fails.
    let tabs: Vec<_> = (1..=16)
        .rev()
        .map(|id| vec![shell(id), agent(100 + id)])
        .collect();
    let mut test = start();
    update(&mut test, &tabs);
    let expected: Vec<_> = (1..=16)
        .rev()
        .map(|id| arranged(&[id], &[100 + id]))
        .collect();
    assert_eq!(sent(&test), expected);
    test.verify().unwrap();
}

#[test]
fn external_fixture_leaves_a_tab_with_one_group_alone() {
    let mut test = start();
    update(
        &mut test,
        &[vec![shell(1), shell(2)], vec![agent(3), agent(4)], vec![]],
    );
    assert_eq!(sent(&test), [] as [Json; 0]);
    test.verify().unwrap();
}

#[test]
fn external_fixture_ignores_order_and_focus() {
    let mut test = start();
    for panes in [
        vec![
            shell(1),
            shell(2),
            open(agent(3)),
            hidden(agent(4)),
            hidden(agent(5)),
        ],
        // Another member is open.
        vec![
            shell(1),
            shell(2),
            open(agent(5)),
            hidden(agent(4)),
            hidden(agent(3)),
        ],
        // Only the hidden members changed places.
        vec![
            shell(1),
            shell(2),
            open(agent(5)),
            hidden(agent(3)),
            hidden(agent(4)),
        ],
        // The user swapped the column panes, and an agent changed its state.
        vec![
            shell(2),
            shell(1),
            open(agent_in(5, AgentState::Busy)),
            hidden(agent(3)),
            hidden(agent(4)),
        ],
    ] {
        update(&mut test, &[panes]);
        assert_eq!(sent(&test), [arranged(&[1, 2], &[3, 4, 5])]);
    }
    test.verify().unwrap();
}

#[test]
fn external_fixture_arranges_again_when_the_groups_change() {
    let mut test = start();
    let mut expected = vec![];
    for (panes, command) in [
        (vec![shell(1), agent(2)], arranged(&[1], &[2])),
        // A pane opens.
        (vec![shell(1), shell(3), agent(2)], arranged(&[1, 3], &[2])),
        // An agent starts in it.
        (vec![shell(1), agent(3), agent(2)], arranged(&[1], &[2, 3])),
        // A pane closes, which brings back the first groups.
        (vec![shell(1), agent(2)], arranged(&[1], &[2])),
    ] {
        expected.push(command);
        for _ in 0..2 {
            update(&mut test, std::slice::from_ref(&panes));
            assert_eq!(sent(&test), expected);
        }
    }
    test.verify().unwrap();
}

#[test]
fn external_fixture_follows_a_tab_whose_position_shifts() {
    let mut test = start();
    let tab = vec![shell(1), agent(2)];
    let expected = [arranged(&[1], &[2])];
    update(&mut test, &[vec![shell(5)], tab.clone()]);
    assert_eq!(sent(&test), expected);
    update(&mut test, &[tab]);
    assert_eq!(sent(&test), expected);
    test.verify().unwrap();
}

#[test]
fn external_fixture_retries_a_refused_arrangement() {
    let mut test = start();
    test.expect_refused(command(&[1], &[2]), "a pane is fullscreen")
        .unwrap();
    for sends in [1, 2, 2] {
        update(&mut test, &[vec![shell(1), agent(2)]]);
        assert_eq!(sent(&test), vec![arranged(&[1], &[2]); sends]);
    }
    test.verify().unwrap();
}
