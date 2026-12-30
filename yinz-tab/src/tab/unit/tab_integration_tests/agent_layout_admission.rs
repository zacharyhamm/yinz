//! Tiled agent and controller worker placement through swap layouts and split fallback.

use super::*;
use crate::tab::swap_layouts::SwapLayouts;
use yinz_panes::layout_applier::LayoutPane;
use yinz_panes::panes::PaneCollection;
use yinz_types::agent::launch::LaunchReason;
use yinz_types::input::layout::{Layout, Run, RunPluginOrAlias};
use yinz_types::internal_ids::PluginId;

pub(super) const TAB_BAR: PaneId = PaneId::Plugin(PluginId::new(1));
pub(super) const STATUS_BAR: PaneId = PaneId::Plugin(PluginId::new(2));
pub(super) const SHELL: PaneId = PaneId::Terminal(TerminalId::new(1));

fn agent(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

/// The shipped default layout and swap layouts, with the plugin aliases resolved as the default
/// config resolves them.
pub(super) fn shipped_default_layout() -> Layout {
    let layout = shipped_layout(|kdl| {
        kdl.replace(r#"location="tab-bar""#, r#"location="yinz:tab-bar""#)
            .replace(r#"location="status-bar""#, r#"location="yinz:status-bar""#)
    });
    assert!(layout
        .swap_tiled_layouts
        .iter()
        .any(|(_, name)| name.as_deref() == Some("vertical")));
    layout
}

/// The shipped default layout and swap layouts, after `edit`.
pub(super) fn shipped_layout(edit: impl Fn(String) -> String) -> Layout {
    let read = |kdl: &[u8]| edit(String::from_utf8(kdl.to_vec()).unwrap());
    let layout = read(yinz_config::assets::DEFAULT_LAYOUT);
    let swap = read(yinz_config::assets::DEFAULT_SWAP_LAYOUT);
    yinz_config::kdl::layout::from_kdl(
        &layout,
        Some("default.kdl".into()),
        Some(("default.swap.kdl", &swap)),
        None,
    )
    .unwrap()
}

pub(super) fn plugin_ids() -> HashMap<RunPluginOrAlias, Vec<crate::PluginId>> {
    [("yinz:tab-bar", TAB_BAR), ("yinz:status-bar", STATUS_BAR)]
        .into_iter()
        .map(|(url, id)| {
            let run =
                yinz_runtime::plugin_location::run_plugin_or_alias_from_url(url, &None, None, None)
                    .unwrap();
            let PaneId::Plugin(id) = id else {
                unreachable!()
            };
            (run, vec![id])
        })
        .collect()
}

fn agent_run() -> Option<Run> {
    Some(Run::Command(RunCommand {
        command: "claude".into(),
        ..Default::default()
    }))
}

/// A tab with the shipped default layout holding one shell, its UI plugins loaded.
pub(super) fn default_tab() -> Tab {
    let layout = shipped_default_layout();
    let (base_layout, floating_layout) = layout.template.clone().unwrap();
    let mut tab = tab_with_swap_layouts_of(
        &layout,
        base_layout,
        floating_layout,
        &[TerminalId::new(1)],
        &[],
    );
    tab.set_pane_selectable(TAB_BAR, false);
    tab.set_pane_selectable(STATUS_BAR, false);
    assert!(tab.get_pane_with_id(SHELL).is_some());
    tab
}

/// A tab with the swap layouts of `layout`, its UI plugins not loaded yet.
pub(super) fn tab_with_swap_layouts_of(
    layout: &Layout,
    base_layout: TiledPaneLayout,
    floating_layout: Vec<FloatingPaneLayout>,
    terminal_ids: &[TerminalId],
    floating_terminal_ids: &[TerminalId],
) -> Tab {
    let mut tab = create_new_tab_with_swap_layouts(
        Size {
            cols: 240,
            rows: 50,
        },
        ModeInfo::default(),
        (vec![], vec![]),
        None,
        true,
        true,
    );
    tab.tiled_panes.drain();
    tab.is_pending = true;
    tab.swap_layouts = SwapLayouts::new(
        (
            layout.swap_tiled_layouts.clone(),
            layout.swap_floating_layouts.clone(),
        ),
        tab.display_area.clone(),
    );
    tab.apply_layout(
        base_layout,
        floating_layout,
        terminal_ids.iter().map(|id| (*id, None)).collect(),
        floating_terminal_ids.iter().map(|id| (*id, None)).collect(),
        plugin_ids(),
        ClientId::new(1),
        None,
    )
    .unwrap();
    tab
}

fn select_swap_layout(tab: &mut Tab, name: &str) {
    for _ in 0..10 {
        if tab.swap_layout_info().0.as_deref() == Some(name) {
            assert!(!tab.swap_layouts.is_tiled_damaged());
            return;
        }
        tab.next_swap_layout().unwrap();
    }
    panic!("swap layout {name} never became current");
}

fn admit(tab: &mut Tab, id: PaneId) -> Result<(), LaunchReason> {
    tab.new_tiled_agent_pane(
        id,
        None,
        agent_run(),
        false,
        None,
        &mut None,
        None,
        true,
        false,
    )
}

/// The distinct left edges of the content panes: one per column of a columnar layout.
fn content_columns(tab: &Tab) -> Vec<usize> {
    let mut columns: Vec<usize> = tab
        .get_tiled_panes()
        .filter(|(id, _)| **id != TAB_BAR && **id != STATUS_BAR)
        .map(|(_, pane)| pane.position_and_size().x)
        .collect();
    columns.sort_unstable();
    columns.dedup();
    columns
}

fn assert_active_layout(tab: &Tab, name: &str) {
    assert_eq!(
        tab.swap_layout_info(),
        (Some(name.to_owned()), false),
        "the swap layout stays selected and clean"
    );
}

#[test]
fn agents_follow_the_selected_layout_and_a_close_reapplies_it() {
    let mut tab = default_tab();
    select_swap_layout(&mut tab, "three-columns");
    assert_eq!(content_columns(&tab).len(), 1);

    for (id, columns) in [(2, 2), (3, 3), (4, 3)] {
        assert!(matches!(admit(&mut tab, agent(id)), Ok(())));
        assert!(tab.tiled_panes.panes_contain(&agent(id)));
        assert_active_layout(&tab, "three-columns");
        assert_eq!(content_columns(&tab).len(), columns, "after agent {id}");
    }

    tab.close_pane(agent(4), false, None);
    assert_active_layout(&tab, "three-columns");
    assert_eq!(content_columns(&tab).len(), 3);
    tab.close_pane(agent(3), false, None);
    assert_active_layout(&tab, "three-columns");
    assert_eq!(content_columns(&tab).len(), 2);
}

#[test]
fn an_agent_does_not_take_focus() {
    let mut tab = default_tab();
    let client_id = ClientId::new(1);
    let focused = tab.get_active_pane_id(client_id);
    assert!(matches!(admit(&mut tab, agent(2)), Ok(())));
    assert_eq!(tab.get_active_pane_id(client_id), focused);
}

#[test]
fn a_manual_resize_is_replaced_by_the_selected_layout() {
    let mut tab = default_tab();
    select_swap_layout(&mut tab, "three-columns");
    admit(&mut tab, agent(2)).unwrap();
    admit(&mut tab, agent(3)).unwrap();
    let expected_columns = content_columns(&tab);
    assert_eq!(expected_columns.len(), 3);
    tab.close_pane(agent(3), false, None);
    tab.resize(
        ClientId::new(1),
        ResizeStrategy::new(Resize::Increase, Some(Direction::Right)),
    )
    .unwrap();
    assert!(tab.swap_layouts.is_tiled_damaged());

    admit(&mut tab, agent(3)).unwrap();
    assert_active_layout(&tab, "three-columns");
    assert_eq!(content_columns(&tab), expected_columns);
}

#[test]
fn without_auto_layout_an_agent_splits_in_the_same_tab() {
    let mut tab = default_tab();
    select_swap_layout(&mut tab, "three-columns");
    admit(&mut tab, agent(2)).unwrap();
    tab.update_auto_layout(false);
    admit(&mut tab, agent(3)).unwrap();
    assert!(tab.tiled_panes.panes_contain(&agent(3)));
    assert_eq!(tab.swap_layout_info(), (Some("three-columns".into()), true));
    assert!(
        content_columns(&tab).len() < 3
            || region(&mut tab, agent(2)).2 != region(&mut tab, agent(3)).2
    );
}

#[test]
fn agent_uses_the_next_layout_when_the_selected_variant_cannot_fit() {
    let mut tab = tab_from_worker_layout(
        r#"layout {
            pane
            swap_tiled_layout name="selected" {
                tab exact_panes=1 { pane; }
                tab exact_panes=2 split_direction="vertical" { pane size=1000; pane; }
            }
            swap_tiled_layout name="rows" {
                tab exact_panes=2 { pane; pane; }
            }
        }"#,
        1,
    );
    select_swap_layout(&mut tab, "selected");
    admit(&mut tab, agent(2)).unwrap();
    assert_active_layout(&tab, "rows");
    assert_eq!(content_columns(&tab).len(), 1);
}

#[test]
fn an_agent_splits_when_no_swap_layout_can_hold_it() {
    let mut tab = tab_from_worker_layout("layout { pane; }", 1);
    assert_active_layout(&tab, "BASE");
    admit(&mut tab, agent(2)).unwrap();
    assert!(tab.tiled_panes.panes_contain(&agent(2)));
    assert_eq!(tab.swap_layout_info(), (Some("BASE".into()), true));
}

#[test]
fn an_agent_is_rejected_when_the_tab_cannot_fit_a_split() {
    let mut tab = create_new_tab_with_swap_layouts(
        Size {
            cols: yinz_panes::pane::MIN_TERMINAL_WIDTH,
            rows: yinz_panes::pane::MIN_TERMINAL_HEIGHT,
        },
        ModeInfo::default(),
        (vec![], vec![]),
        None,
        true,
        true,
    );
    let before = tab.get_pane_with_id(SHELL).unwrap().position_and_size();
    assert_eq!(
        admit(&mut tab, agent(2)),
        Err(LaunchReason::InsufficientRoom)
    );
    assert!(tab.get_pane_with_id(agent(2)).is_none());
    assert_eq!(
        tab.get_pane_with_id(SHELL).unwrap().position_and_size(),
        before
    );
}

#[test]
fn an_agent_splits_only_the_flexible_axis_of_a_fixed_size_pane() {
    for fixed_height in [true, false] {
        let mut tab = tab_from_worker_layout("layout { pane; }", 1);
        tab.auto_layout = false;
        let pane = tab.get_pane_with_id_mut(SHELL).unwrap();
        let mut geom = pane.position_and_size();
        if fixed_height {
            geom.rows = yinz_types::pane_size::Dimension::fixed(geom.rows.as_usize());
        } else {
            geom.cols = yinz_types::pane_size::Dimension::fixed(geom.cols.as_usize());
        }
        pane.set_geom(geom);

        admit(&mut tab, agent(2)).unwrap();
        let old = tab.get_pane_with_id(SHELL).unwrap().position_and_size();
        let new = tab.get_pane_with_id(agent(2)).unwrap().position_and_size();
        if fixed_height {
            assert_eq!((old.rows, new.rows), (geom.rows, geom.rows));
            assert_eq!(old.x + old.cols.as_usize(), new.x);
        } else {
            assert_eq!((old.cols, new.cols), (geom.cols, geom.cols));
            assert_eq!(old.y + old.rows.as_usize(), new.y);
        }
    }
}

#[test]
fn an_agent_past_the_pane_limit_is_rejected() {
    let mut tab = default_tab();
    tab.max_panes = Some(tab.get_tiled_pane_ids().len());
    assert!(matches!(
        admit(&mut tab, agent(2)),
        Err(LaunchReason::PaneLimit)
    ));
    assert!(tab.get_pane_with_id(agent(2)).is_none());
}

fn worker(tab: &mut Tab, controller: PaneId, id: PaneId) {
    tab.admit_controller_worker(controller, id, None, agent_run())
        .unwrap();
}

fn ordinary_pane(tab: &mut Tab, id: PaneId) {
    tab.new_tiled_pane(id, None, None, false, false, true, None, None, None)
        .unwrap();
}

fn region(tab: &mut Tab, member: PaneId) -> (usize, usize, usize, usize) {
    let visible = tab
        .stack_list_id_of_member(&member)
        .and_then(|id| tab.stack_lists.get(&id))
        .map_or(member, |list| list.visible);
    let g = tab.tiled_panes.worker_region_geometry(visible).unwrap();
    (g.x, g.y, g.cols.as_usize(), g.rows.as_usize())
}

#[test]
fn controller_worker_stack_occupies_one_slot_through_layout_changes_and_closure() {
    let client = ClientId::new(1);
    for list_mode in [false, true] {
        // Compare every rectangle with the same layout holding one ordinary pane in the
        // worker slot. In particular the third column cannot come from splitting the controller.
        let mut tab = default_tab();
        let mut reference = default_tab();
        tab.stacked_pane_list.set(list_mode);
        for t in [&mut tab, &mut reference] {
            select_swap_layout(t, "three-columns");
            ordinary_pane(t, agent(2));
        }
        let focus = tab.get_active_pane_id(client);
        ordinary_pane(&mut reference, agent(3));
        worker(&mut tab, SHELL, agent(3));
        let first_region = region(&mut reference, agent(3));
        assert_eq!(content_columns(&tab).len(), 3);
        assert_eq!(region(&mut tab, agent(3)), first_region);
        assert_eq!(tab.get_active_pane_id(client), focus);
        assert_active_layout(&tab, "three-columns");
        worker(&mut tab, SHELL, agent(4));
        assert_eq!(region(&mut tab, agent(4)), first_region);
        assert_eq!(tab.get_active_pane_id(client), focus);
        assert_active_layout(&tab, "three-columns");

        ordinary_pane(&mut tab, agent(5));
        ordinary_pane(&mut reference, agent(5));
        for layout in ["three-columns", "quad"] {
            for t in [&mut tab, &mut reference] {
                select_swap_layout(t, layout);
            }
            for id in [SHELL, agent(2), agent(3), agent(5)] {
                assert_eq!(
                    region(&mut tab, id),
                    region(&mut reference, id),
                    "{layout}: {id:?}"
                );
            }
            assert_eq!(region(&mut tab, agent(4)), region(&mut reference, agent(3)));
            assert_eq!(tab.get_active_pane_id(client), focus);
            assert_eq!(tab.worker_region_members(agent(4)).len(), 2);
        }
        let incarnation = tab.worker_region_id(SHELL).unwrap().to_owned();
        tab.close_pane(agent(3), false, None);
        assert_eq!(tab.owned_workers(SHELL), &[agent(4)]);
        assert_eq!(tab.worker_region_id(SHELL), Some(incarnation.as_str()));
        assert_eq!(region(&mut tab, agent(4)), region(&mut reference, agent(3)));
        assert_active_layout(&tab, "quad");
        worker(&mut tab, SHELL, agent(6));
        for t in [&mut tab, &mut reference] {
            t.previous_swap_layout().unwrap();
            assert_active_layout(t, "three-columns");
        }
        assert_eq!(region(&mut tab, agent(6)), region(&mut reference, agent(3)));
        tab.close_pane(agent(4), false, None);
        tab.close_pane(agent(6), false, None);
        reference.close_pane(agent(3), false, None);
        assert!(tab.worker_region_id(SHELL).is_none());
        assert_active_layout(&tab, "three-columns");
        for id in [SHELL, agent(2), agent(5)] {
            assert_eq!(region(&mut tab, id), region(&mut reference, id));
        }
        assert_eq!(tab.get_active_pane_id(client), focus);
    }
}

#[test]
fn separate_controller_worker_stacks_follow_the_layout_independently() {
    let mut tab = default_tab();
    select_swap_layout(&mut tab, "three-columns");
    ordinary_pane(&mut tab, agent(2));
    worker(&mut tab, SHELL, agent(3));
    worker(&mut tab, SHELL, agent(4));
    worker(&mut tab, agent(2), agent(5));
    worker(&mut tab, agent(2), agent(6));
    select_swap_layout(&mut tab, "quad");
    tab.revalidate_worker_stacks();
    assert_eq!(tab.owned_workers(SHELL), &[agent(3), agent(4)]);
    assert_eq!(tab.owned_workers(agent(2)), &[agent(5), agent(6)]);
    assert_eq!(region(&mut tab, agent(3)), region(&mut tab, agent(4)));
    assert_eq!(region(&mut tab, agent(5)), region(&mut tab, agent(6)));
    assert_ne!(region(&mut tab, agent(3)), region(&mut tab, agent(5)));
    tab.close_pane(agent(3), false, None);
    tab.close_pane(agent(4), false, None);
    assert_active_layout(&tab, "quad");
    assert_eq!(region(&mut tab, agent(5)), region(&mut tab, agent(6)));
}

#[test]
fn controller_worker_stack_preserves_a_manually_resized_layout() {
    let mut tab = default_tab();
    select_swap_layout(&mut tab, "three-columns");
    ordinary_pane(&mut tab, agent(2));
    tab.resize_pane_with_id(
        ResizeStrategy::new(Resize::Increase, Some(Direction::Right)),
        SHELL,
    )
    .unwrap();
    let unrelated = region(&mut tab, agent(2));
    assert!(tab.swap_layouts.is_tiled_damaged());
    worker(&mut tab, SHELL, agent(3));
    let split_region = region(&mut tab, agent(3));
    worker(&mut tab, SHELL, agent(4));
    assert_eq!(region(&mut tab, agent(4)), split_region);
    tab.close_pane(agent(3), false, None);
    assert_eq!(region(&mut tab, agent(4)), split_region);
    assert!(tab.swap_layouts.is_tiled_damaged());
    tab.close_pane(agent(4), false, None);
    assert!(tab.swap_layouts.is_tiled_damaged());
    assert_eq!(region(&mut tab, agent(2)), unrelated);
}

#[test]
fn a_floating_controller_keeps_focus_while_its_workers_use_the_active_tiled_layout() {
    let mut tab = default_tab();
    select_swap_layout(&mut tab, "three-columns");
    ordinary_pane(&mut tab, agent(2));
    let floating = agent(3);
    tab.new_floating_pane(floating, None, None, false, true, None, None)
        .unwrap();
    let client = ClientId::new(1);
    assert_eq!(tab.get_active_pane_id(client), Some(floating));
    let floating_geom = tab.get_pane_with_id(floating).unwrap().position_and_size();
    for id in [agent(4), agent(5)] {
        worker(&mut tab, floating, id);
        assert_eq!(tab.get_active_pane_id(client), Some(floating));
        assert_eq!(
            tab.get_pane_with_id(floating).unwrap().position_and_size(),
            floating_geom
        );
        assert_eq!(
            tab.swap_layouts.tiled_layout_info(),
            (Some("three-columns".into()), false)
        );
        assert_eq!(content_columns(&tab).len(), 3);
    }
    assert_eq!(region(&mut tab, agent(4)), region(&mut tab, agent(5)));
}

#[test]
fn worker_stack_uses_the_independent_column_of_a_mixed_stacked_layout() {
    let mut tab = default_tab();
    select_swap_layout(&mut tab, "three-columns");
    ordinary_pane(&mut tab, agent(2));
    worker(&mut tab, SHELL, agent(3));
    worker(&mut tab, SHELL, agent(4));
    select_swap_layout(&mut tab, "half-stacked");
    tab.revalidate_worker_stacks();
    assert_eq!(tab.owned_workers(SHELL), &[agent(3), agent(4)]);
    assert_eq!(region(&mut tab, agent(3)).0, 0);
    assert_eq!(region(&mut tab, agent(3)), region(&mut tab, agent(4)));
    assert_eq!(region(&mut tab, SHELL), region(&mut tab, agent(2)));
    assert_ne!(region(&mut tab, SHELL), region(&mut tab, agent(3)));
}

#[test]
fn worker_stack_skips_shared_and_undersized_layout_regions() {
    let layout = yinz_config::kdl::layout::from_kdl(
        r#"
        layout {
            pane
            swap_tiled_layout name="columns" { tab { pane split_direction="vertical" { children; }; }; }
            swap_tiled_layout name="shared" { tab { pane stacked=true { children; }; }; }
            swap_tiled_layout name="short" { tab { pane; pane size=5 command="claude"; }; }
            swap_tiled_layout name="rows" { tab { pane { children; }; }; }
        }
    "#,
        None,
        None,
        None,
    )
    .unwrap();
    let mut tab = create_new_tab_with_swap_layouts(
        Size {
            cols: 100,
            rows: 30,
        },
        ModeInfo::default(),
        (layout.swap_tiled_layouts, vec![]),
        None,
        true,
        true,
    );
    worker(&mut tab, SHELL, agent(2));
    worker(&mut tab, SHELL, agent(3));
    assert_active_layout(&tab, "columns");
    // A shared stack would mix the controller with its workers. The next layout's command
    // slot is tall enough for one worker, but its title row leaves four rows for the second.
    tab.next_swap_layout().unwrap();
    assert_active_layout(&tab, "rows");
    assert_eq!(region(&mut tab, agent(2)), region(&mut tab, agent(3)));
    assert_ne!(region(&mut tab, SHELL), region(&mut tab, agent(2)));
    tab.close_pane(agent(2), false, None);
    tab.previous_swap_layout().unwrap();
    assert_active_layout(&tab, "short");
    assert_eq!(region(&mut tab, agent(3)).3, 5);
    assert_eq!(
        tab.admit_controller_worker(SHELL, agent(4), None, agent_run()),
        Err(LaunchReason::InsufficientRoom)
    );
    assert_eq!(tab.owned_workers(SHELL), &[agent(3)]);
    assert_active_layout(&tab, "short");
}

fn tab_from_worker_layout(kdl: &str, terminals: u32) -> Tab {
    let layout = yinz_config::kdl::layout::from_kdl(kdl, None, None, None).unwrap();
    let (base, floating) = layout.template.unwrap();
    let ids = (1..=terminals)
        .map(|id| (TerminalId::new(id), None))
        .collect();
    create_new_tab_with_swap_layouts(
        Size {
            cols: 100,
            rows: 30,
        },
        ModeInfo::default(),
        (layout.swap_tiled_layouts, vec![]),
        Some((base, floating, ids, vec![], plugin_ids())),
        true,
        true,
    )
}

#[test]
fn reordered_classic_worker_stack_survives_cycling_and_automatic_relayout() {
    let mut tab = tab_from_worker_layout(
        r#"
        layout {
            pane
            swap_tiled_layout name="columns" { tab { pane split_direction="vertical" { children; }; }; }
            swap_tiled_layout name="rows" { tab { pane { children; }; }; }
        }
        "#,
        1,
    );
    let workers = [agent(2), agent(3), agent(4)];
    for id in workers {
        worker(&mut tab, SHELL, id);
    }
    assert_active_layout(&tab, "columns");
    let incarnation = tab.worker_region_id(SHELL).unwrap().to_owned();
    let client = ClientId::new(1);
    tab.focus_pane_with_id(workers[1], false, false, client)
        .unwrap();
    tab.move_pane_by_pane_id(workers[1], Some(Direction::Up));
    tab.focus_pane_with_id(SHELL, false, false, client).unwrap();

    let assert_stack = |tab: &Tab| {
        let mut displayed =
            workers.map(|id| (id, tab.get_pane_with_id(id).unwrap().position_and_size()));
        displayed.sort_by_key(|(_, geom)| geom.y);
        let stack = displayed[0].1.stacked.unwrap();
        assert!(displayed
            .iter()
            .all(|(_, geom)| geom.stacked == Some(stack)));
        assert_eq!(
            displayed.map(|(id, geom)| (id, geom.is_expanded_in_stack())),
            [(agent(3), true), (agent(2), false), (agent(4), false)]
        );
        assert_eq!(tab.owned_workers(SHELL), workers);
        assert_eq!(tab.worker_region_id(SHELL), Some(incarnation.as_str()));
    };
    assert_stack(&tab);
    let column = region(&mut tab, workers[0]);
    tab.next_swap_layout().unwrap();
    assert_active_layout(&tab, "rows");
    assert_stack(&tab);
    let row = region(&mut tab, workers[0]);
    assert_ne!(row, column);
    ordinary_pane(&mut tab, agent(5));
    assert_active_layout(&tab, "rows");
    assert_stack(&tab);
    assert_ne!(region(&mut tab, workers[0]), row);
}

#[test]
fn cycling_without_a_fitting_alternative_preserves_focus_and_expansion() {
    let client = ClientId::new(1);
    for alternatives in [
        "",
        r#"swap_tiled_layout name="three" { tab exact_panes=3 { pane { children; }; }; }
           swap_tiled_layout name="four" { tab exact_panes=4 { pane { children; }; }; }"#,
    ] {
        let mut tab = tab_from_worker_layout(
            &format!(
                r#"layout {{
                pane stacked=true {{ pane expanded=true focus=true; pane; }}
                {alternatives}
            }}"#
            ),
            2,
        );
        let panes = [SHELL, agent(2)];
        let geoms =
            |tab: &Tab| panes.map(|id| tab.get_pane_with_id(id).unwrap().position_and_size());
        assert_eq!(tab.get_active_pane_id(client), Some(SHELL));
        tab.focus_pane_with_id(agent(2), false, false, client)
            .unwrap();
        let before = geoms(&tab);
        assert!(before[1].is_expanded_in_stack());
        for cycle in [Tab::next_swap_layout, Tab::previous_swap_layout] {
            cycle(&mut tab).unwrap();
            assert_active_layout(&tab, "BASE");
            assert_eq!(tab.get_active_pane_id(client), Some(agent(2)));
            assert_eq!(geoms(&tab), before);
        }
        tab.toggle_active_pane_fullscreen(client);
        let migrated = tab.swap_layouts.migration_state();
        tab.swap_layouts.restore_migration(migrated);
        tab.previous_swap_layout().unwrap();
        assert_eq!(tab.tiled_panes.fullscreen_pane_id(), Some(agent(2)));
        assert_active_layout(&tab, "BASE");
        tab.toggle_active_pane_fullscreen(client);

        // Repairing the same layout still applies its declared focus and expansion.
        tab.swap_layouts.set_is_tiled_damaged();
        tab.next_swap_layout().unwrap();
        assert_active_layout(&tab, "BASE");
        assert_eq!(tab.get_active_pane_id(client), Some(SHELL));
        assert!(geoms(&tab)[0].is_expanded_in_stack());
    }
}

