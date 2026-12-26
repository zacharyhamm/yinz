//! A `default_tab_template` with a sidebar plugin beside its `children` node. The node stays
//! unfilled in a tab without panes of its own, so nothing but plugins is in that tab, and the
//! sidebar is all that can be selected there.
use super::floating_only_tab::{add_tab, plugins_of};
use super::*;
use crate::PluginId;
use yinz_types::input::layout::Layout;
use yinz_types::pane_size::Viewport;

const CLIENT: ClientId = ClientId::new(1);
const SHELL: TerminalId = TerminalId::new(1);

fn layout(tabs: &str) -> Layout {
    let kdl = format!(
        r#"layout {{
            default_tab_template {{
                pane size=1 borderless=true {{ plugin location="yinz:tab-bar"; }}
                pane split_direction="vertical" {{
                    pane size=30 {{ plugin location="yinz:strider"; }}
                    children
                }}
                pane size=1 borderless=true {{ plugin location="yinz:status-bar"; }}
            }}
            {tabs}
        }}"#
    );
    yinz_config::kdl::layout::from_kdl(&kdl, None, None, None).unwrap()
}

/// The panes of the tab whose plugins are numbered from `first_plugin`, in the order of the layout.
fn plugins(first_plugin: u32) -> [PaneId; 3] {
    [0, 1, 2].map(|index| PaneId::Plugin(PluginId::new(first_plugin + index)))
}

/// The plugins of a tab have loaded: the bars said that they cannot be selected, and each of them
/// drew a frame.
fn load_plugins(screen: &mut Screen, tab: TabId, first_plugin: u32) {
    let [tab_bar, _sidebar, status_bar] = plugins(first_plugin);
    let tab = screen.core.tabs.get_mut(&tab).unwrap();
    for bar in [tab_bar, status_bar] {
        tab.set_pane_selectable(bar, false);
    }
    for id in plugins(first_plugin) {
        let PaneId::Plugin(id) = id else {
            unreachable!()
        };
        tab.handle_plugin_bytes(id, CLIENT, b"frame".to_vec())
            .unwrap();
    }
}

fn area(screen: &Screen, tab: TabId, pane: PaneId) -> Viewport {
    let pane = screen.core.tabs[&tab].get_pane_with_id(pane).unwrap();
    pane.position_and_size().into()
}

fn is_selectable(screen: &Screen, tab: TabId, pane: PaneId) -> bool {
    screen.core.tabs[&tab]
        .get_pane_with_id(pane)
        .unwrap()
        .selectable()
}

#[test]
fn a_tab_with_only_a_sidebar_plugin_stays_open() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let with_tabs = layout("tab name=\"one\"\ntab name=\"two\" { pane; }");
    let tabs = [
        ("the first tab", layout("").new_tab().0),
        ("a tab without panes", with_tabs.tabs[0].1.clone()),
        ("a new tab", with_tabs.new_tab().0),
    ];
    for (index, (case, layout)) in tabs.into_iter().enumerate() {
        let (tab, first_plugin) = (TabId::new(index), 10 * (index as u32 + 1));
        let sidebar = plugins(first_plugin)[1];
        add_tab(&mut screen, tab, layout, first_plugin, &[]);
        assert!(is_selectable(&screen, tab, sidebar), "{case}");

        load_plugins(&mut screen, tab, first_plugin);
        screen.settle_tabs().unwrap();
        assert!(screen.core.tabs.contains_key(&tab), "{case} was closed");
        assert_eq!(screen.core.tabs.len(), index + 1, "{case}");
        assert!(is_selectable(&screen, tab, sidebar), "{case}");
        assert_eq!(
            screen.core.tabs[&tab].get_active_pane_id(CLIENT),
            Some(sidebar),
            "{case}"
        );
        // Nothing else is there to take the space beside it.
        let full = Viewport {
            x: 0,
            y: 1,
            cols: 80,
            rows: 22,
        };
        assert_eq!(area(&screen, tab, sidebar), full, "{case}");
    }
}

#[test]
fn a_sidebar_plugin_from_an_overriding_layout_can_be_selected_beside_a_kept_terminal() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let tab = TabId::new(0);
    let shell_only = TiledPaneLayout::default();
    add_tab(&mut screen, tab, shell_only, 1, &[SHELL]);
    let (overriding, _) = layout("").new_tab();
    let plugin_ids = plugins_of(&overriding, 10);
    screen
        .core
        .tabs
        .get_mut(&tab)
        .unwrap()
        .override_layout(
            overriding,
            vec![],
            None,
            None,
            vec![],
            vec![],
            plugin_ids,
            true,
            false,
            CLIENT,
            None,
        )
        .unwrap();
    let sidebar = plugins(10)[1];
    assert!(is_selectable(&screen, tab, sidebar));

    load_plugins(&mut screen, tab, 10);
    screen.settle_tabs().unwrap();
    assert!(is_selectable(&screen, tab, sidebar));
    let tab = screen.core.tabs.get_mut(&tab).unwrap();
    assert!(tab.has_pane_with_pid(&PaneId::Terminal(SHELL)));
    tab.focus_pane_with_id(sidebar, false, false, CLIENT)
        .unwrap();
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(sidebar));
}
