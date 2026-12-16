use crate::{
    testing::{parent, Harness},
    types::data::PipeSource,
    v1::{Entry, Finished, Group, Operation as Op, Port, Value},
    *,
};
use std::collections::BTreeMap;

pub(crate) fn actor(n: u32) -> Actor {
    Actor {
        id: 1,
        generation: Some(format!("00000000-0000-0000-0000-{n:012x}")),
    }
}
pub(crate) fn load(initial_render: bool) -> Op {
    Op::Load(v1::Load {
        configuration: json!({"option":"test"}),
        initial_render,
    })
}
pub(crate) fn render() -> Op {
    Op::Render(v1::Render {
        rows: 1,
        columns: 2,
    })
}
fn permission(id: &str, outcome: Result<PermissionStatus, String>) -> Op {
    Op::PermissionResult(Permission {
        id: id.into(),
        outcome,
    })
}
fn pipe() -> Op {
    Op::Pipe(v1::Delivery {
        message: json!({"source":"Keybind","name":"hello","payload":null,"args":{},"is_private":false}),
    })
}
fn palette() -> Op {
    Op::Palette(v1::Delivery {
        message: json!({"extra":42}),
    })
}
fn web() -> Op {
    Op::Web(v1::Web {
        request: json!({"query_pairs":[["x","a"],["x","b"]],"query":{"x":"b"},"headers":{},"extra":true}),
    })
}
fn retire(client: Actor) -> Op {
    Op::RetireClient(v1::Retire { client })
}
fn error(f: Finished) -> String {
    assert!(!f.loaded && !f.render_requested);
    f.value.unwrap_err()
}
fn ports(f: &Finished, out: &str, log: &str) {
    assert_eq!(f.output, Port::Text(out.into()));
    assert_eq!(f.diagnostics, Port::Text(log.into()));
    assert!(
        f.busy.is_none() && f.worker_init.is_none() && f.edit.is_none() && f.error_detail.is_none()
    );
}

const ALL: Capabilities = Capabilities {
    render: true,
    pipe: true,
    palette: true,
    web: true,
};
struct Empty;
impl Plugin for Empty {
    const CAPABILITIES: Capabilities = ALL;
}
#[derive(Default)]
struct Guest {
    calls: Vec<(&'static str, Actor)>,
    permissions: Vec<Permission>,
    panic: bool,
}
impl Guest {
    fn mark(&mut self, name: &'static str, a: &Actor) {
        self.calls.push((name, a.clone()));
        assert!(!self.panic, "panic in {name}")
    }
}
impl Plugin for Guest {
    const CAPABILITIES: Capabilities = ALL;
    fn load(&mut self, c: BTreeMap<String, String>, h: &mut Host<'_>) {
        assert_eq!(c["option"], "test");
        self.mark("load", h.actor());
        assert_eq!(h.context(), &parent());
    }
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        self.mark("update", h.actor());
        true
    }
    fn pipe(&mut self, m: PipeMessage, h: &mut Host<'_>) -> bool {
        self.mark("pipe", h.actor());
        assert_eq!(m.name, "hello");
        true
    }
    fn palette(&mut self, m: Json, h: &mut Host<'_>) {
        self.mark("palette", h.actor());
        assert_eq!(m, json!({"extra":42}));
        h.request_render();
    }
    fn web(&mut self, r: Json, h: &mut Host<'_>) {
        self.mark("web", h.actor());
        assert_eq!(web(), Op::Web(v1::Web { request: r }));
        h.request_render();
    }
    fn render(&mut self, r: usize, c: usize, h: &mut Host<'_>) -> String {
        self.mark("render", h.actor());
        assert_eq!((r, c), (1, 2));
        "contents".into()
    }
    fn permission_result(&mut self, p: Permission, h: &mut Host<'_>) {
        self.mark("permission", h.actor());
        self.permissions.push(p);
    }
    fn unload(&mut self, h: &mut Host<'_>) {
        self.mark("unload", h.actor())
    }
    fn retire_client(&mut self, a: Actor) {
        self.mark("retire", &a)
    }
}

