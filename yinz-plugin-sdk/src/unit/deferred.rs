use crate::{
    lifecycle::{actor, load, render},
    testing::{parent, Harness},
    types::{
        data::{
            EventType::{self, *},
            HttpVerb,
        },
        pick::{PickCommand, PickKind, PickOptions, PickResult as PickReply},
        units::FractionalSeconds,
    },
    v1::{Entry, Finished, Group, Operation as Op, Port, Value},
    PluginCommand as C, *,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::Duration,
};

type Hook = Box<dyn FnOnce(&mut Host<'_>)>;
#[derive(Default)]
struct Guest {
    next: Option<Hook>,
    events: Vec<Event>,
    private: Vec<Permission>,
    redraw: bool,
}
impl Guest {
    fn enter(&mut self, h: &mut Host<'_>) {
        if let Some(f) = self.next.take() {
            f(h);
        }
    }
}
impl Plugin for Guest {
    fn update(&mut self, e: Event, h: &mut Host<'_>) -> bool {
        self.events.push(e);
        self.enter(h);
        self.redraw
    }
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        self.enter(h);
    }
    fn permission_result(&mut self, p: Permission, h: &mut Host<'_>) {
        self.private.push(p);
        self.enter(h);
    }
    fn unload(&mut self, h: &mut Host<'_>) {
        self.enter(h);
    }
}
type Test = Harness<Guest>;
fn test() -> Test {
    Harness::start(Guest::default(), parent()).unwrap()
}
fn hook(t: &mut Test, f: impl FnOnce(&mut Host<'_>) + 'static) {
    t.driver.plugin.next = Some(Box::new(f));
}
fn act(t: &mut Test, a: Actor, f: impl FnOnce(&mut Host<'_>) + 'static) -> Finished {
    hook(t, f);
    let out = t.update(a, Event::InputReceived).unwrap();
    assert_eq!(out.value, Ok(Value::Unit));
    out
}
fn unit(t: &mut Harness<impl Plugin>, c: C) {
    t.expect(c, TypedReply::Unit(())).unwrap();
}
fn sub(e: EventType) -> C {
    C::Subscribe([e].into())
}
fn unsub(e: EventType) -> C {
    C::Unsubscribe([e].into())
}
fn token(n: u64) -> String {
    format!("yinz.sdk:1:{n}")
}
fn context(n: u64) -> BTreeMap<String, String> {
    let mut c = BTreeMap::from([("same".into(), "user".into())]);
    if n != 0 {
        c.insert("yinz.sdk.request".into(), token(n));
    }
    c
}
fn run(n: u64) -> C {
    C::RunCommand(
        vec!["inert".into()],
        Default::default(),
        "/".into(),
        context(n),
        Some(20),
        Some(true),
    )
}
fn web(n: u64) -> C {
    C::WebRequest(
        "inert".into(),
        HttpVerb::Post,
        Default::default(),
        vec![255],
        context(n),
        Some("stream".into()),
        None,
    )
}
fn options(timeout_ms: Option<u64>) -> PickOptions {
    PickOptions {
        kind: PickKind::File,
        roots: None,
        extensions: None,
        hidden: None,
        timeout_ms,
    }
}
fn pick(n: u64) -> C {
    C::Pick(PickCommand::Start {
        request_id: token(n),
        options: options(None),
    })
}
fn ack_pick(t: &mut Test, c: C) {
    t.expect(c, TypedReply::Pick(None)).unwrap();
}
fn echo(t: &Harness<impl Plugin>, n: u64) -> BTreeMap<String, String> {
    t.commands()
        .iter()
        .find_map(|r| match &r.decoded {
            Some(C::RunCommand(_, _, _, c, ..) | C::WebRequest(_, _, _, _, c, ..))
                if c == &context(n) =>
            {
                Some(c.clone())
            },
            _ => None,
        })
        .unwrap()
}
fn result(t: &Harness<impl Plugin>, n: u64) -> Event {
    Event::RunCommandResult(Some(7), vec![255], vec![0], echo(t, n))
}
fn picked(t: &Harness<impl Plugin>, n: u64, r: Result<Option<String>, String>) -> Event {
    let request_id = t
        .commands()
        .iter()
        .find_map(|c| match &c.decoded {
            Some(C::Pick(PickCommand::Start { request_id, .. })) if request_id == &token(n) => {
                Some(request_id.clone())
            },
            _ => None,
        })
        .unwrap();
    Event::PickResult(PickReply {
        request_id,
        result: r,
    })
}
fn actors(t: &Harness<impl Plugin>, expected: &[Actor]) {
    assert_eq!(
        t.commands()
            .iter()
            .map(|c| c.call.actor.clone())
            .collect::<Vec<_>>(),
        expected
            .iter()
            .cloned()
            .map(|a| Some(Some(a)))
            .collect::<Vec<_>>()
    );
}
fn empty(t: &Harness<impl Plugin>) {
    assert_eq!(t.driver.tasks.counts(), (0, 0, 0, 0, 0));
}
struct Probe(Rc<Cell<usize>>);
impl Drop for Probe {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
fn mark(h: &mut Host<'_>, n: u8) -> Result<(), Error> {
    h.command(C::Write(vec![n]))?;
    Ok(())
}

#[test]
fn sdk_turn_scope() {
    let mut t = test();
    hook(&mut t, |h| {
        let id = h.defer(|_| panic!("revoked")).unwrap();
        h.cancel(id).unwrap();
        h.cancel(id).unwrap();
        h.defer(|h| {
            h.request_render();
            h.log("load");
            Ok(())
        })
        .unwrap();
    });
    let f = t.call(Some(actor(1)), load(false)).unwrap();
    assert!(f.loaded && f.render_requested);
    assert_eq!(f.diagnostics, Port::Text("load\n".into()));
    assert!(t.call(Some(actor(2)), Op::Tick).unwrap().render_requested);
    assert!(!t.call(Some(actor(2)), Op::Tick).unwrap().render_requested);
    let a = Actor {
        id: 8,
        generation: None,
    };
    let handle = Rc::new(Cell::new(None));
    let save = handle.clone();
    unit(&mut t, sub(RunCommandResult));
    unit(&mut t, run(3));
    act(&mut t, a.clone(), move |h| {
        save.set(Some(
            h.run_command(run(0), |h, _| {
                mark(h, 1)?;
                h.defer(|h| mark(h, 3))?;
                Ok(())
            })
            .unwrap(),
        ));
    });
    let id = handle.get().unwrap();
    let mut other = test();
    act(&mut other, actor(1), move |h| {
        assert!(h.cancel(id).is_err())
    });
    other.verify().unwrap();
    for n in 0..=3 {
        unit(&mut t, C::Write(vec![n]));
    }
    unit(&mut t, unsub(RunCommandResult));
    hook(&mut t, |h| {
        mark(h, 0).unwrap();
        h.defer(|h| mark(h, 2)).unwrap();
    });
    let event = result(&t, 3);
    let f = t.update(actor(2), event.clone()).unwrap();
    // The script fixes five calls and seven replies after initialization.
    assert_eq!(f.exchange_id, 14);
    assert_eq!(t.plugin().events.last(), Some(&event));
    actors(
        &t,
        &[
            a.clone(),
            a.clone(),
            actor(2),
            a.clone(),
            actor(2),
            a.clone(),
            a,
        ],
    );
    assert_eq!(t.terminals().len(), 6);
    empty(&t);
    t.verify().unwrap();
}

#[test]
fn sdk_subscription_lifetime() {
    for ceiling in [3, 4] {
        let mut t = test();
        t.driver.wire.ceiling = ceiling;
        let f = act(&mut t, actor(1), |h| {
            assert!(matches!(
                h.run_command(run(0), |_, _| panic!()),
                Err(Error::GrantExhausted)
            ));
            assert!(matches!(
                h.sleep(Duration::ZERO, |_| panic!()),
                Err(Error::GrantExhausted)
            ));
        });
        assert_eq!(f.exchange_id, 3);
        assert!(t.commands().is_empty());
        empty(&t);
        t.verify().unwrap();
    }
    let mut t = test();
    t.driver.wire.limits.frame = 350;
    act(&mut t, actor(1), |h| {
        let mut c = run(0);
        if let C::RunCommand(argv, ..) = &mut c {
            argv.push("\0".repeat(256));
        }
        assert!(matches!(
            h.run_command(c, |_, _| panic!()),
            Err(Error::Local(_))
        ));
    });
    assert!(t.commands().is_empty());
    empty(&t);
    t.verify().unwrap();

    let mut t = test();
    let raw = json!({"Subscribe":["RunCommandResult","InputReceived","RunCommandResult"]});
    t.expect_raw(raw.clone(), Ok(json!(4)));
    unit(&mut t, run(1));
    unit(&mut t, run(2));
    unit(&mut t, sub(RunCommandResult));
    t.expect_raw(
        json!({"Unsubscribe":["InputReceived","TabUpdate","InputReceived"]}),
        Ok(json!(42)),
    );
    unit(&mut t, C::Unsubscribe(Default::default()));
    act(&mut t, actor(1), move |h| {
        assert_eq!(h.raw_json(raw).unwrap(), json!(4));
        for _ in 0..2 {
            h.run_command(run(0), |_, _| Ok(())).unwrap();
        }
        assert!(h.call(sub(RunCommandResult), |_| None::<()>).is_err());
        assert_eq!(h.raw_json(json!({"Unsubscribe":["InputReceived","RunCommandResult","TabUpdate","InputReceived"]})).unwrap(),json!(42));
        assert_eq!(h.call_raw(unsub(RunCommandResult)).unwrap(), Json::Null);
    });
    t.update(actor(2), result(&t, 2)).unwrap();
    unit(&mut t, unsub(RunCommandResult));
    t.update(actor(2), result(&t, 1)).unwrap();
    empty(&t);
    t.verify().unwrap();

    let mut t = test();
    unit(&mut t, sub(RunCommandResult));
    unit(&mut t, run(1));
    t.expect_raw(json!({"Subscribe":["RunCommandResult"]}), Ok(json!(3)));
    act(&mut t, actor(1), |h| {
        h.run_command(run(0), |_, _| Ok(())).unwrap();
        assert!(matches!(
            h.command(sub(RunCommandResult)),
            Err(Error::Reply(_))
        ));
    });
    t.update(actor(2), result(&t, 1)).unwrap();
    unit(&mut t, unsub(RunCommandResult));
    act(&mut t, actor(2), |h| {
        h.command(unsub(RunCommandResult)).unwrap();
    });
    empty(&t);
    t.verify().unwrap();

    for bad in [Err("denied".into()), Ok(json!(false))] {
        let mut t = test();
        t.expect_raw(json!({"Subscribe":["RunCommandResult"]}), bad.clone());
        act(&mut t, actor(1), |h| {
            assert!(h.run_command(run(0), |_, _| panic!()).is_err())
        });
        unit(&mut t, sub(RunCommandResult));
        t.expect_raw(protocol::encode_command(run(2)).unwrap(), bad.clone());
        t.expect_raw(json!({"Unsubscribe":["RunCommandResult"]}), bad);
        hook(&mut t, |h| {
            assert!(h.run_command(run(0), |_, _| panic!()).is_err())
        });
        let f = t.update(actor(2), Event::InputReceived).unwrap();
        assert!(f.value.is_err());
        unit(&mut t, unsub(RunCommandResult));
        assert!(t.call(Some(actor(1)), Op::Tick).unwrap().value.is_ok());
        actors(&t, &[actor(1), actor(2), actor(2), actor(2), actor(2)]);
        empty(&t);
        t.verify_script().unwrap();
    }
    let mut t = test();
    unit(&mut t, sub(RunCommandResult));
    unit(&mut t, run(1));
    unit(&mut t, run(2));
    unit(&mut t, unsub(RunCommandResult));
    let save = Rc::new(Cell::new(None));
    let copy = save.clone();
    act(&mut t, actor(1), move |h| {
        copy.set(Some(h.run_command(run(0), |_, _| panic!()).unwrap()))
    });
    hook(&mut t, move |h| {
        h.cancel(save.get().unwrap()).unwrap();
        h.run_command(run(0), |_, _| Ok(())).unwrap();
    });
    t.update(actor(2), result(&t, 1)).unwrap();
    t.update(actor(2), result(&t, 1)).unwrap();
    t.update(actor(1), result(&t, 2)).unwrap();
    actors(&t, &[actor(1), actor(1), actor(2), actor(2)]);
    empty(&t);
    t.verify().unwrap();
}

#[test]
fn sdk_result_correlation() {
    for timeout in [None, Some(0), Some(25)] {
        let mut t = test();
        let drops = Rc::new(Cell::new(0));
        let callback = Probe(drops.clone());
        let f = act(&mut t, actor(1), move |h| {
            let err = if timeout.is_none() {
                let mut c = run(0);
                if let C::RunCommand(argv, ..) = &mut c {
                    argv.clear();
                }
                h.run_command(c, move |_, _| {
                    drop(callback);
                    panic!()
                })
            } else {
                h.pick(options(timeout), move |_, _| {
                    drop(callback);
                    panic!()
                })
            }
            .unwrap_err();
            assert!(
                matches!(err,Error::Local(s) if s.contains(if timeout.is_none(){"argv"}else{"timeout_ms"}))
            );
            assert_eq!(drops.get(), 1);
        });
        assert_eq!(f.exchange_id, 3);
        assert!(t.commands().is_empty());
        empty(&t);
        let kind = if timeout.is_none() {
            RunCommandResult
        } else {
            PickResult
        };
        unit(&mut t, sub(kind));
        if timeout.is_none() {
            unit(&mut t, run(1));
        } else {
            ack_pick(&mut t, pick(1));
        }
        act(&mut t, actor(1), move |h| {
            if timeout.is_none() {
                h.run_command(run(0), |h, _| mark(h, 9)).unwrap();
            } else {
                h.pick(options(None), |h, _| mark(h, 9)).unwrap();
            }
        });
        unit(&mut t, C::Write(vec![9]));
        unit(&mut t, unsub(kind));
        let e = if timeout.is_none() {
            result(&t, 1)
        } else {
            picked(&t, 1, Ok(None))
        };
        t.update(actor(2), e).unwrap();
        empty(&t);
        t.verify().unwrap();
    }
    let mut t = test();
    for c in [
        C::RunCommand(
            vec![],
            Default::default(),
            "/".into(),
            Default::default(),
            None,
            None,
        ),
        C::Pick(PickCommand::Start {
            request_id: "manual".into(),
            options: options(Some(25)),
        }),
    ] {
        let expected = if matches!(c, C::Pick(_)) {
            TypedReply::Pick(None)
        } else {
            TypedReply::Unit(())
        };
        let raw = protocol::encode_command(c.clone()).unwrap();
        for _ in 0..3 {
            t.expect_raw(raw.clone(), Ok(Json::Null));
        }
        act(&mut t, actor(1), move |h| {
            assert_eq!(h.command(c.clone()).unwrap(), expected);
            assert_eq!(h.call_raw(c).unwrap(), Json::Null);
            assert_eq!(h.raw_json(raw).unwrap(), Json::Null);
        });
    }
    empty(&t);
    t.verify().unwrap();
    let mut t = test();
    let seen = Rc::new(RefCell::new(vec![]));
    for n in [1, 4] {
        if n == 1 {
            unit(&mut t, sub(RunCommandResult));
        }
        unit(&mut t, run(n));
        if n == 1 {
            unit(&mut t, sub(WebRequestResult));
        }
        unit(&mut t, web(n + 1));
        if n == 1 {
            unit(&mut t, sub(PickResult));
        }
        ack_pick(&mut t, pick(n + 2));
        let s = seen.clone();
        act(&mut t, actor(n as u32), move |h| {
            assert!(h.run_command(run(1), |_, _| panic!()).is_err());
            assert!(h.command(web(1)).is_err());
            assert!(h
                .raw_json(protocol::encode_command(pick(1)).unwrap())
                .is_err());
            let r = s.clone();
            h.run_command(run(0), move |_, v| {
                assert_eq!(
                    (v.exit_code, v.stdout, v.stderr, v.context),
                    (Some(7), vec![255], vec![0], context(n))
                );
                r.borrow_mut().push(n);
                Ok(())
            })
            .unwrap();
            let r = s.clone();
            h.web_request(web(0), move |_, v| {
                assert_eq!(
                    (v.status, v.headers, v.body, v.context),
                    (201, context(0), vec![128], context(n + 1))
                );
                r.borrow_mut().push(n + 1);
                Ok(())
            })
            .unwrap();
            h.pick(options(None), move |_, v| {
                assert_eq!(
                    v,
                    if n == 1 {
                        Err("picker".into())
                    } else {
                        Ok(Some("x".into()))
                    }
                );
                s.borrow_mut().push(n + 2);
                Ok(())
            })
            .unwrap();
        });
    }
    for e in [
        Event::RunCommandResult(None, vec![], vec![], context(0)),
        Event::RunCommandResult(None, vec![], vec![], echo(&t, 2)),
        Event::RunCommandOutput {
            data: vec![255],
            stderr: true,
            context: echo(&t, 1),
        },
        Event::WebRequestStreamChunk {
            stream_id: "stream".into(),
            chunk: vec![1],
            done: true,
            error: None,
        },
    ] {
        t.update(actor(1), e).unwrap();
    }
    assert!(seen.borrow().is_empty());
    for n in [5, 4, 6, 2, 3, 1] {
        let (kind, e) = match n {
            1 | 4 => (RunCommandResult, result(&t, n)),
            2 | 5 => (
                WebRequestResult,
                Event::WebRequestResult(201, context(0), vec![128], echo(&t, n)),
            ),
            _ => (
                PickResult,
                picked(
                    &t,
                    n,
                    if n == 3 {
                        Err("picker".into())
                    } else {
                        Ok(Some("x".into()))
                    },
                ),
            ),
        };
        if n <= 3 {
            unit(&mut t, unsub(kind));
        }
        t.update(actor(2), e.clone()).unwrap();
        t.update(actor(2), e.clone()).unwrap();
        assert_eq!(t.plugin().events.last(), Some(&e));
    }
    assert_eq!(*seen.borrow(), [5, 4, 6, 2, 3, 1]);
    empty(&t);
    t.verify().unwrap();

    for failed in [false, true] {
        let mut t = test();
        unit(&mut t, sub(PickResult));
        if failed {
            t.expect_raw(protocol::encode_command(pick(1)).unwrap(), Ok(json!(true)));
        } else {
            ack_pick(&mut t, pick(1));
        }
        ack_pick(
            &mut t,
            C::Pick(PickCommand::Cancel {
                request_id: token(1),
                timeout: false,
            }),
        );
        unit(&mut t, unsub(PickResult));
        act(&mut t, actor(1), move |h| {
            let id = h.pick(options(None), |_, _| panic!());
            if failed {
                assert!(id.is_err());
            } else {
                h.cancel(id.unwrap()).unwrap();
            }
        });
        t.update(actor(1), picked(&t, 1, Ok(None))).unwrap();
        empty(&t);
        t.verify().unwrap();
    }
}
fn arm(n: u64) -> C {
    C::SetTimeout(FractionalSeconds::new(n as f64))
}
fn timer() -> Event {
    Event::Timer(FractionalSeconds::new(999.0))
}
fn advance(t: &mut Test, n: u64) {
    t.advance(Duration::from_secs(n)).unwrap();
}
fn arms(t: &Test) -> usize {
    t.commands()
        .iter()
        .filter(|r| matches!(r.decoded, Some(C::SetTimeout(_))))
        .count()
}

#[test]
fn sdk_timer_order() {
    let mut t = test();
    let seen = Rc::new(RefCell::new(vec![]));
    unit(&mut t, sub(Timer));
    unit(&mut t, arm(60));
    for (a, n) in [(1, 60), (2, 90)] {
        let s = seen.clone();
        act(&mut t, actor(a), move |h| {
            h.sleep(Duration::from_secs(n), move |h| {
                s.borrow_mut().push(h.actor().clone());
                mark(h, a as u8)
            })
            .unwrap();
        });
    }
    unit(&mut t, arm(10));
    let save = Rc::new(Cell::new(None));
    let copy = save.clone();
    act(&mut t, actor(2), move |h| {
        copy.set(Some(
            h.sleep(Duration::from_secs(10), |_| panic!("cancelled"))
                .unwrap(),
        ))
    });
    assert_eq!(t.driver.tasks.counts().3, 2);
    act(&mut t, actor(1), move |h| {
        h.cancel(save.get().unwrap()).unwrap()
    });
    assert_eq!(t.driver.tasks.counts().3, 1);
    assert_eq!(arms(&t), 2);
    for n in 1..=8 {
        unit(&mut t, arm(n));
        act(&mut t, actor(2), move |h| {
            h.raw_json(protocol::encode_command(arm(n)).unwrap())
                .unwrap();
        });
    }
    for (step, a) in [(1, 2); 8].into_iter().chain([(2, 2), (0, 2), (49, 1)]) {
        advance(&mut t, step);
        let before = t.plugin().events.len();
        t.update(actor(a), timer()).unwrap();
        assert_eq!(t.plugin().events.len(), before + 1);
        assert_eq!(t.plugin().events.last(), Some(&timer()));
        assert!(seen.borrow().is_empty());
        assert_eq!(arms(&t), 10);
    }
    advance(&mut t, 1);
    unit(&mut t, C::Write(vec![1]));
    unit(&mut t, arm(30));
    for _ in 0..2 {
        t.update(actor(2), timer()).unwrap();
        assert_eq!(*seen.borrow(), [actor(1)]);
    }
    advance(&mut t, 30);
    unit(&mut t, C::Write(vec![2]));
    unit(&mut t, unsub(Timer));
    for _ in 0..2 {
        t.update(actor(1), timer()).unwrap();
    }
    assert_eq!(*seen.borrow(), [actor(1), actor(2)]);
    assert_eq!(arms(&t), 11);
    let mut expected = vec![actor(1), actor(1)];
    expected.extend(vec![actor(2); 9]);
    expected.extend([actor(1), actor(2), actor(2), actor(2)]);
    actors(&t, &expected);
    empty(&t);
    t.verify().unwrap();

    for fail in [false, true] {
        let mut t = test();
        unit(&mut t, sub(Timer));
        unit(&mut t, arm(5));
        let save = Rc::new(Cell::new(None));
        let copy = save.clone();
        act(&mut t, actor(1), move |h| {
            assert!(h.sleep(Duration::MAX, |_| panic!()).is_err());
            copy.set(Some(h.sleep(Duration::from_secs(5), |_| panic!()).unwrap()));
        });
        t.expect_raw(
            protocol::encode_command(arm(1)).unwrap(),
            Err("refused".into()),
        );
        act(&mut t, actor(2), |h| {
            assert!(h.sleep(Duration::from_secs(1), |_| panic!()).is_err());
            h.sleep(Duration::from_secs(9), |h| mark(h, 9)).unwrap();
        });
        assert_eq!(t.driver.tasks.counts(), (2, 0, 1, 1, 0));
        advance(&mut t, 2);
        t.expect_raw(
            protocol::encode_command(arm(7)).unwrap(),
            if fail {
                Err("unsupported".into())
            } else {
                Ok(Json::Null)
            },
        );
        if !fail {
            unit(&mut t, C::Write(vec![9]));
        }
        unit(&mut t, unsub(Timer));
        hook(&mut t, move |h| h.cancel(save.get().unwrap()).unwrap());
        let f = t.update(actor(1), Event::InputReceived).unwrap();
        assert_eq!(t.commands()[3].call.actor, Some(Some(actor(2))));
        advance(&mut t, 10);
        assert!(t.update(actor(1), timer()).unwrap().value.is_ok());
        if fail {
            assert!(f.value.unwrap_err().contains("unsupported"));
            t.verify_script().unwrap();
        } else {
            t.verify().unwrap();
        }
        empty(&t);
    }

    let mut t = test();
    for c in [
        sub(Timer),
        arm(2),
        C::Write(vec![1]),
        arm(0),
        C::Write(vec![2]),
        C::Write(vec![3]),
        unsub(Timer),
    ] {
        unit(&mut t, c);
    }
    act(&mut t, actor(1), |h| {
        let next = Rc::new(Cell::new(None));
        let save = next.clone();
        h.sleep(Duration::from_secs(2), move |h| {
            mark(h, 1)?;
            h.cancel(next.get().unwrap())?;
            h.sleep(Duration::ZERO, |h| mark(h, 3))?;
            Ok(())
        })
        .unwrap();
        save.set(Some(h.sleep(Duration::from_secs(2), |_| panic!()).unwrap()));
        h.sleep(Duration::from_secs(2), |h| mark(h, 2)).unwrap();
    });
    advance(&mut t, 10);
    t.update(actor(2), timer()).unwrap();
    assert_eq!(t.commands().len(), 5);
    t.update(actor(2), timer()).unwrap();
    empty(&t);
    t.verify().unwrap();

    let mut t = test();
    let d = Duration::new(100_000_000, 1);
    unit(&mut t, sub(Timer));
    let mut rounded = d.as_secs_f64();
    assert!(Duration::try_from_secs_f64(rounded).unwrap() < d);
    rounded = rounded.next_up();
    unit(&mut t, C::SetTimeout(FractionalSeconds::new(rounded)));
    act(&mut t, actor(1), move |h| {
        h.sleep(d, |_| Ok(())).unwrap();
    });
    assert!(
        Duration::try_from_secs_f64(t.commands()[1].call.command["SetTimeout"].as_f64().unwrap())
            .unwrap()
            >= d
    );
    t.verify().unwrap();
}

fn permission(id: String, outcome: Result<PermissionStatus, String>) -> Op {
    Op::PermissionResult(Permission { id, outcome })
}
fn permissions() -> C {
    C::RequestPluginPermissions(vec![PermissionType::ReadApplicationState])
}
#[test]
fn sdk_private_permissions() {
    let mut t = test();
    let outcomes = [
        Ok(PermissionStatus::Granted),
        Ok(PermissionStatus::Denied),
        Err("coordinator".into()),
    ];
    let save = Rc::new(Cell::new(None));
    for n in 0..4 {
        unit(&mut t, permissions());
        let expected = outcomes.get(n).cloned();
        let id = save.clone();
        act(&mut t, actor(n as u32), move |h| {
            assert!(h.request_permissions(vec![], Some(token(1))).is_err());
            id.set(Some(
                h.wait_for_permissions(vec![PermissionType::ReadApplicationState], move |h, r| {
                    assert_eq!(Some(r), expected);
                    mark(h, n as u8)
                })
                .unwrap(),
            ));
        });
    }
    let ids: Vec<_> = t
        .commands()
        .iter()
        .map(|c| c.call.permission_id.clone().unwrap())
        .collect();
    assert_eq!(ids, (1..=4).map(token).collect::<Vec<_>>());
    t.update(
        actor(2),
        Event::PermissionRequestResult(PermissionStatus::Granted),
    )
    .unwrap();
    assert!(matches!(
        t.plugin().events.last(),
        Some(Event::PermissionRequestResult(_))
    ));
    t.call(
        Some(actor(2)),
        permission("other".into(), Ok(PermissionStatus::Granted)),
    )
    .unwrap();
    assert_eq!(t.driver.tasks.counts().0, 4);
    for n in [2, 0, 1] {
        unit(&mut t, C::Write(vec![n as u8]));
        for _ in 0..2 {
            let op = permission(ids[n].clone(), outcomes[n].clone());
            t.turn(Some(actor(5)), op, Entry::Restore, Group::Continue)
                .unwrap();
        }
        assert_eq!(
            t.commands().last().unwrap().call.actor,
            Some(Some(actor(n as u32)))
        );
    }
    for _ in 0..2 {
        t.call(Some(actor(1)), Op::Tick).unwrap();
    }
    assert_eq!(t.driver.tasks.counts().0, 1);
    act(&mut t, actor(5), move |h| {
        h.cancel(save.get().unwrap()).unwrap()
    });
    t.call(
        Some(actor(5)),
        permission(ids[3].clone(), Ok(PermissionStatus::Denied)),
    )
    .unwrap();
    assert_eq!(t.plugin().private.len(), 8);
    t.expect_raw(
        protocol::encode_command(permissions()).unwrap(),
        Err("no".into()),
    );
    act(&mut t, actor(1), |h| {
        assert!(h
            .wait_for_permissions(vec![PermissionType::ReadApplicationState], |_, _| panic!())
            .is_err())
    });
    empty(&t);
    t.verify().unwrap();
}

#[derive(Default)]
struct Frames {
    mode: &'static str,
    calls: Vec<(Actor, usize)>,
    last: Option<TaskId>,
    explicit: bool,
}
impl Plugin for Frames {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn render_frame(&mut self, rows: usize, columns: usize, h: &mut Host<'_>) -> Frame {
        self.calls.push((h.actor().clone(), rows));
        let text = self.mode;
        let id = match text {
            "replace" => {
                h.invalidate_frame(rows, columns);
                let fresh = format!("fresh {}", self.calls.len());
                h.defer(move |h| h.finish_frame(fresh))
            },
            "now" | "over" => h.defer(move |h| {
                h.finish_frame(text)?;
                assert!(h.finish_frame("twice").is_err());
                Ok(())
            }),
            "X" | "Y" => h.run_command(run(0), move |h, _| h.finish_frame(text)),
            "missing" => h.defer(|_| Ok(())),
            "error" => h.defer(|h| {
                h.finish_frame("discard")?;
                Err(Error::local("callback"))
            }),
            "large" => h.defer(|h| h.finish_frame("\0".repeat(250))),
            "invalid" => {
                h.defer(|_| panic!("invalidated")).unwrap();
                return Frame::Pending(self.last.unwrap());
            },
            _ => return Frame::Ready(text.into()),
        }
        .unwrap();
        self.last = Some(id);
        Frame::Pending(id)
    }
    fn update(&mut self, e: Event, h: &mut Host<'_>) -> bool {
        match e {
            Event::Visible(true) => h.invalidate_frame(1, 2),
            Event::Visible(false) => {
                h.cancel(self.last.unwrap()).unwrap();
                return false;
            },
            _ if self.explicit => h.request_render(),
            _ => return true,
        }
        false
    }
}
type Screen = Harness<Frames>;
fn screen() -> Screen {
    Harness::start(Frames::default(), parent()).unwrap()
}
fn draw(t: &mut Screen, a: u32, rows: usize, mode: &'static str, expected: Option<&str>) {
    t.driver.plugin.mode = mode;
    let f = t
        .call(Some(actor(a)), Op::Render(v1::Render { rows, columns: 2 }))
        .unwrap();
    assert_eq!(
        f.value,
        Ok(expected.map_or(Value::Unchanged, |s| Value::Frame(s.into())))
    );
    assert_eq!(
        f.render_requested,
        matches!(mode, "now" | "over" | "replace")
    );
}
fn start_frame(t: &mut Screen, n: u64, mode: &'static str, fallback: Option<&str>) {
    unit(t, sub(RunCommandResult));
    unit(t, run(n));
    draw(t, 1, 1, mode, fallback);
    assert_eq!(
        t.commands().last().unwrap().call.actor,
        Some(Some(actor(1)))
    );
}
fn settle(t: &mut Screen, n: u64) {
    unit(t, unsub(RunCommandResult));
    assert!(t.update(actor(2), result(t, n)).unwrap().render_requested);
    assert_eq!(
        t.commands().last().unwrap().call.actor,
        Some(Some(actor(1)))
    );
}
fn retire(a: u32) -> Op {
    Op::RetireClient(v1::Retire { client: actor(a) })
}

#[test]
fn sdk_shared_frame_publication() {
    struct Shared;
    impl Plugin for Shared {
        const CAPABILITIES: Capabilities = Frames::CAPABILITIES;
        fn update(&mut self, _: Event, _: &mut Host<'_>) -> bool {
            true
        }
        fn render_frame(&mut self, _: usize, _: usize, h: &mut Host<'_>) -> Frame {
            Frame::Pending(
                h.run_command(run(0), |h, result| {
                    h.finish_frame(format!(
                        "{}/{}",
                        h.actor().id,
                        result.context["yinz.sdk.request"]
                    ))
                })
                .unwrap(),
            )
        }
    }

    let mut t = Harness::start(Shared, parent()).unwrap();
    let a = actor(1);
    let b = Actor { id: 2, ..actor(2) };
    for c in [sub(RunCommandResult), run(1), run(2)] {
        unit(&mut t, c);
    }
    // The host renders both recipients after each separately delivered result.
    let draw_both = |t: &mut Harness<Shared>, expected: [Value; 2]| {
        for (client, frame) in [&a, &b].into_iter().zip(expected) {
            let f = t.call(Some(client.clone()), render()).unwrap();
            assert_eq!(f.value, Ok(frame));
            assert!(!f.render_requested);
        }
    };
    draw_both(&mut t, [Value::Unchanged, Value::Unchanged]);
    let first = Value::Frame(format!("1/{}", token(1)));
    let second = Value::Frame(format!("2/{}", token(2)));
    assert!(t.update(a.clone(), result(&t, 1)).unwrap().render_requested);
    draw_both(&mut t, [first.clone(), Value::Unchanged]);
    unit(&mut t, unsub(RunCommandResult));
    assert!(t.update(b.clone(), result(&t, 2)).unwrap().render_requested);
    draw_both(&mut t, [first, second]);
    actors(&t, &[a.clone(), a, b.clone(), b]);
    empty(&t);
    t.verify().unwrap();
}

#[test]
fn sdk_batched_timer_redraw() {
    #[derive(Default)]
    struct Shared {
        revision: Rc<Cell<u8>>,
        hooks: Vec<u32>,
        change_at: u64,
    }
    impl Plugin for Shared {
        const CAPABILITIES: Capabilities = Frames::CAPABILITIES;
        fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
            let revision = self.revision.clone();
            let owner = h.actor().clone();
            h.sleep(Duration::from_secs(self.change_at), move |h| {
                assert_eq!(h.actor(), &owner);
                revision.set(1);
                h.request_render();
                Ok(())
            })
            .unwrap();
        }
        fn render_frame(&mut self, _: usize, _: usize, h: &mut Host<'_>) -> Frame {
            let client = h.actor().id;
            self.hooks.push(client);
            let revision = self.revision.get();
            if client == 1 && revision == 0 {
                let revision = self.revision.clone();
                return Frame::Pending(
                    h.sleep(Duration::from_secs(1), move |h| {
                        assert_eq!(h.actor(), &actor(1));
                        h.finish_frame(format!("A{}", revision.get()))
                    })
                    .unwrap(),
                );
            }
            let name = if client == 1 { "A" } else { "B" };
            Frame::Pending(
                h.defer(move |h| h.finish_frame(format!("{name}{revision}")))
                    .unwrap(),
            )
        }
    }

    // With tied deadlines the change registered at Load runs before A settles.
    for (change_at, split) in [(2, true), (2, false), (1, false)] {
        let mut t = Harness::start(
            Shared {
                change_at,
                ..Shared::default()
            },
            parent(),
        )
        .unwrap();
        let a = actor(1);
        let b = Actor { id: 2, ..actor(2) };
        unit(&mut t, sub(Timer));
        unit(&mut t, arm(change_at));
        if change_at == 2 {
            unit(&mut t, arm(1));
        }
        unit(&mut t, unsub(Timer));
        t.call(Some(b.clone()), load(false)).unwrap();
        let draw = |t: &mut Harness<Shared>, client: &Actor| {
            let f = t.call(Some(client.clone()), render()).unwrap();
            f.value.unwrap()
        };
        assert_eq!(draw(&mut t, &a), Value::Unchanged);
        assert_eq!(draw(&mut t, &b), Value::Frame("B0".into()));
        t.advance(Duration::from_secs(1)).unwrap();
        if split {
            assert!(t.update(a.clone(), timer()).unwrap().render_requested);
            assert_eq!(draw(&mut t, &a), Value::Frame("A0".into()));
            assert_eq!(draw(&mut t, &b), Value::Frame("B0".into()));
            assert_eq!(t.plugin().hooks, [1, 2]);
        }
        t.advance(Duration::from_secs(1)).unwrap();
        assert!(t.update(a.clone(), timer()).unwrap().render_requested);
        assert_eq!(t.plugin().revision.get(), 1);
        // Both recipients see the latest revision on the first shared pass.
        assert_eq!(draw(&mut t, &a), Value::Frame("A1".into()));
        assert_eq!(draw(&mut t, &b), Value::Frame("B1".into()));
        assert!(!t.update(a.clone(), timer()).unwrap().render_requested);
        assert_eq!(draw(&mut t, &a), Value::Frame("A1".into()));
        assert_eq!(draw(&mut t, &b), Value::Frame("B1".into()));
        if change_at == 2 {
            assert_eq!(t.plugin().hooks, [1, 2, 1, 2]);
            actors(&t, &[b.clone(), b.clone(), a, b]);
        } else {
            assert_eq!(t.plugin().hooks, [1, 2, 2]);
            actors(&t, &[b.clone(), b, a]);
        }
        empty(&t);
        t.verify().unwrap();
    }
}

#[test]
fn sdk_picker_survives_resize() {
    use crate::types::data::{BareKey, KeyWithModifier};

    #[derive(Default)]
    struct Browser {
        status: Rc<RefCell<String>>,
    }
    impl Plugin for Browser {
        const CAPABILITIES: Capabilities = Frames::CAPABILITIES;
        fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
            if event != Event::Key(KeyWithModifier::new(BareKey::Char('o'))) {
                return false;
            }
            let status = self.status.clone();
            h.pick(options(None), move |h, result| {
                assert_eq!(h.actor(), &actor(1));
                *status.borrow_mut() = match result {
                    Ok(Some(path)) => path,
                    Ok(None) => "Dismissed".into(),
                    Err(message) => message,
                };
                h.request_render();
                Ok(())
            })
            .unwrap();
            *self.status.borrow_mut() = "Browsing".into();
            true
        }
        fn render_frame(&mut self, _: usize, columns: usize, h: &mut Host<'_>) -> Frame {
            let text = format!("{columns} {}", self.status.borrow());
            Frame::Pending(h.defer(move |h| h.finish_frame(text)).unwrap())
        }
    }

    for (result, expected) in [
        (Ok(Some("file".into())), "file"),
        (Ok(None), "Dismissed"),
        (Err("Unavailable".into()), "Unavailable"),
    ] {
        let mut t = Harness::start(Browser::default(), parent()).unwrap();
        unit(&mut t, sub(PickResult));
        t.expect(pick(1), TypedReply::Pick(None)).unwrap();
        let open = Event::Key(KeyWithModifier::new(BareKey::Char('o')));
        assert!(t.update(actor(1), open).unwrap().render_requested);
        let draw = |t: &mut Harness<Browser>, columns, status| {
            let size = v1::Render { rows: 10, columns };
            let f = t.call(Some(actor(1)), Op::Render(size)).unwrap();
            assert_eq!(f.value, Ok(Value::Frame(format!("{columns} {status}"))));
        };
        for columns in [80, 80, 81] {
            draw(&mut t, columns, "Browsing");
            assert_eq!(t.commands().len(), 2);
        }
        let reply = picked(&t, 1, result);
        unit(&mut t, unsub(PickResult));
        assert!(t.update(actor(2), reply.clone()).unwrap().render_requested);
        assert!(!t.update(actor(2), reply).unwrap().render_requested);
        for columns in [81, 81, 80] {
            draw(&mut t, columns, expected);
        }
        actors(&t, &[actor(1), actor(1), actor(1)]);
        empty(&t);
        t.verify().unwrap();
    }
}

#[derive(Default)]
struct PickerFrame {
    picker: Option<TaskId>,
    status: Rc<RefCell<Option<String>>>,
    sibling_renders: usize,
}

impl Plugin for PickerFrame {
    const CAPABILITIES: Capabilities = Frames::CAPABILITIES;

    fn render_frame(&mut self, _: usize, columns: usize, h: &mut Host<'_>) -> Frame {
        if h.actor() == &actor(2) {
            self.sibling_renders += 1;
            return Frame::Pending(h.defer(|h| h.finish_frame("sibling")).unwrap());
        }
        if let Some(status) = self.status.borrow().as_ref() {
            return Frame::Ready(format!("{columns} {status}"));
        }
        if columns != 80 && self.picker.is_none() {
            return Frame::Pending(
                h.defer(move |h| h.finish_frame(format!("{columns} previous")))
                    .unwrap(),
            );
        }
        let status = self.status.clone();
        let id = h
            .pick(options(None), move |h, result| {
                assert_eq!(h.actor(), &actor(1));
                mark(h, 7)?;
                let message = match result {
                    Ok(Some(path)) => path,
                    Ok(None) => "Dismissed".into(),
                    Err(message) => message,
                };
                *status.borrow_mut() = Some(message);
                h.finish_frame(format!("{columns} original"))
            })
            .unwrap();
        self.picker = Some(id);
        Frame::Pending(id)
    }

    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if event == Event::InputReceived {
            h.cancel(self.picker.unwrap()).unwrap();
        }
        false
    }
}

