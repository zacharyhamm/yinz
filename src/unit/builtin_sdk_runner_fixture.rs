use std::collections::BTreeMap;
use yinz_plugin_sdk::{Capabilities, Error, Event, Host, Plugin};

#[derive(Default)]
struct Fixture {
    label: String,
    value: String,
}

impl Plugin for Fixture {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, configuration: BTreeMap<String, String>, _: &mut Host<'_>) {
        self.label = configuration.get("label").cloned().unwrap_or_default();
        println!("load {}", self.label);
    }

    fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
        match event {
            Event::CustomMessage(key, value) if key == "set" => {
                self.value = value;
                println!("update {}", self.value);
                true
            },
            Event::CustomMessage(key, _) if key == "exit" => {
                eprintln!("builtin SDK fixture deliberate exit");
                std::process::exit(73);
            },
            _ => false,
        }
    }

    fn render(&mut self, rows: usize, columns: usize, _: &mut Host<'_>) -> String {
        println!("render {}", self.label);
        format!("{}:{} ({rows}x{columns})", self.label, self.value)
    }

    fn unload(&mut self, _: &mut Host<'_>) {
        println!("unload {}", self.label);
    }
}

pub(super) fn run() -> Result<(), Error> {
    yinz_plugin_sdk::run(Fixture::default())
}
