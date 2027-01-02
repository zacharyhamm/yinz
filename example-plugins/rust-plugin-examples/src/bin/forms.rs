#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::data::EventType,
    ui::{finish_frame, form_event, Form, TextInput},
    Capabilities, Event, Host, Plugin, PluginCommand,
};

struct Editor(Form);

fn subscribe() -> PluginCommand {
    PluginCommand::Subscribe([EventType::Key, EventType::Mouse, EventType::PastedText].into())
}

impl Plugin for Editor {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        if let Err(error) = host.command(subscribe()) {
            host.log(&error.to_string());
        }
    }

    fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
        match event {
            Event::PastedText(text) => self.0.insert_pasted_text(&text).is_some(),
            _ => form_event(&mut self.0, &event).should_render(),
        }
    }

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        let buffer = self.0.render_buffer_in_viewport(0, 0, columns, rows);
        finish_frame(host, buffer).unwrap_or_else(|error| {
            host.log(&error.to_string());
            String::new() // Clear the frame on a recoverable rejection.
        })
    }
}
fn editor() -> Editor {
    let label = yinz_plugin_sdk::ui::markdown::render(
        "**Name**",
        30,
        yinz_plugin_sdk::ui::markdown::Options::compact(),
    );
    Editor(Form::new().field("name", &label[0].text, TextInput::empty()))
}
fn main() -> Result<(), yinz_plugin_sdk::Error> {
    yinz_plugin_sdk::run(editor())
}

#[cfg(test)]
#[path = "../unit/forms.rs"]
mod tests;
