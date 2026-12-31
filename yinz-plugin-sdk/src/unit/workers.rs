use crate::types::units::FractionalSeconds;
use crate::{
    testing::{parent, Harness},
    types::data::PluginMessage,
    v1::{Finished, Operation as Op, Port, Value},
    PluginCommand as C, *,
};
use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

#[derive(Default)]
pub(crate) struct Parent(usize);
impl Plugin for Parent {
    fn register_workers(w: &mut Workers) -> Result<(), Error> {
        w.register("jobs", Handler::default)?;
        w.register("Jobs", || Handler {
            count: 100,
            ..Default::default()
        })
    }
    fn pane(config: &BTreeMap<String, String>) -> bool {
        config.contains_key("show")
    }
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        self.0 += 1;
        if let Err(error) = h.post_worker("jobs", "job", "payload") {
            h.log(&error.to_string());
        }
        false
    }
}

fn run(context: BTreeMap<String, String>) -> C {
    C::RunCommand(
        vec!["inert".into()],
        Default::default(),
        "/".into(),
        context,
        None,
        None,
    )
}

#[derive(Default)]
struct Handler {
    count: usize,
    saved: Option<TaskId>,
}
impl Worker for Handler {
    fn message(&mut self, name: &str, payload: &str, h: &mut Host<'_>) -> Result<Job, Error> {
        self.count += 1;
        h.request_render();
        match name {
            "job" => h.post_plugin("answer", &format!("{}:{payload}", self.count))?,
            "reject" => return Err(Error::Local("rejected".into())),
            "immediate" => {
                return h
                    .defer(|h| {
                        h.log("done");
                        Ok(())
                    })
                    .map(Job::Pending)
            },
            "panic" => panic!("worker panic"),
            "bad" => h.output().write_all(&[255]).unwrap(),
            "cancelled" => {
                let id = h.defer(|_| panic!())?;
                h.cancel(id)?;
                return Ok(Job::Pending(id));
            },
            "stale" => {
                h.defer(|_| panic!())?;
                return Ok(Job::Pending(self.saved.unwrap()));
            },
            "timer" => {
                let task = h.sleep_with_result(Duration::from_secs(1), |h, outcome| {
                    outcome?;
                    h.post_plugin("answer", "awake")
                })?;
                return Ok(Job::Pending(task));
            },
            "wait" | "fail" => {
                let fail = name == "fail";
                let id = h.run_command(run(Default::default()), move |h, _| {
                    h.log("callback");
                    if fail {
                        h.defer(|_| Err(Error::Local("nested rejection".into())))?;
                        return Err(Error::Local("deferred rejection".into()));
                    }
                    h.post_plugin("answer", "finished")
                })?;
                self.saved = Some(id);
                return Ok(Job::Pending(id));
            },
            "permission" | "independent" | "escaped" => {
                let id = h.wait_for_permissions(vec![], |h, _| {
                    h.log("private");
                    Ok(())
                })?;
                self.saved = Some(id);
                if name == "escaped" {
                    h.output().write_all(&[0; 256]).unwrap();
                }
                if name != "independent" {
                    return Ok(Job::Pending(id));
                }
            },
            _ => panic!("unexpected job"),
        }
        Ok(Job::Complete)
    }
    fn event(&mut self, event: Event, h: &mut Host<'_>) {
        h.log("event");
        match event {
            Event::InputReceived => {
                h.defer(|_| Err(Error::Local("unrelated".into()))).unwrap();
            },
            Event::Visible(false) => h.cancel(self.saved.unwrap()).unwrap(),
            _ => {},
        }
    }
}
type Test = Harness<Parent>;
fn client(id: u32) -> Actor {
    Actor {
        id,
        generation: None,
    }
}
fn init(name: &str, generation: u64) -> v1::Initialize {
    let mut i = parent();
    i.plugin.generation = generation;
    i.role = v1::Role::Worker(v1::Worker { name: name.into() });
    i
}
fn start() -> Test {
    Harness::start(Parent::default(), init("jobs", 2)).unwrap()
}
fn message(name: &str) -> Op {
    Op::Message(v1::Message {
        name: name.into(),
        payload: "payload".into(),
    })
}
fn event(e: Event) -> Op {
    Op::Event(v1::Event {
        event: protocol::encode_event(&e).unwrap(),
    })
}
fn turn(t: &mut Test, op: Op, busy: bool) -> String {
    let actor = if matches!(op, Op::Message(_)) {
        client(1)
    } else {
        client(2)
    };
    let f = t.call(Some(actor), op).unwrap();
    assert_eq!(f.value, Ok(Value::Unit));
    assert_eq!(f.busy, Some(busy));
    assert!(!f.loaded && !f.render_requested);
    let Port::Text(log) = f.diagnostics else {
        panic!()
    };
    log
}
fn unit(t: &mut Test, c: C) {
    t.expect(c, TypedReply::Unit(())).unwrap();
}
fn answer(s: &str) -> C {
    C::PostMessageToPlugin(PluginMessage::new_to_plugin("answer", s))
}
fn permission(t: &Test) -> Op {
    Op::PermissionResult(Permission {
        id: t.commands()[0].call.permission_id.clone().unwrap(),
        outcome: Ok(PermissionStatus::Granted),
    })
}
#[test]
fn worker_registration_limits() {
    let mut w = Workers::default();
    for (bad, why) in [
        (String::new(), "empty"),
        ("x".repeat(129), "128"),
        ("é".repeat(65), "128"),
    ] {
        assert!(w
            .register(&bad, Handler::default)
            .unwrap_err()
            .to_string()
            .contains(why));
    }
    w.register("a", Handler::default).unwrap();
    w.register(&"é".repeat(64), Handler::default).unwrap();
    for n in 2..16 {
        w.register(&n.to_string(), Handler::default).unwrap();
    }
    let names = w.names();
    assert_eq!(names.len(), 16);
    for (bad, why) in [("a", "duplicate"), ("extra", "16")] {
        assert!(w
            .register(bad, Handler::default)
            .unwrap_err()
            .to_string()
            .contains(why));
        assert_eq!(w.names(), names);
    }
}

