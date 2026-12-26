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

fn stack(ids: impl IntoIterator<Item = u32>) -> PaneTree {
    PaneTree::Stack(ids.into_iter().map(terminal).collect())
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
    screen_with_bar(2)
}

/// `bar` is the height the layout gives the bar. It takes one row in any case, but a saved
/// layout keeps the configured height.
fn screen_with_bar(bar: usize) -> Screen {
    let mut screen = create_non_mirrored_screen(SIZE);
    screen.core.bus.senders = std::mem::take(&mut screen.core.bus.senders).or_sink();
    tab_with_bar(&mut screen, 0, bar, false);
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

/// Terminals 3 and 2 stacked on the left two thirds, 1 on the right.
fn stack_tree() -> PaneTree {
    PaneTree::Row(vec![(2, stack([3, 2])), (1, pane(1))])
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
fn a_stack_is_reported_and_rendered_once_with_its_hidden_members() {
    for list_mode in [false, true] {
        let mut screen = screen();
        screen.core.stacked_pane_list.set(list_mode);
        // The second time, a stack list hides pane 2 and the tree has to find it.
        for _ in 0..2 {
            let (answer, published) = arrange(&mut screen, stack_tree());
            assert_eq!(answer.error_message, None);
            assert_eq!(published, ["report", "render"]);
            let tab = &screen.core.tabs[&TAB];
            assert_eq!(
                tab.pane_is_hidden_stack_list_member(&terminal(2)),
                list_mode
            );
            let info = tab.pane_infos();
            for (id, hidden, member) in [(1, false, false), (2, true, true), (3, false, true)] {
                let info = info.iter().find(|info| info.id == terminal(id)).unwrap();
                assert_eq!(info.focus.is_suppressed, hidden && list_mode, "{id}");
                assert_eq!(info.focus.is_stack_list_member, member && list_mode, "{id}");
            }
        }
        let (answer, published) =
            arrange(&mut screen, PaneTree::Row(vec![(1, pane(3)), (1, pane(1))]));
        assert!(answer
            .error_message
            .unwrap()
            .ends_with("missing: terminal_2"));
        assert!(published.is_empty());
    }
}

/// `PaneInfo` does not tell which kind of list a hidden member belongs to, so a plugin can name
/// one of a floating list.
#[test]
fn hidden_members_of_a_floating_list_are_refused_and_left_alone() {
    let mut screen = scroll_and_warp::screen_with_a_transferred_floating_stack();
    // The transfer emptied the first tab, which the next instruction would close and report.
    screen.settle_tabs().unwrap();
    let tab_id = TabId::new(1);
    let state = |screen: &Screen| {
        let tab = &screen.core.tabs[&tab_id];
        let mut ids = tab.get_all_pane_ids();
        ids.sort_unstable();
        let geoms: Vec<_> = ids
            .into_iter()
            .map(|id| (id, tab.get_pane_with_id(id).unwrap().position_and_size()))
            .filter(|(id, _)| *id != terminal(9))
            .collect();
        format!("{geoms:?} {:?}", tab.stack_list_snapshot())
    };
    let before = state(&screen);
    let tab = &screen.core.tabs[&tab_id];
    assert!(tab.pane_is_hidden_stack_list_member(&terminal(2)));
    let tiled = tab
        .get_pane_with_id(terminal(9))
        .unwrap()
        .position_and_size();

    for tree in [
        stack([9, 2]),
        PaneTree::Row(vec![(1, pane(9)), (1, pane(2))]),
    ] {
        let (answer, published) = arrange(&mut screen, tree);
        let error = answer.error_message.unwrap();
        assert!(
            error.ends_with("unexpected, not tiled: terminal_2"),
            "{error}"
        );
        assert!(published.is_empty(), "{published:?}");
        assert_eq!(state(&screen), before);
        let geom = screen.core.tabs[&tab_id].get_pane_with_id(terminal(9));
        assert_eq!(geom.unwrap().position_and_size(), tiled);
    }

    assert_eq!(arrange(&mut screen, pane(9)).0.error_message, None);
    assert_eq!(state(&screen), before);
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
fn a_client_returns_from_another_tab_to_the_pane_it_left() {
    for list_mode in [false, true] {
        let mut screen = screen();
        screen.core.stacked_pane_list.set(list_mode);
        screen
            .core
            .tabs
            .get_mut(&TAB)
            .unwrap()
            .focus_pane_with_id(terminal(2), false, false, CLIENT)
            .unwrap();
        screen.go_to_tab(TabNumber::new(2), CLIENT).unwrap();
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(terminal(9)));

        assert_eq!(arrange(&mut screen, stack_tree()).0.error_message, None);

        screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(terminal(2)));
        assert_eq!(stack_of(&screen, 2).1, terminal(2));
    }
}

#[test]
fn one_command_sends_one_batch_of_resizes() {
    for list_mode in [false, true] {
        // The last tree takes the stack of the one before apart.
        sends_one_batch_per_tree(list_mode, [tree(), stack_tree(), tree()]);
    }
}

fn sends_one_batch_per_tree(list_mode: bool, trees: [PaneTree; 3]) {
    let mut screen = create_non_mirrored_screen(SIZE);
    screen.core.stacked_pane_list.set(list_mode);
    let (writer, writes) = channels::unbounded();
    screen.core.bus.senders = std::mem::take(&mut screen.core.bus.senders).or_sink();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(writer));
    new_tab(&mut screen, 1, TAB);
    open(&mut screen, 2);
    open(&mut screen, 3);
    writes.try_iter().for_each(drop);

    for tree in trees {
        assert_eq!(arrange(&mut screen, tree).0.error_message, None);
        assert_one_batch(writes.try_iter().map(|(write, _)| write).collect());
    }
}

