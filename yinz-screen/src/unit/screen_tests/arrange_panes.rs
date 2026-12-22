//! `ScreenInstruction::ArrangePanes`: finding the tab, and what a success and a refusal send.

use super::tab_groups::tab_with_bar;
use super::*;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use yinz_bus::route::NotificationEnd;
use yinz_types::data::PaneTree;
use yinz_types::internal_ids::TabNumber;
use yinz_types::tab_bar::TabGroupInfo;

const CLIENT: ClientId = ClientId::new(1);
const OTHER_CLIENT: ClientId = ClientId::new(2);
const TAB: TabId = TabId::new(0);
const BAR: PaneId = PaneId::Plugin(crate::PluginId::new(1));
const SIZE: Size = Size {
    cols: 120,
    rows: 41,
};

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn pane(id: u32) -> PaneTree {
    PaneTree::Pane(terminal(id))
}

fn open(screen: &mut Screen, id: u32) {
    screen
        .core
        .tabs
        .get_mut(&TAB)
        .unwrap()
        .new_pane(
            terminal(id),
            None,
            None,
            false,
            true,
            NewPanePlacement::default(),
            Some(CLIENT),
            None,
        )
        .unwrap();
}

/// Tab 0 with a builtin tab bar and terminals 1 to 3, and tab 1 with terminal 9.
fn screen() -> Screen {
    let mut screen = create_non_mirrored_screen(SIZE);
    screen.core.bus.senders = std::mem::take(&mut screen.core.bus.senders).or_sink();
    tab_with_bar(&mut screen, 0, 2, false);
    open(&mut screen, 2);
    open(&mut screen, 3);
    new_tab(&mut screen, 9, TabId::new(1));
    screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    screen.sync_tab_bar_rows().unwrap();
    screen
}

/// Terminal 2 on the left two thirds, 3 above 1 on the right.
fn tree() -> PaneTree {
    PaneTree::Row(vec![
        (2, pane(2)),
        (1, PaneTree::Column(vec![(1, pane(3)), (1, pane(1))])),
    ])
}

/// Run the command on the screen thread's path. Returns its answer and what it published.
fn arrange(
    screen: &mut Screen,
    tree: PaneTree,
) -> (yinz_bus::route::ActionCompletionResult, Vec<&'static str>) {
    let published = Rc::new(RefCell::new(vec![]));
    let observed = published.clone();
    screen.core.publication_observer =
        Some(Box::new(move |label| observed.borrow_mut().push(label)));
    let (tx, mut answer) = tokio::sync::oneshot::channel();
    let mut completion = NotificationEnd::new(tx);
    completion.require_confirmation("not confirmed".into());
    assert!(process_instruction(
        screen,
        &mut EventLoopState::default(),
        ScreenInstruction::ArrangePanes(tree, Some(completion)),
    )
    .unwrap()
    .is_continue());
    screen.core.publication_observer = None;
    let published = published.borrow().clone();
    (answer.try_recv().unwrap(), published)
}

type Rect = (usize, usize, usize, usize);

fn rects(screen: &Screen) -> Vec<(PaneId, Rect)> {
    screen.core.tabs[&TAB]
        .get_tiled_panes()
        .map(|(id, pane)| {
            let geom = pane.position_and_size();
            (
                *id,
                (geom.x, geom.y, geom.cols.as_usize(), geom.rows.as_usize()),
            )
        })
        .collect()
}

fn arranged(bar: usize) -> Vec<(PaneId, Rect)> {
    let rows = SIZE.rows - bar;
    let upper = rows.div_ceil(2);
    vec![
        (terminal(1), (80, bar + upper, 40, rows - upper)),
        (terminal(2), (0, bar, 80, rows)),
        (terminal(3), (80, bar, 40, upper)),
        (BAR, (0, 0, 120, bar)),
    ]
}

#[test]
fn an_arrangement_is_reported_and_rendered_once() {
    let mut screen = screen();
    let (answer, published) = arrange(&mut screen, tree());
    assert_eq!(answer.error_message, None);
    assert_eq!(answer.exit_status, None);
    assert_eq!(published, ["report", "render"]);
    assert_eq!(rects(&screen), arranged(1));
}

#[test]
fn a_refusal_says_why_and_publishes_nothing() {
    let mut screen = screen();
    let before = rects(&screen);
    let focus = screen.get_active_pane_id(&CLIENT);
    let all = |extra: Vec<(u32, PaneTree)>| {
        let named = [1, 2, 3].map(|id| (1, pane(id)));
        PaneTree::Row(named.into_iter().chain(extra).collect())
    };
    for (tree, reason) in [
        (PaneTree::Row(vec![]), "the tree has an empty Row"),
        (
            all(vec![(1, PaneTree::Column(vec![]))]),
            "the tree has an empty Column",
        ),
        (
            PaneTree::Row(vec![(0, pane(1))]),
            "the tree has a Row child with weight 0",
        ),
        (
            all(vec![(1, pane(2))]),
            "the tree names pane terminal_2 twice",
        ),
        (
            all(vec![(1, pane(70)), (1, pane(71))]),
            "the tree names unknown panes: terminal_70, terminal_71",
        ),
        (
            all(vec![(1, pane(9))]),
            "the tree names panes of more than one tab; not in the tab of pane terminal_1: \
             terminal_9",
        ),
        (
            PaneTree::Row(vec![(1, pane(1)), (1, pane(2))]),
            "the tree must name every tiled pane of the tab and no other; missing: terminal_3",
        ),
    ] {
        let (answer, published) = arrange(&mut screen, tree);
        assert_eq!(answer.error_message.as_deref(), Some(reason));
        assert_eq!(answer.exit_status, Some(1), "{reason}");
        assert!(published.is_empty(), "{reason}: {published:?}");
        assert_eq!(rects(&screen), before, "{reason}");
        assert_eq!(screen.get_active_pane_id(&CLIENT), focus, "{reason}");
    }
}