fn picker_render(t: &mut Harness<PickerFrame>, client: u32, columns: usize) -> Value {
    let size = v1::Render { rows: 10, columns };
    t.call(Some(actor(client)), Op::Render(size))
        .unwrap()
        .value
        .unwrap()
}

#[test]
fn sdk_frame_picker_survives_resize() {
    for (result, expected, current) in [
        (Ok(Some("file".into())), "file", 81),
        (Ok(None), "Dismissed", 80),
        (Err("Unavailable".into()), "Unavailable", 83),
    ] {
        let mut t = Harness::start(PickerFrame::default(), parent()).unwrap();
        // The host can take a newer size (83) just before the result's
        // render pass, without a separate Render at that size while waiting.
        let fallback = Value::Frame("81 previous".into());
        assert_eq!(picker_render(&mut t, 1, 81), fallback);
        assert_eq!(
            picker_render(&mut t, 1, 83),
            Value::Frame("83 previous".into())
        );
        unit(&mut t, sub(PickResult));
        t.expect(pick(3), TypedReply::Pick(None)).unwrap();
        assert_eq!(picker_render(&mut t, 1, 80), Value::Unchanged);
        // Same numeric client, different attachment. It can render normally.
        let sibling = Value::Frame("sibling".into());
        assert_eq!(picker_render(&mut t, 2, 81), sibling);
        for columns in [80, 81, 82, 80, 81] {
            let frame = picker_render(&mut t, 1, columns);
            if columns == 81 {
                assert_eq!(frame, fallback);
            } else {
                assert_eq!(frame, Value::Unchanged);
            }
            assert_eq!(t.commands().len(), 2);
        }
        let storage = t.driver.tasks.storage();
        let reply = picked(&t, 3, result);
        unit(&mut t, C::Write(vec![7]));
        unit(&mut t, unsub(PickResult));
        assert!(t.update(actor(2), reply.clone()).unwrap().render_requested);
        assert!(!t.update(actor(2), reply).unwrap().render_requested);
        assert_eq!(t.driver.tasks.storage(), storage);
        for columns in [current, current, 80] {
            assert_eq!(
                picker_render(&mut t, 1, columns),
                Value::Frame(format!("{columns} {expected}"))
            );
        }
        assert_eq!(picker_render(&mut t, 2, 81), sibling);
        assert_eq!(t.plugin().sibling_renders, 1);
        actors(&t, &vec![actor(1); 4]);
        empty(&t);
        t.verify().unwrap();
    }
}

