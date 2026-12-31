//! One path for a tab-wide option to reach every pane.
//!
//! A pane option used to need a broadcast method on each of `TiledPanes`, `FloatingPanes` and
//! `OverlayPanes`, each a copy of the same loop. Now it needs one `PaneUpdate` variant and one
//! arm in each of the two methods below; every manager applies it through `PaneCollection`.

use yinz_types::agent::theme::AgentThemeMapping;
use yinz_types::style::{ApplicationBaseline, Style, Styling, TerminalTheme};

use crate::pane::Pane;
use crate::panes::kitty_graphics::KittyHostSupport;
use crate::panes::{PaneId, PaneManagerContext};
use crate::ClientId;

/// An option change that applies to every pane of a tab, and sometimes to the style new panes
/// copy.
#[derive(Clone, Copy, Debug)]
pub enum PaneUpdate {
    AgentThemeMapping(AgentThemeMapping),
    ApplicationBaseline(ApplicationBaseline),
    /// Terminal panes follow the application baseline, plugin panes the theme that styles them.
    TerminalTheme {
        terminal: Option<TerminalTheme>,
        plugin: Option<TerminalTheme>,
    },
    Theme(Styling),
    RoundedCorners(bool),
    ArrowFonts(bool),
    RenderOptions {
        styled_underlines: bool,
        osc8_hyperlinks: bool,
    },
    KittyKeyboardProtocolDisabled(bool),
    KittyHostSupport(KittyHostSupport),
    SixelHostSupport(bool),
}

impl PaneUpdate {
    /// Apply the update to one pane. Variants only a terminal understands skip plugin panes.
    pub fn apply_to_pane(&self, pane: &mut dyn Pane) {
        match *self {
            PaneUpdate::AgentThemeMapping(mapping) => {
                if let Some(term) = pane.terminal_mut() {
                    term.update_agent_theme_mapping(mapping);
                }
            },
            PaneUpdate::ApplicationBaseline(baseline) => {
                if let Some(term) = pane.terminal_mut() {
                    term.update_application_baseline(baseline);
                }
            },
            PaneUpdate::TerminalTheme { terminal, plugin } => {
                pane.update_terminal_theme(match pane.pid() {
                    PaneId::Terminal(_) => terminal,
                    PaneId::Plugin(_) => plugin,
                })
            },
            PaneUpdate::Theme(theme) => pane.update_theme(theme),
            PaneUpdate::RoundedCorners(rounded_corners) => {
                pane.update_rounded_corners(rounded_corners)
            },
            PaneUpdate::ArrowFonts(should_support_arrow_fonts) => {
                pane.update_arrow_fonts(should_support_arrow_fonts)
            },
            PaneUpdate::RenderOptions {
                styled_underlines,
                osc8_hyperlinks,
            } => pane.update_render_options(styled_underlines, osc8_hyperlinks),
            PaneUpdate::KittyKeyboardProtocolDisabled(disabled) => {
                if let Some(term) = pane.terminal_mut() {
                    term.update_kitty_keyboard_protocol_disabled(disabled);
                }
            },
            PaneUpdate::KittyHostSupport(supported) => pane.update_kitty_host_support(supported),
            PaneUpdate::SixelHostSupport(supported) => {
                if let Some(term) = pane.terminal_mut() {
                    term.update_sixel_host_support(supported);
                }
            },
        }
    }

    /// Record the update on a style that new panes copy. Variants that are not part of the
    /// style leave it alone.
    pub fn apply_to_style(&self, style: &mut Style) {
        match *self {
            PaneUpdate::AgentThemeMapping(mapping) => style.agent_theme_mapping = mapping,
            PaneUpdate::ApplicationBaseline(baseline) => style.application = baseline,
            PaneUpdate::TerminalTheme { terminal, plugin } => {
                style.terminal = terminal;
                style.plugin_terminal = plugin;
            },
            PaneUpdate::Theme(theme) => style.colors = theme,
            PaneUpdate::RoundedCorners(rounded_corners) => style.rounded_corners = rounded_corners,
            PaneUpdate::ArrowFonts(_)
            | PaneUpdate::RenderOptions { .. }
            | PaneUpdate::KittyKeyboardProtocolDisabled(_)
            | PaneUpdate::KittyHostSupport(_)
            | PaneUpdate::SixelHostSupport(_) => {},
        }
    }
}

/// What a pane manager offers for tab-wide updates: its shared environment and a walk over
/// every pane it owns, including the children of overlay containers.
pub trait PaneCollection {
    fn context_mut(&mut self) -> &mut PaneManagerContext;
    fn for_each_pane_mut(&mut self, f: &mut dyn FnMut(&mut dyn Pane));
    /// Mark every pane for a full repaint, as the manager's own `set_force_render` does.
    fn force_render_all(&mut self);

    /// Record the update on the style new panes copy, then apply it to every pane.
    fn apply_pane_update(&mut self, update: PaneUpdate) {
        update.apply_to_style(&mut self.context_mut().style);
        self.for_each_pane_mut(&mut |pane| update.apply_to_pane(pane));
    }
    fn set_session_is_mirrored(&mut self, session_is_mirrored: bool) {
        self.context_mut().session_is_mirrored = session_is_mirrored;
    }
    fn set_client_dimmed(&mut self, client_id: ClientId, dimmed: bool) {
        let dimmed_clients = &mut self.context_mut().dimmed_clients;
        if dimmed {
            dimmed_clients.insert(client_id);
        } else {
            dimmed_clients.remove(&client_id);
        }
        self.force_render_all();
    }
}