#[test]
fn worker_roles_discovery_and_persistence() {
    let mut p = Harness::start(Parent::default(), parent()).unwrap();
    let mut a = start();
    let mut b = Harness::start(Parent::default(), init("Jobs", 3)).unwrap();
    assert_eq!(p.terminals(), [Finished::success(2, Value::Unit)]);
    for show in [false, true] {
        let configuration = if show {
            json!({"show":"yes"})
        } else {
            json!({})
        };
        let f = p
            .call(None, Op::Describe(v1::Configuration { configuration }))
            .unwrap();
        assert_eq!(f.value, Ok(Value::Pane(json!(show))));
        assert!(!f.loaded);
    }
    assert_eq!(
        p.call(None, Op::DescribeNames).unwrap().value,
        Ok(Value::Names(json!(["Jobs", "jobs"])))
    );
    for t in [&p, &a, &b] {
        assert!(t.commands().is_empty());
        assert_eq!(
            t.ready().capabilities,
            [
                "render",
                yinz_plugin_protocol::PROVIDER_ENVIRONMENT,
                "workers",
                "describe",
                "describe-names"
            ]
        );
    }
    for t in [&a, &b] {
        let f = &t.terminals()[0];
        assert_eq!(f.value, Ok(Value::Unit));
        assert_eq!(f.busy, Some(false));
        assert_eq!(f.worker_init.as_ref().unwrap().phase, v1::Phase::Bind);
    }
    unit(
        &mut p,
        C::PostMessageTo(PluginMessage::new_to_worker("jobs", "job", "payload")),
    );
    p.update(client(4), Event::InputReceived).unwrap();
    assert_eq!(p.commands()[0].call.actor, Some(Some(client(4))));
    assert_eq!(p.plugin().0, 1);
    for (t, n) in [(&mut a, 1), (&mut b, 101)] {
        for i in n..n + 2 {
            unit(t, answer(&format!("{i}:payload")));
            assert!(turn(t, message("job"), false).is_empty());
        }
        assert_eq!(t.plugin().0, 0);
        t.verify().unwrap();
    }
    p.verify().unwrap();
    assert!(p.call(Some(client(1)), message("job")).is_err());
    assert!(a.update(client(1), Event::InputReceived).is_err());
    b.driver.init.plugin.generation += 1;
    assert!(b
        .call(Some(client(1)), Op::Tick)
        .unwrap_err()
        .to_string()
        .contains("stale"));
    assert!(
        matches!(Harness::start(Parent::default(), init("JOBS", 4)), Err(Error::Local(e)) if e.contains("unknown worker"))
    );
}