#[test]
fn sdk_every_hook_and_flags() {
    fn turns(test: &mut Harness<impl Plugin>, actor: Actor) -> [Finished; 9] {
        let scope = Some(actor.clone());
        let message = PipeMessage::new(PipeSource::Keybind, "hello", &None, &None, false);
        [
            test.load(actor.clone(), configuration(), false).unwrap(),
            test.update(actor.clone(), Event::InputReceived).unwrap(),
            test.pipe(actor.clone(), message).unwrap(),
            test.call(scope.clone(), palette()).unwrap(),
            test.call(scope.clone(), web()).unwrap(),
            test.render(actor.clone(), 1, 2).unwrap(),
            test.call(
                scope.clone(),
                permission("x", Ok(PermissionStatus::Granted)),
            )
            .unwrap(),
            test.call(None, retire(actor)).unwrap(),
            test.call(scope, Op::Unload).unwrap(),
        ]
    }

    let mut t = Harness::start(Guest::default(), parent()).unwrap();
    let mut defaults = Harness::start(Empty, parent()).unwrap();
    let expected = [
        ("load", false),
        ("update", true),
        ("pipe", true),
        ("palette", true),
        ("web", true),
        ("render", false),
        ("permission", false),
        ("retire", false),
        ("unload", false),
    ];
    for (((name, dirty), d), f) in expected
        .into_iter()
        .zip(turns(&mut defaults, actor(1)))
        .zip(turns(&mut t, actor(1)))
    {
        assert!(d.loaded && !d.render_requested);
        assert!(f.loaded);
        assert_eq!(f.render_requested, dirty, "{name}");
        ports(&f, "", "");
        if name == "render" {
            assert_eq!(d.value, Ok(Value::Frame(String::new())));
            assert_eq!(f.value, Ok(Value::Frame("contents".into())));
        } else {
            assert_eq!(d.value, Ok(Value::Unit));
            assert_eq!(f.value, Ok(Value::Unit));
        }
    }
    assert_eq!(t.plugin().calls, expected.map(|(name, _)| (name, actor(1))));
}

fn configuration() -> BTreeMap<String, String> {
    BTreeMap::from([("option".into(), "test".into())])
}

#[test]
fn sdk_initial_tick_once() {
    for dirty in [true, false] {
        let mut t = Harness::start(Empty, parent()).unwrap();
        let a = Some(actor(0));
        assert_eq!(
            t.load(actor(0), configuration(), dirty)
                .unwrap()
                .render_requested,
            dirty
        );
        error(t.load(actor(0), configuration(), true).unwrap());
        assert!(!t.call(a.clone(), render()).unwrap().render_requested);
        for expected in [dirty, false, false] {
            let f = t.call(a.clone(), Op::Tick).unwrap();
            assert_eq!(f.value, Ok(Value::Unit));
            assert_eq!(f.render_requested, expected);
            assert!(f.loaded);
        }
    }
    struct Headless;
    impl Plugin for Headless {
        fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
            h.request_render()
        }
    }
    let mut t = Harness::start(Headless, parent()).unwrap();
    let reason = error(t.load(actor(1), configuration(), true).unwrap());
    for s in ["plugin 1", "yinz-plugin-sdk", "render"] {
        assert!(reason.contains(s))
    }
    assert!(
        t.load(actor(2), configuration(), false)
            .unwrap()
            .render_requested
    );
    assert!(t.call(Some(actor(2)), Op::Tick).unwrap().render_requested);
}

