use super::*;
use crate::{
    json,
    lifecycle::{actor, load},
    types::data::EventType,
    v1::{Role, Value, Worker},
    Capabilities, Host,
};
struct Quiet;
impl Plugin for Quiet {}
struct Loud;
impl Plugin for Loud {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        web: true,
        pipe: true,
        palette: true,
    };
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        println!("test process only");
        assert_eq!(h.context().runner, json!({"session":"guest"}));
        assert_eq!(h.context().server.session.as_deref(), Some("host"));
        let _ = h.command(PluginCommand::Write(vec![]));
        false
    }
}
fn init() -> Initialize {
    let mut i = parent();
    i.runner = json!({"session":"guest"});
    i.server.session = Some("host".into());
    i.entry = Some("/entry".into());
    i
}
#[test]
fn sdk_plain_handshake_and_capabilities() {
    let mut t = Harness::start(Quiet, parent()).unwrap();
    assert_eq!(t.ready().version, 1);
    assert_eq!(t.ready().exchange_id, 1);
    assert_eq!(
        t.ready().capabilities,
        [yinz_plugin_protocol::PROVIDER_ENVIRONMENT]
    );
    assert!(t.call(Some(actor(1)), crate::lifecycle::render()).is_err());
    let t = Harness::start(Loud, init()).unwrap();
    assert_eq!(
        t.ready().capabilities,
        [
            "render",
            "pipe",
            "palette",
            "web",
            yinz_plugin_protocol::PROVIDER_ENVIRONMENT
        ]
    );
}
#[test]
fn sdk_initialize_is_pure() {
    let mut t = Harness::start(Loud, init()).unwrap();
    assert_eq!(t.terminals(), [Finished::success(2, Value::Unit)]);
    assert!(t.commands().is_empty());
    assert!(t.call(Some(actor(1)), load(false)).unwrap().loaded);
    for bad in 0..5 {
        let mut i = init();
        match bad {
            0 => i.entry = Some("relative".into()),
            1 => i.root = "relative".into(),
            2 => i.plugin.generation = 0,
            3 => i.exchange_id = 1,
            _ => {
                i.role = Role::Worker(Worker {
                    name: "jobs".into(),
                })
            },
        }
        assert!(Harness::start(Loud, i).is_err())
    }
}

struct Writes;
impl Plugin for Writes {
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        for byte in [255, 1] {
            let _ = h.command(PluginCommand::Write(vec![byte]));
        }
        false
    }
}

fn assert_wire(error: Error, expected: &str) {
    let Error::Wire(message) = error else {
        panic!("expected wire failure, got {error:?}");
    };
    assert_eq!(message, expected);
}

#[test]
fn sdk_scripts_are_strict() -> Result<(), Error> {
    let mut t = Harness::start(Loud, init())?;
    assert!(t
        .expect(PluginCommand::GetPluginIds, TypedReply::Unit(()))
        .is_err());
    t.expect(PluginCommand::Write(vec![]), TypedReply::Unit(()))?;
    assert!(t.verify().is_err());
    assert!(t.verify_script().is_err());
    assert_eq!(
        t.update(actor(1), Event::InputReceived)?.value,
        Ok(Value::Unit)
    );
    t.verify()?;

    let mut t = Harness::start(Writes, parent())?;
    for byte in [255, 1] {
        t.expect(PluginCommand::Write(vec![byte]), TypedReply::Unit(()))?;
    }
    assert_eq!(
        t.update(actor(1), Event::InputReceived)?.value,
        Ok(Value::Unit)
    );
    t.verify()?;
    t.verify_script()?;
    Ok(())
}

struct Subscribes;
impl Subscribes {
    fn command() -> PluginCommand {
        let events = [EventType::Key, EventType::Mouse, EventType::PaneUpdate];
        PluginCommand::Subscribe(events.into())
    }
}
impl Plugin for Subscribes {
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        let result = h.command(Self::command());
        assert!(matches!(result, Err(Error::Host(reason)) if reason == "not now"));
        false
    }
}

