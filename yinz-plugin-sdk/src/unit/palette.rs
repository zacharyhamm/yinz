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
fn fields_match_v1_wire_values() {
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
fn display_text_matches_v1() {
    assert_eq!(
        escape_literal(" # 雪\n\n\t*&amp;[]"),
        r"&#32;\# 雪&#10;&#10;&#9;\*\&amp\;\[\]"
    );
    assert_eq!(sanitize("\x1b[31m雪\x1b[0m\t!\n\r\x07ok"), "雪    !\nok");
}

mod managed {
    use super::*;
    use crate::{
        types::{
            data::{EventType, PaneId},
            internal_ids::TerminalId,
            pick::{PickCommand, PickKind, PickOptions, PickResult},
            units::FractionalSeconds,
        },
        Actor, PluginCommand as C,
    };
    use std::{cell::Cell, rc::Rc, time::Duration};

    struct Guest(Option<Root>, Option<Registration>, Option<crate::TaskId>);
    impl Plugin for Guest {
        const CAPABILITIES: Capabilities = Capabilities {
            palette: true,
            ..Capabilities::NONE
        };
        fn load(&mut self, _: Values, h: &mut Host<'_>) {
            let root = self.0.take().unwrap();
            self.1 = Some(register(h, "id", "Title", root).unwrap());
            assert!(register(h, "id", "Title", Root::Static(vec![])).is_err());
        }
        fn palette(&mut self, _: Json, _: &mut Host<'_>) {
            panic!("raw hook")
        }
        fn update(&mut self, e: Event, h: &mut Host<'_>) -> bool {
            if let Some(id) = self.2.take() {
                h.cancel(id).unwrap();
                h.cancel(id).unwrap();
            }
            if matches!(e, Event::InputReceived) {
                let token = self.1.as_ref().unwrap();
                if token.unregister(h).is_ok() {
                    token.unregister(h).unwrap();
                }
            }
            if matches!(e, Event::BeforeClose) {
                assert!(register(h, "id", "Title", Root::Static(vec![])).is_err());
            }
            false
        }
    }
    type Test = Harness<Guest>;
    fn context() -> Context {
        Context {
            client_id: 1,
            pane_id: PaneId::Terminal(TerminalId::new(1)),
            tab_id: 1,
            current_project: None,
            timezone: None,
            viewport: Some(ActionViewport::default()),
        }
    }
    fn token(i: usize) -> String {
        format!("palette:{i}")
    }
    fn scope() -> Scope {
        Scope {
            registration: token(1),
            ..super::scope()
        }
    }
    fn ack(t: &mut Test, c: C) {
        t.expect(c, TypedReply::Unit(())).unwrap();
    }
    fn command(t: &mut Test, c: Command) {
        ack(t, C::CommandPalette(c))
    }
    fn deny(t: &mut Test, c: C) {
        t.expect_raw(
            crate::protocol::encode_command(c).unwrap(),
            Err("denied".into()),
        );
    }
    fn reply(t: &mut Test, s: Scope, result: Result<Reply, String>) {
        command(t, Command::Reply { scope: s, result });
    }
    fn sub(e: EventType) -> C {
        C::Subscribe([e].into())
    }
    fn unsub(e: EventType) -> C {
        C::Unsubscribe([e].into())
    }
    fn start(root: Root) -> Test {
        let static_actions = matches!(root, Root::Static(_));
        let mut t = Harness::start(Guest(Some(root), None, None), parent()).unwrap();
        ack(&mut t, sub(EventType::BeforeClose));
        command(
            &mut t,
            Command::Register {
                id: "id".into(),
                title: "Title".into(),
                registration: token(1),
                static_actions,
            },
        );
        assert_eq!(t.register_provider(actor(1), "id").unwrap(), token(1));
        t
    }
    fn action(id: &str, label: &str, n: usize) -> Action {
        Action {
            id: id.into(),
            label: label.into(),
            description: String::new(),
            aliases: vec![],
            cells: None,
            status: false,
            resolves: None,
            handle: token(n),
        }
    }
    fn resolved() -> ResolvedError {
        ResolvedError {
            error: "Still checking".into(),
            replacement: Some("Failed".into()),
        }
    }
    fn discover(t: &mut Test, n: usize) {
        reply(
            t,
            scope(),
            Ok(Reply::Actions {
                actions: vec![action("open", "Open", n)],
            }),
        );
        t.discover(actor(1), scope(), context(), "", None).unwrap();
    }
    fn opened(f: impl Fn(&mut Host<'_>, Request) -> Response + 'static) -> Test {
        let mut t = start(Root::Static(vec![Choice::new("open", "Open", f)]));
        discover(&mut t, 2);
        t
    }
    fn choose(t: &mut Test, a: Actor, s: Scope) {
        t.choose(a, s, context(), 2, "open", None).unwrap();
    }
    fn stale(t: &mut Test, s: Scope) {
        reply(t, s, Err("Palette callback is no longer available".into()));
    }
    #[test]
    fn handles_follow_actor_registration_and_opening_across_revisions() {
        let closed = Rc::new(Cell::new(0));
        let count = closed.clone();
        let mut t = opened(move |_, _| {
            let count = count.clone();
            let mut item = Choice::new("row", "Row", |_, _| Ok(Outcome::Close));
            item.description = "desc".into();
            item.aliases.push("alias".into());
            item.cells = Some(vec!["cell".into()]);
            item.status = true;
            item.resolves = Some(resolved());
            Ok(Outcome::Complete {
                notification: "done".into(),
                view: Some(Page::Actions(ActionList {
                    title: "List".into(),
                    initial_query: "start".into(),
                    actions: vec![item],
                    columns: vec![Column {
                        header: "Column".into(),
                        width: None,
                        max_lines: 1,
                        ..Default::default()
                    }],
                    source: Some(
                        Source::new(|_, r| {
                            assert_eq!(r.query, "search");
                            assert_eq!(r.context.viewport, Some(ActionViewport::default()));
                            Ok(Outcome::Actions(vec![]))
                        })
                        .on_close(move |h| {
                            assert_eq!(h.actor(), &actor(1));
                            count.set(count.get() + 1);
                            Ok(())
                        }),
                    ),
                    ..Default::default()
                })),
            })
        });
        discover(&mut t, 3);
        for (a, s) in [
            (actor(2), scope()),
            (
                actor(1),
                Scope {
                    registration: token(9),
                    ..scope()
                },
            ),
            (
                actor(1),
                Scope {
                    opening: 8,
                    ..scope()
                },
            ),
        ] {
            stale(&mut t, s.clone());
            choose(&mut t, a, s);
        }
        stale(&mut t, scope());
        t.discover(actor(1), scope(), context(), "", Some(token(2)))
            .unwrap();
        let s = Scope {
            view: 9,
            revision: 99,
            ..scope()
        };
        let mut row = action("row", "Row", 4);
        row.description = "desc".into();
        row.aliases.push("alias".into());
        row.cells = Some(vec!["cell".into()]);
        row.status = true;
        row.resolves = Some(resolved());
        reply(
            &mut t,
            s.clone(),
            Ok(Reply::Complete {
                notification: "done".into(),
                view: Some(View::Actions {
                    title: "List".into(),
                    description: String::new(),
                    actions: vec![row],
                    initial_query: "start".into(),
                    columns: vec![Column {
                        header: "Column".into(),
                        width: None,
                        max_lines: 1,
                        ..Default::default()
                    }],
                    source: Some(token(5)),
                }),
            }),
        );
        choose(&mut t, actor(1), s);
        let release = Message::Release {
            handles: vec![token(5)],
        };
        t.palette(actor(2), release.clone()).unwrap();
        reply(&mut t, scope(), Ok(Reply::Actions { actions: vec![] }));
        t.discover(actor(1), scope(), context(), "search", Some(token(5)))
            .unwrap();
        for _ in 0..2 {
            t.palette(actor(1), release.clone()).unwrap();
        }
        assert_eq!(closed.get(), 1);
        stale(&mut t, scope());
        t.discover(actor(1), scope(), context(), "", Some(token(5)))
            .unwrap();
        t.palette(actor(1), Message::Dismiss { opening: 2 })
            .unwrap();
        stale(&mut t, scope());
        choose(&mut t, actor(1), scope());
        t.verify().unwrap();
    }

    fn form() -> Test {
        let mut t = opened(|_, _| {
            let fields = vec![
                file("f", "File", Input::default()).unwrap(),
                directory("d", "Dir", Input::default()).unwrap(),
                directory(
                    "extra",
                    "Extra",
                    Input {
                        help: Some("Details".into()),
                        ..Default::default()
                    },
                )
                .unwrap(),
            ];
            let mut form = Form::new("Form", fields, |_, r| {
                Ok(Outcome::Fields(r.values.unwrap()))
            });
            form.confirmation = true;
            Ok(Outcome::View(Page::Form(form)))
        });
        reply(
            &mut t,
            scope(),
            Ok(Reply::View {
                view: View::Form {
                    title: "Form".into(),
                    description: String::new(),
                    fields: vec![
                        file("f", "File", Input::default()).unwrap(),
                        directory("d", "Dir", Input::default()).unwrap(),
                        directory(
                            "extra",
                            "Extra",
                            Input {
                                help: Some("Details".into()),
                                ..Default::default()
                            },
                        )
                        .unwrap(),
                    ],
                    actions: vec![
                        action("browse:f", "Browse… (File)", 3),
                        action("browse:d", "Browse… (Dir)", 4),
                        action("browse:extra", "Browse… (Extra)", 5),
                    ],
                    confirmation: true,
                    submit_label: "Submit".into(),
                    handle: token(6),
                },
            }),
        );
        choose(&mut t, actor(1), scope());
        t
    }
    #[test]
    fn a_browse_button_names_its_field_beside_others_to_type_in() {
        let text = Field::Text {
            id: "name".into(),
            label: "Name".into(),
            initial_value: String::new(),
        };
        let choice = choice("place", "Place", vec!["Here".into()], None).unwrap();
        for (beside, button) in [(text, "Browse… (File)"), (choice, "Browse…")] {
            let fields = vec![beside, file("f", "File", Input::default()).unwrap()];
            let shown = fields.clone();
            let mut t = opened(move |_, _| {
                let form = Form::new("Form", fields.clone(), |_, _| Ok(Outcome::Close));
                Ok(Outcome::View(Page::Form(form)))
            });
            reply(
                &mut t,
                scope(),
                Ok(Reply::View {
                    view: View::Form {
                        title: "Form".into(),
                        description: String::new(),
                        fields: shown,
                        actions: vec![action("browse:f", button, 3)],
                        confirmation: false,
                        submit_label: "Submit".into(),
                        handle: token(4),
                    },
                }),
            );
            choose(&mut t, actor(1), scope());
            t.verify().unwrap();
        }
    }
    fn suspend(suspended: bool) -> Command {
        Command::Suspend {
            scope: scope(),
            suspended,
        }
    }
    fn picked(result: Result<Option<String>, String>) -> Event {
        Event::PickResult(PickResult {
            request_id: "yinz.sdk:1:1".into(),
            result,
        })
    }
    fn pick(kind: PickKind, root: Option<&str>) -> C {
        C::Pick(PickCommand::Start {
            request_id: "yinz.sdk:1:1".into(),
            options: PickOptions {
                kind,
                roots: root.map(|s| vec![s.into()]),
                extensions: None,
                hidden: None,
                timeout_ms: None,
            },
        })
    }
    fn browse_start(t: &mut Test, kind: PickKind, root: Option<&str>, values: Values) {
        command(t, suspend(true));
        ack(t, sub(EventType::PickResult));
        t.expect(pick(kind, root), TypedReply::Pick(None)).unwrap();
        t.choose(
            actor(1),
            scope(),
            context(),
            3,
            if kind == PickKind::File {
                "browse:f"
            } else {
                "browse:d"
            },
            Some(values),
        )
        .unwrap();
    }
    #[test]
    fn browse_preserves_drafts_checks_generation_and_resumes_before_reply() {
        for (kind, file, path, result) in [
            (
                PickKind::File,
                "/tmp/foo",
                Some("/tmp/"),
                Ok(Some("/new".to_string())),
            ),
            (
                PickKind::File,
                "/tmp/project/",
                Some("/tmp/project/"),
                Ok(None),
            ),
            (PickKind::File, "/", Some("/"), Ok(None)),
            (PickKind::Directory, "/tmp/foo", Some("/here"), Ok(None)),
            (
                PickKind::Directory,
                "/tmp/foo",
                None,
                Err("bad\npath".into()),
            ),
        ] {
            let mut t = form();
            let mut values = Values::from([
                ("f".into(), file.into()),
                ("d".into(), path.unwrap_or_default().into()),
            ]);
            browse_start(&mut t, kind, path, values.clone());
            t.update(actor(2), picked(Ok(None))).unwrap();
            t.driver.tasks.diagnostic = Some("previous".into());
            assert!(t.update(actor(2), picked(Ok(None))).unwrap().value.is_err());
            t.palette(actor(2), Message::Cancel { scope: scope() })
                .unwrap();
            command(&mut t, suspend(false));
            let expected = match &result {
                Ok(p) => {
                    if let Some(p) = p {
                        values.insert("f".into(), p.clone());
                    }
                    Ok(Reply::Fields {
                        values: values.clone(),
                    })
                },
                Err(_) => Err("bad path".into()),
            };
            reply(&mut t, scope(), expected);
            ack(&mut t, unsub(EventType::PickResult));
            t.update(actor(1), picked(result.clone())).unwrap();
            t.update(actor(1), picked(result)).unwrap();
            reply(
                &mut t,
                scope(),
                Ok(Reply::Fields {
                    values: values.clone(),
                }),
            );
            assert!(t
                .submit(actor(1), scope(), context(), 3, values)
                .unwrap()
                .value
                .is_ok());
            t.verify_script().unwrap();
        }
    }
    fn cancel_pick(t: &mut Test) {
        t.expect(
            C::Pick(PickCommand::Cancel {
                request_id: "yinz.sdk:1:1".into(),
                timeout: false,
            }),
            TypedReply::Pick(None),
        )
        .unwrap();
        ack(t, unsub(EventType::PickResult));
    }
    #[test]
    fn browse_failure_cancel_and_resume_recovery() {
        for mode in 0..3 {
            let mut t = form();
            if mode == 0 {
                command(&mut t, suspend(true));
                ack(&mut t, sub(EventType::PickResult));
                deny(&mut t, pick(PickKind::File, None));
                command(&mut t, suspend(false));
                reply(&mut t, scope(), Err("denied".into()));
                cancel_pick(&mut t);
                t.choose(
                    actor(1),
                    scope(),
                    context(),
                    3,
                    "browse:f",
                    Some(Values::new()),
                )
                .unwrap();
            } else {
                browse_start(&mut t, PickKind::File, None, Values::new());
                if mode == 1 {
                    cancel_pick(&mut t);
                    t.palette(actor(1), Message::Cancel { scope: scope() })
                        .unwrap();
                } else {
                    deny(&mut t, C::CommandPalette(suspend(false)));
                    command(&mut t, suspend(false));
                    reply(&mut t, scope(), Err("host: denied".into()));
                    ack(&mut t, unsub(EventType::PickResult));
                }
            }
            t.update(actor(1), picked(Ok(None))).unwrap();
            t.verify().unwrap();
        }
    }

    #[test]
    fn replacing_browse_releases_picker_before_start_and_unload_revokes_replacement() {
        let mut t = form();
        browse_start(&mut t, PickKind::Directory, None, Values::new());
        let cancel = |n| {
            C::Pick(PickCommand::Cancel {
                request_id: format!("yinz.sdk:1:{n}"),
                timeout: false,
            })
        };
        t.expect(cancel(1), TypedReply::Pick(None)).unwrap();
        command(&mut t, suspend(false));
        command(&mut t, suspend(true));
        let mut replacement = pick(PickKind::File, None);
        if let C::Pick(PickCommand::Start { request_id, .. }) = &mut replacement {
            *request_id = "yinz.sdk:1:2".into();
        }
        t.expect(replacement, TypedReply::Pick(None)).unwrap();
        t.choose(
            actor(1),
            scope(),
            context(),
            3,
            "browse:f",
            Some(Values::new()),
        )
        .unwrap();
        t.update(actor(1), picked(Ok(None))).unwrap();
        t.expect(cancel(2), TypedReply::Pick(None)).unwrap();
        ack(&mut t, unsub(EventType::BeforeClose));
        ack(&mut t, unsub(EventType::PickResult));
        t.call(Some(actor(2)), Operation::Unload).unwrap();
        t.verify().unwrap();
    }

    fn run(n: u32) -> C {
        let mut ctx = Values::new();
        if n > 0 {
            ctx.insert("yinz.sdk.request".into(), format!("yinz.sdk:1:{n}"));
        }
        C::RunCommand(
            vec!["inert".into()],
            Default::default(),
            "/".into(),
            ctx,
            None,
            None,
        )
    }
    fn result(n: u32) -> Event {
        let C::RunCommand(_, _, _, ctx, ..) = run(n) else {
            unreachable!()
        };
        Event::RunCommandResult(Some(0), vec![], vec![], ctx)
    }
    #[test]
    fn local_cancel_resumes_and_settles_queued_command_as_owner() {
        let saved = Rc::new(Cell::new(None));
        let task = saved.clone();
        let cancelled = Rc::new(Cell::new(false));
        let seen = cancelled.clone();
        let mut t = opened(move |h, r| {
            r.suspend(h, true)?;
            let seen = seen.clone();
            r.on_cancel(h, move |h| {
                assert_eq!(h.actor(), &actor(1));
                assert!(!seen.replace(true));
                Ok(())
            });
            let id = h.run_command(run(0), |_, _| panic!())?;
            task.set(Some(id));
            Ok(Outcome::Pending(id))
        });
        command(&mut t, suspend(true));
        ack(&mut t, sub(EventType::RunCommandResult));
        ack(&mut t, run(1));
        choose(&mut t, actor(1), scope());
        t.driver.plugin.2 = saved.get();
        command(&mut t, suspend(false));
        reply(
            &mut t,
            scope(),
            Err("SDK: palette request cancelled".into()),
        );
        ack(&mut t, unsub(EventType::RunCommandResult));
        t.update(actor(2), result(1)).unwrap();
        t.update(actor(2), result(1)).unwrap();
        assert!(cancelled.get());
        for c in &t.commands()[6..8] {
            assert_eq!(c.call.actor, Some(Some(actor(1))));
        }
        t.verify().unwrap();
    }

    #[test]
    fn unregister_resumes_suspended_root_and_restores_on_denial() {
        let mut t = opened(|h, r| {
            r.suspend(h, true)?;
            h.run_command(run(0), |_, _| panic!()).map(Outcome::Pending)
        });
        command(&mut t, suspend(true));
        ack(&mut t, sub(EventType::RunCommandResult));
        ack(&mut t, run(1));
        choose(&mut t, actor(1), scope());
        let unregister = Command::Unregister {
            registration: token(1),
        };
        command(&mut t, suspend(false));
        deny(&mut t, C::CommandPalette(unregister.clone()));
        command(&mut t, suspend(true));
        t.update(actor(2), Event::InputReceived).unwrap();
        command(&mut t, suspend(false));
        command(&mut t, unregister);
        ack(&mut t, unsub(EventType::BeforeClose));
        ack(&mut t, unsub(EventType::RunCommandResult));
        t.update(actor(2), Event::InputReceived).unwrap();
        t.update(actor(1), result(1)).unwrap();
        for c in &t.commands()[6..11] {
            assert_eq!(c.call.actor, Some(Some(actor(1))));
        }
        t.verify().unwrap();
    }

    #[test]
    fn self_unregister_revokes_only_returned_defer_before_binding() {
        for chained in [false, true] {
            let saved = Rc::new(Cell::new(None::<Registration>));
            let token_slot = saved.clone();
            let ran = Rc::new(Cell::new(false));
            let seen = ran.clone();
            let mut t = opened(move |h, r| {
                let token = token_slot.take().unwrap();
                let stale = r.clone();
                r.on_cancel(h, move |h| stale.finish(h, Ok(Outcome::Close)));
                let seen = seen.clone();
                let remove = move |h: &mut Host<'_>| {
                    h.defer(move |_| {
                        seen.set(true);
                        Ok(())
                    })?;
                    let id = h.defer(|_| panic!())?;
                    token.unregister(h)?;
                    Ok(Outcome::Pending(id))
                };
                if chained {
                    h.defer(move |h| {
                        let result = remove(h);
                        r.finish(h, result)
                    })
                    .map(Outcome::Pending)
                } else {
                    remove(h)
                }
            });
            saved.set(t.plugin().1.clone());
            command(
                &mut t,
                Command::Unregister {
                    registration: token(1),
                },
            );
            ack(&mut t, unsub(EventType::BeforeClose));
            choose(&mut t, actor(1), scope());
            assert!(ran.get());
            t.verify().unwrap();
        }
    }

    #[test]
    fn command_replacement_and_cancel_are_exact_and_chaining_restores_actor() {
        let cancelled = Rc::new(Cell::new(0));
        let seen = cancelled.clone();
        let mut t = start(Root::Dynamic(Source::new(move |h, r| {
            assert!(r.close(h).is_err());
            let hook = r.on_cancel(h, |_| panic!()).unwrap();
            r.remove_hook(h, hook);
            let seen = seen.clone();
            let check = r.clone();
            r.on_cancel(h, move |h| {
                assert!(check.cancelled());
                assert_eq!(h.actor(), &actor(1));
                seen.set(seen.get() + 1);
                Err(Error::Local("cleanup".into()))
            });
            h.run_command(run(0), move |h, _| {
                assert_eq!(h.actor(), &actor(1));
                let next = r.clone();
                let id = h.defer(move |h| next.finish(h, Ok(Outcome::Actions(vec![]))))?;
                r.finish(h, Ok(Outcome::Pending(id)))
            })
            .map(Outcome::Pending)
        })));
        ack(&mut t, sub(EventType::RunCommandResult));
        let other = Scope {
            revision: 7,
            ..scope()
        };
        for (n, s) in [(1, scope()), (2, other.clone()), (3, scope())] {
            ack(&mut t, run(n));
            t.discover(actor(1), s, context(), "", None).unwrap();
        }
        assert_eq!(cancelled.get(), 1);
        for _ in 0..2 {
            t.palette(actor(1), Message::Cancel { scope: scope() })
                .unwrap();
        }
        assert_eq!(cancelled.get(), 2);
        for n in [1, 3] {
            t.update(actor(1), result(n)).unwrap();
        }
        reply(&mut t, other, Ok(Reply::Actions { actions: vec![] }));
        ack(&mut t, unsub(EventType::RunCommandResult));
        t.update(actor(2), result(2)).unwrap();
        t.update(actor(2), result(2)).unwrap();
        assert_eq!(t.commands()[6].call.actor, Some(Some(actor(1))));
        t.verify().unwrap();
    }
    #[test]
    fn a_return_reaches_the_host_with_its_new_page() {
        let mut t = opened(|_, _| {
            Ok(Outcome::Return {
                to: 4,
                notification: None,
                view: Some(Page::Actions(ActionList {
                    title: "List".into(),
                    actions: vec![Choice::new("row", "Row", |_, _| {
                        Ok(Outcome::Return {
                            to: 3,
                            notification: Some("Saved".into()),
                            view: None,
                        })
                    })],
                    ..Default::default()
                })),
            })
        });
        reply(
            &mut t,
            scope(),
            Ok(Reply::Return {
                to: 4,
                notification: String::new(),
                view: Some(View::Actions {
                    title: "List".into(),
                    description: String::new(),
                    actions: vec![action("row", "Row", 3)],
                    initial_query: String::new(),
                    columns: vec![],
                    source: None,
                }),
            }),
        );
        choose(&mut t, actor(1), scope());
        reply(
            &mut t,
            scope(),
            Ok(Reply::Return {
                to: 3,
                notification: "Saved".into(),
                view: None,
            }),
        );
        let last = t.commands().len() - 1;
        t.choose(actor(1), scope(), context(), last, "row", None)
            .unwrap();
        t.verify().unwrap();
    }
    /// The palette is gone, so there is no page to go back to or to open.
    #[test]
    fn a_return_after_a_close_keeps_only_its_notification() {
        for (notification, expected) in [
            (
                Some("Saved"),
                Reply::Complete {
                    notification: "Saved".into(),
                    view: None,
                },
            ),
            (None, Reply::Close),
        ] {
            let mut t = opened(move |h, r| {
                r.close(h)?;
                Ok(Outcome::Return {
                    to: 3,
                    notification: notification.map(str::to_owned),
                    view: Some(Page::Text {
                        title: "hidden".into(),
                        text: String::new(),
                    }),
                })
            });
            command(&mut t, Command::Close { scope: scope() });
            reply(&mut t, scope(), Ok(expected));
            choose(&mut t, actor(1), scope());
            t.verify().unwrap();
        }
    }
    /// Close early, then run two commands in turn before completing.
    fn closed_with_two_steps() -> Test {
        let mut t = opened(|h, r| {
            r.close(h)?;
            r.close(h)?;
            h.run_command(run(0), move |h, _| {
                let done = r.clone();
                let next = h.run_command(run(0), move |h, _| {
                    done.finish(
                        h,
                        Ok(Outcome::Complete {
                            notification: "ok".into(),
                            view: Some(Page::Text {
                                title: "hidden".into(),
                                text: String::new(),
                            }),
                        }),
                    )
                });
                r.finish(h, next.map(Outcome::Pending))
            })
            .map(Outcome::Pending)
        });
        command(&mut t, Command::Close { scope: scope() });
        ack(&mut t, sub(EventType::RunCommandResult));
        ack(&mut t, run(1));
        choose(&mut t, actor(1), scope());
        t
    }
    #[test]
    fn early_close_survives_dismiss_and_disconnect() {
        for leave in [Message::Dismiss { opening: 2 }, Message::Disconnect] {
            let mut t = closed_with_two_steps();
            t.palette(actor(1), leave.clone()).unwrap();
            ack(&mut t, run(2));
            // The host can deliver a result under another client once the first has left.
            t.update(actor(2), result(1)).unwrap();
            t.palette(actor(1), leave).unwrap();
            reply(
                &mut t,
                scope(),
                Ok(Reply::Complete {
                    notification: "ok".into(),
                    view: None,
                }),
            );
            ack(&mut t, unsub(EventType::RunCommandResult));
            t.update(actor(2), result(2)).unwrap();
            // Every step ran for the client that chose the action.
            for sent in &t.commands()[3..] {
                assert_eq!(sent.call.actor, Some(Some(actor(1))));
            }
            t.verify().unwrap();
        }
    }
    #[test]
    fn unload_revokes_an_early_close_that_outlived_its_client() {
        let mut t = closed_with_two_steps();
        t.palette(actor(1), Message::Disconnect).unwrap();
        ack(&mut t, unsub(EventType::BeforeClose));
        ack(&mut t, unsub(EventType::RunCommandResult));
        t.call(Some(actor(2)), Operation::Unload).unwrap();
        t.update(actor(2), result(1)).unwrap();
        t.verify_script().unwrap();
    }
    #[test]
    fn message_errors_reach_the_user_without_a_prefix() {
        let mut t = opened(|_, _| {
            Err(Error::Message(format!(
                " \x1b[31mName\ntaken\x07 {}",
                "界".repeat(2100)
            )))
        });
        reply(
            &mut t,
            scope(),
            Err(format!("Name taken {}", "界".repeat(2037))),
        );
        choose(&mut t, actor(1), scope());
        t.verify().unwrap();
    }
    #[test]
    fn only_local_and_host_errors_convert_to_user_text() {
        for (error, before, after) in [
            (Error::Local("no".into()), "SDK: no", "no"),
            (Error::Host("no".into()), "host: no", "no"),
            (Error::Message("no".into()), "no", "no"),
            (
                Error::Reply("no".into()),
                "invalid success: no",
                "invalid success: no",
            ),
            (
                Error::Wire("no".into()),
                "runner transport: no",
                "runner transport: no",
            ),
            (
                Error::GrantExhausted,
                "no further callback grant available",
                "no further callback grant available",
            ),
        ] {
            for (convert, expected) in [(false, before), (true, after)] {
                let error = error.clone();
                let mut t = opened(move |_, _| {
                    let error = error.clone();
                    Err(if convert { error.into_user() } else { error })
                });
                reply(&mut t, scope(), Err(expected.into()));
                choose(&mut t, actor(1), scope());
                t.verify().unwrap();
            }
        }
    }
    #[test]
    fn failed_callbacks_resume_and_clip_errors_and_dropped_continuations_settle() {
        let mut t = opened(|h, r| {
            r.suspend(h, true)?;
            Err(Error::Local(format!(
                "\x1b[31mbad\n\t{}",
                "界".repeat(2100)
            )))
        });
        command(&mut t, suspend(true));
        command(&mut t, suspend(false));
        reply(
            &mut t,
            scope(),
            Err(format!("SDK: bad  {}", "界".repeat(2038))),
        );
        choose(&mut t, actor(1), scope());
        t.verify().unwrap();
        for missing in [true, false] {
            let mut t = opened(move |h, _| {
                h.defer(move |_| {
                    if missing {
                        Ok(())
                    } else {
                        Err(Error::Local("failed".into()))
                    }
                })
                .map(Outcome::Pending)
            });
            reply(
                &mut t,
                scope(),
                Err(if missing {
                    "SDK: unfinished palette callback"
                } else {
                    "SDK: failed"
                }
                .into()),
            );
            choose(&mut t, actor(1), scope());
            t.verify().unwrap();
        }
    }

    #[test]
    fn before_close_unload_and_skipped_cleanup_revoke_pending_work() {
        for skipped in [false, true] {
            for op in [
                Operation::Unload,
                Operation::Update(crate::v1::Event {
                    event: crate::protocol::encode_event(&Event::BeforeClose).unwrap(),
                }),
                Operation::Palette(Delivery {
                    message: json!(Message::Disconnect),
                }),
            ] {
                let cancelled = Rc::new(Cell::new(false));
                let seen = cancelled.clone();
                let mut t = opened(move |h, r| {
                    let seen = seen.clone();
                    r.on_cancel(h, move |_| {
                        seen.set(true);
                        Ok(())
                    });
                    h.run_command(run(0), |_, _| panic!()).map(Outcome::Pending)
                });
                ack(&mut t, sub(EventType::RunCommandResult));
                ack(&mut t, run(1));
                choose(&mut t, actor(1), scope());
                if !matches!(op, Operation::Palette(_)) {
                    ack(&mut t, unsub(EventType::BeforeClose));
                }
                ack(&mut t, unsub(EventType::RunCommandResult));
                if skipped {
                    t.driver.tasks.diagnostic = Some("previous".into());
                }
                assert_eq!(t.call(Some(actor(1)), op).unwrap().value.is_err(), skipped);
                assert_eq!(cancelled.get(), !skipped);
                assert!(t.update(actor(1), result(1)).unwrap().value.is_ok());
                t.verify_script().unwrap();
            }
        }
    }

    #[test]
    fn live_unregister_keeps_provider_until_ack_and_uses_owner() {
        let mut t = opened(|_, _| Ok(Outcome::Close));
        let unregister = Command::Unregister {
            registration: token(1),
        };
        deny(&mut t, C::CommandPalette(unregister.clone()));
        t.update(actor(2), Event::InputReceived).unwrap();
        reply(&mut t, scope(), Ok(Reply::Close));
        choose(&mut t, actor(1), scope());
        command(&mut t, unregister);
        ack(&mut t, unsub(EventType::BeforeClose));
        t.update(actor(2), Event::InputReceived).unwrap();
        assert_eq!(t.commands()[5].call.actor, Some(Some(actor(1))));
        stale(&mut t, scope());
        choose(&mut t, actor(1), scope());
        t.verify().unwrap();
    }
    #[test]
    fn pending_limit_permits_exact_replacement_and_recovers() {
        let count = Rc::new(Cell::new(0));
        let seen = count.clone();
        let mut t = start(Root::Dynamic(Source::new(move |h, _| {
            seen.set(seen.get() + 1);
            h.sleep(Duration::from_secs(1), |_| panic!())
                .map(Outcome::Pending)
        })));
        ack(&mut t, sub(EventType::Timer));
        ack(&mut t, C::SetTimeout(FractionalSeconds::new(1.0)));
        let request = |t: &mut Test, n| {
            let f = t
                .discover(
                    actor(1),
                    Scope {
                        revision: n,
                        ..scope()
                    },
                    context(),
                    "",
                    None,
                )
                .unwrap();
            assert!(f.value.is_ok());
        };
        for n in 0..4096 {
            request(&mut t, n);
        }
        request(&mut t, 1);
        reply(
            &mut t,
            Scope {
                revision: 4096,
                ..scope()
            },
            Err("too many pending palette operations".into()),
        );
        request(&mut t, 4096);
        assert_eq!(count.get(), 4097);
        t.palette(actor(1), Message::Cancel { scope: scope() })
            .unwrap();
        request(&mut t, 4096);
        assert_eq!(count.get(), 4098);
        ack(&mut t, unsub(EventType::Timer));
        t.palette(actor(1), Message::Disconnect).unwrap();
        t.verify().unwrap();
    }
    #[test]
    fn registration_retry_multiple_providers_and_explicit_subscription() {
        struct Retry;
        impl Plugin for Retry {
            const CAPABILITIES: Capabilities = Guest::CAPABILITIES;
            fn load(&mut self, _: Values, h: &mut Host<'_>) {
                assert!(register(h, "id", "Title", Root::Static(vec![])).is_err());
            }
            fn palette(&mut self, _: Json, h: &mut Host<'_>) {
                h.log("raw");
            }
            fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
                h.command(sub(EventType::BeforeClose)).unwrap();
                let a = register(h, "id", "Title", Root::Static(vec![])).unwrap();
                let b = register(h, "b", "Title", Root::Static(vec![])).unwrap();
                a.unregister(h).unwrap();
                let c = register(h, "id", "Title", Root::Static(vec![])).unwrap();
                a.unregister(h).unwrap();
                b.unregister(h).unwrap();
                c.unregister(h).unwrap();
                false
            }
        }
        let mut t = Harness::start(Retry, parent()).unwrap();
        let reg = |id: &str, n| {
            C::CommandPalette(Command::Register {
                id: id.into(),
                title: "Title".into(),
                registration: token(n),
                static_actions: true,
            })
        };
        let unreg = |n| {
            C::CommandPalette(Command::Unregister {
                registration: token(n),
            })
        };
        t.expect(sub(EventType::BeforeClose), TypedReply::Unit(()))
            .unwrap();
        t.expect_raw(
            crate::protocol::encode_command(reg("id", 1)).unwrap(),
            Err("denied".into()),
        );
        t.expect(unsub(EventType::BeforeClose), TypedReply::Unit(()))
            .unwrap();
        assert!(t.register_provider(actor(1), "id").is_err());
        assert_eq!(
            t.palette(actor(1), Message::Disconnect)
                .unwrap()
                .diagnostics,
            Port::Text("raw\n".into())
        );
        for c in [
            sub(EventType::BeforeClose),
            reg("id", 2),
            reg("b", 3),
            unreg(2),
            reg("id", 4),
            unreg(3),
            unreg(4),
        ] {
            t.expect(c, TypedReply::Unit(())).unwrap();
        }
        t.update(actor(1), Event::InputReceived).unwrap();
        assert_eq!(
            t.call(
                Some(actor(1)),
                Operation::Palette(Delivery { message: json!({}) })
            )
            .unwrap()
            .diagnostics,
            Port::Text("Malformed command palette message\n".into())
        );
        t.verify().unwrap();
    }

    #[test]
    fn invalid_and_denied_views_release_only_staged_handles() {
        let count = Rc::new(Cell::new(0));
        let closed = count.clone();
        let mut t = opened(move |_, _| {
            let closed = closed.clone();
            Ok(Outcome::View(Page::Actions(ActionList {
                title: if closed.get() == 0 {
                    String::new()
                } else {
                    "Valid".into()
                },
                source: Some(Source::new(|_, _| panic!()).on_close(move |_| {
                    closed.set(closed.get() + 1);
                    Ok(())
                })),
                ..Default::default()
            })))
        });
        reply(
            &mut t,
            scope(),
            Err("Palette labels and IDs must be nonempty text without controls".into()),
        );
        choose(&mut t, actor(1), scope());
        assert_eq!(count.get(), 1);
        deny(
            &mut t,
            C::CommandPalette(Command::Reply {
                scope: scope(),
                result: Ok(Reply::View {
                    view: View::Actions {
                        title: "Valid".into(),
                        description: String::new(),
                        actions: vec![],
                        columns: vec![],
                        initial_query: String::new(),
                        source: Some(token(4)),
                    },
                }),
            }),
        );
        assert!(t
            .choose(actor(1), scope(), context(), 2, "open", None)
            .unwrap()
            .value
            .is_err());
        assert_eq!(count.get(), 2);
        for i in [3, 4] {
            stale(&mut t, scope());
            assert!(t
                .discover(actor(1), scope(), context(), "", Some(token(i)))
                .unwrap()
                .value
                .is_ok());
        }
        t.verify_script().unwrap();
    }

    #[test]
    fn oversized_views_show_the_display_limit_without_a_prefix() {
        let mut t = opened(|_, _| {
            Ok(Outcome::View(Page::Text {
                title: "Large".into(),
                text: "x".repeat(yinz_types::command_palette::MAX_DISPLAY_BYTES),
            }))
        });
        reply(
            &mut t,
            scope(),
            Err("Palette display data exceeds 256 KiB".into()),
        );
        choose(&mut t, actor(1), scope());
        t.verify().unwrap();
    }

    #[test]
    fn invalid_binding_revokes_fresh_work_and_preserves_prior_wait() {
        let saved = Rc::new(Cell::new(None));
        let old = saved.clone();
        let mut t = opened(move |h, r| {
            if let Some(id) = old.get() {
                h.defer(|_| panic!())?;
                return Ok(Outcome::Pending(id));
            }
            let id = h.run_command(run(0), move |h, _| r.finish(h, Ok(Outcome::Close)))?;
            old.set(Some(id));
            Ok(Outcome::Pending(id))
        });
        ack(&mut t, sub(EventType::RunCommandResult));
        ack(&mut t, run(1));
        choose(&mut t, actor(1), scope());
        let other = Scope {
            revision: 11,
            ..scope()
        };
        reply(
            &mut t,
            other.clone(),
            Err("SDK: expected fresh palette task".into()),
        );
        choose(&mut t, actor(1), other);
        reply(&mut t, scope(), Ok(Reply::Close));
        ack(&mut t, unsub(EventType::RunCommandResult));
        t.update(actor(1), result(1)).unwrap();
        t.verify().unwrap();
    }
    #[test]
    fn helper_rejects_missing_handles_and_script_mismatch() {
        let mut t = opened(|_, _| Ok(Outcome::Close));
        assert!(t
            .choose(actor(1), scope(), context(), 2, "missing", None)
            .is_err());
        assert!(t
            .submit(actor(1), scope(), context(), 2, Values::new())
            .is_err());
        command(&mut t, suspend(true));
        assert!(t
            .choose(actor(1), scope(), context(), 2, "open", None)
            .is_err());
        assert!(t.verify_script().is_err());
    }
}
