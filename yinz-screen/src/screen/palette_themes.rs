use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use super::{Builtin, EntryKind, Screen};
use crate::ClientId;
use yinz_bus::ServerInstruction;
use yinz_runtime::errors::prelude::*;
use yinz_types::style::{HostTerminalThemeMode, Styling};

pub(super) struct Preview {
    client: ClientId,
    original: Styling,
    /// The terminal block that plugin panes had with `original`.
    original_plugin_terminal: Option<yinz_types::style::TerminalTheme>,
    /// The pane palette to return to: the application baseline's render block, kept
    /// current by `refresh_application_baseline` while the preview is open.
    original_terminal: Option<yinz_types::style::TerminalTheme>,
    saving: Option<uuid::Uuid>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Screen {
    pub(super) fn open_theme_picker(&mut self, client: ClientId) {
        if self.palette.theme_preview.is_some() {
            if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                state
                    .widget
                    .set_error("Theme picker is open in another client".into());
            }
            return;
        }
        let configured = if self.core.host_theme_dark_styling.is_some()
            && self.core.host_theme_light_styling.is_some()
        {
            match self.core.host_terminal_theme_mode {
                Some(HostTerminalThemeMode::Light) => self.core.theme_light_name.as_deref(),
                _ => self.core.theme_dark_name.as_deref(),
            }
        } else {
            self.core.theme_name.as_deref().or(Some("default"))
        };
        // Chrome identifies the active theme: the pane palette follows the session's
        // application baseline, which may differ from this viewer's chrome theme.
        let active = configured
            .filter(|name| self.core.themes.get(*name) == Some(&self.core.style.colors))
            .or_else(|| {
                self.core
                    .themes
                    .iter()
                    .find(|(name, theme)| {
                        **theme == self.core.style.colors
                            && self.core.terminal_themes.get(*name).copied()
                                == self.core.style.terminal
                    })
                    .map(|(name, _)| name.as_str())
            })
            .or_else(|| {
                self.core
                    .themes
                    .iter()
                    .find(|(_, theme)| **theme == self.core.style.colors)
                    .map(|(name, _)| name.as_str())
            })
            .map(|name| format!("theme:{name}"));
        if let Some(state) = self.palette.command_palettes.get_mut(&client) {
            state.widget.open_picker(EntryKind::Theme);
            if let Some(active) = active {
                state.widget.select_id(&active);
            }
            self.palette.theme_preview = Some(Preview {
                client,
                original: self.core.style.colors,
                original_plugin_terminal: self.core.style.plugin_terminal,
                original_terminal: self.core.style.terminal,
                saving: None,
                cancelled: Arc::new(AtomicBool::new(false)),
            });
            self.palette
                .refresh_plugin_palette(&self.core, client, false);
            self.refresh_theme_preview(client);
        }
    }

    pub(super) fn cancel_theme_preview(&mut self, client: ClientId) {
        self.palette.cancel_theme_preview(&mut self.core, client);
    }

    pub(crate) fn refresh_theme_preview(&mut self, client: ClientId) {
        let Some(preview) = self
            .palette
            .theme_preview
            .as_ref()
            .filter(|preview| preview.client == client)
        else {
            return;
        };
        let Some(state) = self
            .palette
            .command_palettes
            .get(&client)
            .filter(|state| state.widget.theme_picker())
        else {
            self.cancel_theme_preview(client);
            return;
        };
        let selected = state
            .widget
            .selected_entry()
            .and_then(|entry| state.actions.get(&entry.id));
        let theme = match selected {
            Some(Builtin::Theme(name)) => self.core.themes.get(name).copied(),
            _ => None,
        };
        let normal = self
            .core
            .host_terminal_theme_mode
            .and_then(|mode| self.core.paired_theme(mode));
        // Entries that are not themes preview the viewer's chrome over the baseline
        // pane palette, which is what panes return to.
        let terminal = match selected {
            Some(Builtin::Theme(name)) => self.core.terminal_themes.get(name).copied(),
            _ => preview.original_terminal,
        };
        let (theme, plugin_terminal) = theme
            .map(|theme| (theme, terminal))
            .or(normal)
            .unwrap_or((preview.original, preview.original_plugin_terminal));
        let style = &self.core.style;
        if style.colors != theme
            || style.terminal != terminal
            || style.plugin_terminal != plugin_terminal
        {
            self.core.style.terminal = terminal;
            self.repaint_theme(theme, plugin_terminal).non_fatal();
        }
    }

