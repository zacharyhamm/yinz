#![forbid(unsafe_code)]

use yinz_plugin_sdk::{
    types::{
        data::EventType,
        notifications::{
            NotificationDecision as Decision, NotificationDelivery as Delivery, NotificationSource,
        },
    },
    Event, Host, Plugin, PluginCommand as C,
};
struct Policy;
impl Plugin for Policy {
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if let Err(error) = h.command(C::Subscribe([EventType::NotificationRequested].into())) {
            h.log(&error.to_string());
        }
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if let Event::NotificationRequested(n) = event {
            let decision = if n.body.starts_with("debug:") {
                Decision::Suppress
            } else if n.body.contains("build finished") {
                Decision::Replace {
                    title: Some("Build".into()),
                    body: Some("Ready to review".into()),
                    delivery: Some(Delivery::Both),
                }
            } else if n.source != NotificationSource::Toast {
                Decision::Replace {
                    title: None,
                    body: None,
                    delivery: Some(Delivery::Toast),
                }
            } else {
                Decision::Pass
            };
            if let Err(error) = h.command(C::ResolveNotification { id: n.id, decision }) {
                h.log(&error.to_string());
            }
        }
        false
    }
}
fn main() -> Result<(), yinz_plugin_sdk::Error> {
    yinz_plugin_sdk::run(Policy)
}

#[cfg(test)]
#[path = "../unit/notification-policy.rs"]
mod tests;
