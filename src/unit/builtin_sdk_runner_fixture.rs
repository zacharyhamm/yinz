use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{
        data::{EventType, InputMode},
        input::actions::Action,
        keys::{BareKey, KeyWithModifier},
    },
    Capabilities, Error, Event, Host, Job, PermissionType, Plugin, PluginCommand, Worker, Workers,
};

#[derive(Default)]
struct Fixture<const CONDITIONAL: bool> {
    label: String,
    value: String,
    attempt: String,
    permission_gate: Option<std::path::PathBuf>,
    rebound_peer: bool,
}

struct DescribeOnly;

impl Worker for DescribeOnly {
    fn message(&mut self, _: &str, _: &str, _: &mut Host<'_>) -> Result<Job, Error> {
        panic!("the Describe fixture does not start workers");
    }
}

impl<const CONDITIONAL: bool> Plugin for Fixture<CONDITIONAL> {
    fn register_workers(workers: &mut Workers) -> Result<(), Error> {
        if CONDITIONAL {
            workers.register("describe-only", || DescribeOnly)?;
        }
        Ok(())
    }

    fn pane(configuration: &BTreeMap<String, String>) -> bool {
        let applies = !CONDITIONAL
            || !configuration
                .get("duplicate_focused")
                .is_some_and(|value| value == "true");
        applies != configuration.contains_key("test-describe-mismatch")
    }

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
        if CONDITIONAL {
            self.permission_gate = configuration.get("permission-gate").map(Into::into);
            let ids = host.get_plugin_ids().unwrap();
            println!(
                "conditional load client={} generation={} pid={} config={configuration:?}",
                host.actor().id,
                host.context().plugin.generation,
                std::process::id()
            );
            let rename = host.command(PluginCommand::RenamePluginPane(
                ids.plugin_id,
                self.label.clone(),
            ));
            if Self::pane(&configuration) {
                rename.unwrap();
            } else {
                println!("headless refusal {}", rename.unwrap_err());
            }
            host.command(PluginCommand::Subscribe(
                [EventType::ModeUpdate, EventType::InitialKeybinds].into(),
            ))
            .unwrap();
            host.wait_for_permissions(
                vec![PermissionType::ChangeApplicationState],
                |host, status| {
                    println!("permission client={} {status:?}", host.actor().id);
                    Ok(())
                },
            )
            .unwrap();
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if CONDITIONAL {
            match &event {
                Event::ModeUpdate(mode) => {
                    if mode.base_mode == Some(InputMode::Tab) && !self.rebound_peer {
                        host.command(PluginCommand::RebindKeys {
                            keys_to_rebind: vec![(
                                InputMode::Normal,
                                KeyWithModifier::new(BareKey::F(10)),
                                vec![Action::NoOp],
                            )],
                            keys_to_unbind: vec![(
                                InputMode::Normal,
                                KeyWithModifier::new(BareKey::F(9)),
                            )],
                            write_config_to_disk: false,
                        })
                        .unwrap();
                        self.rebound_peer = true;
                    }
                    let joining = mode.base_mode == Some(InputMode::Pane);
                    if let Some(gate) = &self.permission_gate
                        && (joining || mode.mode == InputMode::Locked)
                    {
                        host.wait_for_permissions(
                            vec![PermissionType::ChangeApplicationState],
                            move |host, status| {
                                println!("mode permission client={} {status:?}", host.actor().id);
                                Ok(())
                            },
                        )
                        .unwrap();
                        if joining {
                            std::fs::write(
                                gate.with_extension("ready"),
                                host.actor().id.to_string(),
                            )
                            .unwrap();
                            std::fs::File::open(gate).unwrap().lock_shared().unwrap();
                        }
                    }
                    println!("mode client={} {:?}", host.actor().id, mode.base_mode);
                    return true;
                },
                Event::InitialKeybinds(keys) => {
                    let normal_keys: Vec<_> = keys
                        .iter()
                        .filter(|(mode, _)| *mode == InputMode::Normal)
                        .flat_map(|(_, bindings)| bindings.iter().map(|(key, _)| key.to_string()))
                        .collect();
                    println!("keys client={} normal={normal_keys:?}", host.actor().id);
                },
                _ => {},
            }
        }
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

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        println!("render {}", self.label);
        if CONDITIONAL {
            return format!("{} client={}", self.label, host.actor().id);
        }
        format!(
            "{}{}:{} ({rows}x{columns})",
            self.label, self.attempt, self.value
        )
    }

    fn unload(&mut self, host: &mut Host<'_>) {
        if CONDITIONAL {
            println!(
                "unload {} generation={}",
                self.label,
                host.context().plugin.generation
            );
        } else {
            println!("unload {}", self.label);
        }
    }
}

pub(super) fn run<const CONDITIONAL: bool>() -> Result<(), Error> {
    yinz_plugin_sdk::run(Fixture::<CONDITIONAL>::default())
}