#[test]
fn sdk_script_refuses_subscriptions_in_any_order() -> Result<(), Error> {
    // Every set iterates in its own random order.
    for _ in 0..32 {
        let mut t = Harness::start(Subscribes, parent())?;
        t.expect_refused(Subscribes::command(), "not now")?;
        let done = t.update(actor(1), Event::InputReceived)?;
        assert_eq!(done.value, Ok(Value::Unit));
        t.verify()?;
    }
    Ok(())
}

#[test]
fn sdk_script_replays_second_command_failure() -> Result<(), Error> {
    let cases = [
        (
            Some(json!({"Write":[7]})),
            "scripted command mismatch at command #2, expected Write, actual Write, arguments differ",
        ),
        (
            Some(json!({"Subscribe":[]})),
            "scripted command mismatch at command #2, expected Subscribe, actual Write",
        ),
        (
            Some(json!({"private-key":"secret"})),
            "scripted command mismatch at command #2, expected unknown raw command, actual Write",
        ),
        (None, "unscripted command #2, actual Write, no expectation"),
    ];
    for (second, diagnostic) in cases {
        let mut t = Harness::start(Writes, parent())?;
        t.expect(PluginCommand::Write(vec![255]), TypedReply::Unit(()))?;
        if let Some(command) = second {
            t.expect_raw(command, Ok(Json::Null));
            // The mismatch must take precedence over an unused reply.
            t.expect(PluginCommand::Write(vec![1]), TypedReply::Unit(()))?;
        }
        assert_wire(
            t.update(actor(1), Event::InputReceived).unwrap_err(),
            diagnostic,
        );
        for _ in 0..2 {
            assert_wire(t.verify().unwrap_err(), diagnostic);
            assert_wire(t.verify_script().unwrap_err(), diagnostic);
            assert_eq!(t.commands().len(), 2);
            assert_eq!(
                t.commands()[0].decoded,
                Some(PluginCommand::Write(vec![255]))
            );
            assert_eq!(t.commands()[1].decoded, Some(PluginCommand::Write(vec![1])));
            assert_eq!(t.terminals(), [Finished::success(2, Value::Unit)]);
            assert_wire(
                t.update(actor(1), Event::InputReceived).unwrap_err(),
                diagnostic,
            );
            assert_wire(t.call(Some(actor(1)), load(false)).unwrap_err(), diagnostic);
        }
    }
    Ok(())
}

#[test]
fn sdk_script_counts_calls_across_turns() -> Result<(), Error> {
    let mut t = Harness::start(Writes, parent())?;
    for byte in [255, 1, 255, 7] {
        t.expect(PluginCommand::Write(vec![byte]), TypedReply::Unit(()))?;
    }
    t.update(actor(1), Event::InputReceived)?;
    let diagnostic =
        "scripted command mismatch at command #4, expected Write, actual Write, arguments differ";
    assert_wire(
        t.update(actor(1), Event::InputReceived).unwrap_err(),
        diagnostic,
    );
    assert_wire(t.verify().unwrap_err(), diagnostic);
    assert_eq!(t.commands().len(), 4);
    assert_eq!(t.terminals().len(), 2);
    Ok(())
}

#[test]
fn sdk_verify_prioritizes_earlier_rejection_over_script_failure() -> Result<(), Error> {
    let mut t = Harness::start(Writes, parent())?;
    let failed = t.call(None, Operation::UnloadStatus)?;
    assert_eq!(failed.value.unwrap_err(), "premature cleanup operation");
    let earlier = t.verify().unwrap_err().to_string();
    assert!(earlier.contains(&format!("exchange {} failed", failed.exchange_id)));
    t.verify_script()?;
    t.expect(
        PluginCommand::Subscribe(Default::default()),
        TypedReply::Unit(()),
    )?;
    let diagnostic = "scripted command mismatch at command #1, expected Subscribe, actual Write";
    assert_wire(
        t.update(actor(1), Event::InputReceived).unwrap_err(),
        diagnostic,
    );
    assert_wire(t.verify_script().unwrap_err(), diagnostic);
    assert_eq!(t.verify().unwrap_err().to_string(), earlier);
    assert_eq!(t.commands().len(), 1);
    Ok(())
}

