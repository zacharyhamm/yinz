use super::*;
use crate::{web_requests::guest_request, ServerSession};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use yinz_types::web::WebAuth;

#[path = "web_routes/web_actions_sdk.rs"]
mod web_actions_sdk;

const TOKEN: &str = "b0a5aea3-c1bf-4ac7-8df0-76127f928c2c";
const UNISSUABLE_INCARNATIONS: [&str; 3] = [
    "00000000-0000-0000-0000-000000000000",
    "b0a5aea3-c1bf-1ac7-8df0-76127f928c2c",
    "b0a5aea3-c1bf-4ac7-cdf0-76127f928c2c",
];

fn agent() -> Value {
    json!({"id":"a","kind":"codex","session_id":"s"})
}

fn request(method: WebMethod, path: &str) -> WebRequest {
    WebRequest {
        id: 0,
        method,
        path: path.into(),
        segments: path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        query: vec![],
        headers: vec![],
        body: None,
        auth: WebAuth {
            session: "public".into(),
            label: "phone".into(),
        },
        deadline_ms: 90_000,
    }
}

fn get(path: &str, query: &[(&str, &str)]) -> WebRequest {
    let mut request = request(WebMethod::Get, path);
    request.query = query
        .iter()
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect();
    request
}

fn raw(path: &str, body: impl Into<String>) -> WebRequest {
    let mut request = request(WebMethod::Post, path);
    request.headers = vec![("content-type".into(), "application/json".into())];
    request.body = Some(body.into());
    request
}

fn post(path: &str, body: Value) -> WebRequest {
    raw(path, body.to_string())
}

type Envelope = (u16, Fields, Value);

fn envelope(response: WebResponse) -> Envelope {
    (
        response.status,
        response
            .headers
            .into_iter()
            .map(|(key, val)| (key, json!(val)))
            .collect(),
        serde_json::from_str(&response.body).unwrap(),
    )
}

fn check_error(actual: &Envelope, status: u16, code: &str, message: Option<&str>, retry: bool) {
    let mut headers = serde_json::from_value::<Fields>(json!({
        "cache-control":"no-store", "content-type":"application/json; charset=utf-8"
    }))
    .unwrap();
    if retry {
        headers.insert("retry-after".into(), json!("5"));
    }
    let body = match message {
        Some(message) => json!({"error":{"code":code,"message":message}}),
        None => json!({"error":{"code":code}}),
    };
    assert_eq!(actual, &(status, headers, body));
}

struct Steel {
    runtime: yinz_steel::Runtime,
    sent: Arc<Mutex<Vec<Value>>>,
    clock: Arc<AtomicU64>,
    refuse_timer_subscription: Arc<AtomicBool>,
    refuse_timer: Arc<AtomicU64>,
    id: u64,
    keys: Vec<String>,
    owns_read: bool,
}

impl Steel {
    fn new(annotations: bool) -> Self {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let out = sent.clone();
        let clock = Arc::new(AtomicU64::new(0));
        let now = clock.clone();
        let refuse_timer_subscription = Arc::new(AtomicBool::new(false));
        let subscription_refusal = refuse_timer_subscription.clone();
        let refuse_timer = Arc::new(AtomicU64::new(0));
        let refusal = refuse_timer.clone();
        let mut runtime = yinz_steel::Runtime::new_with_clocks(
            move |_, _, command| {
                let mut sent = out.lock().unwrap();
                match command.as_str() {
                    Some("GetPluginIds") => Ok(json!({"client_id":2,"plugin_id":7})),
                    _ if ["AgentView", "HttpRespond"]
                        .iter()
                        .any(|name| command.get(*name).is_some()) =>
                    {
                        sent.push(command);
                        Ok(Value::Null)
                    },
                    _ if command.get("SetTimeout").is_some() => {
                        let remaining = refusal.load(Ordering::SeqCst);
                        if remaining > 0 && refusal.fetch_sub(1, Ordering::SeqCst) == 1 {
                            anyhow::bail!("fixture timer refusal");
                        }
                        Ok(Value::Null)
                    },
                    _ if command.get("Subscribe") == Some(&json!(["Timer"]))
                        && subscription_refusal.swap(false, Ordering::SeqCst) =>
                    {
                        anyhow::bail!("fixture timer subscription refusal");
                    },
                    _ if ["HttpAssets", "HttpPublish", "Subscribe", "Unsubscribe"]
                        .iter()
                        .any(|name| command.get(*name).is_some()) =>
                    {
                        Ok(Value::Null)
                    },
                    _ => {
                        sent.push(command.clone());
                        anyhow::bail!("unexpected test command {command}")
                    },
                }
            },
            move || now.load(Ordering::SeqCst),
            || 0,
        )
        .unwrap();
        runtime.invoke("yinz-async-enter", vec![json!(2)]).unwrap();
        let source = if annotations {
            r#"(yinz-web-agent-app (hash) '("build.state"))"#
        } else {
            "(yinz-web-agent-app (hash))"
        };
        runtime.eval(source).unwrap();
        assert!(sent.lock().unwrap().is_empty());
        Self {
            runtime,
            sent,
            clock,
            refuse_timer_subscription,
            refuse_timer,
            id: 0,
            keys: if annotations {
                vec!["build.state".into()]
            } else {
                vec![]
            },
            owns_read: true,
        }
    }