fn expect_run(t: &mut Test) {
    unit(
        t,
        run(BTreeMap::from([(
            "yinz.sdk.request".into(),
            "yinz.sdk:2:1".into(),
        )])),
    );
}
fn completion(t: &Test) -> Op {
    let Some(C::RunCommand(_, _, _, context, ..)) = &t.commands()[0].decoded else {
        panic!()
    };
    event(Event::RunCommandResult(
        Some(0),
        vec![],
        vec![],
        context.clone(),
    ))
}
#[test]
fn worker_fifo_uses_one_task_and_original_actor() {
    let mut t = start();
    expect_run(&mut t);
    let mut queue = VecDeque::from([("wait", "first"), ("job", "second"), ("job", "third")]);
    let mut pump = |t: &mut Test| {
        while t.terminals().last().unwrap().busy == Some(false) {
            let Some((name, payload)) = queue.pop_front() else {
                break;
            };
            let op = Op::Message(v1::Message {
                name: name.into(),
                payload: payload.into(),
            });
            let f = t.call(Some(client(1)), op).unwrap();
            assert_eq!(f.value, Ok(Value::Unit));
            assert_eq!(f.diagnostics, Port::default());
            assert!(!f.render_requested);
        }
        queue.len()
    };
    assert_eq!(pump(&mut t), 2);
    assert!(turn(&mut t, event(Event::InputReceived), true).contains("unrelated"));
    assert_eq!(pump(&mut t), 2);
    assert!(turn(&mut t, Op::Tick, true).is_empty());
    assert_eq!(pump(&mut t), 2);
    let result = completion(&t);
    unit(&mut t, answer("finished"));
    assert_eq!(turn(&mut t, result, false), "event\ncallback\n");
    assert_eq!(t.commands()[1].call.actor, Some(Some(client(1))));
    assert_eq!(t.commands()[1].generation, 2);
    unit(&mut t, answer("2:second"));
    unit(&mut t, answer("3:third"));
    assert_eq!(pump(&mut t), 0);
    let delay = FractionalSeconds::new(1.0);
    unit(&mut t, C::SetTimeout(delay));
    turn(&mut t, message("timer"), true);
    turn(&mut t, event(Event::Timer(delay)), true);
    t.advance(Duration::from_secs(1)).unwrap();
    unit(&mut t, answer("awake"));
    turn(&mut t, event(Event::Timer(delay)), false);
    assert_eq!(t.commands()[5].call.actor, Some(Some(client(1))));
    assert_eq!(t.commands()[5].generation, 2);
    t.verify().unwrap();
}

#[test]
fn worker_rejections_do_not_skip_next_message() {
    let mut t = start();
    expect_run(&mut t);
    turn(&mut t, message("fail"), true);
    let result = completion(&t);
    let log = turn(&mut t, result, false);
    assert!(log.contains("deferred rejection") && log.contains("nested rejection"));
    assert_eq!(t.commands().len(), 1);
    assert_eq!(turn(&mut t, message("immediate"), false), "done\n");
    for (job, why) in [("reject", "rejected"), ("cancelled", "fresh worker task")] {
        assert!(turn(&mut t, message(job), false).contains(why));
        assert_eq!(turn(&mut t, message("immediate"), false), "done\n");
    }
    t.verify().unwrap();
}

#[test]
fn worker_private_waits_cancellation_and_independent_tasks() {
    for job in ["permission", "independent"] {
        let mut t = start();
        unit(&mut t, C::RequestPluginPermissions(vec![]));
        let busy = job == "permission";
        turn(&mut t, message(job), busy);
        if !busy {
            assert!(turn(&mut t, message("stale"), false).contains("fresh worker task"));
        }
        assert_eq!(
            turn(
                &mut t,
                event(Event::PermissionRequestResult(PermissionStatus::Granted)),
                busy
            ),
            "event\n"
        );
        let op = permission(&t);
        assert_eq!(turn(&mut t, op, false), "private\n");
        t.verify().unwrap();
    }
    let mut t = start();
    unit(&mut t, C::RequestPluginPermissions(vec![]));
    turn(&mut t, message("permission"), true);
    turn(&mut t, event(Event::Visible(false)), false);
    let op = permission(&t);
    assert!(turn(&mut t, op, false).is_empty());
    t.verify().unwrap();
}