#[test]
fn sdk_verify_reports_hook_assertion_after_script() -> Result<(), Error> {
    struct Keys;
    impl Plugin for Keys {
        fn update(&mut self, _: Event, host: &mut Host<'_>) -> bool {
            for byte in [255, 1] {
                host.command(PluginCommand::Write(vec![byte])).unwrap();
            }
            assert_eq!(host.actor().id, 43, "unexpected client");
            true
        }
    }

    let mut t = Harness::start(Keys, parent())?;
    for byte in [255, 1] {
        t.expect(PluginCommand::Write(vec![byte]), TypedReply::Unit(()))?;
    }
    let client = Actor {
        id: 42,
        generation: None,
    };
    t.update(client.clone(), Event::InputReceived)?;
    assert_eq!(t.commands().len(), 2);
    let failure = t.verify().unwrap_err().to_string();
    let terminal = &t.terminals()[1];
    assert_eq!(terminal.exchange_id, 5);
    let reason = terminal.value.as_ref().unwrap_err();
    assert!(reason.contains("unexpected client"));
    assert!(failure.contains("exchange 5") && failure.contains(reason));
    t.verify_script()?;

    let next = t.update(client, Event::InputReceived)?;
    assert_eq!(next.value.unwrap_err(), "plugin quarantined");
    assert_eq!(t.verify().unwrap_err().to_string(), failure);
    Ok(())
}

#[test]
fn sdk_verify_remembers_rejection_after_success() -> Result<(), Error> {
    let mut t = Harness::start(Quiet, parent())?;
    let failed = t.turn(None, Operation::UnloadStatus, Entry::Enter, Group::Start)?;
    let diagnostic = failed.value.unwrap_err();
    assert_eq!(diagnostic, "premature cleanup operation");
    assert!(t.call(Some(actor(1)), load(false))?.loaded);
    t.verify_script()?;
    assert!(t.verify().unwrap_err().to_string().contains(&diagnostic));
    Ok(())
}

// Send fixed wire orders instead of relying on randomized HashSet iteration.
struct Emit(Json);
impl Plugin for Emit {
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        if let Ok(reply) = h.raw_json(self.0.clone()) {
            assert_eq!(reply, Json::Null);
        }
        false
    }
}

fn assert_mismatch(mut t: Harness<impl Plugin>, detail: &str) {
    let diagnostic = format!("scripted command mismatch at command #1, {detail}");
    assert_wire(
        t.update(actor(1), Event::InputReceived).unwrap_err(),
        &diagnostic,
    );
    assert_wire(t.verify().unwrap_err(), &diagnostic);
    assert_eq!(t.commands().len(), 1);
    assert_eq!(t.terminals().len(), 1);
}

#[test]
fn sdk_raw_script_diagnostics_never_include_payloads() -> Result<(), Error> {
    let secret = "private-data".repeat(4096);
    let unknown = json!({(secret.clone()):secret});
    let malformed = json!({"Write":secret});
    let write = json!({"Write":[42]});
    for raw in [unknown, malformed, json!(secret)] {
        let mut t = Harness::start(Emit(raw.clone()), parent())?;
        t.expect_raw(raw.clone(), Ok(Json::Null));
        t.update(actor(1), Event::InputReceived)?;
        t.verify()?;

        let mut t = Harness::start(Emit(write.clone()), parent())?;
        t.expect_raw(raw.clone(), Err(secret.clone()));
        assert_mismatch(t, "expected unknown raw command, actual Write");

        let mut t = Harness::start(Emit(raw.clone()), parent())?;
        t.expect_raw(write.clone(), Ok(Json::Null));
        assert_mismatch(t, "expected Write, actual unknown raw command");

        let mut t = Harness::start(Emit(raw.clone()), parent())?;
        t.expect_raw(Json::Null, Ok(Json::Null));
        assert_mismatch(
            t,
            "expected unknown raw command, actual unknown raw command",
        );

        let mut t = Harness::start(Emit(raw), parent())?;
        let diagnostic = "unscripted command #1, actual unknown raw command, no expectation";
        assert_wire(
            t.update(actor(1), Event::InputReceived).unwrap_err(),
            diagnostic,
        );
        assert_wire(t.verify_script().unwrap_err(), diagnostic);
    }
    Ok(())
}