#[test]
fn cycling_marks_the_current_layout_damaged_when_it_no_longer_fits() {
    for cycle in [Tab::next_swap_layout, Tab::previous_swap_layout] {
        let mut tab = tab_from_worker_layout("layout { pane; }", 1);
        tab.update_auto_layout(false);
        ordinary_pane(&mut tab, agent(2));
        assert_active_layout(&tab, "BASE");
        cycle(&mut tab).unwrap();
        assert_eq!(tab.swap_layout_info(), (Some("BASE".into()), true));
    }
}

#[test]
fn background_worker_keeps_focused_stack_member_expanded() {
    let mut tab = tab_from_worker_layout(
        r#"
        layout {
            pane focus=true
            pane command="sibling"
            swap_tiled_layout name="workers" {
                tab exact_panes=3 split_direction="vertical" {
                    pane stacked=true {
                        pane
                        pane command="sibling" expanded=true
                    }
                    pane command="claude"
                }
            }
        }
    "#,
        2,
    );
    let client = ClientId::new(1);
    assert_eq!(tab.get_active_pane_id(client), Some(SHELL));
    worker(&mut tab, SHELL, agent(3));
    assert_active_layout(&tab, "workers");
    assert_eq!(tab.get_active_pane_id(client), Some(SHELL));
    let shell = tab.get_pane_with_id(SHELL).unwrap().position_and_size();
    let sibling = tab.get_pane_with_id(agent(2)).unwrap().position_and_size();
    assert!(shell.stacked.is_some());
    assert_eq!(shell.stacked, sibling.stacked);
    assert!(shell.rows.as_usize() > 1);
    assert_eq!(sibling.rows.as_usize(), 1);
    tab.render_panes(&mut Output::default(), Some(client))
        .unwrap();
    assert_eq!(tab.get_active_pane_id(client), Some(SHELL));
}