    /// Decode the request natively and from the JSON a plugin receives. Both must agree.
    fn decode(&self, request: &WebRequest) -> Result<Value, WebResponse> {
        let guest = guest_request(request, None, &ServerSession::Fixed("test".into()));
        let decoded = decode(request, &self.keys, self.owns_read);
        let adapted = decode_guest(&guest, &self.keys, self.owns_read);
        match (&decoded, &adapted) {
            (Ok(decoded), Ok(adapted)) => assert_eq!(decoded, adapted, "{request:?}"),
            (Err(decoded), Err(adapted)) => assert_eq!(
                (decoded.status, &decoded.headers, &decoded.body),
                (adapted.status, &adapted.headers, &adapted.body),
                "{request:?}"
            ),
            _ => panic!("{request:?}: {decoded:?} but {adapted:?} from guest JSON"),
        }
        decoded
    }

    fn send(&mut self, request: &WebRequest) -> Vec<Value> {
        self.id += 1;
        let mut request = request.clone();
        request.id = self.id;
        request.deadline_ms += self.clock.load(Ordering::SeqCst) as i64;
        self.runtime
            .web(guest_request(
                &request,
                None,
                &ServerSession::Fixed("test".into()),
            ))
            .unwrap();
        self.take_commands()
    }

    fn take_commands(&self) -> Vec<Value> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    fn response(&self, commands: Vec<Value>) -> Envelope {
        assert_eq!(commands.len(), 1, "{commands:?}");
        let response = &commands[0]["HttpRespond"];
        assert_eq!(response["request_id"], self.id);
        let normalized: Value =
            serde_json::from_str(response["response"].as_str().unwrap()).unwrap();
        (
            normalized["status"].as_u64().unwrap() as u16,
            normalized["headers"].as_object().unwrap().clone(),
            serde_json::from_str(normalized["body"].as_str().unwrap()).unwrap(),
        )
    }

    fn view(&mut self, request: &WebRequest) -> (Value, Value) {
        let commands = self.send(request);
        assert_eq!(commands.len(), 1, "{request:?}: {commands:?}");
        let view = &commands[0]["AgentView"];
        let op = serde_json::from_str(view["request"].as_str().unwrap()).unwrap();
        (view["id"].clone(), op)
    }

    fn reply(&mut self, id: Value, reply: Value) -> Envelope {
        self.runtime.update(json!({"CustomMessage":["agent-view-response",json!({"id":id,"reply":reply}).to_string()]})).unwrap();
        self.response(self.take_commands())
    }

    fn accepted(&mut self, request: &WebRequest, op: &str) -> Value {
        let rust = self.decode(request).unwrap();
        let (id, steel) = self.view(request);
        assert_eq!(rust, steel, "{request:?}");
        assert_eq!(rust["op"], op);
        assert!(
            self.reply(
                id,
                json!({"error":{"code":"not_found","message":"fixture target"}})
            )
            .0 == 404
        );
        rust
    }

    fn rejected(&mut self, request: &WebRequest, status: u16, code: &str, message: Option<&str>) {
        let rust = envelope(self.decode(request).unwrap_err());
        check_error(&rust, status, code, message, false);
        let commands = self.send(request);
        assert_eq!(rust, self.response(commands), "{request:?}");
    }

    fn invalid(&mut self, request: &WebRequest, message: &str) {
        self.rejected(request, 400, "invalid", Some(message));
    }

    fn early_rejection(
        &mut self,
        request: &WebRequest,
        native_parse_error: bool,
        message: &str,
        reply: Value,
        status: u16,
    ) {
        let rust = envelope(self.decode(request).unwrap_err());
        check_error(&rust, 400, "invalid", Some(message), false);
        let (id, operation) = self.view(request);
        assert_eq!(
            Operation::parse(&operation.to_string()).is_err(),
            native_parse_error
        );
        let expected_error = reply.get("error").cloned();
        let actual = self.reply(id, reply);
        assert_eq!(actual.0, status);
        if let Some(error) = expected_error {
            assert_eq!(actual.2, json!({"error":error}));
        } else {
            assert_eq!(actual.2["response"]["outcome"], "rejected");
        }
    }
}