#[test]
fn sdk_typed_subscriptions_require_the_scripted_operation() {
    use crate::types::data::EventType::{InputReceived, TabUpdate};

    struct Subscriber;
    impl Plugin for Subscriber {
        fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
            let command = PluginCommand::Subscribe([InputReceived, TabUpdate].into());
            matches!(h.command(command), Ok(TypedReply::Unit(())))
        }
    }

    let mut t = Harness::start(Subscriber, parent()).unwrap();
    let events = [TabUpdate, InputReceived].into();
    t.expect(PluginCommand::Subscribe(events), TypedReply::Unit(()))
        .unwrap();
    assert!(
        t.update(actor(1), Event::InputReceived)
            .unwrap()
            .render_requested
    );
    t.verify().unwrap();

    let mut t = Harness::start(Subscriber, parent()).unwrap();
    let events = [TabUpdate, InputReceived].into();
    t.expect(PluginCommand::Unsubscribe(events), TypedReply::Unit(()))
        .unwrap();
    assert_mismatch(t, "expected Unsubscribe, actual Subscribe");
}

#[test]
fn sdk_typed_subscriptions_match_event_sets() {
    use crate::types::data::EventType::{InputReceived, TabUpdate};

    let events = [TabUpdate, InputReceived];
    for (tag, expected) in [
        ("Subscribe", PluginCommand::Subscribe(events.into())),
        ("Unsubscribe", PluginCommand::Unsubscribe(events.into())),
    ] {
        let first = json!({(tag): ["TabUpdate", "InputReceived"]});
        let reversed = json!({(tag): ["InputReceived", "TabUpdate"]});
        for wire in [&first, &reversed] {
            let mut t = Harness::start(Emit(wire.clone()), parent()).unwrap();
            t.expect(expected.clone(), TypedReply::Unit(())).unwrap();
            let f = t.update(actor(1), Event::InputReceived).unwrap();
            assert_eq!(f, Finished::success(4, Value::Unit));
            assert_eq!(&t.commands()[0].call.command, wire);
            assert_eq!(t.commands()[0].decoded.as_ref(), Some(&expected));
            t.verify().unwrap();

            let mut t = Harness::start(Emit(wire.clone()), parent()).unwrap();
            t.expect_refused(expected.clone(), "denied").unwrap();
            t.update(actor(1), Event::InputReceived).unwrap();
            assert_eq!(&t.commands()[0].call.command, wire);
            t.verify_script().unwrap();
        }

        let different = json!({(tag): ["PaneUpdate", "InputReceived"]});
        let mut t = Harness::start(Emit(different), parent()).unwrap();
        t.expect(expected, TypedReply::Unit(())).unwrap();
        assert_mismatch(
            t,
            &format!("expected {tag}, actual {tag}, arguments differ"),
        );

        let mut t = Harness::start(Emit(reversed), parent()).unwrap();
        t.expect_raw(first, Ok(Json::Null));
        assert_mismatch(
            t,
            &format!("expected {tag}, actual {tag}, arguments differ"),
        );
    }
}

#[test]
fn sdk_typed_write_preserves_byte_order() {
    let reversed = protocol::encode_command(PluginCommand::Write(vec![2, 1])).unwrap();
    let mut t = Harness::start(Emit(reversed), parent()).unwrap();
    t.expect(PluginCommand::Write(vec![1, 2]), TypedReply::Unit(()))
        .unwrap();
    assert_mismatch(t, "expected Write, actual Write, arguments differ");
}