#[test]
fn background_worker_keeps_focus_through_tab_bar_render() {
    let mut tab = tab_from_worker_layout(
        r#"
        layout {
            pane size=2 borderless=true { plugin location="yinz:tab-bar"; }
            pane focus=true
            swap_tiled_layout name="workers" {
                tab exact_panes=3 {
                    pane size=2 borderless=true { plugin location="yinz:tab-bar"; }
                    pane
                    pane command="claude" focus=true
                }
            }
        }
    "#,
        1,
    );
    let client = ClientId::new(1);
    tab.set_pane_selectable(TAB_BAR, false);
    tab.set_tab_group_count(1).unwrap();
    assert_eq!(tab.get_active_pane_id(client), Some(SHELL));
    worker(&mut tab, SHELL, agent(2));
    assert_active_layout(&tab, "workers");
    assert_eq!(tab.get_active_pane_id(client), Some(SHELL));
    let rows_before_render = tab.get_pane_with_id(TAB_BAR).unwrap().rows();
    tab.render_panes(&mut Output::default(), Some(client))
        .unwrap();
    assert_eq!(tab.get_active_pane_id(client), Some(SHELL));
    assert_eq!(rows_before_render, 1);
    assert_eq!(tab.get_pane_with_id(TAB_BAR).unwrap().rows(), 1);
    assert_eq!(tab.get_viewport().y, 1);
}

