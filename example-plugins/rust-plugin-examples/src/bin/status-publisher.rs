//! A shared counter. Every click reports its count to the acting client.
//! Renew the button after two clicks and withdraw it after three.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    Error, Event, Host, Plugin, StatusAudience, StatusSegment, StatusStyle, StatusTarget,
};

#[derive(Default)]
struct Counter {
    label: String,
    priority: i16,
    count: usize,
}

impl Counter {
    fn button(&self) -> StatusSegment {
        StatusSegment {
            id: "button".into(),
            audience: StatusAudience::All,
            target: StatusTarget::Session,
            priority: self.priority,
            text: self.label.clone(),
            style: StatusStyle::Emphasis,
            actionable: true,
        }
    }

    fn clicked(&mut self, host: &mut Host<'_>) -> Result<(), Error> {
        self.count += 1;
        match self.count {
            2 => host.put_status_segment(self.button())?,
            3 => host.remove_status_segment("button")?,
            _ => {},
        }
        host.put_status_segment(StatusSegment {
            id: format!("count-{}", host.actor().id),
            audience: StatusAudience::Actor,
            text: format!("{}={}", self.label, self.count),
            priority: i16::MIN,
            style: StatusStyle::Plain,
            actionable: false,
            ..self.button()
        })
    }
}

impl Plugin for Counter {
    fn load(&mut self, config: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.label = config
            .get("label")
            .cloned()
            .unwrap_or_else(|| "Clicks".into());
        self.priority = config
            .get("priority")
            .and_then(|s| s.parse().ok())
            .unwrap_or_default();
        if let Err(error) = host
            .subscribe_status_activations()
            .and_then(|()| host.put_status_segment(self.button()))
        {
            host.log(&error.to_string());
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if let Event::StatusSegmentActivated(id) = event
            && id == "button"
            && let Err(error) = self.clicked(host)
        {
            host.log(&error.to_string());
        }
        false
    }
}

fn main() -> Result<(), Error> {
    yinz_plugin_sdk::run(Counter::default())
}

#[cfg(test)]
#[path = "../unit/status-publisher.rs"]
mod tests;