#[test]
fn sdk_frame_picker_lifetime() {
    let start = || {
        let mut t = Harness::start(PickerFrame::default(), parent()).unwrap();
        unit(&mut t, sub(PickResult));
        t.expect(pick(1), TypedReply::Pick(None)).unwrap();
        assert_eq!(picker_render(&mut t, 1, 80), Value::Unchanged);
        t
    };
    // Without a resize the callback's frame is still authoritative.
    let mut t = start();
    unit(&mut t, C::Write(vec![7]));
    unit(&mut t, unsub(PickResult));
    let reply = picked(&t, 1, Ok(None));
    assert!(t.update(actor(2), reply).unwrap().render_requested);
    assert_eq!(
        picker_render(&mut t, 1, 80),
        Value::Frame("80 original".into())
    );
    empty(&t);
    t.verify().unwrap();

    for retire_owner in [false, true] {
        let mut t = start();
        assert_eq!(picker_render(&mut t, 1, 81), Value::Unchanged);
        t.expect(
            C::Pick(PickCommand::Cancel {
                request_id: token(1),
                timeout: false,
            }),
            TypedReply::Pick(None),
        )
        .unwrap();
        unit(&mut t, unsub(PickResult));
        if retire_owner {
            t.call(None, retire(1)).unwrap();
            assert_eq!(t.commands().len(), 2);
            assert_eq!(t.driver.tasks.storage(), (0, 0));
            t.call(Some(actor(2)), Op::Tick).unwrap();
        } else {
            t.update(actor(2), Event::InputReceived).unwrap();
        }
        let late = picked(&t, 1, Ok(Some("late".into())));
        assert!(!t.update(actor(2), late).unwrap().render_requested);
        assert!(t.plugin().status.borrow().is_none());
        actors(&t, &vec![actor(1); 4]);
        empty(&t);
        t.verify().unwrap();
    }

    let mut t = start();
    assert_eq!(picker_render(&mut t, 1, 81), Value::Unchanged);
    t.call(Some(actor(2)), Op::Unload).unwrap();
    status(&mut t, true);
    unit(&mut t, unsub(PickResult));
    cancel(&mut t, 2);
    actors(&t, &[actor(1), actor(1), actor(1)]);
    empty(&t);
    t.verify().unwrap();
}

