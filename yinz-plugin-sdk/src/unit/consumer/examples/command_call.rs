//! One plugin calls a command of another. `command_call provider` registers `math.double`, and
//! `command_call caller` calls it for every pipe message with a payload. Both need `shared true`
//! to run once per session, and the caller's manifest needs the permission
//! `MessageAndLaunchOtherPlugins`.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    time::Duration,
};
use yinz_plugin_sdk::{
    run,
    types::{data::EventType, plugin_commands::CommandInfo},
    Capabilities, Error, Event, Host, Json, PipeMessage, Plugin, PluginCommand,
};

const COMMAND: &str = "math.double";
const LIMIT: Duration = Duration::from_secs(10);

struct Provider;

impl Plugin for Provider {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let commands = vec![CommandInfo {
            name: COMMAND.into(),
            description: "Doubles a number. Payload: the number".into(),
        }];
        if let Err(error) = host.command(PluginCommand::SetCommands(commands)) {
            host.log(&error.to_string());
        }
    }

    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        let Some(call) = message.call else {
            return false;
        };
        let number = message.payload.and_then(|text| text.parse::<i32>().ok());
        let result = number
            .map(|number| (i64::from(number) * 2).to_string())
            .ok_or_else(|| "the payload must be a number".to_owned());
        if let Err(error) = host.command(PluginCommand::ReplyToCall { call, result }) {
            host.log(&error.to_string());
        }
        false
    }
}

/// The IDs of the calls that still wait for a result.
#[derive(Default)]
struct Caller {
    waiting: Rc<RefCell<BTreeSet<String>>>,
    calls: u64,
}

impl Caller {
    fn call(&mut self, payload: String, host: &mut Host<'_>) -> Result<(), Error> {
        self.calls += 1;
        let id = self.calls.to_string();
        host.command(PluginCommand::CallCommand {
            id: id.clone(),
            name: COMMAND.into(),
            payload: Some(payload),
        })?;
        self.waiting.borrow_mut().insert(id.clone());
        // A provider that never answers gives no result, so set a limit.
        let waiting = self.waiting.clone();
        host.sleep(LIMIT, move |host| {
            if waiting.borrow_mut().remove(&id) {
                host.log(&format!("call {id}: no result in time, outcome unknown"));
            }
            Ok(())
        })?;
        Ok(())
    }
}

impl Plugin for Caller {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let events = [EventType::CustomMessage].into();
        if let Err(error) = host.command(PluginCommand::Subscribe(events)) {
            host.log(&error.to_string());
        }
    }

    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        if let Some(payload) = message.payload
            && let Err(error) = self.call(payload, host)
        {
            host.log(&error.to_string());
        }
        false
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if let Event::CustomMessage(name, body) = event
            && name == "command-result"
            && let Ok(body) = body.parse::<Json>()
            && let Some(id) = body["id"].as_str()
            // A result after the limit is ignored.
            && self.waiting.borrow_mut().remove(id)
        {
            let result = &body["result"];
            host.log(&match result["Ok"].as_str() {
                Some(text) => format!("call {id}: {text}"),
                None => format!(
                    "call {id}: {} {}",
                    result["Err"]["kind"], result["Err"]["message"]
                ),
            });
        }
        false
    }
}

fn main() -> Result<(), Error> {
    match std::env::args().nth(1).as_deref() {
        Some("provider") => run(Provider),
        Some("caller") => run(Caller::default()),
        _ => {
            eprintln!("usage: command_call provider|caller");
            std::process::exit(2);
        },
    }
}

#[cfg(test)]
#[path = "unit/command_call.rs"]
mod tests;