fn standard_routes() -> [(WebRequest, &'static str, Option<&'static str>); 27] {
    let submission = json!({"agent":agent(),"submission_id":"retry"});
    let launch_submission = json!({"agent":agent(),"submission_id":format!("{TOKEN}.retry")});
    let only_agent = json!({"agent":agent()});
    // Independent inventory from the SDK's public route table.
    [
        (get("/api/agents", &[]), "list", None),
        (
            get("/api/history", &[("run", "r")]),
            "history",
            Some("run is required"),
        ),
        (
            get("/api/hit", &[("run", "r"), ("revision", "1")]),
            "hit",
            Some("required field is missing"),
        ),
        (
            get("/api/event", &[("run", "r"), ("revision", "2")]),
            "event",
            Some("required field is missing"),
        ),
        (
            get("/api/tools", &[("run", "r"), ("revisions", "2,1")]),
            "tools",
            Some("run is required"),
        ),
        (
            get("/api/usage", &[("agent", "a")]),
            "usage",
            Some("required field is missing"),
        ),
        (get("/api/prompts", &[]), "prompts", None),
        (
            get("/api/agent/launch-choices", &[("project", "p")]),
            "launch_choices",
            None,
        ),
        (
            post("/api/file", json!({"run":"r","path":"src/lib.rs"})),
            "file",
            Some("required field is missing"),
        ),
        (
            post(
                "/api/agent/assistant-reply",
                json!({"agent":agent(),"run":"r","filter":{"after":0,"query":null}}),
            ),
            "assistant_reply",
            Some("required field is missing"),
        ),
        (
            post(
                "/api/agent/launch",
                json!({"kind":"codex","project":"p","checkout":{"type":"new","branch":"topic"},"submission_id":format!("{TOKEN}.retry"),"group":0}),
            ),
            "launch",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/dupe", launch_submission.clone()),
            "dupe",
            Some("required field is missing"),
        ),
        (
            post(
                "/api/agent/fork",
                json!({"agent":agent(),"submission_id":format!("{TOKEN}.retry"),"kind":"claude"}),
            ),
            "fork",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/launch-status", launch_submission),
            "launch_status",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/destinations", only_agent.clone()),
            "destinations",
            Some("required field is missing"),
        ),
        (
            post(
                "/api/agent/move",
                json!({"agent":agent(),"destination":{"type":"new_tab","group":0,"name":null}}),
            ),
            "move",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/close", only_agent.clone()),
            "close",
            Some("required field is missing"),
        ),
        (
            post(
                "/api/agent/prompt",
                json!({"agent":agent(),"submission_id":"retry","text":"a\nb\tc"}),
            ),
            "prompt",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/submission-status", submission.clone()),
            "submission_status",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/discard-submission", submission),
            "discard_submission",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/focus", only_agent.clone()),
            "focus",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/screen", only_agent.clone()),
            "screen",
            Some("agent is required"),
        ),
        (
            post("/api/agent/term", json!({"agent":agent(),"after":"cursor"})),
            "terminal",
            Some("required field is missing"),
        ),
        (
            post(
                "/api/agent/term/input",
                json!({"agent":agent(),"data":"eQ=="}),
            ),
            "terminal_input",
            Some("required field is missing"),
        ),
        (
            post("/api/agent/term/stream", only_agent),
            "terminal_stream",
            Some("required field is missing"),
        ),
        (
            post(
                "/api/agent/question/answer",
                json!({"agent":agent(),"run":"r","submission":{"token":TOKEN,"answers":[{"id":"color","choices":[0]}]}}),
            ),
            "answer_question",
            Some("required field is missing"),
        ),
        (
            post(
                "/api/agent/keys",
                json!({"agent":agent(),"keys":["enter","y"]}),
            ),
            "keys",
            Some("required field is missing"),
        ),
    ]
}

#[test]
fn all_routes_and_methods() {
    let mut steel = Steel::new(true);
    for (mut request, op, missing) in standard_routes() {
        let value = steel.accepted(&request, op);
        if matches!(op, "list" | "history") {
            assert_eq!(value["pane_annotation_keys"], json!(["build.state"]));
        } else {
            assert!(value.get("pane_annotation_keys").is_none());
        }
        if op == "screen" {
            assert_eq!(value["lines"], 80);
        }
        assert!(value.get("input").is_none());
        request.path.push('/');
        assert_eq!(steel.accepted(&request, op), value);
        let mut wrong = request.clone();
        wrong.method = if request.method == WebMethod::Get {
            request.method = WebMethod::Head;
            assert_eq!(steel.accepted(&request, op), value);
            WebMethod::Post
        } else {
            wrong.method = WebMethod::Head;
            steel.rejected(&wrong, 405, "method_not_allowed", None);
            WebMethod::Get
        };
        wrong.body = Some("{".into());
        steel.rejected(&wrong, 405, "method_not_allowed", None);

        let mut bad = request.clone();
        if request.method == WebMethod::Post {
            let mut body: Value = serde_json::from_str(bad.body.as_deref().unwrap()).unwrap();
            body["pane_annotation_keys"] = json!(["forged"]);
            bad.body = Some(body.to_string());
            steel.invalid(&bad, "unknown parameter");
            bad.body = Some("{}".into());
        } else {
            bad.query
                .push(("pane_annotation_keys".into(), "forged".into()));
            steel.invalid(&bad, "unknown parameter");
            bad.query.clear();
        }
        if let Some(message) = missing {
            steel.invalid(&bad, message);
        }
    }

    let mut decoded = get("/%61pi/agents/", &[]);
    decoded.segments[0] = "api".into();
    assert_eq!(
        steel.accepted(&decoded, "list")["pane_annotation_keys"],
        json!(["build.state"])
    );
    for path in [
        "/api",
        "/api/agents/extra",
        "/prefix/api/agents",
        "/api/Agents",
    ] {
        steel.rejected(&get(path, &[]), 404, "not_found", None);
    }
    assert_eq!(
        Steel::new(false).accepted(&get("/api/agents", &[]), "list"),
        json!({"op":"list"})
    );
}

