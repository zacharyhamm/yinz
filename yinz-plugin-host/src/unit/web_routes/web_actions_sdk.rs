use super::*;
use anyhow::Context;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::{Duration, Instant},
};
use yinz_builtins::web_actions::{Budget, ClockSample, Fragment, Fragments, Rendered, WebActions};
use yinz_bus::web::ReplySlot;
use yinz_plugin_sdk::{
    protocol,
    testing::{parent, Harness},
    types::{data::EventType, units::FractionalSeconds},
    v1, Actor, Capabilities, Event, Host, Plugin, PluginCommand as C, TypedReply,
};
use yinz_types::{
    agent::control::{AgentOutcome, AgentResponse, TerminalFrame},
    data::PermissionType,
    web::WebReply,
};

type Decoded = Result<Value, WebResponse>;

struct Guest {
    actions: WebActions,
    admissions: Rc<RefCell<BTreeMap<u64, Decoded>>>,
}
impl Plugin for Guest {
    const CAPABILITIES: Capabilities = Capabilities {
        web: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        host.command(C::Subscribe([EventType::CustomMessage].into()))
            .unwrap();
    }

    fn web(&mut self, request: Value, host: &mut Host<'_>) {
        let id = request["id"].as_u64().unwrap();
        let deadline = request["deadline_ms"].as_i64().unwrap();
        let operation = self.admissions.borrow_mut().remove(&id).unwrap();
        self.actions.web(id, deadline, operation, host);
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if let Event::CustomMessage(name, payload) = &event
            && let "abandon-http" | "cancel-view" = name.as_str()
        {
            self.actions
                .cancel(payload.parse().unwrap(), name == "abandon-http", host);
        } else {
            self.actions.update(event, host);
        }
        false
    }

    fn retire_client(&mut self, actor: Actor) {
        self.actions.retire_client(&actor);
    }

