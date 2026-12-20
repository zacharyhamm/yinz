use yinz_plugin_sdk::{
    json, types::data::EventType, Capabilities, Event, Host, Json, Plugin, PluginCommand as C,
};

#[derive(Default)]
pub struct Policy(pub usize, pub bool);
impl Plugin for Policy {
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe([EventType::NotificationRequested].into()))
            .unwrap();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if let Event::NotificationRequested(n) = event
            && !self.1
        {
            self.0 += 1;
            let decision = match n.body.as_str() {
                "hide" => json!("Suppress"),
                body => {
                    json!({"Replace":{"title":"policy","body":format!("decision-{}",self.0),"delivery":if body=="desktop"{"Desktop"}else{"Both"}}})
                },
            };
            h.raw_json(json!({"ResolveNotification":{"id":n.id,"decision":decision}}))
                .unwrap();
        }
        false
    }
}
#[derive(Default)]
pub struct Observer {
    arrivals: std::collections::HashMap<String, Json>,
    results: Vec<String>,
}
impl Plugin for Observer {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe(
            [
                EventType::NotificationReceived,
                EventType::NotificationResolved,
                EventType::ModeUpdate,
            ]
            .into(),
        ))
        .unwrap();
        h.request_render();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        match event {
            Event::NotificationReceived(n) => {
                self.arrivals.insert(json!(n.id).to_string(), json!(n));
                false
            },
            Event::NotificationResolved(result) => {
                let n = result.original;
                assert_eq!(
                    self.arrivals.remove(&json!(n.id).to_string()),
                    Some(json!(n))
                );
                assert_eq!(result.fallback_reason, None);
                let history = h.call_raw(C::ListNotifications).unwrap();
                let last = history.as_array().unwrap().last().unwrap();
                assert_eq!(last["id"], json!(n.id));
                assert_eq!(last["outcome"]["suppressed"], result.suppressed);
                let body = if result.suppressed {
                    "suppressed"
                } else {
                    &result.body
                };
                self.results
                    .push(format!("{}:{body}:{:?}", n.body, result.delivery));
                true
            },
            Event::ModeUpdate(_) => true,
            _ => false,
        }
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        if self.results.is_empty() {
            "observer ready".into()
        } else {
            self.results.join("\n")
        }
    }
}
