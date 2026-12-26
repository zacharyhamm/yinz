//! A tab that has only its bars and a floating pane, as it is saved with its session, moved to
//! another one, or handed to a new server.
use super::*;
use crate::PluginId;
use yinz_types::pane_size::Viewport;

const CLIENT: ClientId = ClientId::new(1);
const TAB: TabId = TabId::new(0);
const SHELL: PaneId = PaneId::Terminal(TerminalId::new(1));
const FLOATING: TerminalId = TerminalId::new(2);

/// The plugins of `layout`, numbered from `first_plugin`.
pub(super) fn plugins_of(
    layout: &TiledPaneLayout,
    first_plugin: u32,
) -> HashMap<RunPluginOrAlias, Vec<PluginId>> {
    layout
        .extract_run_instructions()
        .into_iter()
        .filter_map(|run| match run {
            Some(Run::Plugin(run)) => Some(run),
            _ => None,
        })
        .zip(first_plugin..)
        .map(|(run, plugin)| (run, vec![PluginId::new(plugin)]))
        .collect()
}

/// Add `layout` as the tab `id`, with its plugins numbered from `first_plugin`.
pub(super) fn add_tab(
    screen: &mut Screen,
    id: TabId,
    layout: TiledPaneLayout,
    first_plugin: u32,
    terminals: &[TerminalId],
) {
    let plugins = plugins_of(&layout, first_plugin);
    screen
        .new_tab(id, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen
        .apply_layout(
            layout,
            vec![],
            terminals.iter().map(|id| (*id, None)).collect(),
            vec![],
            plugins,
            id,
            true,
            CLIENT,
            None,
        )
        .unwrap();
}

fn areas(screen: &Screen, tab: TabId, first_plugin: u32) -> [Viewport; 2] {
    [first_plugin, first_plugin + 1].map(|id| {
        let bar = PaneId::Plugin(PluginId::new(id));
        let bar = screen.core.tabs[&tab].get_pane_with_id(bar).unwrap();
        bar.position_and_size().into()
    })
}

#[test]
fn bars_without_a_tiled_pane_keep_their_places_in_a_saved_or_moved_tab() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let read = |kdl: &str| {
        let layout = yinz_config::kdl::layout::from_kdl(kdl, None, None, None).unwrap();
        layout.tabs[0].1.clone()
    };
    let layout = read(
        r#"layout {
            tab {
                pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                pane
                pane size=1 borderless=true { plugin location="yinz:status-bar"; }
            }
        }"#,
    );
    add_tab(&mut screen, TAB, layout, 1, &[TerminalId::new(1)]);
    let bars = areas(&screen, TAB, 1);

    let tab = screen.core.tabs.get_mut(&TAB).unwrap();
    for bar in [1, 2] {
        tab.set_pane_selectable(PaneId::Plugin(PluginId::new(bar)), false);
    }
    tab.new_pane(
        PaneId::Terminal(FLOATING),
        None,
        None,
        false,
        true,
        NewPanePlacement::Floating(None),
        Some(CLIENT),
        None,
    )
    .unwrap();
    tab.close_pane(SHELL, false, None);
    assert_eq!(areas(&screen, TAB, 1), bars);

    let (saved, _) = yinz_session::session_serialization::serialize_session_layout(
        screen.get_layout_metadata(None, None).into(),
    )
    .unwrap();
    // A live update hands a tab over the same way as a move to another session.
    let (_, terminals, moved) = screen.check_tab_can_be_warped(Some(TAB), CLIENT).unwrap();
    assert_eq!(terminals, [FLOATING]);
    for (index, layout) in [read(&saved), moved.tiled_layout].into_iter().enumerate() {
        let (tab, first_plugin) = (TabId::new(index + 1), 10 * (index as u32 + 1));
        add_tab(&mut screen, tab, layout, first_plugin, &[]);
        assert_eq!(areas(&screen, tab, first_plugin), bars, "{saved}");
    }
}

/// v0.1.3 lets a side bar grow over the area of the last content pane and saves it without a size.
/// It then covers what the other bars leave, and only one row is left of the area beside the bars.
#[test]
fn a_floating_pane_over_bars_that_cover_the_tab_is_restored_and_moved() {
    let mut screen = create_non_mirrored_screen(Size {
        cols: 120,
        rows: 30,
    });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let saved = r#"layout {
        tab {
            pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
            pane {
                pane borderless=true { plugin location="yinz:compact-bar"; }
                pane size=1 borderless=true { plugin location="yinz:status-bar"; }
            }
            floating_panes {
                pane { height 15; width 60; x 30; y 6; }
            }
        }
    }"#;
    let saved = yinz_config::kdl::layout::from_kdl(saved, None, None, None).unwrap();
    let (_, mut tiled, mut floating) = saved.tabs[0].clone();
    // The second one is handed over by the first, as a live update does with every tab.
    for (index, how) in ["restored", "moved"].into_iter().enumerate() {
        let (tab_id, first_plugin) = (TabId::new(index), 10 * (index as u32 + 1));
        let terminal = TerminalId::new(first_plugin);
        let plugins = plugins_of(&tiled, first_plugin);
        screen
            .new_tab(tab_id, (vec![], vec![]), None, Some(CLIENT))
            .unwrap();
        screen
            .apply_layout(
                tiled,
                floating,
                vec![],
                vec![(terminal, None)],
                plugins,
                tab_id,
                true,
                CLIENT,
                None,
            )
            .unwrap_or_else(|error| panic!("the tab cannot be {how}: {error:#}"));
        let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
        for bar in first_plugin..first_plugin + 3 {
            tab.set_pane_selectable(PaneId::Plugin(PluginId::new(bar)), false);
        }
        let pane = tab.get_pane_with_id(PaneId::Terminal(terminal)).unwrap();
        assert_eq!(
            Viewport::from(pane.position_and_size()),
            Viewport {
                x: 30,
                y: 6,
                cols: 60,
                rows: 15
            },
            "{how}"
        );
        let (_, terminals, moved) = screen
            .check_tab_can_be_warped(Some(tab_id), CLIENT)
            .unwrap();
        assert_eq!(terminals, [terminal]);
        (tiled, floating) = (moved.tiled_layout, moved.floating_layout);
    }
}
