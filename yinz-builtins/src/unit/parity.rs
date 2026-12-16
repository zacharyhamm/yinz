use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        data::{BareKey, EventType, HookPayload, InputMode, PaneId},
        input::hooks::HookPoint,
        internal_ids::ClientId,
    },
    v1::{Configuration, Finished, Operation, Port, Value},
    *,
};

#[derive(Default)]
struct SharedTest {
    owner: ClientId,
    presses: usize,
}

impl Plugin for SharedTest {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        host.command(PluginCommand::Subscribe([EventType::Key].into()))
            .unwrap();
        host.request_permissions(vec![PermissionType::ChangeApplicationState], None)
            .unwrap();
        let ids = host.get_plugin_ids().unwrap();
        self.owner = ids.client_id;
        host.command(PluginCommand::RenamePluginPane(
            ids.plugin_id,
            "shared-test".into(),
        ))
        .unwrap();
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let Event::Key(key) = event else {
            return false;
        };
        assert_eq!(host.get_plugin_ids().unwrap().client_id, self.owner);
        self.presses += 1;
        if key.bare_key == BareKey::Char('m') {
            host.command(PluginCommand::SwitchToMode(InputMode::Locked))
                .unwrap();
        }
        true
    }

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        assert_eq!((rows, columns), (10, 120));
        let ids = host.get_plugin_ids().unwrap();
        let client = ids.client_id;
        let presses = self.presses;
        let (last, counts) = if presses == 0 {
            ("-".into(), String::new())
        } else {
            (client.to_string(), format!("{client} -> {presses}"))
        };
        format!(
            "\x1b[1mshared-test\x1b[0m   plugin_id={}\n\
             you are client {client}\towner: {}\trendered for: [ClientId({client})]\n\
             your presses: {presses}\ttotal: {presses}\tlast presser: {last}\n\
             per client: {counts}\n\
             [m] locked mode   [f] floating pane   [Esc] close\n",
            ids.plugin_id, self.owner,
        )
    }
}

struct AgentPolicy;
struct InertWorker;

impl Worker for InertWorker {
    fn message(&mut self, _: &str, _: &str, _: &mut Host<'_>) -> Result<Job, Error> {
        panic!("the discovery-only worker should never receive a job")
    }
}

impl Plugin for AgentPolicy {
    fn register_workers(workers: &mut Workers) -> Result<(), Error> {
        // Describe is advertised only for a nonempty worker roster.
        workers.register("fixture", || InertWorker)
    }

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        host.command(PluginCommand::Subscribe([EventType::Hook].into()))
            .unwrap();
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let Event::Hook { point, payload } = event else {
            return false;
        };
        let diagnostic = match payload {
            HookPayload::SessionStart {
                session_name,
                client_id,
            } => json!({ "session_name": session_name, "client_id": client_id }),
            HookPayload::Agent { pane_id, agent, .. } if point == HookPoint::AgentWaiting => {
                let detail = agent.detail.as_deref().unwrap_or_default();
                let kind = if agent.kind.is_empty() {
                    "agent"
                } else {
                    &agent.kind
                };
                let message = if detail.is_empty() {
                    "is waiting for you"
                } else {
                    detail
                };
                host.command(PluginCommand::Notify(
                    format!("{kind} in pane {pane_id}: {message}"),
                    Some(PaneId::Terminal(pane_id)),
                    None,
                ))
                .unwrap();
                json!({ "pane_id": pane_id, "agent": { "kind": agent.kind, "detail": detail } })
            },
            other => panic!("unexpected hook payload: {other:?}"),
        };
        host.log(&format!("hook {point} {diagnostic}"));
        false
    }
}

fn compare_turn<P: Plugin>(
    test: &mut Harness<P>,
    fixture: &Json,
    step: &Json,
    deliver: impl FnOnce(&mut Harness<P>) -> Finished,
) -> Finished {
    let start = test.commands().len();
    let commands = step["commands"].as_array().unwrap();
    for expected in commands {
        let command = protocol::decode_command(expected[0].clone()).unwrap();
        let reply = match command {
            PluginCommand::GetPluginIds => protocol::decode_typed_reply(
                &CommandType::GetPluginIds,
                fixture["plugin_ids"].clone(),
            )
            .unwrap(),
            PluginCommand::Subscribe(_)
            | PluginCommand::RequestPluginPermissions(_)
            | PluginCommand::RenamePluginPane(..)
            | PluginCommand::SwitchToMode(_)
            | PluginCommand::Notify(..) => TypedReply::Unit(()),
            other => panic!("missing reply for fixture command: {other:?}"),
        };
        test.expect(command, reply).unwrap();
    }
    let finished = deliver(test);
    test.verify().unwrap();
    let actual = &test.commands()[start..];
    assert_eq!(actual.len(), commands.len(), "step {}", step["step"]);
    for (record, expected) in actual.iter().zip(commands) {
        assert_eq!(
            record.call.actor,
            Some(Some(Actor {
                id: expected[1].as_u64().unwrap().try_into().unwrap(),
                generation: None,
            })),
        );
        assert_eq!(record.call.permission_id, None);
    }
    assert_eq!(finished.output, Port::Text(String::new()));
    finished
}

