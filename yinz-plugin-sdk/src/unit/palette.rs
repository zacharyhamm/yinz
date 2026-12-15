use super::*;
use crate::{
    json,
    lifecycle::actor,
    testing::{parent, Harness},
    v1::{Delivery, Operation, Port},
    Capabilities, Error, Event, Plugin, PluginCommand, TypedReply,
};

fn scope() -> Scope {
    Scope {
        registration: "token".into(),
        opening: 2,
        view: 3,
        revision: 4,
    }
}

#[test]
fn decode_diagnoses_once_then_accepts_the_next_delivery() {
    struct Raw;
    impl Plugin for Raw {}
    let deliver = |message| Operation::Palette(Delivery { message });
    let valid = deliver(json!({"type":"cancel","scope":scope()}));
    let mut disabled = Harness::start(Raw, parent()).unwrap();
    assert!(disabled.call(Some(actor(1)), valid.clone()).is_err());

    struct Guest(Vec<crate::Actor>);
    impl Plugin for Guest {
        const CAPABILITIES: Capabilities = Capabilities {
            palette: true,
            ..Capabilities::NONE
        };
        fn palette(&mut self, message: Json, host: &mut Host<'_>) {
            if let Some(message) = decode(message, host) {
                assert!(matches!(message, Message::Cancel { scope: s } if s == scope()));
                self.0.push(host.actor().clone());
            }
        }
    }
    let mut t = Harness::start(Guest(vec![]), parent()).unwrap();
    for bad in [
        json!({"type":"private"}),
        json!({"type":"cancel","scope":{"registration":"secret","opening":"wrong","view":3,"revision":4}}),
    ] {
        let f = t.call(Some(actor(1)), deliver(bad)).unwrap();
        assert_eq!(
            f.diagnostics,
            Port::Text("Malformed command palette message\n".into())
        );
        assert_eq!(f.output, Port::Text(String::new()));
        assert!(!f.render_requested);
        assert!(t.plugin().0.is_empty());
    }
    let f = t.call(Some(actor(2)), valid).unwrap();
    assert_eq!(f.diagnostics, Port::Text(String::new()));
    assert_eq!(t.plugin().0, [actor(2)]);
    assert!(t.commands().is_empty());
    t.verify().unwrap();
}

#[test]
fn commands_use_one_unit_acknowledgement_each() {
    struct Guest;
    impl Plugin for Guest {
        fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
            h.palette_register("id", "Title", "token", true).unwrap();
            h.palette_reply(scope(), Ok(Reply::Close)).unwrap();
            h.palette_reply(scope(), Err("failed".into())).unwrap();
            h.palette_suspend(scope(), true).unwrap();
            h.palette_suspend(scope(), false).unwrap();
            h.palette_close(scope()).unwrap();
            h.palette_unregister("token").unwrap();
            assert!(matches!(h.palette_close(scope()), Err(Error::Host(s)) if s == "denied"));
            assert!(matches!(h.palette_close(scope()), Err(Error::Reply(_))));
            false
        }
    }
    let mut t = Harness::start(Guest, parent()).unwrap();
    for command in [
        Command::Register {
            id: "id".into(),
            title: "Title".into(),
            registration: "token".into(),
            static_actions: true,
        },
        Command::Reply {
            scope: scope(),
            result: Ok(Reply::Close),
        },
        Command::Reply {
            scope: scope(),
            result: Err("failed".into()),
        },
        Command::Suspend {
            scope: scope(),
            suspended: true,
        },
        Command::Suspend {
            scope: scope(),
            suspended: false,
        },
        Command::Close { scope: scope() },
        Command::Unregister {
            registration: "token".into(),
        },
    ] {
        t.expect(PluginCommand::CommandPalette(command), TypedReply::Unit(()))
            .unwrap();
    }
    let close = json!({"CommandPalette":{"type":"close","scope":scope()}});
    t.expect_raw(close.clone(), Err("denied".into()));
    t.expect_raw(close, Ok(json!(42)));
    t.update(actor(7), Event::InputReceived).unwrap();
    t.verify().unwrap();
    assert_eq!(t.commands().len(), 9);
    for command in t.commands() {
        assert_eq!(command.call.actor, Some(Some(actor(7))));
    }
}