    fn unload(&mut self, host: &mut Host<'_>) {
        self.actions.unload(host);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RenderCall {
    Decorate(bool),
    Row(bool),
    Header(bool),
    Budget { remaining: usize, plain: bool },
    Screen(String),
}

struct Renderer {
    calls: Rc<RefCell<Vec<RenderCall>>>,
    list_copies: Option<usize>,
}

impl Fragments for Renderer {
    fn decorate_list(&self, mut rows: Value) -> anyhow::Result<Value> {
        let rows = rows.as_array_mut().context("fixture rows")?;
        self.calls.borrow_mut().push(RenderCall::Decorate(
            rows[0].get("pane_annotations").is_some(),
        ));
        if let Some(copies) = self.list_copies {
            rows.resize(copies, rows[0].clone());
            return Ok(json!(rows));
        }
        if rows[0].get("pane_annotations").is_none() {
            rows[0]["pane_annotations"] = json!({"build.state":"green"});
        }
        let mut clone = rows[0].clone();
        clone["original"] = rows[0].clone();
        rows.push(clone);
        Ok(json!(rows))
    }

    fn render(&self, part: Fragment<'_>) -> anyhow::Result<Rendered> {
        let mut calls = self.calls.borrow_mut();
        let mut used_markdown = false;
        let html = match part {
            Fragment::Row(row) => {
                let has_metadata = row.get("pane_annotations").is_some();
                calls.push(RenderCall::Row(has_metadata));
                if has_metadata {
                    "<row metadata>"
                } else {
                    "<row>"
                }
                .to_owned()
            },
            Fragment::Header { live, .. } => {
                calls.push(RenderCall::Header(live.get("pane_annotations").is_some()));
                "<header>".into()
            },
            Fragment::Details(_) => "<details>".into(),
            Fragment::Screen(text) => {
                calls.push(RenderCall::Screen(text.into()));
                "<screen>".into()
            },
            Fragment::Reader(value, budget) | Fragment::Event(value, budget) => {
                let Budget {
                    remaining,
                    force_plain,
                } = budget;
                calls.push(RenderCall::Budget {
                    remaining,
                    plain: force_plain,
                });
                let (rich, plain) =
                    if let Some(options) = value.get("markdown").and_then(Value::as_object) {
                        (
                            options["rich"].as_str().unwrap(),
                            options["plain"].as_str().unwrap(),
                        )
                    } else {
                        (
                            value["rich"].as_str().unwrap(),
                            value["plain"].as_str().unwrap(),
                        )
                    };
                used_markdown = !force_plain && rich != plain;
                if force_plain { plain } else { rich }.into()
            },
        };
        Ok(Rendered {
            html,
            used_markdown,
        })
    }
}

fn actor(id: u32) -> Actor {
    Actor {
        id,
        generation: None,
    }
}

fn attached(generation: &str) -> Actor {
    Actor {
        id: 2,
        generation: Some(generation.to_owned()),
    }
}

fn timer_cmd(seconds: f64) -> C {
    C::SetTimeout(FractionalSeconds::new(seconds))
}

fn http(id: u64, response: WebResponse) -> C {
    C::HttpRespond {
        request_id: id,
        response: json!({"status":response.status,"headers":response.headers,"body":response.body})
            .to_string(),
    }
}

fn success(payload: Value) -> WebResponse {
    WebResponse {
        status: 200,
        headers: [
            ("cache-control".into(), "no-store".into()),
            (
                "content-type".into(),
                "application/json; charset=utf-8".into(),
            ),
        ]
        .into(),
        body: payload.to_string(),
    }
}

fn reply(view: &str, result: Value) -> Event {
    Event::CustomMessage(
        "agent-view-response".into(),
        json!({"id":view,"reply":result}).to_string(),
    )
}

struct Fixture {
    sdk: Harness<Guest>,
    clock: Rc<Cell<ClockSample>>,
    owns_read: bool,
    owns_input: Rc<Cell<bool>>,
    input_checks: Rc<Cell<usize>>,
    render_calls: Rc<RefCell<Vec<RenderCall>>>,
    serial: u64,
    keys: Vec<String>,
}

impl Fixture {
    fn new(annotations: bool) -> Self {
        Self::with_list_copies(annotations, None)
    }

    fn with_list_copies(annotations: bool, list_copies: Option<usize>) -> Self {
        let clock = Rc::new(Cell::new(ClockSample {
            epoch_ms: 0,
            monotonic: Instant::now(),
        }));
        let sample = clock.clone();
        let owns_input = Rc::new(Cell::new(true));
        let input = owns_input.clone();
        let input_checks = Rc::new(Cell::new(0));
        let checks = input_checks.clone();
        let render_calls = Rc::default();
        let actions = WebActions::new(
            move || sample.get(),
            Renderer {
                calls: Rc::clone(&render_calls),
                list_copies,
            },
            move || {
                checks.set(checks.get() + 1);
                input.get()
            },
        );
        let guest = Guest {
            actions,
            admissions: Rc::default(),
        };
        let mut sdk = Harness::start(guest, parent()).unwrap();
        sdk.expect(
            C::Subscribe([EventType::CustomMessage].into()),
            TypedReply::Unit(()),
        )
        .unwrap();
        assert_eq!(
            sdk.load(actor(1), Default::default(), false).unwrap().value,
            Ok(v1::Value::Unit)
        );
        Self {
            sdk,
            clock,
            owns_read: true,
            owns_input,
            input_checks,
            render_calls,
            serial: 0,
            keys: if annotations {
                vec!["build.state".into()]
            } else {
                vec![]
            },
        }
    }

    fn unit(&mut self, command: C) {
        self.sdk.expect(command, TypedReply::Unit(())).unwrap();
    }

    fn fail_command(&mut self, command: C) {
        self.sdk.expect_raw(
            protocol::encode_command(command).unwrap(),
            Err("private refusal".into()),
        );
    }

    fn subscribe_timer(&mut self) {
        self.unit(C::Subscribe([EventType::Timer].into()));
    }

    fn unsubscribe_timer(&mut self) {
        self.unit(C::Unsubscribe([EventType::Timer].into()));
    }

    fn advance(&mut self, epoch_ms: i64, elapsed: u64) {
        let mut sample = self.clock.get();
        sample.epoch_ms = epoch_ms;
        sample.monotonic += Duration::from_secs(elapsed);
        self.clock.set(sample);
        self.sdk.advance(Duration::from_secs(elapsed)).unwrap();
    }

    fn expect_view(&mut self, op: Value, accepted: bool) -> String {
        self.serial += 1;
        let view = format!("web:1:{}", self.serial);
        let command = C::AgentView {
            id: view.clone(),
            request: op.to_string(),
        };
        if accepted {
            self.unit(command);
        } else {
            self.fail_command(command);
        }
        view
    }

    fn web(&mut self, actor: Actor, request: &WebRequest) {
        let decoded = decode(request, &self.keys, self.owns_read);
        let guest_request = guest_request(request, None, &ServerSession::Fixed("test".into()));
        assert!(self
            .sdk
            .plugin()
            .admissions
            .borrow_mut()
            .insert(request.id, decoded)
            .is_none());
        self.call(
            Some(actor),
            v1::Operation::Web(v1::Web {
                request: guest_request,
            }),
        );
        assert!(self.sdk.plugin().admissions.borrow().is_empty());
    }

    fn call(&mut self, actor: Option<Actor>, operation: v1::Operation) {
        let terminal = self.sdk.call(actor, operation).unwrap();
        assert_eq!(terminal.value, Ok(v1::Value::Unit), "{terminal:?}");
    }

    fn admit(&mut self, actor: Actor, request: &WebRequest, arm: Option<f64>) -> String {
        if let Some(seconds) = arm {
            self.unit(timer_cmd(seconds));
        }
        let view = self.expect_view(decode(request, &self.keys, self.owns_read).unwrap(), true);
        self.web(actor, request);
        view
    }

    fn admit_reference(&mut self, request: &WebRequest, expected: Value) -> String {
        self.subscribe_timer();
        let view = self.admit(actor(2), request, Some(40.0));
        let Some(C::AgentView { request, .. }) = &self.sdk.commands().last().unwrap().decoded
        else {
            panic!("expected an AgentView");
        };
        assert_eq!(serde_json::from_str::<Value>(request).unwrap(), expected);
        view
    }

    fn update(&mut self, actor: Actor, event: Event) {
        let terminal = self.sdk.update(actor, event).unwrap();
        assert_eq!(terminal.value, Ok(v1::Value::Unit), "{terminal:?}");
    }

    fn respond(&mut self, actor: Actor, id: u64, view: &str, result: Value, expected: WebResponse) {
        let index = self.sdk.commands().len();
        self.unit(http(id, expected));
        self.unsubscribe_timer();
        self.update(actor.clone(), reply(view, result.clone()));
        let command = self
            .sdk
            .commands()
            .get(index)
            .expect("correlated reply must send HttpRespond");
        assert_eq!(command.call.actor, Some(Some(actor.clone())));
        self.update(actor, reply(view, result));
    }

    fn retire(&mut self, actor: Actor) {
        self.call(
            None,
            v1::Operation::RetireClient(v1::Retire { client: actor }),
        );
    }

    fn verify(&self) {
        self.sdk.verify().unwrap()
    }
}

#[test]
fn all_validated_actions_and_admission_errors() {
    let mut fx = Fixture::new(true);
    let mut steel = Steel::new(true);
    for (mut request, op, _) in standard_routes() {
        request.id = fx.serial + 1;
        let (steel_id, operation) = steel.view(&request);
        assert_eq!(operation["op"], op);
        let view = fx.admit_reference(&request, operation);
        let origin = actor(2);
        fx.web(origin.clone(), &request);
        let native = json!({"error":{"code":"not_found","message":"fixture target"}});
        assert_eq!(steel.reply(steel_id, native.clone()).0, 404);
        fx.respond(
            origin,
            request.id,
            &view,
            native,
            response(404, "not_found", Some("fixture target")),
        );
    }

    let mut head = get(
        "/api/history",
        &[
            ("run", "r"),
            ("before", r#"{"created_at_ms":null,"revision":3}"#),
            ("worker", "main"),
        ],
    );
    head.id = 100;
    head.method = WebMethod::Head;
    let (steel_id, expected) = steel.view(&head);
    let view = fx.admit_reference(&head, expected);
    let native = json!({"ok":{"live":null,"header":{"details":null},"events":[],"before":{"revision":2},"more":true}});
    let mut enriched = native["ok"].clone();
    enriched["header_html"] = "<header>".into();
    enriched["details_html"] = "<details>".into();
    fx.respond(actor(2), head.id, &view, native.clone(), success(enriched));
    assert_eq!(steel.reply(steel_id, native).0, 200);

    for (index, (mut request, code, status, message)) in [
        (
            get("/api/history", &[("run", "a"), ("run", "b")]),
            "invalid",
            400,
            Some("duplicate parameter"),
        ),
        (
            get("/api/agents", &[("pane_annotation_keys", "forged")]),
            "invalid",
            400,
            Some("unknown parameter"),
        ),
        (
            raw("/api/agent/prompt", " ".repeat(MAX_REQUEST_BODY + 1)),
            "bad_json",
            400,
            None,
        ),
        (get("/api/agent/term", &[]), "method_not_allowed", 405, None),
        (get("/api/Agents", &[]), "not_found", 404, None),
    ]
    .into_iter()
    .enumerate()
    {
        request.id = 200 + index as u64;
        fx.unit(http(request.id, response(status, code, message)));
        fx.web(actor(1), &request);
        fx.web(actor(1), &request);
    }
    fx.verify();
}

#[test]
fn initial_timer_refusals_keep_steel_error_parity() {
    let mut request = post("/api/agent/focus", json!({"agent":agent()}));
    for (deadline, timer_refusal, status, code, message) in [
        (45_000, None, 500, "internal", None),
        (
            45_000,
            Some((40.0, 2)),
            502,
            "failed",
            Some("Agent view failed"),
        ),
        (40_000, Some((40.0, 1)), 500, "internal", None),
        (5_000, Some((5.0, 1)), 500, "internal", None),
    ] {
        request.deadline_ms = deadline;
        let mut steel = Steel::new(false);
        let mut fx = Fixture::new(false);
        if let Some((delay, refusal)) = timer_refusal {
            steel.refuse_timer.store(refusal, Ordering::SeqCst);
            fx.subscribe_timer();
            fx.fail_command(timer_cmd(delay));
        } else {
            steel
                .refuse_timer_subscription
                .store(true, Ordering::SeqCst);
            fx.fail_command(C::Subscribe([EventType::Timer].into()));
        }
        let commands = steel.send(&request);
        check_error(&steel.response(commands), status, code, message, false);

        fx.unit(http(request.id, response(status, code, message)));
        // A refused subscription is reconciled on the replay turn.
        fx.unsubscribe_timer();
        fx.web(actor(1), &request);
        fx.web(actor(1), &request);
        fx.verify();
    }
}

#[test]
fn command_refusals_and_correlated_reply_errors() {
    let mut fx = Fixture::new(false);
    let mut request = post("/api/agent/focus", json!({"agent":agent()}));
    request.deadline_ms = 45_000;
    request.id = 1;
    fx.subscribe_timer();
    fx.unit(timer_cmd(40.0));
    fx.expect_view(decode(&request, &[], true).unwrap(), false);
    fx.unit(http(1, agent_error("focus", ViewFailure::Sdk)));
    fx.unsubscribe_timer();
    fx.web(actor(1), &request);
    fx.web(actor(1), &request);

    for (index, (result, code, status, message)) in [
        (json!(null), "failed", 502, "Agent view failed"),
        (
            json!({"ok":true,"extra":0}),
            "failed",
            502,
            "Agent view failed",
        ),
        (
            json!({"error":{"code":"invalid","message":0}}),
            "failed",
            502,
            "Agent view failed",
        ),
        (
            json!({"error":{"code":"unavailable","message":"native"}}),
            "unavailable",
            409,
            "native",
        ),
        (
            json!({"error":{"code":"paused","message":"native"}}),
            "paused",
            503,
            "native",
        ),
        (
            json!({"error":{"code":"launch_unknown","message":"native"}}),
            "launch_unknown",
            503,
            "native",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        request.id = 2 + index as u64;
        fx.subscribe_timer();
        let view = fx.admit(actor(2), &request, Some(40.0));
        fx.update(
            actor(2),
            Event::CustomMessage("agent-view-response".into(), "{".into()),
        );
        fx.update(
            actor(2),
            Event::CustomMessage("unknown".into(), json!({"id":view}).to_string()),
        );
        fx.update(actor(3), reply(&view, json!({"ok":true})));
        fx.respond(
            actor(2),
            request.id,
            &view,
            result,
            response(status, code, Some(message)),
        );
    }
    request.id += 1;
    fx.subscribe_timer();
    let view = fx.admit(actor(2), &request, Some(40.0));
    let long = "💡".repeat(2100);
    fx.respond(
        actor(2),
        request.id,
        &view,
        json!({"error":{"code":"failed","message":long}}),
        response(502, "failed", Some(&"💡".repeat(2000))),
    );
    fx.verify();
}

#[test]
fn recoverable_rearm_succeeds_as_a_web_turn_and_preserves_armed_wait() {
    let mut fx = Fixture::new(false);
    let mut request = get("/api/prompts", &[]);
    fx.subscribe_timer();
    let survivor = fx.admit(actor(1), &request, Some(40.0));

    let old = attached(TOKEN);
    let replacement = attached("8351204b-a0ad-4528-a655-06297802cdba");
    request.id = 1;
    request.deadline_ms = 5_000;
    let retired = fx.admit(old.clone(), &request, Some(5.0));
    request.id = 2;
    request.deadline_ms = 10_000;
    let failed = fx.admit(replacement.clone(), &request, None);
    fx.retire(old.clone());
    // Re-run on a Web turn with an active duplicate. Only the unarmed wait
    // relies on the refused registration, and the old attachment is fenced.
    request.id = 0;
    fx.fail_command(timer_cmd(10.0));
    fx.unit(http(2, internal()));
    let offset = fx.sdk.commands().len();
    fx.web(actor(1), &request);
    assert!(fx.sdk.commands()[offset..]
        .iter()
        .all(|command| command.call.actor == Some(Some(replacement.clone()))));
    fx.update(old, reply(&retired, json!({"ok":null})));
    fx.update(replacement.clone(), reply(&failed, json!({"ok":true})));
    let values = json!([1, true, null]);
    fx.respond(
        actor(1),
        0,
        &survivor,
        json!({"ok":values}),
        success(values),
    );
    fx.advance(45_000, 45);
    fx.update(replacement, Event::Timer(FractionalSeconds::new(5.0)));
    fx.verify();
}

#[test]
fn recoverable_rearm_preserves_later_agents_refresh() {
    let mut fx = Fixture::with_list_copies(false, Some(1));
    let mut request = get("/api/prompts", &[]);
    request.deadline_ms = 10_000;
    fx.subscribe_timer();
    fx.admit(actor(1), &request, Some(10.0));
    request.id = 1;
    request.deadline_ms = 2_000;
    let early = fx.admit(actor(2), &request, Some(2.0));
    request.id = 2;
    request.deadline_ms = 5_000;
    let failed = fx.admit(actor(3), &request, None);
    let mut agents = get("/api/agents", &[]);
    agents.id = 3;
    agents.deadline_ms = 15_000;
    let origin = attached(TOKEN);
    let refresh = fx.admit(origin.clone(), &agents, None);

    fx.unit(http(1, success(json!(null))));
    fx.fail_command(timer_cmd(5.0));
    fx.unit(http(2, internal()));
    fx.update(actor(2), reply(&early, json!({"ok":null})));
    fx.update(actor(3), reply(&failed, json!({"ok":true})));

    fx.advance(10_000, 10);
    fx.unit(timer_cmd(5.0));
    fx.update(actor(1), Event::Timer(FractionalSeconds::new(10.0)));
    assert_eq!(
        fx.sdk.commands().last().unwrap().call.actor,
        Some(Some(origin.clone()))
    );

    let row = json!({"id":"a","badge":"ready"});
    fx.respond(
        origin,
        agents.id,
        &refresh,
        json!({"ok":{"agents":[row],"count":1,"next":"opaque"}}),
        success(
            json!({"agents":[{"id":"a","badge":"ready","html":"<row>"}],"count":1,"next":"opaque"}),
        ),
    );
    fx.verify();
}

#[test]
fn expiry_wins_without_timer_and_http_wins_ties() {
    let focus = || post("/api/agent/focus", json!({"agent":agent()}));
    for (deadline, epoch, elapsed, returns_503, timer_first) in [
        (5_000, 5_000, 0, false, false),
        (5_000, -500, 5, false, false),
        (40_000, -500, 40, false, false),
        (40_000, 40_000, 40, false, true),
        (45_000, 40_000, 40, true, false),
        (45_000, 40_000, 40, true, true),
    ] {
        let mut fx = Fixture::new(false);
        let mut request = focus();
        request.deadline_ms = deadline;
        fx.subscribe_timer();
        let delay = (deadline as f64 / 1000.0).min(40.0);
        let view = fx.admit(actor(2), &request, Some(delay));
        fx.advance(epoch, elapsed);
        if returns_503 {
            fx.unit(http(
                request.id,
                response(503, "unavailable", Some("Agent view timed out")),
            ));
        }
        fx.unsubscribe_timer();
        if timer_first {
            fx.update(actor(1), Event::Timer(FractionalSeconds::new(delay)));
        }
        fx.update(actor(2), reply(&view, json!({"ok":{"focused":true}})));
        fx.update(actor(1), Event::Timer(FractionalSeconds::new(delay)));
        fx.web(actor(2), &request);
        fx.verify();
    }
    let mut fx = Fixture::new(false);
    let mut expired = focus();
    expired.deadline_ms = 0;
    fx.web(actor(2), &expired);
    expired.deadline_ms = 90_000;
    fx.web(actor(2), &expired);
    expired.id = 1;
    fx.subscribe_timer();
    let view = fx.admit(actor(2), &expired, Some(40.0));
    fx.unit(http(
        1,
        response(503, "unavailable", Some("Agent view was cancelled")),
    ));
    fx.unsubscribe_timer();
    fx.update(
        actor(2),
        Event::CustomMessage("cancel-view".into(), "1".into()),
    );
    fx.update(actor(2), reply(&view, json!({"ok":true})));
    fx.verify();
}

#[test]
fn active_limit_and_unload_release_every_wait() {
    let mut fx = Fixture::new(false);
    fx.subscribe_timer();
    let mut request = get("/api/prompts", &[]);
    for id in 0..64 {
        request.id = id;
        fx.admit(actor(2), &request, (id == 0).then_some(40.0));
    }
    for id in 64..(64 + 1025) {
        request.id = id;
        fx.unit(http(id, response(503, "busy", None)));
        fx.web(actor(2), &request);
        fx.web(actor(2), &request);
    }
    // The first busy ID aged out of the 1024-entry replay window.
    request.id = 64;
    fx.unit(http(64, response(503, "busy", None)));
    fx.web(actor(2), &request);
    fx.unsubscribe_timer();
    fx.call(Some(actor(2)), v1::Operation::Unload);
    fx.advance(90_000, 90);
    fx.update(actor(2), Event::Timer(FractionalSeconds::new(40.0)));
    fx.update(actor(2), reply("web:1:1", json!({"ok":null})));
    fx.verify();
}

#[test]
fn terminal_stream_reselects_input_and_fences_canceled_deliveries() {
    let mut fx = Fixture::new(false);
    let mut request = post(
        "/api/agent/term/stream",
        json!({"agent":agent(),"after":"frame-cookie"}),
    );
    fx.owns_read = false;
    fx.unit(http(0, response(403, "stream_refused", None)));
    fx.web(actor(1), &request);
    fx.owns_read = true;
    let frame = TerminalFrame {
        cols: 80,
        rows: 24,
        cursor: "next".into(),
        snapshot: true,
        snapshot_continues: false,
        supports_kitty_keyboard_protocol: true,
        data: "G1tI4piD".into(),
    };
    let native = json!({"response": AgentResponse {
        terminal: Some(frame.clone()),
        ..AgentResponse::new(AgentOutcome::Ok)
    }});
    let old = attached(TOKEN);
    let replacement = attached("8351204b-a0ad-4528-a655-06297802cdba");
    for (id, cancellation) in [(1, "abandon-http"), (2, "retire"), (3, "expiry")] {
        request.id = id;
        request.deadline_ms = fx.clock.get().epoch_ms + 5000;
        fx.subscribe_timer();
        let view = fx.admit(old.clone(), &request, Some(5.0));
        fx.unsubscribe_timer();
        match cancellation {
            "abandon-http" => fx.update(
                old.clone(),
                Event::CustomMessage(cancellation.into(), id.to_string()),
            ),
            "retire" => fx.retire(old.clone()),
            "expiry" => fx.advance(request.deadline_ms, 0),
            _ => unreachable!(),
        }
        fx.update(replacement.clone(), reply(&view, json!({"ok":native})));
        fx.update(old.clone(), reply(&view, json!({"ok":native})));
        fx.web(old.clone(), &request);
    }
    assert_eq!(fx.input_checks.get(), 0);
    assert!(fx.render_calls.borrow().is_empty());

    let mut env = crate::test_env::test_env();
    *env.permissions.lock().unwrap() = Some([PermissionType::RunCommands].into());
    env.web.set_target(Some(env.plugin_id));
    env.web
        .register(env.plugin_id, 1, env.web_pending.clone(), Arc::default());
    for (id, allow, drop_receiver) in [(4, true, false), (5, false, false), (6, true, true)] {
        request.id = id;
        request.deadline_ms = fx.clock.get().epoch_ms + 90_000;
        let (slot, receiver) = ReplySlot::new();
        env.web.admit(env.plugin_id, 1, id, slot.clone()).unwrap();
        fx.owns_input.set(true);
        fx.subscribe_timer();
        let view = fx.admit(replacement.clone(), &request, Some(40.0));
        fx.owns_input.set(allow);
        let mut receiver = Some(receiver);
        if drop_receiver {
            drop(receiver.take());
            assert!(slot.is_closed());
        }
        let offset = fx.sdk.commands().len();
        let mut expected = native.clone();
        expected["input"] = allow.into();
        fx.respond(
            replacement.clone(),
            id,
            &view,
            json!({"ok":native}),
            success(expected),
        );
        let command = fx.sdk.commands()[offset].decoded.clone().unwrap();
        let ack = crate::yinz_exports::run_plugin_command(&mut env, command).unwrap();
        assert!(matches!(
            ack,
            crate::response::DecodedResponse::Json(Value::Null)
        ));
        assert!(env.web_pending.lock().unwrap().is_empty());
        assert!(slot.is_closed());
        if let Some(mut receiver) = receiver {
            let WebReply::Response(delivered) = receiver.try_recv().unwrap() else {
                panic!("expected a validated response");
            };
            assert_eq!(delivered.status, 200);
            let answer: Value = serde_json::from_str(&delivered.body).unwrap();
            let response: AgentResponse =
                serde_json::from_value(answer["response"].clone()).unwrap();
            assert_eq!(response.outcome, AgentOutcome::Ok);
            assert_eq!(response.terminal, Some(frame.clone()));
            assert_eq!(answer["input"], json!(allow));
        }
    }
    assert_eq!(fx.input_checks.get(), 3);
    fx.verify();
}

#[test]
fn opted_in_list_checks_public_traversal_before_rendering() {
    let request = get("/api/agents", &[]);
    let public = json!({"id":"a","badge":"ready","link":"/agent/a"});
    let mut annotated = public.clone();
    annotated["pane_annotations"] = json!({"build.state":"green"});
    // Each clean row takes ten Steel bridge visits before rendering.
    for (copies, fits) in [(7_600, true), (10_000, false)] {
        let mut fx = Fixture::with_list_copies(true, Some(copies));
        let origin = actor(2);
        fx.subscribe_timer();
        let view = fx.admit(origin.clone(), &request, Some(40.0));
        let expected = if fits {
            let mut rendered = public.clone();
            rendered["html"] = "<row>".into();
            success(json!({"agents":vec![rendered; copies],"count":1}))
        } else {
            internal()
        };
        fx.respond(
            origin,
            request.id,
            &view,
            json!({"ok":{"agents":[annotated],"count":1}}),
            expected,
        );
        let calls = fx.render_calls.borrow();
        assert_eq!(calls[0], RenderCall::Decorate(true));
        assert_eq!(calls.len(), 1 + if fits { copies } else { 0 });
        assert!(calls[1..]
            .iter()
            .all(|call| *call == RenderCall::Row(false)));
        fx.verify();
    }
}

#[test]
fn projection_preserves_public_rows_and_private_header_context() {
    let row = json!({"id":"a","badge":"ready","link":"/agent/a","pane_annotations":{"build.state":"green"}});
    for opted_in in [false, true] {
        let mut fx = Fixture::new(opted_in);
        let origin = actor(2);
        let mut request = get("/api/agents", &[]);
        fx.subscribe_timer();
        let view = fx.admit(origin.clone(), &request, Some(40.0));
        let mut native = row.clone();
        if !opted_in {
            native.as_object_mut().unwrap().remove("pane_annotations");
        }
        let payload = json!({"agents":[native],"count":1,"next":"opaque"});
        let mut public = row.clone();
        if opted_in {
            public.as_object_mut().unwrap().remove("pane_annotations");
        }
        let mut duplicate = public.clone();
        duplicate["original"] = public.clone();
        let html = if opted_in { "<row>" } else { "<row metadata>" };
        public["html"] = html.into();
        duplicate["html"] = html.into();
        fx.respond(
            origin.clone(),
            request.id,
            &view,
            json!({"ok":payload}),
            success(json!({"agents":[public,duplicate],"count":1,"next":"opaque"})),
        );
        assert_eq!(
            *fx.render_calls.borrow(),
            [
                RenderCall::Decorate(opted_in),
                RenderCall::Row(!opted_in),
                RenderCall::Row(!opted_in)
            ]
        );

        for path in ["/api/history", "/api/hit"] {
            let projection = opted_in && path == "/api/history";
            request = get(path, &[("run", "r")]);
            if path == "/api/hit" {
                request.query.push(("revision".into(), "1".into()));
            }
            request.id = fx.serial + 1;
            let mut live = row.clone();
            if projection {
                live["pane_annotations"]["private"] = "x".repeat(4 * 1024 * 1024).into();
            }
            let payload = json!({"live":live,"header":{"details":{"permission":null}},"events":[],
                "before":{"created_at_ms":null,"revision":7},"selection":{"question":null}});
            let mut public = payload.clone();
            if projection {
                public["live"]
                    .as_object_mut()
                    .unwrap()
                    .remove("pane_annotations");
            }
            public["header_html"] = "<header>".into();
            public["details_html"] = "<details>".into();
            fx.subscribe_timer();
            let view = fx.admit(origin.clone(), &request, Some(40.0));
            fx.respond(
                origin.clone(),
                request.id,
                &view,
                json!({"ok":payload}),
                success(public),
            );
            assert_eq!(
                fx.render_calls.borrow().last(),
                Some(&RenderCall::Header(true))
            );
        }
        fx.verify();
    }
}

#[test]
fn fitting_counts_escaped_bytes_and_revisits_earlier_markdown() {
    let mut fx = Fixture::new(false);
    let origin = actor(2);
    let mut request = get("/api/history", &[("run", "r")]);
    let rich = "é\"\\\n".repeat(10);
    let first = json!({"revision":3,"rich":rich,"plain":"<pre>✓</pre>","raw":{"question":null}});
    let second = json!({"revision":4,"rich":"x".repeat(35),"plain":"x".repeat(35),"raw":{"permission":"keep"}});
    let mut payload = json!({"live":null,"header":{"details":null},"events":[first,second],"next":"cursor","padding":""});
    let mut expected = payload.clone();
    expected["header_html"] = "<header>".into();
    expected["details_html"] = "<details>".into();
    expected["events"][0]["html"] = "".into();
    expected["events"][1]["html"] = "".into();
    let rich_bytes = Value::String(rich).to_string().len() - 2;
    let max = yinz_types::web::MAX_RESPONSE_BODY;
    let available = rich_bytes + 5;
    let padding = "p".repeat(max - expected.to_string().len() - available);
    payload["padding"] = json!(padding);
    expected["padding"] = json!(padding);
    expected["events"][0]["html"] = first["plain"].clone();
    expected["events"][1]["html"] = second["plain"].clone();
    fx.subscribe_timer();
    let view = fx.admit(origin.clone(), &request, Some(40.0));
    fx.respond(
        origin.clone(),
        request.id,
        &view,
        json!({"ok":payload}),
        success(expected),
    );
    assert_eq!(
        *fx.render_calls.borrow(),
        [
            RenderCall::Header(false),
            RenderCall::Budget {
                remaining: available,
                plain: false
            },
            RenderCall::Budget {
                remaining: 5,
                plain: false
            },
            RenderCall::Budget {
                remaining: 0,
                plain: true
            },
        ]
    );

    for (index, path) in ["/api/event", "/api/tools", "/api/tools"]
        .into_iter()
        .enumerate()
    {
        request = if path == "/api/event" {
            get(path, &[("run", "r"), ("revision", "2")])
        } else {
            get(path, &[("run", "r"), ("revisions", "2,1")])
        };
        request.id = index as u64 + 1;
        let mut payload = json!({"header":{"title":"fixture"},"markdown":{"rich":"é\"".repeat(100),"plain":"✓"}, "tool":null,
            "page":{"events":[{"raw":"\u{1b}","html":"<already rendered>"}],"more":true,"padding":""}});
        let mut skeleton = payload.clone();
        skeleton["html"] = "".into();
        let remaining = if index == 2 { 2 } else { 10 };
        payload["page"]["padding"] = "p"
            .repeat(max - skeleton.to_string().len() - remaining)
            .into();
        fx.subscribe_timer();
        let view = fx.admit(origin.clone(), &request, Some(40.0));
        let mut expected = payload.clone();
        expected["html"] = "✓".into();
        let expected = if index == 2 {
            internal()
        } else {
            success(expected)
        };
        fx.respond(
            origin.clone(),
            request.id,
            &view,
            json!({"ok":payload}),
            expected,
        );
        assert_eq!(
            fx.render_calls.borrow()[fx.render_calls.borrow().len() - 2..],
            [
                RenderCall::Budget {
                    remaining,
                    plain: false
                },
                RenderCall::Budget {
                    remaining: 0,
                    plain: true
                },
            ]
        );
    }
    fx.verify();
}

#[test]
fn success_keeps_native_objects_and_raw_terminal_input() {
    let mut fx = Fixture::new(false);
    let origin = actor(2);
    for (index, (mut request, expected_op, payload)) in [
        (post("/api/file", json!({"run":"r","path":"src/lib.rs"})), "file", json!({"content":"fn main() {}","path":"src/lib.rs","truncated":false})),
        (post("/api/agent/term/input", json!({"agent":agent(),"data":{"mouse":"G1s8MDsxOzJN"}})), "terminal_input", json!({"response":{"outcome":"accepted","bytes":9}})),
        (post("/api/agent/term/input", json!({"agent":agent(),"data":{"bare_key":"Enter","key_modifiers":[]}})), "terminal_input", json!({"response":{"outcome":"rejected","reason":"changed"}})),
        (post("/api/agent/term/input", json!({"agent":agent(),"data":"AP8="})), "terminal_input", json!({"response":{"outcome":"accepted"}})),
        (post("/api/agent/focus", json!({"agent":agent()})), "focus", json!({"pane_id":"terminal_2"})),
        (post("/api/agent/screen", json!({"agent":agent()})), "screen", json!({"response":{"output":null,"cursor":"next"}})),
        (post("/api/agent/launch-status", json!({"agent":agent(),"submission_id":format!("{TOKEN}.id")})), "launch_status",
            json!({"response":{"outcome":"accepted","receipt":{"agent":agent(),"launch_id":TOKEN}}})),
        (post("/api/agent/submission-status", json!({"agent":agent(),"submission_id":"retry"})), "submission_status",
            json!({"response":{"outcome":"accepted","receipt":{"submission_id":"retry","launch_id":TOKEN}}})),
    ].into_iter().enumerate() {
        request.id = index as u64;
        let mut steel = Steel::new(false);
        let (_, expected) = steel.view(&request);
        assert_eq!(expected["op"], expected_op);
        let view = fx.admit_reference(&request, expected);
        let mut output = payload.clone();
        match expected_op {
            "focus" => output = json!({"ok":payload}),
            "screen" => output["html"] = "<screen>".into(),
            _ => (),
        }
        fx.respond(origin.clone(), request.id, &view, json!({"ok":payload}), success(output));
    }
    assert_eq!(
        *fx.render_calls.borrow(),
        [RenderCall::Screen(String::new())]
    );
    fx.verify();
}

#[test]
fn replies_can_complete_out_of_order_under_their_exact_actor() {
    let mut fx = Fixture::new(false);
    let mut request = get("/api/prompts", &[]);
    fx.subscribe_timer();
    let first = attached(TOKEN);
    let second = attached("8351204b-a0ad-4528-a655-06297802cdba");
    let first_view = fx.admit(first.clone(), &request, Some(40.0));
    request.id = 1;
    let second_view = fx.admit(second.clone(), &request, None);
    fx.update(first.clone(), reply(&second_view, json!({"ok":"stale"})));
    fx.unit(http(1, success(json!("second"))));
    fx.update(second, reply(&second_view, json!({"ok":"second"})));
    fx.respond(
        first,
        0,
        &first_view,
        json!({"ok":"first"}),
        success(json!("first")),
    );
    fx.verify();
}