#[test]
fn ordinary_stack_members_match_individually_when_admitting_a_worker() {
    for list_mode in [false, true] {
        let mut tab = tab_from_worker_layout(
            r#"
            layout {
                pane stacked=true {
                    pane
                    pane expanded=true
                }
                swap_tiled_layout name="workers" {
                    tab exact_panes=3 split_direction="vertical" {
                        pane stacked=true { pane; pane; }
                        pane command="claude" close_on_exit=true
                    }
                }
            }
            "#,
            2,
        );
        tab.stacked_pane_list.set(list_mode);
        tab.sync_stacked_pane_list_mode();
        let client = ClientId::new(1);
        let controller = tab.get_active_pane_id(client).unwrap();
        let members = tab.worker_region_members(controller);
        assert_eq!(
            members.iter().copied().collect::<HashSet<_>>(),
            HashSet::from([SHELL, agent(2)])
        );
        let list_id = tab.stack_list_id_of_member(&controller);
        assert_eq!(list_id.is_some(), list_mode);
        // A worker with a different command matches an ordinary stack leaf by position.
        // That leaf cannot be exchanged with the independent command leaf.
        assert!(tab
            .prepare_tiled_swap(
                Some(&LayoutPane::new_pane(agent(3), None)),
                Some(1),
                true,
                false
            )
            .is_none());
        assert_eq!(tab.worker_region_members(controller), members);
        assert_eq!(tab.stack_list_id_of_member(&controller), list_id);
        if let Some(id) = list_id {
            assert_eq!(tab.stack_lists[&id].visible, controller);
        }
        assert_eq!(tab.get_active_pane_id(client), Some(controller));
        assert_active_layout(&tab, "BASE");

        worker(&mut tab, controller, agent(3));
        assert_active_layout(&tab, "workers");
        assert_eq!(tab.worker_region_members(controller), members);
        assert_eq!(tab.worker_region_members(agent(3)), vec![agent(3)]);
        assert_ne!(region(&mut tab, controller), region(&mut tab, agent(3)));
        assert_eq!(tab.get_active_pane_id(client), Some(controller));
    }
}