#[test]
fn paging_and_query_bounds() {
    let mut steel = Steel::new(false);
    let cursor = r#"{"created_at_ms":-377705116800000,"revision":2}"#;
    let null_cursor = r#"{"created_at_ms":null,"revision":3}"#;
    let scope = r#"{"start":null,"end":null,"worker":null}"#;
    for query in [
        vec![("query", "find"), ("from", "000")],
        vec![("query", ""), ("worker", "main"), ("tz", "")],
        vec![("before", cursor), ("worker", "main")],
        vec![("after_revision", "0")],
        vec![("from", "9223372036854775806")],
    ] {
        let mut query = query;
        query.insert(0, ("run", "r"));
        steel.accepted(&get("/api/history", &query), "history");
    }
    for (query, message) in [
        (
            vec![("before", cursor), ("after_revision", "0")],
            "before and after_revision are mutually exclusive",
        ),
        (
            vec![("from", "0"), ("before", cursor)],
            "from cannot be combined with before, after_revision or worker",
        ),
        (
            vec![("from", "0"), ("after_revision", "0")],
            "from cannot be combined with before, after_revision or worker",
        ),
        (
            vec![("from", "0"), ("worker", "w")],
            "from cannot be combined with before, after_revision or worker",
        ),
        (
            vec![("query", "x"), ("before", cursor)],
            "query cannot be combined with before, after_revision or worker",
        ),
        (
            vec![("query", "x"), ("after_revision", "0")],
            "query cannot be combined with before, after_revision or worker",
        ),
        (
            vec![("query", "x"), ("worker", "w")],
            "query cannot be combined with before, after_revision or worker",
        ),
        (vec![("run", "again")], "duplicate parameter"),
        (vec![("agent", "\u{85}")], "invalid agent"),
    ] {
        let mut query = query;
        query.insert(0, ("run", "r"));
        steel.invalid(&get("/api/history", &query), message);
    }
    let last = r#"{"created_at_ms":0,"revision":"old","revision":2}"#;
    assert_eq!(
        steel.accepted(
            &get("/api/history", &[("run", "r"), ("before", last)]),
            "history"
        )["before"],
        json!({"created_at_ms":0,"revision":2})
    );
    for bad in [
        r#"{"created_at_ms":-377705116800001,"revision":1}"#,
        r#"{"created_at_ms":253402300800000,"revision":1}"#,
        r#"{"created_at_ms":1.0,"revision":1}"#,
        r#"{"created_at_ms":null,"revision":1.0}"#,
        r#"{"created_at_ms":null,"revision":0}"#,
        r#"{"created_at_ms":null,"revision":9223372036854775807}"#,
        r#"{"revision":1}"#,
        r#"{"created_at_ms":null,"revision":1,"extra":true}"#,
        "null",
    ] {
        steel.invalid(
            &get("/api/history", &[("run", "r"), ("before", bad)]),
            "invalid before",
        );
    }
    let max_time = r#"{"created_at_ms":253402300799999,"revision":9223372036854775806}"#;
    steel.accepted(
        &get("/api/history", &[("run", "r"), ("before", max_time)]),
        "history",
    );
    for bad in [
        "",
        "0",
        "000",
        "-1",
        "+1",
        "1.0",
        "１",
        "9223372036854775807",
        "00000000000000000001",
        "1\n",
    ] {
        steel.invalid(
            &get("/api/hit", &[("run", "r"), ("revision", bad)]),
            "invalid revision",
        );
    }
    assert_eq!(
        steel.accepted(
            &get(
                "/api/event",
                &[("run", "r"), ("revision", "0000000000000000001")]
            ),
            "event"
        )["revision"],
        1
    );
    let run = [("run", "r")];
    steel.invalid(
        &get("/api/tools", &run),
        "tools requires exactly one of revisions or range",
    );
    steel.invalid(
        &get(
            "/api/tools",
            &[run[0], ("revisions", "1"), ("range", scope)],
        ),
        "tools requires exactly one of revisions or range",
    );
    steel.invalid(
        &get(
            "/api/tools",
            &[run[0], ("revisions", "1"), ("before", cursor)],
        ),
        "before requires range",
    );
    for bad in ["0", "", ",", "1,", "1, 2", &vec!["1"; 31].join(",")] {
        steel.invalid(
            &get("/api/tools", &[run[0], ("revisions", bad)]),
            "invalid revisions",
        );
    }
    assert_eq!(
        steel.accepted(
            &get(
                "/api/tools",
                &[run[0], ("revisions", &vec!["2"; 30].join(","))]
            ),
            "tools"
        )["revisions"],
        json!(vec![2; 30])
    );
    for bad in [
        r#"{"start":null,"end":null}"#,
        r#"{"start":null,"end":null,"worker":""}"#,
        r#"{"start":3,"end":null,"worker":null}"#,
    ] {
        steel.invalid(
            &get("/api/tools", &[run[0], ("range", bad)]),
            "invalid range",
        );
    }
    for range in [
        scope.to_owned(),
        format!(r#"{{"start":{null_cursor},"end":{cursor},"worker":"w"}}"#),
    ] {
        steel.accepted(
            &get(
                "/api/tools",
                &[run[0], ("range", &range), ("before", cursor)],
            ),
            "tools",
        );
    }
    for end in [null_cursor, r#"{"created_at_ms":null,"revision":2}"#] {
        let range = format!(r#"{{"start":{null_cursor},"end":{end},"worker":null}}"#);
        steel.early_rejection(
            &get("/api/tools", &[run[0], ("range", &range)]),
            true,
            "range endpoints must be ordered",
            json!({"error":{"code":"invalid","message":"range endpoints must be ordered"}}),
            400,
        );
    }
}

#[test]
fn post_media_json_and_depth_precedence() {
    let mut steel = Steel::new(false);
    let path = "/api/agent/focus";
    let normal = json!({"agent":agent()});
    let mut media = post(path, normal.clone());
    media
        .headers
        .insert(0, ("content-type".into(), "text/plain".into()));
    media.headers[1].1 = " Application/JSON ; charset=UTF-8".into();
    steel.accepted(&media, "focus");
    media.headers.reverse();
    steel.rejected(&media, 400, "bad_json", None);
    media.headers.clear();
    steel.rejected(&media, 400, "bad_json", None);
    let mut absent = raw(path, "");
    absent.body = None;
    steel.rejected(&absent, 400, "bad_json", None);
    let arrays = |depth: usize| format!("{}null{}", "[".repeat(depth), "]".repeat(depth));
    let objects = |depth: usize| format!("{}null{}", r#"{"x":"#.repeat(depth), "}".repeat(depth));

    for body in ["", "{", "{} {}", &arrays(128), &format!("{}x", arrays(65))] {
        steel.rejected(&raw(path, body), 400, "bad_json", None);
    }
    for body in ["null", "3", "[]", &arrays(64)] {
        steel.invalid(&raw(path, body), "request body must be a JSON object");
    }
    steel.rejected(&raw(path, arrays(65)), 500, "internal", None);

    for nested in [arrays(63), objects(63)] {
        steel.invalid(
            &raw(path, format!(r#"{{"x":1,"x":{nested}}}"#)),
            "duplicate field",
        );
    }
    for nested in [arrays(64), objects(64)] {
        steel.rejected(
            &raw(path, format!(r#"{{"x":1,"x":{nested}}}"#)),
            500,
            "internal",
            None,
        );
        steel.invalid(
            &raw(path, format!(r#"{{"x":{nested},"x":1}}"#)),
            "duplicate field",
        );
    }
    for body in [
        r#"{"agent":[],"\u0061gent":{}}"#,
        r#"{"stuff":[{"x":1,"\u0078":2}]}"#,
    ] {
        steel.invalid(&raw(path, body), "duplicate field");
    }
    let mixed = raw(path, r#"{"agent":null,"unknown":true}"#);
    let rust = envelope(decode(&mixed, &[], true).unwrap_err());
    let commands = steel.send(&mixed);
    let legacy = steel.response(commands);
    for result in [rust, legacy] {
        let message = result.2["error"]["message"].as_str().unwrap();
        assert!(["invalid agent", "unknown parameter"].contains(&message));
        check_error(&result, 400, "invalid", Some(message), false);
    }

    let body = normal.to_string();
    let padding = " ".repeat(MAX_REQUEST_BODY - body.len());
    steel.accepted(&raw(path, format!("{body}{padding}")), "focus");
    // This request would be blocked by the listener before reaching the Steel app.
    check_error(
        &envelope(decode(&raw(path, format!("{body}{padding} ")), &[], true).unwrap_err()),
        400,
        "bad_json",
        None,
        false,
    );
}

#[test]
fn input_bounds_and_post_shapes() {
    let mut steel = Steel::new(false);
    for (field, limit, stem) in [
        ("run", 512, "/api/history"),
        ("query", 1024, "/api/history"),
        ("tz", 64, "/api/history"),
    ] {
        let text = "é".repeat(limit / 2);
        let query = |value: &str| {
            let query = if field == "run" {
                vec![(field, value)]
            } else {
                vec![("run", "r"), (field, value)]
            };
            get(stem, &query)
        };
        steel.accepted(&query(&text), "history");
        steel.invalid(&query(&(text + "é")), &format!("invalid {field}"));
    }
    let path = "é".repeat(2048);
    steel.accepted(&post("/api/file", json!({"run":"r","path":path})), "file");
    steel.invalid(
        &post("/api/file", json!({"run":"r","path":path+"x"})),
        "invalid path",
    );
    let prompt = |text: String, id: String| {
        post(
            "/api/agent/prompt",
            json!({"agent":agent(),"text":text,"submission_id":id}),
        )
    };
    steel.accepted(&prompt("é".repeat(16384), "x".repeat(64)), "prompt");
    steel.invalid(
        &prompt("é".repeat(16384) + "x", "id".into()),
        "invalid text",
    );
    for bad in ["", " \t\n", "a\r", "a\u{85}"] {
        steel.invalid(&prompt(bad.into(), "id".into()), "invalid text");
    }
    for bad in ["", "ä", "a b", &"x".repeat(65)] {
        steel.invalid(&prompt("text".into(), bad.into()), "invalid submission_id");
    }
    let dupe = |id: String| {
        post(
            "/api/agent/dupe",
            json!({"agent":agent(),"submission_id":id}),
        )
    };
    steel.accepted(&dupe(format!("{TOKEN}.{}", "x".repeat(91))), "dupe");
    steel.invalid(&dupe("x".repeat(129)), "invalid submission_id");
    let launch = |checkout: Value, group: Value| {
        post(
            "/api/agent/launch",
            json!({
                "kind":"codex","project":"p","checkout":checkout,"group":group,"submission_id":format!("{TOKEN}.retry")
            }),
        )
    };
    let checkout = json!({"type":"existing","path":"/tmp/checkout"});
    steel.accepted(&launch(checkout.clone(), json!(u32::MAX)), "launch");
    for bad in [json!(-1), json!(4294967296u64), json!(0.0), Value::Null] {
        steel.invalid(&launch(checkout.clone(), bad), "invalid group");
    }
    steel.early_rejection(
        &launch(json!({"type":"existing","path":"relative"}), json!(0)),
        true,
        "Choose an absolute checkout path",
        json!({"error":{"code":"invalid","message":"Choose an absolute checkout path"}}),
        400,
    );

    for lines in [json!(1), json!(200)] {
        assert_eq!(
            steel.accepted(
                &post("/api/agent/screen", json!({"agent":agent(),"lines":lines})),
                "screen"
            )["lines"],
            lines
        );
    }
    for lines in [json!(0), json!(201), json!(80.0), Value::Null] {
        steel.invalid(
            &post("/api/agent/screen", json!({"agent":agent(),"lines":lines})),
            "invalid lines",
        );
    }
    steel.invalid(
        &post("/api/agent/keys", json!({"agent":agent()})),
        "required field is missing",
    );
    for keys in [json!([]), json!(["ctrl-c"]), json!(vec!["y"; 9])] {
        steel.invalid(
            &post("/api/agent/keys", json!({"agent":agent(),"keys":keys})),
            "invalid keys",
        );
    }
    for bad in [
        json!({"id":"a","kind":"codex"}),
        json!({"id":"a","kind":"codex","session_id":"s","host":"x"}),
        json!({"id":" ","kind":"codex","session_id":"s"}),
    ] {
        steel.invalid(
            &post("/api/agent/focus", json!({"agent":bad})),
            "invalid agent",
        );
    }
    let terminal = |after: Value| post("/api/agent/term", json!({"agent":agent(),"after":after}));
    assert!(steel
        .accepted(
            &post("/api/agent/term", json!({"agent":agent()})),
            "terminal"
        )
        .get("after")
        .is_none());
    for bad in [Value::Null, json!("")] {
        steel.invalid(&terminal(bad), "invalid after");
    }

    for request in [
        post(
            "/api/agent/move",
            json!({"agent":agent(),"destination":{"type":"tab","group":0,"tab":1}}),
        ),
        post(
            "/api/agent/assistant-reply",
            json!({"agent":agent(),"run":"r","filter":{"after":"private"}}),
        ),
        post(
            "/api/agent/question/answer",
            json!({"agent":agent(),"run":"r","submission":{"token":TOKEN,"decision":"private"}}),
        ),
        post(
            "/api/agent/term/input",
            json!({"agent":agent(),"data":{"bare_key":"private","key_modifiers":[]}}),
        ),
        launch(
            json!({"type":"new","branch":"topic","private":true}),
            json!(0),
        ),
    ] {
        let (id, operation) = steel.view(&request);
        let error = Operation::parse(&operation.to_string()).unwrap_err();
        let legacy = steel.reply(
            id,
            json!({"error":{"code":error.code,"message":error.message}}),
        );
        assert_eq!(legacy.0, 400);
        check_error(
            &envelope(decode(&request, &[], true).unwrap_err()),
            400,
            "invalid",
            Some("invalid operation"),
            false,
        );
    }
}

#[test]
fn encoded_operation_limit_and_agent_errors() {
    let mut steel = Steel::new(false);
    for (prefix, lines, size) in [
        ("x", 32719, 65535),
        ("xx", 32719, 65536),
        ("x", 32720, 65537),
    ] {
        let text = prefix.to_owned() + &"\n".repeat(lines);
        let body = json!({"agent":agent(),"submission_id":"s","text":text});
        let request = post("/api/agent/prompt", body.clone());
        let mut operation = body;
        operation["op"] = json!("prompt");
        assert_eq!(operation.to_string().len(), size);
        assert!(request.body.as_ref().unwrap().len() <= MAX_REQUEST_BODY);
        assert!(text.len() <= 32768);
        if size <= 65536 {
            assert_eq!(steel.accepted(&request, "prompt"), operation);
        } else {
            steel.rejected(&request, 502, "failed", Some("Agent view failed"));
        }
    }
    let focus = post("/api/agent/focus", json!({"agent":agent()}));
    let list = get("/api/agents", &[]);
    for (request, op, code, status, retry) in [
        (&focus, "focus", "unavailable", 409, false),
        (&list, "list", "unavailable", 503, true),
        (&list, "list", "paused", 503, true),
        (&list, "list", "launch_unknown", 503, false),
        (&list, "list", "launch_conflict", 409, false),
        (&list, "list", "launch_rejected", 409, false),
        (&list, "list", "launch_failed", 502, false),
        (&list, "list", "target_changed", 409, false),
        (&list, "list", "destination_closed", 409, false),
        (&list, "list", "question_closed", 409, false),
        (&list, "list", "not_found", 404, false),
        (&list, "list", "invalid", 400, false),
        (&list, "list", "failed", 502, false),
    ] {
        let (id, _) = steel.view(request);
        let actual = steel.reply(id, json!({"error":{"code":code,"message":"native detail"}}));
        check_error(&actual, status, code, Some("native detail"), retry);
        assert_eq!(
            envelope(agent_error(op, ViewFailure::Native(code, "native detail"))),
            actual
        );
    }

    steel.view(&focus);
    steel.clock.store(40_000, Ordering::SeqCst);
    steel.runtime.update(json!({"Timer":0.0})).unwrap();
    let actual = steel.response(steel.take_commands());
    check_error(
        &actual,
        503,
        "unavailable",
        Some("Agent view timed out"),
        true,
    );
    assert_eq!(envelope(agent_error("focus", ViewFailure::Timeout)), actual);

    // Cancel the real view deferred while allowing its web response observer to run.
    steel
        .runtime
        .eval(
            r#"
        (define original-agent-view yinz-agent-view)
        (define captured-view #f)
        (set! yinz-agent-view (lambda (request)
           (set! captured-view (original-agent-view request))
           captured-view))
    "#,
        )
        .unwrap();
    steel.view(&focus);
    steel.runtime.eval("(yinz-cancel! captured-view)").unwrap();
    steel.runtime.invoke("yinz-async-poll", vec![]).unwrap();
    let actual = steel.response(steel.take_commands());
    check_error(
        &actual,
        503,
        "unavailable",
        Some("Agent view was cancelled"),
        true,
    );
    assert_eq!(envelope(agent_error("focus", ViewFailure::Cancel)), actual);
}

#[test]
fn terminal_prompt_and_fork_early_rejections() {
    let mut steel = Steel::new(false);
    let input = |data: Value| {
        post(
            "/api/agent/term/input",
            json!({"agent":agent(),"data":data}),
        )
    };
    for valid in [
        json!("eQ=="),
        json!({"bare_key":"Enter","key_modifiers":["Shift"]}),
        json!({"mouse":"G1tNICEh"}),
        json!({"mouse":"G1s8MDsxOzJN"}),
        json!({"mouse":"G1s8MDswOzBN"}),
    ] {
        steel.accepted(&input(valid), "terminal_input");
    }
    for bad in [
        json!("bad base64"),
        json!({"mouse":"!"}),
        json!({"mouse":"YQ=="}),
        json!({"mouse":"G1tNICEhYQ=="}),
    ] {
        steel.early_rejection(
            &input(bad),
            false,
            "invalid data",
            json!({"ok":{"response":{"outcome":"rejected"}}}),
            200,
        );
    }
    let answer = |agent: Value, submission: Value| {
        post(
            "/api/agent/question/answer",
            json!({"agent":agent,"run":"r","submission":submission}),
        )
    };
    let permission = json!({"token":TOKEN,"decision":"allow"});
    let claude = json!({"id":"a","kind":"claude","session_id":"s"});
    steel.accepted(&answer(claude, permission), "answer_question");
    steel.accepted(
        &answer(
            agent(),
            json!({"token":TOKEN,"answers":[{"id":"color","choices":[],"text":"blue"}]}),
        ),
        "answer_question",
    );
    let message = "Choose a valid response for the open prompt.";
    for answers in [
        json!([]),
        json!([{"id":"color","choices":[0,0]}]),
        json!([{"id":"color","choices":[]}]),
    ] {
        steel.early_rejection(
            &answer(agent(), json!({"token":TOKEN,"answers":answers})),
            false,
            message,
            json!({"error":{"code":"invalid","message":message}}),
            400,
        );
    }
    steel.early_rejection(
        &answer(
            json!({"id":"a","kind":"claude","session_id":"s"}),
            json!({"token":TOKEN,"answers":[{"id":"color","choices":[0],"text":" \t"}]}),
        ),
        false,
        "Enter text for the custom answer or clear it if you selected a choice.",
        json!({"error":{"code":"invalid","message":message}}),
        400,
    );
    let fork = post(
        "/api/agent/fork",
        json!({"agent":agent(),"kind":"codex","submission_id":format!("{TOKEN}.retry")}),
    );
    let message = "Choose a different provider";
    steel.early_rejection(
        &fork,
        false,
        message,
        json!({"error":{"code":"invalid","message":message}}),
        400,
    );

    steel.runtime.eval(r#"(yinz-web-route "POST" "/api/agent/term" (lambda (_) (yinz-web-error 403 "read_only")))"#).unwrap();
    steel.owns_read = false;
    steel.rejected(
        &raw("/api/agent/term/stream", "{"),
        403,
        "stream_refused",
        None,
    );
}

#[test]
fn launch_admission_checks_stateless_inputs() {
    let mut steel = Steel::new(false);
    let qualified = format!("{TOKEN}.retry");
    let launch = |id: &str, kind: &str, checkout: Value| {
        post(
            "/api/agent/launch",
            json!({"kind":kind,"project":"p","checkout":checkout,"submission_id":id}),
        )
    };
    let dupe = |id: &str| {
        post(
            "/api/agent/dupe",
            json!({"agent":agent(),"submission_id":id}),
        )
    };
    let fork = |id: &str, kind: &str| {
        post(
            "/api/agent/fork",
            json!({"agent":agent(),"submission_id":id,"kind":kind}),
        )
    };
    let status = |id: &str| {
        post(
            "/api/agent/launch-status",
            json!({"agent":agent(),"submission_id":id}),
        )
    };
    let existing = json!({"type":"existing","path":"/tmp/checkout"});
    let unknown = json!({"error":{"code":"launch_unknown","message":"No launch receipt"}});
    let restarted = json!({"error":{"code":"target_changed","message":"The server restarted after this launch."}});
    for bad in [
        "retry".to_owned(),
        TOKEN.to_owned(),
        "invalid.retry".to_owned(),
        format!("{}.retry", TOKEN.replace('-', "")),
        format!("{}.retry", TOKEN.to_ascii_uppercase()),
    ]
    .into_iter()
    .chain(UNISSUABLE_INCARNATIONS.map(|instance| format!("{instance}.retry")))
    {
        for request in [
            launch(&bad, "codex", existing.clone()),
            dupe(&bad),
            fork(&bad, "claude"),
        ] {
            steel.early_rejection(
                &request,
                false,
                "Use a server-qualified launch submission ID.",
                unknown.clone(),
                503,
            );
        }
        steel.early_rejection(
            &status(&bad),
            false,
            "Use a server-qualified launch submission ID.",
            restarted.clone(),
            409,
        );
    }
    // The decoder forwards the original ID so the native owner can check receipts or staleness.
    steel.accepted(&dupe(&format!("{TOKEN}.")), "dupe");
    for (request, op) in [
        (launch(&qualified, "codex", existing.clone()), "launch"),
        (dupe(&qualified), "dupe"),
        (fork(&qualified, "custom_provider-2"), "fork"),
        (status(&qualified), "launch_status"),
    ] {
        assert_eq!(steel.accepted(&request, op)["submission_id"], qualified);
    }

    let unavailable = json!({"error":{"code":"invalid","message":"Choose an offered provider"}});
    for kind in ["bad kind", "Codex", &"a".repeat(33)] {
        for request in [
            launch(&qualified, kind, existing.clone()),
            fork(&qualified, kind),
        ] {
            steel.early_rejection(
                &request,
                false,
                "Choose an offered provider.",
                unavailable.clone(),
                400,
            );
        }
    }

    steel.early_rejection(
        &launch(&qualified, "codex", json!({"type":"existing","path":"/tmp/bad\u{0}checkout"})),
        false,
        "Choose a valid absolute checkout path.",
        json!({"error":{"code":"invalid","message":"Selected worktree no longer belongs to this project"}}),
        400,
    );
    let branch = |name| launch(&qualified, "codex", json!({"type":"new","branch":name}));
    for valid in [
        "topic/fix-768",
        "répair/123",
        "@",
        "@{-1}",
        " topic ",
        "\u{2003}topic\u{2003}",
    ] {
        assert_eq!(
            steel.accepted(&branch(valid), "launch")["checkout"]["branch"],
            valid
        );
    }
    for bad in [
        "topic:bad",
        "HEAD",
        "-topic",
        "topic.",
        "a..b",
        "a//b",
        "a/.b",
        "a.lock/b",
        "a@{1}",
        "a b",
        "a\\b",
    ] {
        steel.early_rejection(
            &branch(bad),
            false,
            "Enter a valid Git branch name.",
            json!({"error":{"code":"invalid","message":"Git rejected the branch"}}),
            400,
        );
    }
}

#[test]
fn file_and_move_admission_leave_live_checks_to_owners() {
    let mut steel = Steel::new(false);
    let file = |path| post("/api/file", json!({"run":"r","path":path}));
    for valid in ["./notes.txt", "/tmp/run/notes.txt"] {
        steel.accepted(&file(valid), "file");
    }
    for bad in ["../notes.txt", "a/../notes.txt", "/tmp/../notes.txt", "."] {
        steel.early_rejection(
            &file(bad),
            false,
            "Choose a file inside the run’s working directory.",
            json!({"error":{"code":"not_found","message":"Could not open the file in this run’s working directory."}}),
            404,
        );
    }
    let move_tab = |incarnation| {
        post(
            "/api/agent/move",
            json!({"agent":agent(),"destination":{"type":"tab","group":0,"tab":1,"incarnation":incarnation}}),
        )
    };
    steel.accepted(&move_tab(TOKEN), "move");
    for bad in ["not-a-uuid"].into_iter().chain(UNISSUABLE_INCARNATIONS) {
        steel.early_rejection(
            &move_tab(bad),
            false,
            "Invalid destination tab incarnation.",
            json!({"error":{"code":"unavailable","message":"Destination changed. Refresh destinations and choose again."}}),
            503,
        );
    }
}

#[test]
fn question_admission_checks_token_variant_and_typed_size() {
    let mut steel = Steel::new(false);
    let answer = |agent, submission| {
        post(
            "/api/agent/question/answer",
            json!({"agent":agent,"run":"r","submission":submission}),
        )
    };
    let claude = json!({"id":"a","kind":"claude","session_id":"s"});
    let invalid = json!({"error":{"code":"invalid","message":"Choose a valid response for the open prompt."}});
    steel.early_rejection(
        &answer(
            agent(),
            json!({"token":"not-a-uuid","answers":[{"id":"color","choices":[0]}]}),
        ),
        false,
        "Invalid prompt token.",
        json!({"error":{"code":"question_closed","message":"This prompt has closed."}}),
        409,
    );
    steel.early_rejection(
        &answer(agent(), json!({"token":TOKEN,"decision":"allow"})),
        false,
        "Only Claude supports permission responses.",
        invalid.clone(),
        400,
    );
    let submission = json!({"token":TOKEN,"answers":[{"id":"color","choices":[0]}]});
    steel.early_rejection(
        &answer(
            json!({"id":"a","kind":"pi","session_id":"s"}),
            submission.clone(),
        ),
        false,
        "Only Claude and Codex support question responses.",
        json!({"error":{"code":"target_changed","message":"Agent or run changed"}}),
        409,
    );
    steel.accepted(&answer(claude.clone(), submission), "answer_question");

    let mut answers: Vec<_> = (0..12)
        .map(|index| json!({"id":format!("choice-{index}"),"choices":[0]}))
        .collect();
    answers.push(json!({"id":"custom","choices":[],"text":""}));
    let mut submission = json!({"token":TOKEN.replace('-', ""),"answers":answers});
    let typed: PromptSubmission = serde_json::from_value(submission.clone()).unwrap();
    let overhead = serde_json::to_vec(&typed).unwrap().len();
    for size in [65_536, 65_537] {
        submission["answers"][12]["text"] = json!("x".repeat(size - overhead));
        let typed: PromptSubmission = serde_json::from_value(submission.clone()).unwrap();
        assert_eq!(serde_json::to_vec(&typed).unwrap().len(), size);
        let request = answer(claude.clone(), submission.clone());
        if size == 65_536 {
            steel.accepted(&request, "answer_question");
        } else {
            steel.early_rejection(
                &request,
                false,
                "Answers exceed 64 KiB. Shorten the text and try again.",
                invalid.clone(),
                400,
            );
        }
    }
}

#[test]
fn guest_requests_keep_repeated_keys_and_absent_bodies() {
    let guest =
        |request: &WebRequest| guest_request(request, None, &ServerSession::Fixed("test".into()));
    let refused = |guest: &Value| envelope(decode_web_request(guest).unwrap_err());

    // The guest's query map keeps one of these. Only the ordered pairs show the repetition.
    let repeated = guest(&get("/api/history", &[("run", "a"), ("run", "b")]));
    assert_eq!(repeated["query"], json!({"run":"b"}));
    check_error(
        &refused(&repeated),
        400,
        "invalid",
        Some("duplicate parameter"),
        false,
    );
    let absent = guest(&request(WebMethod::Post, "/api/agent/focus"));
    assert_eq!(absent["body"], Value::Null);
    check_error(&refused(&absent), 400, "bad_json", None, false);

    // The builtin owns its terminal routes and asks for no pane annotations.
    assert_eq!(
        decode_web_request(&guest(&get("/api/agents", &[]))).unwrap(),
        json!({"op":"list"})
    );
    let stream = guest(&post("/api/agent/term/stream", json!({"agent":agent()})));
    assert_eq!(
        decode_web_request(&stream).unwrap(),
        json!({"op":"terminal_stream","agent":agent()})
    );

    for key in ["method", "segments", "query_pairs", "headers"] {
        let mut malformed = guest(&get("/api/agents", &[]));
        malformed.as_object_mut().unwrap().remove(key);
        check_error(&refused(&malformed), 500, "internal", None, false);
    }
}