#[test]
fn sdk_frame_lifetime() {
    struct Legacy(usize);
    impl Plugin for Legacy {
        const CAPABILITIES: Capabilities = Frames::CAPABILITIES;
        fn render(&mut self, r: usize, _: usize, _: &mut Host<'_>) -> String {
            self.0 += 1;
            if r == 2 {
                String::new()
            } else {
                format!("{r}/{}", self.0)
            }
        }
    }
    let mut legacy = Harness::start(Legacy(0), parent()).unwrap();
    for (i, rows) in (1..=64).chain([64, 1]).enumerate() {
        let f = legacy
            .call(Some(actor(1)), Op::Render(v1::Render { rows, columns: 2 }))
            .unwrap();
        assert_eq!(
            f.value,
            Ok(Value::Frame(if rows == 2 {
                String::new()
            } else {
                format!("{rows}/{}", i + 1)
            }))
        );
        assert_eq!(legacy.driver.tasks.storage(), (0, 0));
        empty(&legacy);
    }
    legacy.verify().unwrap();

    let mut t = screen();
    draw(&mut t, 1, 1, "now", Some("now"));
    t.update(actor(2), Event::InputReceived).unwrap();
    draw(&mut t, 1, 1, "F", Some("F"));
    draw(&mut t, 1, 1, "over", Some("over"));
    empty(&t);
    t.verify().unwrap();

    // Each Render must return its own replacement before any later grant.
    let mut t = screen();
    draw(&mut t, 1, 1, "F", Some("F"));
    draw(&mut t, 1, 1, "replace", Some("fresh 2"));
    draw(&mut t, 1, 1, "replace", Some("fresh 3"));
    start_frame(&mut t, 3, "X", Some("fresh 3"));
    settle(&mut t, 3);
    draw(&mut t, 1, 1, "duplicate", Some("X"));
    empty(&t);
    t.verify().unwrap();

    // The host script fixes the exact number of Render grants per batch.
    for explicit in [false, true] {
        for sequence in 0..3 {
            let mut t = screen();
            draw(&mut t, 1, 1, "F", Some("F"));
            start_frame(&mut t, 1, "X", Some("F"));
            t.driver.plugin.explicit = explicit;
            if sequence == 2 {
                assert!(
                    t.update(actor(1), Event::InputReceived)
                        .unwrap()
                        .render_requested
                );
                draw(&mut t, 1, 1, "duplicate", Some("F"));
            }
            settle(&mut t, 1);
            if sequence == 1 {
                assert!(
                    t.update(actor(2), Event::InputReceived)
                        .unwrap()
                        .render_requested
                );
                draw(&mut t, 1, 1, "Ready Y", Some("Ready Y"));
            } else {
                let text = if sequence == 2 {
                    start_frame(&mut t, 2, "Y", Some("F"));
                    settle(&mut t, 2);
                    "Y"
                } else {
                    "X"
                };
                for _ in 0..2 {
                    draw(&mut t, 1, 1, "duplicate", Some(text));
                }
            }
            assert_eq!(
                t.plugin().calls,
                vec![(actor(1), 1); if sequence == 0 { 2 } else { 3 }]
            );
            empty(&t);
            t.verify().unwrap();
        }
    }
    let mut t = screen();
    draw(&mut t, 1, 1, "", Some(""));
    start_frame(&mut t, 1, "X", Some(""));
    unit(&mut t, unsub(RunCommandResult));
    draw(&mut t, 1, 2, "wide", Some("wide"));
    start_frame(&mut t, 2, "Y", Some(""));
    unit(&mut t, run(3));
    draw(&mut t, 1, 2, "X", Some("wide"));
    assert_eq!(t.driver.tasks.storage(), (2, 4));
    for n in [1, 2] {
        t.update(actor(2), result(&t, n)).unwrap();
    }
    draw(&mut t, 2, 1, "sibling", Some("sibling"));
    let before = t.commands().len();
    t.call(None, retire(1)).unwrap();
    assert_eq!(t.commands().len(), before);
    assert_eq!(t.driver.tasks.storage(), (1, 7));
    unit(&mut t, unsub(RunCommandResult));
    t.call(Some(actor(2)), Op::Tick).unwrap();
    assert_eq!(
        t.commands().last().unwrap().call.actor,
        Some(Some(actor(1)))
    );
    unit(&mut t, sub(RunCommandResult));
    unit(&mut t, run(4));
    draw(&mut t, 1, 2, "Y", None);
    t.update(actor(1), result(&t, 3)).unwrap();
    assert_eq!(t.driver.tasks.counts().0, 1);
    settle(&mut t, 4);
    t.call(None, retire(1)).unwrap();
    start_frame(&mut t, 5, "X", None);
    unit(&mut t, unsub(RunCommandResult));
    t.update(actor(1), Event::Visible(true)).unwrap();
    start_frame(&mut t, 6, "Y", None);
    unit(&mut t, unsub(RunCommandResult));
    t.update(actor(1), Event::Visible(false)).unwrap();
    empty(&t);
    t.verify().unwrap();

    for mode in ["missing", "error", "invalid", "large"] {
        let mut t = screen();
        draw(&mut t, 1, 1, "F", Some("F"));
        if mode == "invalid" {
            draw(&mut t, 1, 1, "now", Some("now"));
            t.update(actor(1), Event::InputReceived).unwrap();
        }
        t.driver.wire.limits.frame = 350;
        t.driver.plugin.mode = mode;
        let f = t.call(Some(actor(1)), render()).unwrap();
        if mode == "large" {
            assert_eq!(f.busy, None);
            assert!(f.value.unwrap_err().contains("frame limit"));
            assert_eq!(t.driver.tasks.storage(), (0, 0));
            assert!(t
                .call(Some(actor(1)), Op::Tick)
                .unwrap()
                .value
                .unwrap_err()
                .contains("quarantined"));
        } else {
            let fallback = if mode == "invalid" { "now" } else { "F" };
            assert_eq!(f.value, Ok(Value::Frame(fallback.into())));
            assert!(t.call(Some(actor(1)), Op::Tick).unwrap().value.is_err());
            start_frame(
                &mut t,
                if mode == "invalid" { 3 } else { 2 },
                "Y",
                Some(fallback),
            );
        }
        t.verify_script().unwrap();
    }
}