#[test]
fn a_controller_close_releases_its_workers_before_the_close_relayout() {
    for list_mode in [false, true] {
        let mut tab = tab_from_worker_layout(
            r#"
            layout {
                pane stacked=true { pane; pane; }
                swap_tiled_layout name="columns" {
                    tab exact_panes=3 split_direction="vertical" { pane; pane; pane; }
                }
            }
            "#,
            2,
        );
        tab.stacked_pane_list.set(list_mode);
        tab.sync_stacked_pane_list_mode();
        worker(&mut tab, SHELL, agent(3));
        assert_active_layout(&tab, "columns");
        assert_eq!(tab.owned_workers(SHELL), &[agent(3)]);
        tab.close_pane(SHELL, false, None);
        assert!(tab.worker_region_id(SHELL).is_none());
        assert_active_layout(&tab, "BASE");
        assert_eq!(
            tab.worker_region_members(agent(2))
                .into_iter()
                .collect::<HashSet<_>>(),
            HashSet::from([agent(2), agent(3)])
        );
    }
}

#[test]
fn an_extracted_pane_is_returned_when_only_a_worker_title_row_would_fit() {
    use crate::tab::{AcceptedPane, ExtractedPanePlacement};
    let mut tab = tab_from_worker_layout(
        r#"
        layout {
            pane
            swap_tiled_layout name="pair" {
                tab exact_panes=2 split_direction="vertical" { pane; pane; }
            }
        }
        "#,
        1,
    );
    tab.resize_whole_tab(Size { cols: 15, rows: 8 }).unwrap();
    worker(&mut tab, SHELL, agent(2));
    worker(&mut tab, SHELL, agent(3));
    assert_active_layout(&tab, "pair");
    assert!(tab.tiled_panes.has_room_for_new_pane(None));
    assert!(tab.worker_split(1).is_none());

    let mut source = default_tab();
    ordinary_pane(&mut source, agent(4));
    let pane = source.extract_pane_leaving_tab(agent(4)).unwrap();
    let geometry = pane.position_and_size();
    let AcceptedPane::NoRoom(pane) = tab.accept_extracted_pane(pane, ExtractedPanePlacement::Tiled)
    else {
        panic!("the transfer must return the unplaced pane");
    };
    assert_eq!(pane.pid(), agent(4));
    assert_eq!(pane.position_and_size(), geometry);
    assert!(!tab.has_pane_with_pid(&agent(4)));
    assert_active_layout(&tab, "pair");
    let client = ClientId::new(1);
    // Create the floating pane while its default geometry fits, then shrink the tab.
    tab.resize_whole_tab(Size {
        cols: 100,
        rows: 30,
    })
    .unwrap();
    tab.show_floating_panes();
    tab.add_floating_pane(pane, agent(4), None, true, Some(client))
        .unwrap();
    tab.resize_whole_tab(Size { cols: 15, rows: 8 }).unwrap();
    assert!(tab.pane_id_is_floating(&agent(4)));
    assert_eq!(tab.get_active_pane_id(client), Some(agent(4)));
    for refusal in [
        tab.toggle_pane_embed_or_floating(client),
        tab.toggle_pane_embed_or_floating_for_pane_id(agent(4), Some(client)),
    ] {
        assert!(refusal
            .unwrap_err()
            .to_string()
            .contains("not enough room to embed"));
    }
    assert!(tab.pane_id_is_floating(&agent(4)));
    assert_eq!(tab.get_active_pane_id(client), Some(agent(4)));
    ordinary_pane(&mut tab, agent(5));
    assert!(tab.suppressed_panes.contains_key(&agent(5)));
    let stand_in = crate::tab::StandIn {
        pane_id: agent(4),
        is_scrollback_editor: false,
        lent: true,
    };
    tab.suppressed_panes.get_mut(&agent(5)).unwrap().restored_by = Some(stand_in);
    tab.unsuppress_pane(agent(5), false);
    assert_eq!(tab.suppressed_panes[&agent(5)].restored_by, Some(stand_in));
    tab.close_pane(agent(4), false, None);
    assert!(tab.pane_id_is_floating(&agent(5)));
}

