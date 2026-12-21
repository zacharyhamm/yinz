use crate::plugin_tests::reference_trace::Trace;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
pub(super) struct Reference {
    trace: Trace,
    replies: Arc<Mutex<BTreeMap<String, Value>>>,
    pub(super) commands: Vec<(Value, u32)>,
}

impl Reference {
    pub(super) fn new(
        name: &str,
        configuration: Value,
        replies: Arc<Mutex<BTreeMap<String, Value>>>,
    ) -> Self {
        let trace = Trace::new("deno", name, configuration, std::path::Path::new(""));
        Self {
            trace,
            replies,
            commands: vec![],
        }
    }

    pub(super) fn step(&mut self, operation: Value, now: u64) -> Value {
        // Recorded replies guard every assumption made by the original fixed-reply host.
        let input =
            json!({"operation":operation,"now":now,"replies":*self.replies.lock().unwrap()});
        let result = self
            .trace
            .replay(input, |_| panic!("fixed JSON reference has no host calls"))
            .0;
        self.commands.extend(
            serde_json::from_value::<Vec<(Value, u32)>>(result["commands"].clone()).unwrap(),
        );
        result["value"].clone()
    }
}
