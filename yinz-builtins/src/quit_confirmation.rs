use crate::common_ui::theme_changed;
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{
        data::{EventType, PaneId},
        geometry::{
            FloatingPaneCoordinates,
            PercentOrFixed::{Fixed, Percent},
        },
        internal_ids::PluginId,
        style::Styling,
    },
    ui::{dialog_event, finish_frame, Button, Dialog, Form, FormEvent, Rect, Text},
    Capabilities, Event, Host, Plugin, PluginCommand,
};

#[derive(Default)]
pub struct QuitConfirmation {
    dialog: Option<Dialog>,
    theme: Option<Styling>,
}

impl Plugin for QuitConfirmation {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn pane(_: &BTreeMap<String, String>) -> bool {
        true
    }

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        let message = match configuration.get("reason").map(String::as_str) {
            Some("last_pane") => "That was the last pane. Quit Yinz?",
            _ => "Are you sure you want to quit?",
        };
        let mut form = Form::new()
            .button("cancel", Button::new("Cancel"))
            .button("quit", Button::new("Quit"));
        form.focus_on("cancel");
        let mut dialog = Dialog::new(Text::new("Quit Yinz?").color_all(2), form)
            .message(Text::new(message))
            .help(Text::new(
                "<Tab/Arrows> select  <Enter> confirm  <Esc> cancel",
            ));
        if let Some(notice) = configuration.get("notice") {
            dialog.set_status(Some(Text::new(notice).color_all(3)));
        }
        let placement = FloatingPaneCoordinates {
            x: Some(Percent(30)),
            y: Some(Percent(30)),
            width: Some(Percent(40)),
            height: Some(Fixed(dialog.height())),
            ..Default::default()
        };
        self.dialog = Some(dialog);
        let id = PluginId::new(host.context().plugin.id);
        for command in [
            PluginCommand::Subscribe(
                [EventType::Key, EventType::Mouse, EventType::ModeUpdate].into(),
            ),
            PluginCommand::SetSelectable(true),
            PluginCommand::RenamePluginPane(id, "quit confirmation".into()),
            PluginCommand::ChangeOverlayCoordinates {
                placements: vec![(PaneId::Plugin(id), placement)],
                override_user_placement: false,
            },
        ] {
            if let Err(error) = host.command(command) {
                host.log(&error.to_string());
            }
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let Some(dialog) = &mut self.dialog else {
            return false;
        };
        if let Event::ModeUpdate(mode) = &event {
            return theme_changed(&mut self.theme, mode);
        }
        let quit = match dialog_event(dialog, &event) {
            FormEvent::Cancel => false,
            FormEvent::ButtonPressed(id) if id == "cancel" => false,
            FormEvent::ButtonPressed(id) if id == "quit" => true,
            action => return action.should_render(),
        };
        // Input may already be queued while the host closes the pane.
        self.dialog = None;
        if let Err(error) = host.command(PluginCommand::CloseSelf) {
            host.log(&error.to_string());
        }
        if quit && let Err(error) = host.command(PluginCommand::QuitYinz) {
            host.log(&error.to_string());
        }
        false
    }

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        let Some(dialog) = &mut self.dialog else {
            return String::new();
        };
        let buffer = dialog.render_buffer(Rect::new(0, 0, columns, rows));
        finish_frame(host, buffer).unwrap_or_else(|error| {
            host.log(&error.to_string());
            String::new()
        })
    }
}

#[cfg(test)]
#[path = "unit/quit_confirmation.rs"]
mod tests;