    pub(crate) fn save_palette_theme(&mut self, client: ClientId, name: String, permanent: bool) {
        let Some(preview) = self
            .palette
            .theme_preview
            .as_mut()
            .filter(|preview| preview.client == client && preview.saving.is_none())
        else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        preview.saving = Some(request);
        if let Some(state) = self.palette.command_palettes.get_mut(&client) {
            state.widget.set_busy(true);
        }
        if let Err(error) =
            self.core
                .bus
                .senders
                .send_to_server(ServerInstruction::SavePaletteTheme {
                    client,
                    request,
                    name,
                    permanent,
                    cancelled: preview.cancelled.clone(),
                })
        {
            self.palette_theme_saved(client, request, Err(error.to_string()));
        }
    }

    pub(crate) fn palette_theme_saved(
        &mut self,
        client: ClientId,
        request: uuid::Uuid,
        result: Result<String, String>,
    ) {
        if self.macro_theme_saved(request, &result) {
            return;
        }
        if self
            .palette
            .theme_preview
            .as_ref()
            .is_none_or(|preview| preview.client != client || preview.saving != Some(request))
        {
            return;
        }
        match result {
            Ok(message) => {
                super::notify(&self.core.bus.senders, message);
                // The server published the saved theme's baseline before this reply, so
                // `original_terminal` already holds it. When another configuration layer
                // overrode the save, it is the unchanged baseline, and panes must not keep
                // rendering the preview.
                if let Some(preview) = self.palette.theme_preview.take()
                    && self.core.style.terminal != preview.original_terminal
                {
                    self.set_render_terminal(preview.original_terminal);
                }
                self.close_command_palette(client);
            },
            Err(error) => {
                if let Some(preview) = self.palette.theme_preview.as_mut() {
                    preview.saving = None;
                    let original = preview.original;
                    let plugin_terminal = preview.original_plugin_terminal;
                    self.core.style.terminal = preview.original_terminal;
                    self.repaint_theme(original, plugin_terminal).non_fatal();
                }
                if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    state.widget.set_busy(false);
                    state.show_failure("Apply theme", &error);
                }
            },
        }
    }
}

impl super::CommandPaletteController {
    pub(in crate::screen) fn theme_preview_client(&self) -> Option<ClientId> {
        self.theme_preview.as_ref().map(|preview| preview.client)
    }

    pub(in crate::screen) fn update_preview_baseline(
        &mut self,
        render: Option<yinz_types::style::TerminalTheme>,
    ) -> Option<ClientId> {
        // The preview keeps rendering its own block; cancel and save return to this one.
        let preview = self.theme_preview.as_mut()?;
        preview.original_terminal = render;
        Some(preview.client)
    }

    pub(super) fn cancel_theme_preview(
        &mut self,
        core: &mut crate::screen::ScreenCore,
        client: ClientId,
    ) {
        if self
            .theme_preview
            .as_ref()
            .is_none_or(|preview| preview.client != client)
        {
            return;
        }
        if let Some(preview) = self.theme_preview.take() {
            core.style.terminal = preview.original_terminal;
            core.repaint_theme(preview.original, preview.original_plugin_terminal)
                .non_fatal();
            if let Some(mode) = core.host_terminal_theme_mode {
                core.repaint_theme_mode(mode).non_fatal();
            }
        }
    }
}