#[test]
fn sdk_preload_and_grouped_cleanup() {
    let mut t = Harness::start(Guest::default(), parent()).unwrap();
    let a = Some(actor(1));
    let b = Some(actor(2));
    for op in [Op::Tick, render()] {
        let f = t.call(a.clone(), op).unwrap();
        assert!(f.value.is_ok() && !f.loaded)
    }
    error(t.call(None, Op::UnloadStatus).unwrap());
    error(
        t.turn(a.clone(), Op::Cancel, Entry::Restore, Group::Continue)
            .unwrap(),
    );
    let f = t.call(a.clone(), Op::Unload).unwrap();
    assert_eq!(f.value, Ok(Value::Unit));
    assert!(!f.loaded);
    error(t.call(a.clone(), Op::Unload).unwrap());
    let f = t
        .turn(
            b.clone(),
            Op::Update(v1::Event {
                event: json!("InputReceived"),
            }),
            Entry::Enter,
            Group::Continue,
        )
        .unwrap();
    assert!(!f.loaded && f.render_requested);
    let status = Ok(Value::Status(v1::Status { finished: true }));
    assert_eq!(
        t.turn(None, Op::UnloadStatus, Entry::Enter, Group::Continue)
            .unwrap()
            .value,
        status
    );
    error(
        t.turn(b, Op::Cancel, Entry::Restore, Group::Continue)
            .unwrap(),
    );
    assert_eq!(
        t.turn(a.clone(), Op::Cancel, Entry::Restore, Group::Continue)
            .unwrap()
            .value,
        Ok(Value::Unit)
    );
    error(
        t.turn(a, Op::Cancel, Entry::Restore, Group::Continue)
            .unwrap(),
    );
    error(t.update(actor(1), Event::InputReceived).unwrap());
    assert_eq!(t.call(None, Op::UnloadStatus).unwrap().value, status);
    assert_eq!(
        t.plugin().calls,
        [
            ("render", actor(1)),
            ("unload", actor(1)),
            ("update", actor(2))
        ]
    );
}

#[test]
fn sdk_retire_exact_attachment() {
    let mut t = Harness::start(Guest::default(), parent()).unwrap();
    t.call(Some(actor(1)), load(true)).unwrap();
    t.call(None, retire(actor(1))).unwrap();
    assert!(t.call(Some(actor(2)), Op::Tick).unwrap().render_requested);
    let rendered = t.call(Some(actor(2)), render()).unwrap();
    assert_eq!(rendered.value, Ok(Value::Frame("contents".into())));
    t.verify().unwrap();
    assert_eq!(
        t.plugin().calls,
        [
            ("load", actor(1)),
            ("retire", actor(1)),
            ("render", actor(2))
        ]
    );
}

#[test]
fn sdk_permissions_private_and_ordinary() {
    let mut t = Harness::start(Guest::default(), parent()).unwrap();
    t.update(
        actor(2),
        Event::PermissionRequestResult(PermissionStatus::Denied),
    )
    .unwrap();
    t.verify().unwrap();
    assert!(t.plugin().permissions.is_empty());
    for outcome in [
        Ok(PermissionStatus::Granted),
        Ok(PermissionStatus::Denied),
        Err("failed".into()),
    ] {
        let f = t
            .turn(
                Some(actor(1)),
                permission("unknown", outcome.clone()),
                Entry::Restore,
                Group::Continue,
            )
            .unwrap();
        assert_eq!(f.value, Ok(Value::Unit));
        assert_eq!(
            t.plugin().permissions.last(),
            Some(&Permission {
                id: "unknown".into(),
                outcome
            })
        );
    }
}