#[test]
fn a_transfer_can_be_placed_as_a_hidden_ordinary_list_member() {
    use crate::tab::{AcceptedPane, ExtractedPanePlacement};
    for close_visible in [false, true] {
        let mut tab = tab_from_worker_layout(
            r#"
        layout {
            pane
            swap_tiled_layout name="pair" {
                tab exact_panes=2 split_direction="vertical" { pane; pane command="claude" close_on_exit=true; }
            }
            swap_tiled_layout name="mixed" {
                tab exact_panes=3 split_direction="vertical" {
                    pane stacked=true { pane expanded=true; pane; }
                    pane command="claude" close_on_exit=true
                }
            }
        }
        "#,
            1,
        );
        tab.stacked_pane_list.set(true);
        worker(&mut tab, SHELL, agent(2));
        tab.resize_whole_tab(Size { cols: 15, rows: 8 }).unwrap();
        assert!(!tab.tiled_panes.has_room_for_new_pane(None));
        assert!(tab.has_room_for_extracted_pane(
            &ExtractedPanePlacement::Tiled,
            &LayoutPane::new_pane(agent(3), None),
            false
        ));
        assert!(!tab.has_room_for_extracted_pane(
            &ExtractedPanePlacement::TiledStack { members: 2 },
            &LayoutPane::new_pane(agent(3), None),
            false
        ));
        let mut source = default_tab();
        ordinary_pane(&mut source, agent(3));
        let pane = source.extract_pane_leaving_tab(agent(3)).unwrap();
        assert!(matches!(
            tab.accept_extracted_pane(pane, ExtractedPanePlacement::Tiled),
            AcceptedPane::Accepted
        ));
        assert_active_layout(&tab, "mixed");
        assert!(tab.pane_is_hidden_stack_list_member(&agent(3)));
        assert_eq!(tab.worker_region_members(SHELL), vec![SHELL, agent(3)]);
        assert_eq!(tab.owned_workers(SHELL), &[agent(2)]);
        tab.close_pane(if close_visible { SHELL } else { agent(3) }, false, None);
        assert_active_layout(&tab, "pair");
    }
}

