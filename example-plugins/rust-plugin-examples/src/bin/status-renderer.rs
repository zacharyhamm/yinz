//! One instance per client. Press s to subscribe, a to activate the first
//! button, or p to try the previous button after a replacement.
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{data::EventType, keys::BareKey},
    Capabilities, Error, Event, Host, Plugin, PluginCommand, StatusSegmentView,
};

#[derive(Default)]
struct Renderer {
    rows: Vec<StatusSegmentView>,
    previous: Option<String>,
    snapshots: usize,
    message: String,
}

impl Renderer {
    fn first(&self) -> Option<&str> {
        self.rows.iter().find_map(|row| row.handle.as_deref())
    }
}

impl Plugin for Renderer {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.message = match host.command(PluginCommand::Subscribe([EventType::Key].into())) {
            Ok(_) => "Press s to subscribe".into(),
            Err(error) => error.to_string(),
        };
        host.request_render();
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        match event {
            Event::StatusSegments(rows) => {
                let old = self.first().map(str::to_owned);
                self.rows = rows;
                if old.as_deref() != self.first() {
                    self.previous = old;
                }
                self.snapshots += 1;
                self.message = "a activates, p retries previous".into();
            },
            Event::Key(key) => {
                let result = match key.bare_key {
                    BareKey::Char('s') => host.subscribe_status_segments(),
                    BareKey::Char('a') => {
                        host.activate_status_segment(self.first().unwrap_or_default())
                    },
                    BareKey::Char('p') => {
                        host.activate_status_segment(self.previous.as_deref().unwrap_or_default())
                    },
                    _ => return false,
                };
                self.message = match result {
                    Ok(()) => "Accepted".into(),
                    Err(error) => format!("Refused {error}"),
                };
            },
            _ => return false,
        }
        true
    }

    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        let text = self
            .rows
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        format!("View {} [{}]\r\n{}", self.snapshots, text, self.message)
    }
}

fn main() -> Result<(), Error> {
    yinz_plugin_sdk::run(Renderer::default())
}