#[test]
fn shared_test_pane() {
    let fixture: Json = include_str!("fixtures/shared-test.json").parse().unwrap();
    let mut test = Harness::start(SharedTest::default(), parent()).unwrap();
    let actor = Actor {
        id: 1,
        generation: None,
    };
    for step in fixture["steps"].as_array().unwrap() {
        let input = &step["input"];
        let result = &step["result"];
        let finished = compare_turn(&mut test, &fixture, step, |test| {
            match input[0].as_str().unwrap() {
                "load" => test.load(actor.clone(), BTreeMap::new(), false),
                "update" => test.update(
                    actor.clone(),
                    protocol::decode_event(input[1].clone()).unwrap(),
                ),
                "render" => test.render(
                    actor.clone(),
                    input[1].as_u64().unwrap().try_into().unwrap(),
                    input[2].as_u64().unwrap().try_into().unwrap(),
                ),
                other => panic!("unexpected fixture input: {other}"),
            }
            .unwrap()
        });
        let value = result
            .as_str()
            .map_or(Value::Unit, |frame| Value::Frame(frame.into()));
        assert_eq!(finished.value, Ok(value));
        assert_eq!(finished.render_requested, result.as_bool().unwrap_or(false));
        assert!(finished.loaded);
        assert_eq!(finished.diagnostics, Port::Text(String::new()));
    }
}

#[test]
fn agent_policy_headless() {
    let fixture: Json = include_str!("fixtures/agent-policy.json").parse().unwrap();
    let mut test = Harness::start(AgentPolicy, parent()).unwrap();
    assert!(!test
        .ready()
        .capabilities
        .iter()
        .any(|name| name == "render"));
    let actor = Actor {
        id: 1,
        generation: None,
    };

    let (render, deliveries) = fixture["steps"].as_array().unwrap().split_last().unwrap();
    assert_eq!(render["input"]["render"], json!([1, 80]));
    assert_eq!(render["result"], "");
    assert_eq!(render["diagnostics"], json!([]));
    // Discovery must precede Load for its terminal to have clear lifecycle flags.
    let description = compare_turn(&mut test, &fixture, render, |test| {
        test.call(
            None,
            Operation::Describe(Configuration {
                configuration: json!({}),
            }),
        )
        .unwrap()
    });
    assert_eq!(description.value, Ok(Value::Pane(json!(false))));
    assert!(!description.loaded && !description.render_requested);
    assert_eq!(description.diagnostics, Port::Text(String::new()));

    for step in deliveries {
        let input = &step["input"];
        let finished = compare_turn(&mut test, &fixture, step, |test| {
            if input.get("load").is_some() {
                test.load(actor.clone(), BTreeMap::new(), false)
            } else {
                let mut event = input.get("update").unwrap().clone();
                if event["Hook"]["point"] == "agent_waiting" {
                    event["Hook"]["payload"]["agent"]["state"] = json!("Waiting");
                }
                test.update(actor.clone(), protocol::decode_event(event).unwrap())
            }
            .unwrap()
        });
        assert!(finished.loaded);
        assert_eq!(finished.value, Ok(Value::Unit));
        assert_eq!(
            finished.render_requested,
            step["result"].as_bool().unwrap_or(false)
        );
        let Port::Text(log) = finished.diagnostics else {
            panic!("expected diagnostic text")
        };
        let diagnostics: Vec<_> = log
            .lines()
            .map(|line| {
                let (point, payload) = line.strip_prefix("hook ").unwrap().split_once(' ').unwrap();
                json!([point, payload.parse::<Json>().unwrap()])
            })
            .collect();
        assert_eq!(&diagnostics, step["diagnostics"].as_array().unwrap());
    }
}