fn status(t: &mut Harness<impl Plugin>, finished: bool) {
    let before = t.commands().len();
    let f = t
        .turn(None, Op::UnloadStatus, Entry::Enter, Group::Continue)
        .unwrap();
    assert_eq!(f.value, Ok(Value::Status(v1::Status { finished })));
    assert_eq!(t.commands().len(), before);
}
fn cancel(t: &mut Harness<impl Plugin>, n: u32) -> Finished {
    t.turn(Some(actor(n)), Op::Cancel, Entry::Restore, Group::Continue)
        .unwrap()
}
fn grace(t: &mut Test, n: u64) {
    let event = protocol::encode_event(&result(t, n)).unwrap();
    let f = t
        .turn(
            Some(actor(2)),
            Op::Update(v1::Event { event }),
            Entry::Enter,
            Group::Continue,
        )
        .unwrap();
    assert_eq!(f.value, Ok(Value::Unit));
}
#[test]
fn sdk_unload_grace() {
    // A failed final release consumes its grant. A repeated Cancel must
    // neither retry the command nor enter the dropped callbacks.
    let mut t = test();
    for c in [sub(Timer), arm(10), permissions()] {
        unit(&mut t, c);
    }
    act(&mut t, actor(2), |h| {
        h.sleep(Duration::from_secs(10), |_| panic!()).unwrap();
        h.sleep(Duration::from_secs(20), |_| panic!()).unwrap();
        h.wait_for_permissions(vec![PermissionType::ReadApplicationState], |_, _| panic!())
            .unwrap();
    });
    assert!(t.call(Some(actor(1)), Op::Unload).unwrap().value.is_ok());
    status(&mut t, true);
    t.expect_raw(json!({"Unsubscribe":["Timer"]}), Err("release".into()));
    assert!(cancel(&mut t, 1).value.unwrap_err().contains("release"));
    assert!(cancel(&mut t, 1).value.unwrap_err().contains("quarantined"));
    assert_eq!(t.driver.tasks.counts().0, 0);
    actors(&t, &vec![actor(2); 4]);
    t.verify_script().unwrap();

    for chain in [false, true] {
        let mut t = test();
        let drops = Rc::new(Cell::new(0));
        let done = Rc::new(Cell::new(0));
        let called = Rc::new(Cell::new(0));
        let picker = Rc::new(Cell::new(None));
        let command = Rc::new(Cell::new(None));
        let p = picker.clone();
        let probe = Probe(drops.clone());
        unit(&mut t, sub(PickResult));
        ack_pick(&mut t, pick(1));
        act(&mut t, actor(1), move |h| {
            p.set(Some(
                h.pick(options(None), move |_, _| {
                    drop(probe);
                    panic!("picker")
                })
                .unwrap(),
            ))
        });
        let p = picker.get().unwrap();
        let c = command.clone();
        let probe = Probe(done.clone());
        let count = called.clone();
        unit(&mut t, sub(RunCommandResult));
        unit(&mut t, run(2));
        act(&mut t, actor(2), move |h| {
            c.set(Some(
                h.run_command(run(0), move |h, _| {
                    count.set(count.get() + 1);
                    drop(probe);
                    mark(h, 8)?;
                    if chain {
                        assert!(h.await_unload(p).is_err());
                        let next = h.run_command(run(0), |h, _| mark(h, 9))?;
                        h.await_unload(next)?;
                    }
                    Ok(())
                })
                .unwrap(),
            ))
        });
        hook(&mut t, move |h| {
            assert!(matches!(h.await_unload(p),Err(Error::Local(s)) if s.contains("picker")));
            h.await_unload(command.get().unwrap()).unwrap();
        });
        assert!(t.call(Some(actor(1)), Op::Unload).unwrap().value.is_ok());
        assert_eq!(t.driver.tasks.counts(), (2, 0, 2, 0, 1));
        assert_eq!(t.commands().len(), 4);
        status(&mut t, false);
        if chain {
            assert!(cancel(&mut t, 1).value.is_err());
        }
        status(&mut t, false);
        assert_eq!((drops.get(), done.get()), (0, 0));
        unit(&mut t, C::Write(vec![8]));
        if chain {
            unit(&mut t, run(3));
            unit(&mut t, C::Write(vec![9]));
        }
        unit(&mut t, unsub(RunCommandResult));
        grace(&mut t, 2);
        assert_eq!(t.plugin().events.last(), Some(&result(&t, 2)));
        assert_eq!((called.get(), done.get(), drops.get()), (1, 1, 0));
        if chain {
            status(&mut t, false);
            grace(&mut t, 3);
        }
        assert_eq!(t.driver.tasks.counts(), (1, 0, 1, 0, 0));
        status(&mut t, true);
        assert_eq!(drops.get(), 0);
        if chain {
            assert!(cancel(&mut t, 2).value.is_err());
        }
        unit(&mut t, unsub(PickResult));
        assert!(cancel(&mut t, 1).value.is_ok());
        let mut expected = vec![actor(1), actor(1)];
        expected.extend(vec![actor(2); if chain { 6 } else { 4 }]);
        expected.push(actor(1));
        actors(&t, &expected);
        empty(&t);
        assert_eq!(drops.get(), 1);
        if !chain {
            t.verify().unwrap();
        }
        assert!(cancel(&mut t, 1).value.is_err());
        assert!(t
            .update(actor(1), picked(&t, 1, Ok(None)))
            .unwrap()
            .value
            .is_err());
        t.verify_script().unwrap();
        drop(t);
        assert_eq!((called.get(), done.get(), drops.get()), (1, 1, 1));
    }
    for permission in [true, false] {
        let mut t = test();
        let drops = Rc::new(Cell::new(0));
        let probe = Probe(drops.clone());
        if permission {
            unit(&mut t, permissions());
        } else {
            unit(&mut t, sub(PickResult));
            ack_pick(&mut t, pick(1));
        }
        hook(&mut t, move |h| {
            let id = if permission {
                h.wait_for_permissions(vec![PermissionType::ReadApplicationState], move |_, _| {
                    drop(probe);
                    panic!()
                })
            } else {
                h.pick(options(None), move |_, _| {
                    drop(probe);
                    panic!()
                })
            }
            .unwrap();
            assert!(h.await_unload(id).is_err());
        });
        t.call(Some(actor(1)), Op::Unload).unwrap();
        status(&mut t, true);
        t.verify().unwrap();
        assert_eq!(drops.get(), 0);
        drop(t);
        assert_eq!(drops.get(), 1);
    }
}

