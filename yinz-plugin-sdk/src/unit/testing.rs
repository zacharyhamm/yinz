use super::*;
use crate::{
    json,
    lifecycle::{actor, load},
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
    assert!(t.ready().capabilities.is_empty());
    assert!(t.call(Some(actor(1)), crate::lifecycle::render()).is_err());
    let t = Harness::start(Loud, init()).unwrap();
    assert_eq!(t.ready().capabilities, ["render", "pipe", "palette", "web"]);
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
#[test]
fn sdk_scripts_are_strict() {
    for kind in ["missing", "mismatch", "exact"] {
        let mut t = Harness::start(Loud, init()).unwrap();
        assert!(t
            .expect(PluginCommand::GetPluginIds, TypedReply::Unit(()))
            .is_err());
        if kind != "missing" {
            t.expect(
                PluginCommand::Write(if kind == "exact" { vec![] } else { vec![1] }),
                TypedReply::Unit(()),
            )
            .unwrap();
            assert!(t.verify().is_err());
        }
        let f = t.update(actor(1), Event::InputReceived);
        if kind == "exact" {
            assert_eq!(f.unwrap().value, Ok(Value::Unit));
            t.verify().unwrap();
        } else {
            let expected = if kind == "missing" {
                "unscripted command"
            } else {
                "scripted command mismatch"
            };
            assert!(f.unwrap_err().to_string().contains(expected));
            assert!(t.verify().is_err());
            assert_eq!(t.terminals().len(), 1);
        }
    }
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

fn assert_mismatch(mut t: Harness<impl Plugin>) {
    let error = t.update(actor(1), Event::InputReceived).unwrap_err();
    assert!(matches!(error, Error::Wire(s) if s.contains("scripted command mismatch")));
    assert!(t.verify().is_err());
    assert_eq!(t.commands().len(), 1);
    assert_eq!(t.terminals().len(), 1);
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
    assert_mismatch(t);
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
        }

        let different = json!({(tag): ["PaneUpdate", "InputReceived"]});
        let mut t = Harness::start(Emit(different), parent()).unwrap();
        t.expect(expected, TypedReply::Unit(())).unwrap();
        assert_mismatch(t);

        let mut t = Harness::start(Emit(reversed), parent()).unwrap();
        t.expect_raw(first, Ok(Json::Null));
        assert_mismatch(t);
    }
}

#[test]
fn sdk_typed_write_preserves_byte_order() {
    let reversed = protocol::encode_command(PluginCommand::Write(vec![2, 1])).unwrap();
    let mut t = Harness::start(Emit(reversed), parent()).unwrap();
    t.expect(PluginCommand::Write(vec![1, 2]), TypedReply::Unit(()))
        .unwrap();
    assert_mismatch(t);
}