#[test]
fn invalid_form_reaches_host_intact_for_handle_release() {
    struct Guest(Reply);
    impl Plugin for Guest {
        fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
            h.palette_reply(scope(), Ok(self.0.clone())).unwrap();
            false
        }
    }
    let field = text("name", "Name", Input::default()).unwrap();
    let reply = Reply::View {
        view: View::Form {
            title: "Add".into(),
            description: String::new(),
            fields: vec![field; 2],
            submit_label: "Save".into(),
            handle: "submit-42".into(),
            actions: vec![],
            confirmation: false,
        },
    };
    assert!(reply.validate().is_err());
    assert_eq!(reply.handles(), ["submit-42"]);
    let mut t = Harness::start(Guest(reply.clone()), parent()).unwrap();
    t.expect(
        PluginCommand::CommandPalette(Command::Reply {
            scope: scope(),
            result: Ok(reply),
        }),
        TypedReply::Unit(()),
    )
    .unwrap();
    t.update(actor(2), Event::InputReceived).unwrap();
    t.verify().unwrap();
    assert_eq!(t.commands().len(), 1);
}

#[test]
fn fields_match_steel_wire_values() {
    let wire = |field: Result<Field, String>| json!(field.unwrap());
    assert_eq!(
        wire(text("a", "A", Input::default())),
        json!({"type":"text","id":"a","label":"A","initialValue":""})
    );
    assert_eq!(
        wire(directory(
            "a",
            "A",
            Input {
                initial_value: "/tmp".into(),
                ..Default::default()
            }
        )),
        json!({"type":"directory","id":"a","label":"A","initialValue":"/tmp"})
    );
    for (kind, field) in [
        (
            "text",
            text(
                "a",
                "A",
                Input {
                    help: Some(String::new()),
                    ..Default::default()
                },
            ),
        ),
        (
            "directory",
            directory(
                "a",
                "A",
                Input {
                    error: Some(String::new()),
                    ..Default::default()
                },
            ),
        ),
        ("multiline", multiline("a", "A", Input::default())),
        ("number", number("a", "A", Input::default())),
        ("file", file("a", "A", Input::default())),
        ("key", key("a", "A", Input::default())),
    ] {
        assert_eq!(
            wire(field),
            json!({"type":"input","id":"a","label":"A","initialValue":"",
            "options":{"kind":kind,"help":"","error":"","minimum":null,"maximum":null}})
        );
    }
    let settings = Input {
        initial_value: "4".into(),
        help: Some("a\n\tb".into()),
        error: Some("oops".into()),
        minimum: Some(-1),
        maximum: Some(7),
    };
    assert_eq!(
        wire(number("a", "A", settings)),
        json!({"type":"input","id":"a","label":"A","initialValue":"4",
        "options":{"kind":"number","help":"a\n\tb","error":"oops","minimum":-1,"maximum":7}})
    );
    for (initial, expected) in [(None, "x"), (Some("y".into()), "y")] {
        assert_eq!(
            wire(choice("a", "A", vec!["x".into(), "y".into()], initial)),
            json!({"type":"choice","id":"a","label":"A","options":["x","y"],"initialValue":expected})
        );
    }
}

#[test]
fn constructors_validate_before_returning_fields() {
    for bad in [" ", "a\n", "a\x1b"] {
        assert!(text(bad, "A", Input::default()).is_err());
        assert!(directory("a", bad, Input::default()).is_err());
        assert!(choice("a", "A", vec![bad.into()], None).is_err());
    }
    assert!(choice("a", "A", vec![], None).is_err());
    assert!(choice("a", "A", vec!["x".into()], Some("y".into())).is_err());
    assert!(number(
        "a",
        "A",
        Input {
            minimum: Some(2),
            maximum: Some(1),
            ..Default::default()
        }
    )
    .is_err());
    assert!(multiline(
        "a",
        "A",
        Input {
            initial_value: "x\n\ty".into(),
            ..Default::default()
        }
    )
    .is_ok());
    assert!(file(
        "a",
        "A",
        Input {
            initial_value: "\x1b".into(),
            ..Default::default()
        }
    )
    .is_err());
    assert!(key(
        "a",
        "A",
        Input {
            error: Some("\r".into()),
            ..Default::default()
        }
    )
    .is_err());
}

#[test]
fn display_text_matches_steel() {
    assert_eq!(
        escape_literal(" # 雪\n\n\t*&amp;[]"),
        r"&#32;\# 雪&#10;&#10;&#9;\*\&amp\;\[\]"
    );
    assert_eq!(sanitize("\x1b[31m雪\x1b[0m\t!\n\r\x07ok"), "雪    !\nok");
}
