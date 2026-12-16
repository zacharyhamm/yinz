use std::collections::BTreeMap;
use yinz_plugin_sdk::{Capabilities, Error, Event, Host, Plugin};

#[derive(Default)]
struct Fixture {
    label: String,
    value: String,
    attempt: String,
}

impl Plugin for Fixture {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.label = configuration.get("label").cloned().unwrap_or_default();
        if let Some(control) = configuration.get("test-control") {
            let control = std::path::Path::new(control);
            assert!(
                control.is_absolute(),
                "expected absolute SDK fixture control path"
            );
            self.attempt = std::fs::read_to_string(control).expect("read SDK fixture control");
            let plugin = &host.context().plugin;
            let identity = format!(
                "sdk-load {} {} plugin={} client={} generation={}",
                self.attempt,
                plugin.location.display(),
                plugin.id,
                host.actor().id,
                plugin.generation
            );
            if self.attempt.starts_with("fail-") {
                if self.attempt == "fail-reload" {
                    // Hold Load until the live fixture admits its directed pipe.
                    let gate = std::fs::File::open(control).expect("open SDK fixture gate");
                    gate.lock_shared().expect("wait for SDK fixture gate");
                }
                eprintln!("{identity} pid={}", std::process::id());
                std::process::exit(73);
            }
            println!("{identity}");
        }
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
        format!(
            "{}{}:{} ({rows}x{columns})",
            self.label, self.attempt, self.value
        )
    }

    fn unload(&mut self, _: &mut Host<'_>) {
        println!("unload {}", self.label);
    }
}

pub(super) fn run() -> Result<(), Error> {
    yinz_plugin_sdk::run(Fixture::default())
}