#[test]
fn moving_a_controller_within_its_tab_and_holding_its_exit_preserve_ownership() {
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};
    let mut tab = tab_from_worker_layout(
        r#"
        layout {
            pane command="controller"
            swap_tiled_layout name="pair" {
                tab exact_panes=2 split_direction="vertical" { pane; pane; }
            }
        }
        "#,
        1,
    );
    worker(&mut tab, SHELL, agent(2));
    let incarnation = tab.worker_region_id(SHELL).unwrap().to_owned();
    let pane = tab.extract_pane(SHELL, true).unwrap();
    tab.add_floating_pane(pane, SHELL, None, true, None)
        .unwrap();
    assert_eq!(tab.worker_region_id(SHELL), Some(incarnation.as_str()));

    let layout = PaneTabsLayout {
        tabs: vec![PaneTabDescriptor {
            metadata: Default::default(),
            label: "Controller".into(),
            location: "yinz:fixture-plugin-for-tests".into(),
            initial_cwd: None,
            configuration: Default::default(),
        }],
        active: 0,
    };
    tab.mount_pane_tabs(SHELL, layout, 0, ClientId::new(1))
        .unwrap();
    tab.close_pane(SHELL, false, Some(0));
    assert!(tab.get_terminal(SHELL).unwrap().exited());
    assert_eq!(tab.worker_region_id(SHELL), Some(incarnation.as_str()));
    assert_eq!(tab.owned_workers(SHELL), &[agent(2)]);
}

