//! Stage the binary beside plugin.kdl after each build. The fixed probe uses RunCommands.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    run,
    types::{
        data::{BareKey, EventType, KeyWithModifier},
        internal_ids::PluginId,
        units::FractionalSeconds,
    },
    ui::{serialize_text_with_coordinates, Text},
    Capabilities, Error, Event, Host, Plugin, PluginCommand,
};

fn main() -> Result<(), Error> {
    run(Clock::default())
}

#[derive(Default)]
struct Clock {
    id: Option<PluginId>,
    starts: u32,
    pending: bool,
    done: bool,
    probe: Probe,
    timer_error: bool,
}

#[derive(Default)]
enum Probe {
    #[default]
    Unavailable,
    Waiting,
    Ok,
    Failed,
}

fn probe_context() -> BTreeMap<String, String> {
    BTreeMap::from([("rust-clock".into(), "startup".into())])
}

impl Clock {
    fn start(&mut self, host: &mut Host<'_>) -> Result<(), Error> {
        host.command(PluginCommand::Subscribe(
            [
                EventType::Key,
                EventType::Timer,
                EventType::RunCommandResult,
            ]
            .into(),
        ))?;
        self.id = Some(host.get_plugin_ids()?.plugin_id);
        // This reply only acknowledges dispatch. The exit status arrives in update.
        host.command(PluginCommand::RunCommand(
            vec!["/usr/bin/true".into()],
            BTreeMap::new(),
            "/".into(),
            probe_context(),
            Some(128),
            None,
        ))?;
        self.probe = Probe::Waiting;
        Ok(())
    }
}

impl Plugin for Clock {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        if let Err(error) = self.start(host) {
            host.log(&error.to_string());
        }
        host.request_render();
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        match event {
            Event::Key(key) if key == KeyWithModifier::new(BareKey::Char('x')) && !self.pending => {
                if let Err(error) =
                    host.command(PluginCommand::SetTimeout(FractionalSeconds::new(1.0)))
                {
                    host.log(&error.to_string());
                    self.timer_error = true;
                } else {
                    self.timer_error = false;
                    self.starts = self.starts.saturating_add(1);
                    self.pending = true;
                    self.done = false;
                }
            },
            Event::Timer(_) if self.pending => {
                self.pending = false;
                self.done = true;
            },
            Event::RunCommandResult(code, _, _, context) if context == probe_context() => {
                self.probe = if code == Some(0) {
                    Probe::Ok
                } else {
                    host.log(&format!("startup probe failed with status {code:?}"));
                    Probe::Failed
                };
            },
            _ => return false,
        }
        true
    }

    fn render(&mut self, rows: usize, columns: usize, _: &mut Host<'_>) -> String {
        let timer = if self.pending {
            "running"
        } else if self.done {
            "done"
        } else {
            "idle"
        };
        let probe = match self.probe {
            Probe::Unavailable => "unavailable - see log",
            Probe::Waiting => "waiting",
            Probe::Ok => "ok",
            Probe::Failed => "failed",
        };
        let id = self.id.map(|id| id.to_string()).unwrap_or_default();
        let mut status = format!("Starts {} Timer {timer}", self.starts);
        if status.len() > columns {
            status = format!("{} {timer}", self.starts);
        }
        let lines = [
            if self.id.is_none() || self.timer_error {
                "Clock error"
            } else {
                "Clock [x] start 1s"
            }
            .to_owned(),
            format!("Plugin {id} Runner PID {}", std::process::id()),
            status,
            format!("Probe {probe}"),
        ];
        let mut frame = String::new();
        for (row, mut line) in lines.into_iter().take(rows).enumerate() {
            // All labels and numbers are ASCII.
            line.truncate(columns);
            frame.push_str(&serialize_text_with_coordinates(
                &Text::new(line),
                0,
                row,
                Some(columns),
                Some(1),
            ));
        }
        frame
    }
}

#[cfg(test)]
#[path = "unit/clock.rs"]
mod tests;