struct Grouped {
    extra: &'static str,
    seen: Vec<Actor>,
}
impl Plugin for Grouped {
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        h.request_permissions(
            vec![PermissionType::ReadApplicationState],
            Some("private".into()),
        )
        .unwrap();
    }
    fn update(&mut self, e: Event, h: &mut Host<'_>) -> bool {
        self.seen.push(h.actor().clone());
        assert!(matches!(
            e,
            Event::PermissionRequestResult(PermissionStatus::Granted)
        ));
        h.output().write_all(b"abc").unwrap();
        h.log("ab");
        true
    }
    fn permission_result(&mut self, p: Permission, h: &mut Host<'_>) {
        self.seen.push(h.actor().clone());
        assert_eq!(
            p,
            Permission {
                id: "private".into(),
                outcome: Ok(PermissionStatus::Granted)
            }
        );
        h.output()
            .write_all(if self.extra == "display" {
                b"defghi"
            } else {
                b"defgh"
            })
            .unwrap();
        h.log(if self.extra == "log" { "cde" } else { "cd" });
        h.request_render();
    }
}
#[test]
fn sdk_grouped_permission_capture() {
    for extra in ["", "display", "log"] {
        let mut t = Harness::start(
            Grouped {
                extra,
                seen: vec![],
            },
            parent(),
        )
        .unwrap();
        t.driver.wire.limits.display = 8;
        t.driver.wire.limits.log = 6;
        t.expect(
            PluginCommand::RequestPluginPermissions(vec![PermissionType::ReadApplicationState]),
            TypedReply::Unit(()),
        )
        .unwrap();
        let f = t.call(Some(actor(1)), load(false)).unwrap();
        assert!(f.loaded && !f.render_requested);
        let c = &t.commands()[0].call;
        assert_eq!(c.exchange_id, 3);
        assert_eq!(c.permission_id.as_deref(), Some("private"));
        assert_eq!(c.actor, Some(Some(actor(1))));
        let update = t
            .update(
                actor(2),
                Event::PermissionRequestResult(PermissionStatus::Granted),
            )
            .unwrap();
        let result = t
            .turn(
                Some(actor(1)),
                permission("private", Ok(PermissionStatus::Granted)),
                Entry::Restore,
                Group::Continue,
            )
            .unwrap();
        assert_eq!(
            [f.exchange_id, update.exchange_id, result.exchange_id],
            [4, 5, 6]
        );
        assert!(update.loaded && update.render_requested);
        ports(&update, "abc", "ab\n");
        ports(
            &result,
            if extra == "display" { "" } else { "defgh" },
            if extra == "log" { "" } else { "cd\n" },
        );
        if extra.is_empty() {
            assert!(result.loaded && result.render_requested);
            t.verify().unwrap();
        } else {
            error(result);
            error(t.update(actor(1), Event::InputReceived).unwrap());
            t.verify_script().unwrap();
        }
        assert_eq!(t.plugin().seen, [actor(2), actor(1)]);
    }
}

struct Fill;
impl Plugin for Fill {
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        h.output().write_all(b"12345678").unwrap();
        h.log(
            match h.actor().generation.as_ref().unwrap().as_bytes()[35] {
                b'1' => "aa",
                b'2' => "aaa",
                _ => "aaaaa",
            },
        );
        false
    }
}
#[test]
fn sdk_group_capture_resets() {
    for (group, n, over) in [
        (Group::Start, 3, false),
        (Group::ResetDisplay, 1, false),
        (Group::ResetDisplay, 2, true),
        (Group::Continue, 1, true),
    ] {
        let mut t = Harness::start(Fill, parent()).unwrap();
        t.driver.wire.limits.display = 8;
        t.driver.wire.limits.log = 6;
        let first = t
            .update(
                actor(if group == Group::Start { 3 } else { 1 }),
                Event::InputReceived,
            )
            .unwrap();
        assert_eq!(first.value, Ok(Value::Unit));
        let tick = t
            .turn(Some(actor(2)), Op::Tick, Entry::Restore, group)
            .unwrap();
        ports(&tick, "", "");
        assert_eq!(tick.value, Ok(Value::Unit));
        let next = t
            .turn(
                Some(actor(n)),
                Op::Update(v1::Event {
                    event: json!("InputReceived"),
                }),
                Entry::Enter,
                Group::Continue,
            )
            .unwrap();
        assert_eq!(next.value.is_err(), over);
        ports(
            &next,
            if group == Group::Continue {
                ""
            } else {
                "12345678"
            },
            match n {
                1 => "aa\n",
                2 => "",
                _ => "aaaaa\n",
            },
        );
    }
}

#[test]
fn sdk_panics_before_and_after_callback() {
    for op in [
        load(false),
        pipe(),
        palette(),
        web(),
        render(),
        Op::Update(v1::Event {
            event: json!("InputReceived"),
        }),
        permission("x", Ok(PermissionStatus::Denied)),
        retire(actor(1)),
        Op::Unload,
    ] {
        let mut t = Harness::start(
            Guest {
                panic: true,
                ..Guest::default()
            },
            parent(),
        )
        .unwrap();
        let scope = (!matches!(op, Op::RetireClient(_))).then(|| actor(1));
        assert!(error(t.call(scope, op).unwrap()).contains("panic in"));
        assert!(error(t.call(Some(actor(2)), Op::Unload).unwrap()).contains("quarantined"));
        assert_eq!(t.plugin().calls.len(), 1);
        assert_eq!(t.terminals().len(), 3);
    }
}