#[test]
fn clients_keep_their_own_focus() {
    let mut screen = screen();
    screen.add_client(OTHER_CLIENT).unwrap();
    screen.set_client_size(OTHER_CLIENT, SIZE).unwrap();
    screen.go_to_tab(TabNumber::new(1), OTHER_CLIENT).unwrap();
    let tab = screen.core.tabs.get_mut(&TAB).unwrap();
    for (client, id) in [(CLIENT, 1), (OTHER_CLIENT, 3)] {
        tab.focus_pane_with_id(terminal(id), false, false, client)
            .unwrap();
    }
    assert_eq!(arrange(&mut screen, tree()).0.error_message, None);
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(terminal(1)));
    assert_eq!(screen.get_active_pane_id(&OTHER_CLIENT), Some(terminal(3)));
}

#[test]
fn one_command_sends_one_batch_of_resizes() {
    let mut screen = create_non_mirrored_screen(SIZE);
    let (writer, writes) = channels::unbounded();
    screen.core.bus.senders = std::mem::take(&mut screen.core.bus.senders).or_sink();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(writer));
    new_tab(&mut screen, 1, TAB);
    open(&mut screen, 2);
    open(&mut screen, 3);
    writes.try_iter().for_each(drop);

    assert_eq!(arrange(&mut screen, tree()).0.error_message, None);

    let writes: Vec<_> = writes.try_iter().map(|(write, _)| write).collect();
    let count = |wanted: fn(&PtyWriteInstruction) -> bool| {
        writes.iter().filter(|write| wanted(write)).count()
    };
    assert_eq!(
        count(|write| matches!(write, PtyWriteInstruction::StartCachingResizes)),
        1
    );
    assert_eq!(
        count(|write| matches!(write, PtyWriteInstruction::ApplyCachedResizes)),
        1
    );
    let position = |wanted: fn(&PtyWriteInstruction) -> bool| writes.iter().position(wanted);
    let start = position(|write| matches!(write, PtyWriteInstruction::StartCachingResizes));
    let end = position(|write| matches!(write, PtyWriteInstruction::ApplyCachedResizes));
    let resizes: Vec<_> = (0..writes.len())
        .filter(|index| matches!(writes[*index], PtyWriteInstruction::ResizePty(..)))
        .collect();
    assert!(!resizes.is_empty());
    assert!(resizes
        .iter()
        .all(|index| start < Some(*index) && Some(*index) < end));
}

#[test]
fn the_tab_bar_still_grows_for_a_second_group() {
    let mut screen = screen();
    assert_eq!(arrange(&mut screen, tree()).0.error_message, None);
    assert_eq!(rects(&screen), arranged(1));
    screen.restore_tab_group(
        TabId::new(1),
        &TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id: 1,
                name: "Other".into(),
            }),
            ..Default::default()
        },
    );
    screen.sync_tab_bar_rows().unwrap();
    assert_eq!(rects(&screen), arranged(2));
}

/// Each container of `layout` as its direction and children, each pane as its size.
fn structure(layout: &TiledPaneLayout) -> String {
    let size = match layout.split_size {
        Some(size) => format!("{size:?}"),
        None => "rest".into(),
    };
    if layout.children.is_empty() {
        return size;
    }
    let children: Vec<_> = layout.children.iter().map(structure).collect();
    format!(
        "{size} {:?}[{}]",
        layout.children_split_direction,
        children.join(", ")
    )
}

#[test]
fn an_arranged_tab_survives_a_saved_layout() {
    let mut screen = screen();
    assert_eq!(arrange(&mut screen, tree()).0.error_message, None);
    let save = |screen: &Screen| {
        let (kdl, _) = yinz_session::session_serialization::serialize_session_layout(
            screen.get_layout_metadata(None, None).into(),
        )
        .unwrap();
        yinz_config::kdl::layout::from_kdl(&kdl, None, None, None)
            .unwrap()
            .tabs
            .remove(0)
            .1
    };
    let saved = save(&screen);

    let mut restored = create_non_mirrored_screen(SIZE);
    restored.core.bus.senders = std::mem::take(&mut restored.core.bus.senders).or_sink();
    let Some(Run::Plugin(bar)) = saved.children[0].run.clone() else {
        panic!("expected the tab bar first in {saved:#?}");
    };
    restored
        .new_tab(TAB, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    // The saved layout lists its panes in slot order: 2, 3, 1.
    restored
        .apply_layout(
            saved.clone(),
            vec![],
            [2, 3, 1].map(|id| (TerminalId::new(id), None)).to_vec(),
            vec![],
            HashMap::from([(bar, vec![crate::PluginId::new(1)])]),
            TAB,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    restored.sync_tab_bar_rows().unwrap();
    for ((id, actual), (expected_id, expected)) in rects(&restored).into_iter().zip(arranged(1)) {
        assert_eq!(id, expected_id);
        let edges = |(x, y, cols, rows): Rect| [x, y, x + cols, y + rows];
        for (a, b) in edges(actual).into_iter().zip(edges(expected)) {
            // The file holds whole percentages.
            assert!(a.abs_diff(b) <= 1, "{id}: {actual:?} is not {expected:?}");
        }
    }
    assert_eq!(structure(&save(&restored)), structure(&saved));
}
