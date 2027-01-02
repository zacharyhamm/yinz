//! One instance per client. Press s to subscribe, a to activate the first
//! button, or p to try the previous button after a replacement.

#![forbid(unsafe_code)]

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
    fn first(&self) -> Option<(usize, &str)> {
        self.rows
            .iter()
            .enumerate()
            .find_map(|(index, row)| row.handle.as_deref().map(|handle| (index, handle)))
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
                let old = self.first().map(|(_, handle)| handle.to_owned());
                self.rows = rows;
                if let Some(old) = old
                    && self.first().is_none_or(|(_, handle)| handle != old)
                {
                    self.previous = Some(old);
                }
                self.snapshots += 1;
                self.message.clear();
            },
            Event::Key(key) if key.key_modifiers.is_empty() => {
                let result = match key.bare_key {
                    BareKey::Char('s') => host.subscribe_status_segments(),
                    BareKey::Char('a') => {
                        let Some((_, handle)) = self.first() else {
                            return false;
                        };
                        host.activate_status_segment(handle)
                    },
                    BareKey::Char('p') => {
                        let Some(handle) = self.previous.as_deref() else {
                            return false;
                        };
                        host.activate_status_segment(handle)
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
        let mut frame = format!("View {} [{}]", self.snapshots, text);
        if self.snapshots > 0 {
            if let Some((index, _)) = self.first() {
                frame.push_str(&format!(
                    "\r\na activates #{} ({})",
                    index + 1,
                    self.rows[index].text
                ));
            } else {
                frame.push_str("\r\nNo button available");
            }
            if self.previous.is_some() {
                frame.push_str(", p retries previous");
            }
        }
        if !self.message.is_empty() {
            frame.push_str("\r\n");
            frame.push_str(&self.message);
        }
        frame
    }
}

fn main() -> Result<(), Error> {
    yinz_plugin_sdk::run(Renderer::default())
}

#[cfg(test)]
#[path = "../unit/status-renderer.rs"]
mod tests;