fn fail(_: &mut Host<'_>) -> Result<(), Error> {
    Err(Error::local("once"))
}
fn runaway(h: &mut Host<'_>) -> Result<(), Error> {
    h.defer(runaway)?;
    Ok(())
}

#[test]
fn sdk_cancelled_tail_at_callback_limit() {
    let mut t = test();
    for c in [
        sub(RunCommandResult),
        run(1),
        C::Write(vec![7]),
        unsub(RunCommandResult),
    ] {
        unit(&mut t, c);
    }
    let calls = Rc::new(Cell::new(0));
    let count = calls.clone();
    act(&mut t, actor(1), move |h| {
        h.run_command(run(0), |h, _| mark(h, 7)).unwrap();
        for _ in 0..4096 {
            let count = count.clone();
            h.defer(move |_| {
                count.set(count.get() + 1);
                Ok(())
            })
            .unwrap();
        }
        let tail = h.defer(|_| panic!("cancelled")).unwrap();
        h.cancel(tail).unwrap();
    });
    assert_eq!(calls.get(), 4096);
    let next = t.update(actor(2), result(&t, 1)).unwrap();
    assert_eq!(next.value, Ok(Value::Unit));
    empty(&t);
    t.verify().unwrap();
}

#[test]
fn sdk_capture_failure_during_release_error() {
    for invalid in [false, true] {
        let mut t = test();
        let drops = Rc::new(Cell::new(0));
        let pending = Probe(drops.clone());
        for c in [sub(RunCommandResult), run(1), permissions()] {
            unit(&mut t, c);
        }
        act(&mut t, actor(1), move |h| {
            h.run_command(run(0), move |h, _| {
                if invalid {
                    h.output().write_all(&[255]).unwrap();
                }
                Ok(())
            })
            .unwrap();
            h.wait_for_permissions(vec![PermissionType::ReadApplicationState], move |_, _| {
                drop(pending);
                panic!("unanswered")
            })
            .unwrap();
        });
        t.expect_raw(
            json!({"Unsubscribe":["RunCommandResult"]}),
            Err("denied".into()),
        );
        let failure = t.update(actor(2), result(&t, 1)).unwrap();
        let reason = failure.value.unwrap_err();
        if invalid {
            assert!(reason.contains("invalid UTF-8"));
            assert_eq!(drops.get(), 1);
            assert_eq!(t.driver.tasks.counts().0, 0);
        } else {
            assert_eq!(reason, "host: denied");
            unit(&mut t, unsub(RunCommandResult));
        }
        let next = t.update(actor(2), Event::InputReceived).unwrap();
        if invalid {
            assert_eq!(next.value, Err("plugin quarantined".into()));
            assert_eq!(t.plugin().events.len(), 2);
        } else {
            assert_eq!(next.value, Ok(Value::Unit));
            assert_eq!(t.plugin().events.len(), 3);
            assert_eq!(drops.get(), 0);
        }
        t.verify_script().unwrap();
        drop(t);
        assert_eq!(drops.get(), 1);
    }
}