#[test]
fn worker_post_failures_use_one_exchange() {
    let mut p = Harness::start(Parent::default(), parent()).unwrap();
    let mut t = start();
    for (reply, why) in [
        (Err("denied".into()), "denied"),
        (Ok(json!(42)), "invalid success"),
    ] {
        p.expect_raw(
            protocol::encode_command(C::PostMessageTo(PluginMessage::new_to_worker(
                "jobs", "job", "payload",
            )))
            .unwrap(),
            reply.clone(),
        );
        let f = p.update(client(1), Event::InputReceived).unwrap();
        assert!(matches!(f.diagnostics, Port::Text(log) if log.contains(why)));
        let n = t.commands().len() + 1;
        t.expect_raw(
            protocol::encode_command(answer(&format!("{n}:payload"))).unwrap(),
            reply,
        );
        assert!(turn(&mut t, message("job"), false).contains(why));
    }
    p.verify().unwrap();
    t.verify().unwrap();
}

#[test]
fn worker_busy_frame_fallback() {
    let mut t = start();
    // 256 NULs fit the display budget and the raw ceiling. JSON uses six
    // bytes per NUL, forcing a retry while a real permission wait is live.
    t.driver.wire.limits.frame = 768;
    unit(&mut t, C::RequestPluginPermissions(vec![]));
    let f = t.call(Some(client(1)), message("escaped")).unwrap();
    assert_eq!(t.terminals().len(), 2);
    assert_eq!(f.busy, Some(false));
    assert_eq!(f.output, Port::default());
    assert!(f.value.unwrap_err().contains("frame limit"));
    assert_eq!(t.driver.tasks.counts().0, 0);
    let late = t.call(Some(client(2)), permission(&t)).unwrap();
    assert!(late.value.unwrap_err().contains("quarantined"));
    assert_eq!(late.busy, Some(false));
    assert_eq!(late.diagnostics, Port::default());
    t.verify_script().unwrap();
}

#[test]
fn worker_fatal_results_are_idle() {
    for job in ["panic", "bad"] {
        let mut t = start();
        let f = t.call(Some(client(1)), message(job)).unwrap();
        assert!(f.value.is_err());
        assert_eq!(f.busy, Some(false));
        assert!(t
            .call(Some(client(1)), Op::Tick)
            .unwrap()
            .value
            .unwrap_err()
            .contains("quarantined"));
        t.verify_script().unwrap();
    }
}

#[test]
fn worker_invalid_delivery_discards_pending_job() {
    let mut t = start();
    unit(&mut t, C::RequestPluginPermissions(vec![]));
    turn(&mut t, message("permission"), true);
    let failed = t.call(Some(client(1)), message("panic")).unwrap();
    assert!(failed.value.unwrap_err().contains("already busy"));
    assert_eq!(failed.busy, Some(false));
    assert_eq!(t.driver.tasks.counts().0, 0);
    t.verify_script().unwrap();
}

#[test]
fn worker_skips_an_unknown_event_and_keeps_its_job() {
    let unknown = |event: Json| Op::Event(v1::Event { event });
    let mut t = start();
    assert!(turn(&mut t, unknown(Json::Null), false).contains("skipped the event"));
    unit(&mut t, C::RequestPluginPermissions(vec![]));
    turn(&mut t, message("permission"), true);
    let future = json!({"FutureEvent": {"id": 1}});
    assert!(turn(&mut t, unknown(future.clone()), true).contains("\"FutureEvent\""));
    assert_eq!(turn(&mut t, unknown(future), true), "");
    let action = json!({"UserAction": [{"FutureAction": 1}, 1, null, null]});
    assert_eq!(turn(&mut t, unknown(action), true), "event\n");
    let granted = permission(&t);
    assert_eq!(turn(&mut t, granted, false), "private\n");
    t.verify_script().unwrap();
}

#[test]
fn worker_capture_overflow_discards_pending_job() {
    let mut t = start();
    t.driver.wire.limits.display = 255;
    unit(&mut t, C::RequestPluginPermissions(vec![]));
    let f = t.call(Some(client(1)), message("escaped")).unwrap();
    assert!(f.value.unwrap_err().contains("group budget"));
    assert_eq!(f.busy, Some(false));
    assert_eq!(t.driver.tasks.counts().0, 0);
    t.verify_script().unwrap();
}
