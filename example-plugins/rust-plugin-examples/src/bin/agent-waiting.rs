#![forbid(unsafe_code)]

use yinz_plugin_sdk::{
    types::{data::EventType, input::hooks::HookPoint},
    Event, Host, Plugin, PluginCommand as C,
};
struct Waiting;
impl Plugin for Waiting {
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if let Err(error) = h.command(C::Subscribe([EventType::Hook].into())) {
            h.log(&error.to_string());
        }
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if let Event::Hook {
            point: HookPoint::AgentWaiting,
            ..
        } = event
            && let Err(error) =
                h.command(C::Notify("An agent is waiting for you".into(), None, None))
        {
            h.log(&error.to_string());
        }
        false
    }
}
fn main() -> Result<(), yinz_plugin_sdk::Error> {
    yinz_plugin_sdk::run(Waiting)
}

#[cfg(test)]
#[path = "../unit/agent-waiting.rs"]
mod tests;