#[test]
fn sdk_error_once() {
    let mut t = test();
    t.call(Some(actor(1)), load(false)).unwrap();
    for c in [
        sub(RunCommandResult),
        run(1),
        run(2),
        C::Write(vec![1]),
        C::Write(vec![2]),
        C::Write(vec![3]),
    ] {
        unit(&mut t, c);
    }
    act(&mut t, actor(1), |h| {
        h.run_command(run(0), |h, _| {
            h.request_render();
            h.output().write_all(b"kept").unwrap();
            h.log("first");
            mark(h, 1)?;
            h.defer(|h| mark(h, 3))?;
            fail(h)
        })
        .unwrap();
        h.run_command(run(0), |_, _| panic!("skipped")).unwrap();
    });
    hook(&mut t, |h| {
        h.defer(|h| mark(h, 2)).unwrap();
    });
    let f = t.update(actor(2), result(&t, 1)).unwrap();
    assert!(f.loaded && f.render_requested);
    assert_eq!(f.value, Ok(Value::Unit));
    assert_eq!(f.output, Port::Text("kept".into()));
    assert_eq!(f.diagnostics, Port::Text("first\n".into()));
    let next = t.update(actor(2), result(&t, 2)).unwrap();
    assert_eq!(next.exchange_id, f.exchange_id + 1);
    assert_eq!(next.value, Err("SDK: once".into()));
    assert!(!next.loaded && !next.render_requested);
    assert_eq!(t.plugin().events.len(), 2);
    assert_eq!(t.driver.tasks.counts().0, 0);
    unit(&mut t, run(5));
    unit(&mut t, unsub(RunCommandResult));
    assert!(
        act(&mut t, actor(2), |h| {
            h.run_command(run(0), |_, _| Ok(())).unwrap();
        })
        .loaded
    );
    assert!(t.update(actor(1), result(&t, 5)).unwrap().value.is_ok());
    actors(
        &t,
        &[
            actor(1),
            actor(1),
            actor(1),
            actor(1),
            actor(2),
            actor(1),
            actor(2),
            actor(2),
        ],
    );
    empty(&t);
    t.verify_script().unwrap();

    let mut t = test();
    for c in [sub(Timer), arm(0), arm(0), unsub(Timer)] {
        unit(&mut t, c);
    }
    act(&mut t, actor(1), |h| {
        h.sleep(Duration::ZERO, |_| Ok(())).unwrap();
        h.defer(fail).unwrap();
    });
    assert!(t.update(actor(2), timer()).unwrap().value.is_err());
    assert_eq!(arms(&t), 1);
    assert!(t.call(Some(actor(2)), Op::Tick).unwrap().value.is_ok());
    assert_eq!(arms(&t), 2);
    assert!(t.update(actor(2), timer()).unwrap().value.is_ok());
    actors(&t, &vec![actor(1); 4]);
    empty(&t);
    t.verify_script().unwrap();

    let mut t = test();
    hook(&mut t, |h| {
        h.defer(fail).unwrap();
        h.defer(|_| Err(Error::local("λ".repeat(800)))).unwrap();
    });
    let f = t.call(Some(actor(1)), Op::Unload).unwrap();
    assert!(f.value.is_ok());
    let message = t.call(None, Op::UnloadStatus).unwrap().value.unwrap_err();
    assert!(message.starts_with("SDK: once, SDK: λ") && message.len() <= 1024);
    status(&mut t, true);
    assert!(cancel(&mut t, 1).value.is_ok());
    t.verify_script().unwrap();

    let mut t = test();
    act(&mut t, actor(1), |h| runaway(h).unwrap());
    empty(&t);
    assert!(t
        .call(Some(actor(1)), Op::Tick)
        .unwrap()
        .value
        .unwrap_err()
        .contains("limit"));
    assert!(t.call(Some(actor(1)), Op::Tick).unwrap().value.is_ok());
    t.verify_script().unwrap();

    for panic in [false, true] {
        let mut t = test();
        t.driver.wire.limits.display = 2;
        hook(&mut t, move |h| {
            h.defer(move |h| {
                assert!(!panic, "callback panic");
                h.output().write_all(b"too long").unwrap();
                Ok(())
            })
            .unwrap();
        });
        let f = t.update(actor(1), Event::InputReceived).unwrap();
        assert!(f.value.unwrap_err().contains(if panic {
            "callback panic"
        } else {
            "group budget"
        }));
        assert!(t
            .call(Some(actor(1)), Op::Tick)
            .unwrap()
            .value
            .unwrap_err()
            .contains("quarantined"));
        empty(&t);
        t.verify_script().unwrap();
    }
    let mut t = test();
    t.driver.wire.ceiling = 4;
    act(&mut t, actor(1), |h| {
        h.defer(fail).unwrap();
    });
    let f = t.call(Some(actor(1)), Op::Tick).unwrap();
    assert_eq!(f.exchange_id, 4);
    assert_eq!(f.value, Err("SDK: once".into()));
    t.verify_script().unwrap();

    let mut t = test();
    hook(&mut t, |h| {
        h.defer(|h| mark(h, 0)).unwrap();
        h.defer(|_| panic!("after broken exchange")).unwrap();
    });
    assert!(matches!(
        t.update(actor(1), Event::InputReceived),
        Err(Error::Wire(_))
    ));
    assert!(t.call(Some(actor(1)), Op::Tick).is_err());
    assert!(t.verify_script().is_err());
    assert_eq!(t.terminals().len(), 1);
}