fn assert_one_batch(writes: Vec<PtyWriteInstruction>) {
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

fn save(screen: &Screen) -> TiledPaneLayout {
    let (kdl, _) = yinz_session::session_serialization::serialize_session_layout(
        screen.get_layout_metadata(None, None).into(),
    )
    .unwrap();
    yinz_config::kdl::layout::from_kdl(&kdl, None, None, None)
        .unwrap()
        .tabs
        .remove(0)
        .1
}

/// The terminals of `layout`, which holds `ids` in the order of the file, in the order a layout
/// hands them out: the first of each child before the rest.
fn assignment_order(layout: &TiledPaneLayout, ids: &mut impl Iterator<Item = u32>) -> Vec<u32> {
    if layout.children.is_empty() {
        let is_plugin = matches!(layout.run, Some(Run::Plugin(_)));
        return ids.take(usize::from(!is_plugin)).collect();
    }
    let (mut first, mut rest) = (vec![], vec![]);
    for child in &layout.children {
        let mut child = assignment_order(child, ids).into_iter();
        first.extend(child.next());
        rest.extend(child);
    }
    first.extend(rest);
    first
}

/// A new screen with `saved` loaded, its terminals numbered `ids` in the order of the file.
fn load(saved: &TiledPaneLayout, ids: &[u32], list_mode: bool) -> Screen {
    let mut restored = create_non_mirrored_screen(SIZE);
    restored.core.bus.senders = std::mem::take(&mut restored.core.bus.senders).or_sink();
    restored.core.stacked_pane_list.set(list_mode);
    let Some(Run::Plugin(bar)) = saved.children[0].run.clone() else {
        panic!("expected the tab bar first in {saved:#?}");
    };
    restored
        .new_tab(TAB, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    restored
        .apply_layout(
            saved.clone(),
            vec![],
            assignment_order(saved, &mut ids.iter().copied())
                .into_iter()
                .map(|id| (TerminalId::new(id), None))
                .collect(),
            vec![],
            HashMap::from([(bar, vec![crate::PluginId::new(1)])]),
            TAB,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    restored.sync_tab_bar_rows().unwrap();
    restored
}

/// The file holds whole percentages, so an edge can move by a cell.
#[track_caller]
fn assert_close(actual: Rect, expected: Rect) {
    let edges = |(x, y, cols, rows): Rect| [x, y, x + cols, y + rows];
    for (a, b) in edges(actual).into_iter().zip(edges(expected)) {
        assert!(a.abs_diff(b) <= 1, "{actual:?} is not {expected:?}");
    }
}

#[test]
fn an_arranged_tab_survives_a_saved_layout() {
    let mut screen = screen();
    assert_eq!(arrange(&mut screen, tree()).0.error_message, None);
    let saved = save(&screen);
    // The saved layout lists its panes in slot order.
    let restored = load(&saved, &[2, 3, 1], false);
    for ((id, actual), (expected_id, expected)) in rects(&restored).into_iter().zip(arranged(1)) {
        assert_eq!(id, expected_id);
        assert_close(actual, expected);
    }
    assert_eq!(structure(&save(&restored)), structure(&saved));
}

/// Terminal 1 on the left half. On the right half, 2 is above 3, 4 and 5 side by side, with 3 as
/// wide as the other two.
#[test]
fn a_split_inside_another_one_survives_a_saved_layout() {
    let mut screen = screen_with_bar(1);
    open(&mut screen, 4);
    open(&mut screen, 5);
    let side_by_side = |left: PaneTree, right: PaneTree| PaneTree::Row(vec![(1, left), (1, right)]);
    let tree = side_by_side(
        pane(1),
        PaneTree::Column(vec![
            (1, pane(2)),
            (1, side_by_side(pane(3), side_by_side(pane(4), pane(5)))),
        ]),
    );
    assert_eq!(arrange(&mut screen, tree).0.error_message, None);
    let live = rects(&screen);
    assert_eq!(
        live,
        [
            (terminal(1), (0, 1, 60, 40)),
            (terminal(2), (60, 1, 60, 20)),
            (terminal(3), (60, 21, 30, 20)),
            (terminal(4), (90, 21, 15, 20)),
            (terminal(5), (105, 21, 15, 20)),
            (BAR, (0, 0, 120, 1)),
        ]
    );

    let saved = save(&screen);
    let restored = load(&saved, &[1, 2, 3, 4, 5], false);
    for ((id, actual), (expected_id, expected)) in rects(&restored).into_iter().zip(live) {
        assert_eq!(id, expected_id);
        assert_close(actual, expected);
    }
    assert_eq!(structure(&save(&restored)), structure(&saved));
}

/// The members of the stack holding `id` in order, its open member and its whole rectangle.
fn stack_of(screen: &Screen, id: u32) -> (Vec<PaneId>, PaneId, Rect) {
    let tab = &screen.core.tabs[&TAB];
    let geom = |id| tab.get_pane_with_id(id).unwrap().position_and_size();
    let lists = tab.stack_list_snapshot();
    if let Some(list) = lists
        .iter()
        .find(|list| list.members.contains(&terminal(id)))
    {
        let whole = geom(list.visible);
        return (
            list.members.clone(),
            list.visible,
            (
                whole.x,
                whole.y,
                whole.cols.as_usize(),
                whole.rows.as_usize(),
            ),
        );
    }
    let stack_id = geom(terminal(id)).stacked;
    assert!(stack_id.is_some(), "{id} is not in a stack");
    let mut members: Vec<_> = tab
        .get_tiled_panes()
        .map(|(id, pane)| (*id, pane.position_and_size()))
        .filter(|(_, geom)| geom.stacked == stack_id)
        .collect();
    members.sort_by_key(|(_, geom)| geom.y);
    let first = members[0].1;
    let rows = members.iter().map(|(_, geom)| geom.rows.as_usize()).sum();
    let open = members
        .iter()
        .find(|(_, geom)| geom.is_expanded_in_stack())
        .unwrap()
        .0;
    (
        members.into_iter().map(|(id, _)| id).collect(),
        open,
        (first.x, first.y, first.cols.as_usize(), rows),
    )
}

#[track_caller]
fn assert_same_stack(actual: (Vec<PaneId>, PaneId, Rect), expected: &(Vec<PaneId>, PaneId, Rect)) {
    assert_eq!((&actual.0, actual.1), (&expected.0, expected.1));
    assert_close(actual.2, expected.2);
}

#[test]
fn an_arranged_stack_survives_a_saved_layout() {
    for list_mode in [false, true] {
        let mut screen = screen();
        screen.core.stacked_pane_list.set(list_mode);
        for id in [4, 5] {
            open(&mut screen, id);
        }
        // Pane 5 has the focus and is open in the middle of the stack.
        let tree = PaneTree::Row(vec![
            (3, stack([4, 5, 1])),
            (1, PaneTree::Column(vec![(1, pane(3)), (1, pane(2))])),
        ]);
        assert_eq!(arrange(&mut screen, tree).0.error_message, None);
        let expected = stack_of(&screen, 1);
        assert_eq!(expected.0, [4, 5, 1].map(terminal));
        assert_eq!((expected.1, expected.2), (terminal(5), (0, 1, 90, 40)));

        let saved = save(&screen);
        let restored = load(&saved, &[4, 5, 1, 3, 2], list_mode);
        assert_eq!(restored.core.tabs[&TAB].has_stack_lists(), list_mode);
        assert_same_stack(stack_of(&restored, 1), &expected);
        let others = |screen: &Screen| {
            rects(screen)
                .into_iter()
                .filter(|(id, _)| [terminal(2), terminal(3)].contains(id))
                .collect::<Vec<_>>()
        };
        for ((id, actual), (expected_id, expected)) in
            others(&restored).into_iter().zip(others(&screen))
        {
            assert_eq!(id, expected_id);
            assert_close(actual, expected);
        }
        assert_eq!(structure(&save(&restored)), structure(&saved));
    }
}

/// Two stacks side by side, as low as their members allow, with opposite ends open. Rows of one
/// stack then start where rows of the other do without either being open there.
#[test]
fn side_by_side_stacks_keep_their_share_in_a_saved_layout() {
    // The order of the IDs matters: read pane by pane in this order, the row of stacks shows no
    // percentage. Terminal 9 is in the other tab.
    let left = [1, 10, 11, 12, 13, 14];
    let right = [2, 4, 5, 6, 7, 8];
    for list_mode in [false, true] {
        // With a second row for the bar, a quarter of the rest would be too low when loaded.
        let mut screen = screen_with_bar(1);
        for id in (4..=8).chain(10..=14) {
            open(&mut screen, id);
        }
        screen.core.stacked_pane_list.set(list_mode);
        let tree = PaneTree::Column(vec![
            (1, PaneTree::Row(vec![(1, stack(left)), (1, stack(right))])),
            (3, pane(3)),
        ]);
        assert_eq!(arrange(&mut screen, tree).0.error_message, None);
        for id in [left[0], right[5]] {
            screen
                .core
                .tabs
                .get_mut(&TAB)
                .unwrap()
                .focus_pane_with_id(terminal(id), false, false, CLIENT)
                .unwrap();
        }
        let expected = [stack_of(&screen, left[0]), stack_of(&screen, right[0])];
        assert_eq!(
            expected,
            [
                (left.map(terminal).to_vec(), terminal(1), (0, 1, 60, 10)),
                (right.map(terminal).to_vec(), terminal(8), (60, 1, 60, 10)),
            ]
        );

        let saved = save(&screen);
        assert_eq!(
            saved.children[1].split_size,
            Some(yinz_types::geometry::SplitSize::Percent(25)),
            "{}",
            structure(&saved)
        );
        let ids: Vec<_> = left.into_iter().chain(right).chain([3]).collect();
        let mut restored = load(&saved, &ids, list_mode);
        for expected in &expected {
            let PaneId::Terminal(member) = expected.1 else {
                unreachable!()
            };
            assert_same_stack(stack_of(&restored, member.get()), expected);
        }
        assert_eq!(structure(&save(&restored)), structure(&saved));

        restored
            .resize_to_screen(Size {
                cols: SIZE.cols,
                rows: 81,
            })
            .unwrap();
        for (id, x) in [(left[0], 0), (right[0], 60)] {
            assert_close(stack_of(&restored, id).2, (x, 1, 60, 20));
        }
    }
}