#[test]
fn cycling_applies_the_new_pane_count_variant_of_the_same_layout() {
    for cycle in [Tab::next_swap_layout, Tab::previous_swap_layout] {
        let mut tab = tab_from_worker_layout(
            r#"layout {
            pane
            swap_tiled_layout name="columns" {
                tab exact_panes=2 { pane; pane; }
                tab exact_panes=3 split_direction="vertical" { pane; pane; pane; }
            }
        }"#,
            1,
        );
        ordinary_pane(&mut tab, agent(2));
        assert_active_layout(&tab, "columns");
        tab.auto_layout = false;
        ordinary_pane(&mut tab, agent(3));
        assert!(content_columns(&tab).len() < 3);
        cycle(&mut tab).unwrap();
        assert_eq!(content_columns(&tab).len(), 3);
    }
}

#[test]
fn background_placement_preserves_two_clients_focus() {
    let mut tab = tab_from_worker_layout(
        r#"layout {
        pane focus=true
        pane
        swap_tiled_layout name="merged" {
            tab exact_panes=3 split_direction="vertical" {
                pane stacked=true { pane; pane; }
                pane command="claude" close_on_exit=true
            }
        }
    }"#,
        2,
    );
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    tab.tiled_panes.set_session_is_mirrored(false);
    tab.add_client(second, None).unwrap();
    tab.tiled_panes.focus_pane(SHELL, first);
    tab.tiled_panes.focus_pane(agent(2), second);
    admit(&mut tab, agent(3)).unwrap();
    assert_eq!(tab.swap_layout_info(), (Some("BASE".into()), true));
    for (client, id) in [(first, SHELL), (second, agent(2))] {
        assert_eq!(tab.get_active_pane_id(client), Some(id));
        assert!(!tab
            .get_pane_with_id(id)
            .unwrap()
            .position_and_size()
            .is_collapsed_in_stack());
    }
}

#[test]
fn background_layout_keeps_focus_on_a_leftover_inserted_into_a_stack() {
    let mut tab = tab_from_worker_layout(
        r#"layout {
        pane focus=true
        pane command="one"
        pane command="two"
    }"#,
        3,
    );
    let layout = yinz_config::kdl::layout::from_kdl(
        r#"layout {
        pane stacked=true { pane command="one" expanded=true; pane command="two"; }
    }"#,
        None,
        None,
        None,
    )
    .unwrap()
    .template
    .unwrap()
    .0;
    let mut applier = tab.layout_applier(None);
    let prepared = applier
        .prepare_tiled_relayout(&layout, 3, &[], &[], None, true)
        .unwrap();
    applier.apply_prepared_tiled_layout(prepared);
    assert_eq!(tab.get_active_pane_id(ClientId::new(1)), Some(SHELL));
    assert!(tab
        .get_pane_with_id(SHELL)
        .unwrap()
        .position_and_size()
        .is_expanded_in_stack());
}

#[test]
fn swap_probe_cannot_split_an_incoming_ui_plugin_to_fit_existing_terminals() {
    let mut tab = tab_from_worker_layout("layout { pane; pane; }", 2);
    let mut source = default_tab();
    let pane = source.get_pane_with_id(TAB_BAR).unwrap();
    let incoming = LayoutPane::incoming(pane);
    let layout = TiledPaneLayout {
        run: pane.invoked_with().clone(),
        borderless: Some(false),
        ..Default::default()
    };
    assert!(!pane.selectable());
    assert!(tab
        .layout_applier(None)
        .prepare_tiled_relayout(&layout, 3, &[], &[], Some(&incoming), true)
        .is_err());
    source.set_pane_selectable(TAB_BAR, true);
    let incoming = LayoutPane::incoming(source.get_pane_with_id(TAB_BAR).unwrap());
    // The same layout can split the selectable plugin when the leaf supplies a frame.
    assert!(tab
        .layout_applier(None)
        .prepare_tiled_relayout(&layout, 3, &[], &[], Some(&incoming), true)
        .is_ok());
    let borderless_layout = TiledPaneLayout {
        borderless: None,
        ..layout
    };
    assert!(tab
        .layout_applier(None)
        .prepare_tiled_relayout(&borderless_layout, 3, &[], &[], Some(&incoming), true)
        .is_err());
    assert!(tab.tiled_panes.panes_contain(&SHELL));
    assert!(tab.tiled_panes.panes_contain(&agent(2)));
}

#[test]
fn hidden_editor_close_preserves_the_selected_ordinary_stack_member() {
    let mut tab = tab_from_worker_layout(
        "layout { pane stacked=true { pane expanded=true focus=true; pane; pane; }; }",
        3,
    );
    tab.stacked_pane_list.set(true);
    tab.sync_stacked_pane_list_mode();
    let client = ClientId::new(1);
    tab.replace_active_pane_with_editor_pane(agent(4), client)
        .unwrap();
    tab.focus_pane_with_id(agent(3), false, false, client)
        .unwrap();
    assert!(tab.pane_is_hidden_stack_list_member(&agent(4)));
    assert_active_layout(&tab, "BASE");
    tab.close_pane(agent(4), false, None);
    assert!(tab.pane_is_hidden_stack_list_member(&SHELL));
    assert_eq!(tab.get_active_pane_id(client), Some(agent(3)));
}