#[test]
fn sdk_sleep_rearm_failure_settles_original_actor() {
    for legacy in [false, true] {
        let mut t = test();
        unit(&mut t, sub(Timer));
        unit(&mut t, arm(10));
        act(&mut t, actor(3), |h| {
            h.sleep_with_result(Duration::from_secs(10), |h, outcome| {
                outcome?;
                mark(h, 10)
            })
            .unwrap();
        });
        unit(&mut t, arm(2));
        let early = Rc::new(Cell::new(None));
        let handle = early.clone();
        act(&mut t, actor(1), move |h| {
            handle.set(Some(
                h.sleep(Duration::from_secs(2), |_| panic!("revoked timer"))
                    .unwrap(),
            ));
        });
        act(&mut t, actor(2), move |h| {
            let cancel = Rc::new(Cell::new(None));
            let queued = cancel.clone();
            h.sleep_with_result(Duration::from_secs(5), move |h, outcome| {
                assert_eq!(h.actor(), &actor(2));
                assert!(matches!(outcome, Err(Error::Host(reason)) if reason == "fixture refusal"));
                h.cancel(queued.get().unwrap())?;
                mark(h, 5)
            })
            .unwrap();
            cancel.set(Some(
                h.sleep_with_result(Duration::from_secs(6), |_, _| panic!("revoked outcome"))
                    .unwrap(),
            ));
            if legacy {
                h.sleep(Duration::from_secs(7), |_| panic!("legacy refusal"))
                    .unwrap();
            }
        });
        act(&mut t, actor(4), |h| {
            h.sleep_with_result(Duration::from_secs(15), |h, outcome| {
                outcome?;
                mark(h, 15)
            })
            .unwrap();
        });
        t.expect_raw(
            protocol::encode_command(arm(5)).unwrap(),
            Err("fixture refusal".into()),
        );
        unit(&mut t, C::Write(vec![5]));
        hook(&mut t, move |h| h.cancel(early.get().unwrap()).unwrap());
        let terminal = t.update(actor(1), Event::InputReceived).unwrap();
        if legacy {
            assert!(terminal.value.unwrap_err().contains("fixture refusal"));
        } else {
            assert_eq!(terminal.value, Ok(Value::Unit));
        }
        for entry in &t.commands()[3..5] {
            assert_eq!(entry.call.actor, Some(Some(actor(2))));
        }
        unit(&mut t, C::Write(vec![10]));
        unit(&mut t, arm(5));
        advance(&mut t, 10);
        assert_eq!(t.update(actor(1), timer()).unwrap().value, Ok(Value::Unit));
        assert_eq!(t.commands()[5].call.actor, Some(Some(actor(3))));
        assert_eq!(t.commands()[6].call.actor, Some(Some(actor(4))));
        unit(&mut t, C::Write(vec![15]));
        unit(&mut t, unsub(Timer));
        advance(&mut t, 5);
        assert_eq!(t.update(actor(1), timer()).unwrap().value, Ok(Value::Unit));
        assert_eq!(t.commands()[7].call.actor, Some(Some(actor(4))));
        empty(&t);
        t.verify_script().unwrap();
    }
}

#[test]
fn builtin_permission_cancellation_releases_only_the_expired_wait() {
    let marker = v1::BUILTIN_PERMISSION_CANCELLATION;
    let mut init = parent();
    init.runner = marker.into();
    let mut t = Harness::start(Guest::default(), init).unwrap();
    let released = Rc::new(Cell::new(0));
    unit(&mut t, permissions());
    unit(&mut t, permissions());
    let probe = Probe(released.clone());
    act(&mut t, actor(1), move |host| {
        host.wait_for_permissions(vec![PermissionType::ReadApplicationState], move |_, _| {
            drop(probe);
            panic!("expired permission wait ran");
        })
        .unwrap();
        host.wait_for_permissions(vec![PermissionType::ReadApplicationState], |h, result| {
            assert_eq!(result, Ok(PermissionStatus::Granted));
            mark(h, 2)
        })
        .unwrap();
    });
    t.call(None, retire(1)).unwrap();
    assert_eq!(released.get(), 0);
    t.call(Some(actor(1)), permission(token(1), Err(marker.into())))
        .unwrap();
    assert_eq!(released.get(), 1);
    assert!(t.plugin().private.is_empty());
    unit(&mut t, C::Write(vec![2]));
    t.call(
        Some(actor(1)),
        permission(token(2), Ok(PermissionStatus::Granted)),
    )
    .unwrap();
    assert_eq!(t.plugin().private.len(), 1);
    empty(&t);
    t.verify().unwrap();
}
