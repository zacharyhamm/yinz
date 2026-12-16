//! The one place yinz-tab's tests build a `Tab`. It lists every `Tab::new` argument once, with
//! the values the tests share, so a test names only what it changes.

use super::*;

/// The client every test tab opens for.
pub(crate) const TEST_TAB_CLIENT: ClientId = ClientId::new(1);

/// `Tab::new`'s arguments, filled with the tests' shared values. Change a field, then `build`.
pub(crate) struct TestTab {
    pub(crate) identity: TabIdentity,
    pub(crate) swap_layouts: (Vec<SwapTiledLayout>, Vec<SwapFloatingLayout>),
    pub(crate) config: TabConfig,
    pub(crate) shared: TabSharedState,
    pub(crate) os_api: Box<dyn ServerOsApi>,
    pub(crate) senders: ThreadSenders,
}

impl TestTab {
    /// A tab of `size` for [`TEST_TAB_CLIENT`], who is also the session's only attached client.
    /// Each test module brings its own fake os api and senders.
    pub(crate) fn new(
        size: Size,
        default_mode_info: ModeInfo,
        os_api: Box<dyn ServerOsApi>,
        senders: ThreadSenders,
    ) -> Self {
        let mut connected_clients_in_app = AttachedClients::default();
        connected_clients_in_app.insert(TEST_TAB_CLIENT);
        TestTab {
            identity: TabIdentity {
                id: TabId::new(0),
                position: TabPosition::new(0),
                name: String::new(),
                display_area: size,
                client_id: Some(TEST_TAB_CLIENT),
            },
            swap_layouts: (vec![], vec![]),
            config: TabConfig {
                max_panes: None,
                style: Style::default(),
                default_mode_info,
                pane_frame_style: PaneFrameStyle::Full,
                auto_layout: true,
                session_is_mirrored: true,
                copy_options: CopyOptions::default(),
                default_shell: PathBuf::from("my_default_shell"),
                default_editor: None,
                debug: false,
                arrow_fonts: true,
                styled_underlines: true,
                osc8_hyperlinks: true,
                explicitly_disable_kitty_keyboard_protocol: false,
                max_agent_width: 0,
                mouse: TabMouseOptions {
                    advanced_mouse_actions: true,
                    mouse_scroll_resize: true,
                    mouse_hover_effects: yinz_types::input::options::MouseHoverEffects {
                        pane_highlight: true,
                        tips: true,
                        bars: true,
                        plugins: true,
                    },
                    focus_follows_mouse: false,
                    mouse_click_through: false,
                    context_menu_on_right_click: false,
                    context_menu_override_agent_mouse: true,
                },
            },
            shared: TabSharedState {
                stacked_resize: Rc::new(Cell::new(true)),
                stacked_pane_list: Rc::new(Cell::new(false)),
                character_cell_size: Rc::new(RefCell::new(None)),
                sixel_image_store: Rc::new(RefCell::new(SixelImageStore::default())),
                kitty_image_store: Rc::new(RefCell::new(KittyImageStore::default())),
                connected_clients_in_app: Rc::new(RefCell::new(connected_clients_in_app)),
                terminal_emulator_colors: Rc::new(RefCell::new(Palette::default())),
                terminal_emulator_color_codes: Rc::new(RefCell::new(HashMap::new())),
                current_pane_group: Rc::new(RefCell::new(PaneGroups::new(ThreadSenders {
                    context: Some(crate::test_context()),
                    ..Default::default()
                }))),
                currently_marking_pane_group: Rc::new(RefCell::new(HashMap::new())),
            },
            os_api,
            senders,
        }
    }

    pub(crate) fn build(self) -> Tab {
        Tab::new(
            self.identity,
            self.swap_layouts,
            self.config,
            self.shared,
            self.os_api,
            self.senders,
        )
    }
}

/// The senders a test tab gets unless it captures a channel: a drain thread discards what they
/// are sent, and sends keep production semantics.
pub(crate) fn test_tab_senders() -> ThreadSenders {
    ThreadSenders {
        context: Some(crate::test_context()),
        ..Default::default()
    }
    .or_sink()
}
