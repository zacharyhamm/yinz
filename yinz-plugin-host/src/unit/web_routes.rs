use super::*;
use crate::{web_requests::guest_request, ServerSession};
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

struct Routes {
    keys: Vec<String>,
    owns_read: bool,
}

impl Routes {
    fn new(annotations: bool) -> Self {
        Self {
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

    fn accepted(&mut self, request: &WebRequest, op: &str) -> Value {
        let rust = self.decode(request).unwrap();
        assert_eq!(rust["op"], op);
        rust
    }

    fn rejected(&mut self, request: &WebRequest, status: u16, code: &str, message: Option<&str>) {
        let rust = envelope(self.decode(request).unwrap_err());
        check_error(&rust, status, code, message, false);
    }

    fn invalid(&mut self, request: &WebRequest, message: &str) {
        self.rejected(request, 400, "invalid", Some(message));
    }
}
fn standard_routes() -> [(WebRequest, &'static str, Option<&'static str>); 28] {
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
            get("/api/prompts/text", &[("id", "7")]),
            "prompt_text",
            Some("required field is missing"),
        ),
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
    let mut routes = Routes::new(true);
    for (mut request, op, missing) in standard_routes() {
        let value = routes.accepted(&request, op);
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
        assert_eq!(routes.accepted(&request, op), value);
        let mut wrong = request.clone();
        wrong.method = if request.method == WebMethod::Get {
            request.method = WebMethod::Head;
            assert_eq!(routes.accepted(&request, op), value);
            WebMethod::Post
        } else {
            wrong.method = WebMethod::Head;
            routes.rejected(&wrong, 405, "method_not_allowed", None);
            WebMethod::Get
        };
        wrong.body = Some("{".into());
        routes.rejected(&wrong, 405, "method_not_allowed", None);

        let mut bad = request.clone();
        if request.method == WebMethod::Post {
            let mut body: Value = serde_json::from_str(bad.body.as_deref().unwrap()).unwrap();
            body["pane_annotation_keys"] = json!(["forged"]);
            bad.body = Some(body.to_string());
            routes.invalid(&bad, "unknown parameter");
            bad.body = Some("{}".into());
        } else {
            bad.query
                .push(("pane_annotation_keys".into(), "forged".into()));
            routes.invalid(&bad, "unknown parameter");
            bad.query.clear();
        }
        if let Some(message) = missing {
            routes.invalid(&bad, message);
        }
    }

    let mut decoded = get("/%61pi/agents/", &[]);
    decoded.segments[0] = "api".into();
    assert_eq!(
        routes.accepted(&decoded, "list")["pane_annotation_keys"],
        json!(["build.state"])
    );
    for path in [
        "/api",
        "/api/agents/extra",
        "/prefix/api/agents",
        "/api/Agents",
    ] {
        routes.rejected(&get(path, &[]), 404, "not_found", None);
    }
    assert_eq!(
        Routes::new(false).accepted(&get("/api/agents", &[]), "list"),
        json!({"op":"list"})
    );
}

#[test]
fn paging_and_query_bounds() {
    let mut routes = Routes::new(false);
    let longest = "q".repeat(1024);
    // A pasted line of code can hold tabs.
    for query in [longest.as_str(), "if x:\treturn"] {
        assert_eq!(
            routes.accepted(&get("/api/prompts", &[("query", query)]), "prompts")["query"],
            json!(query)
        );
    }
    routes.invalid(
        &get("/api/prompts", &[("query", &format!("{longest}q"))]),
        "invalid query",
    );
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
        routes.accepted(&get("/api/history", &query), "history");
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
        routes.invalid(&get("/api/history", &query), message);
    }
    let last = r#"{"created_at_ms":0,"revision":"old","revision":2}"#;
    assert_eq!(
        routes.accepted(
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
        routes.invalid(
            &get("/api/history", &[("run", "r"), ("before", bad)]),
            "invalid before",
        );
    }
    let max_time = r#"{"created_at_ms":253402300799999,"revision":9223372036854775806}"#;
    routes.accepted(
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
        routes.invalid(
            &get("/api/hit", &[("run", "r"), ("revision", bad)]),
            "invalid revision",
        );
    }
    assert_eq!(
        routes.accepted(
            &get(
                "/api/event",
                &[("run", "r"), ("revision", "0000000000000000001")]
            ),
            "event"
        )["revision"],
        1
    );
    let run = [("run", "r")];
    routes.invalid(
        &get("/api/tools", &run),
        "tools requires exactly one of revisions or range",
    );
    routes.invalid(
        &get(
            "/api/tools",
            &[run[0], ("revisions", "1"), ("range", scope)],
        ),
        "tools requires exactly one of revisions or range",
    );
    routes.invalid(
        &get(
            "/api/tools",
            &[run[0], ("revisions", "1"), ("before", cursor)],
        ),
        "before requires range",
    );
    for bad in ["0", "", ",", "1,", "1, 2", &vec!["1"; 31].join(",")] {
        routes.invalid(
            &get("/api/tools", &[run[0], ("revisions", bad)]),
            "invalid revisions",
        );
    }
    assert_eq!(
        routes.accepted(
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
        routes.invalid(
            &get("/api/tools", &[run[0], ("range", bad)]),
            "invalid range",
        );
    }
    for range in [
        scope.to_owned(),
        format!(r#"{{"start":{null_cursor},"end":{cursor},"worker":"w"}}"#),
    ] {
        routes.accepted(
            &get(
                "/api/tools",
                &[run[0], ("range", &range), ("before", cursor)],
            ),
            "tools",
        );
    }
    for end in [null_cursor, r#"{"created_at_ms":null,"revision":2}"#] {
        let range = format!(r#"{{"start":{null_cursor},"end":{end},"worker":null}}"#);
        routes.invalid(
            &get("/api/tools", &[run[0], ("range", &range)]),
            "range endpoints must be ordered",
        );
    }
}

#[test]
fn post_media_json_and_depth_precedence() {
    let mut routes = Routes::new(false);
    let path = "/api/agent/focus";
    let normal = json!({"agent":agent()});
    let mut media = post(path, normal.clone());
    media
        .headers
        .insert(0, ("content-type".into(), "text/plain".into()));
    media.headers[1].1 = " Application/JSON ; charset=UTF-8".into();
    routes.accepted(&media, "focus");
    media.headers.reverse();
    routes.rejected(&media, 400, "bad_json", None);
    media.headers.clear();
    routes.rejected(&media, 400, "bad_json", None);
    let mut absent = raw(path, "");
    absent.body = None;
    routes.rejected(&absent, 400, "bad_json", None);
    let arrays = |depth: usize| format!("{}null{}", "[".repeat(depth), "]".repeat(depth));
    let objects = |depth: usize| format!("{}null{}", r#"{"x":"#.repeat(depth), "}".repeat(depth));

    for body in ["", "{", "{} {}", &arrays(128), &format!("{}x", arrays(65))] {
        routes.rejected(&raw(path, body), 400, "bad_json", None);
    }
    for body in ["null", "3", "[]", &arrays(64)] {
        routes.invalid(&raw(path, body), "request body must be a JSON object");
    }
    routes.rejected(&raw(path, arrays(65)), 500, "internal", None);

    for nested in [arrays(63), objects(63)] {
        routes.invalid(
            &raw(path, format!(r#"{{"x":1,"x":{nested}}}"#)),
            "duplicate field",
        );
    }
    for nested in [arrays(64), objects(64)] {
        routes.rejected(
            &raw(path, format!(r#"{{"x":1,"x":{nested}}}"#)),
            500,
            "internal",
            None,
        );
        routes.invalid(
            &raw(path, format!(r#"{{"x":{nested},"x":1}}"#)),
            "duplicate field",
        );
    }
    for body in [
        r#"{"agent":[],"\u0061gent":{}}"#,
        r#"{"stuff":[{"x":1,"\u0078":2}]}"#,
    ] {
        routes.invalid(&raw(path, body), "duplicate field");
    }
    let mixed = raw(path, r#"{"agent":null,"unknown":true}"#);
    let rust = envelope(decode(&mixed, &[], true).unwrap_err());
    {
        let result = rust;
        let message = result.2["error"]["message"].as_str().unwrap();
        assert!(["invalid agent", "unknown parameter"].contains(&message));
        check_error(&result, 400, "invalid", Some(message), false);
    }

    let body = normal.to_string();
    let padding = " ".repeat(MAX_REQUEST_BODY - body.len());
    routes.accepted(&raw(path, format!("{body}{padding}")), "focus");
    // This request would be blocked by the listener before reaching the Routes app.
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
    let mut routes = Routes::new(false);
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
        routes.accepted(&query(&text), "history");
        routes.invalid(&query(&(text + "é")), &format!("invalid {field}"));
    }
    let path = "é".repeat(2048);
    routes.accepted(&post("/api/file", json!({"run":"r","path":path})), "file");
    routes.invalid(
        &post("/api/file", json!({"run":"r","path":path+"x"})),
        "invalid path",
    );
    let prompt = |text: String, id: String| {
        post(
            "/api/agent/prompt",
            json!({"agent":agent(),"text":text,"submission_id":id}),
        )
    };
    routes.accepted(&prompt("é".repeat(16384), "x".repeat(64)), "prompt");
    routes.invalid(
        &prompt("é".repeat(16384) + "x", "id".into()),
        "invalid text",
    );
    for bad in ["", " \t\n", "a\r", "a\u{85}"] {
        routes.invalid(&prompt(bad.into(), "id".into()), "invalid text");
    }
    for bad in ["", "ä", "a b", &"x".repeat(65)] {
        routes.invalid(&prompt("text".into(), bad.into()), "invalid submission_id");
    }
    let dupe = |id: String| {
        post(
            "/api/agent/dupe",
            json!({"agent":agent(),"submission_id":id}),
        )
    };
    routes.accepted(&dupe(format!("{TOKEN}.{}", "x".repeat(91))), "dupe");
    routes.invalid(&dupe("x".repeat(129)), "invalid submission_id");
    let launch = |checkout: Value, group: Value| {
        post(
            "/api/agent/launch",
            json!({
                "kind":"codex","project":"p","checkout":checkout,"group":group,"submission_id":format!("{TOKEN}.retry")
            }),
        )
    };
    let checkout = json!({"type":"existing","path":"/tmp/checkout"});
    routes.accepted(&launch(checkout.clone(), json!(u32::MAX)), "launch");
    for bad in [json!(-1), json!(4294967296u64), json!(0.0), Value::Null] {
        routes.invalid(&launch(checkout.clone(), bad), "invalid group");
    }
    routes.invalid(
        &launch(json!({"type":"existing","path":"relative"}), json!(0)),
        "Choose an absolute checkout path",
    );

    for lines in [json!(1), json!(200)] {
        assert_eq!(
            routes.accepted(
                &post("/api/agent/screen", json!({"agent":agent(),"lines":lines})),
                "screen"
            )["lines"],
            lines
        );
    }
    for lines in [json!(0), json!(201), json!(80.0), Value::Null] {
        routes.invalid(
            &post("/api/agent/screen", json!({"agent":agent(),"lines":lines})),
            "invalid lines",
        );
    }
    routes.invalid(
        &post("/api/agent/keys", json!({"agent":agent()})),
        "required field is missing",
    );
    for keys in [json!([]), json!(["ctrl-c"]), json!(vec!["y"; 9])] {
        routes.invalid(
            &post("/api/agent/keys", json!({"agent":agent(),"keys":keys})),
            "invalid keys",
        );
    }
    for bad in [
        json!({"id":"a","kind":"codex"}),
        json!({"id":"a","kind":"codex","session_id":"s","host":"x"}),
        json!({"id":" ","kind":"codex","session_id":"s"}),
    ] {
        routes.invalid(
            &post("/api/agent/focus", json!({"agent":bad})),
            "invalid agent",
        );
    }
    let terminal = |after: Value| post("/api/agent/term", json!({"agent":agent(),"after":after}));
    assert!(routes
        .accepted(
            &post("/api/agent/term", json!({"agent":agent()})),
            "terminal"
        )
        .get("after")
        .is_none());
    for bad in [Value::Null, json!("")] {
        routes.invalid(&terminal(bad), "invalid after");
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
    let mut routes = Routes::new(false);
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
            assert_eq!(routes.accepted(&request, "prompt"), operation);
        } else {
            routes.rejected(&request, 502, "failed", Some("Agent view failed"));
        }
    }
    let focus = post("/api/agent/focus", json!({"agent":agent()}));
    let list = get("/api/agents", &[]);
    for (_request, op, code, status, retry) in [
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
        let actual = envelope(agent_error(op, ViewFailure::Native(code, "native detail")));
        check_error(&actual, status, code, Some("native detail"), retry);
    }
    let actual = envelope(agent_error("focus", ViewFailure::Timeout));
    check_error(
        &actual,
        503,
        "unavailable",
        Some("Agent view timed out"),
        true,
    );
    let actual = envelope(agent_error("focus", ViewFailure::Cancel));
    check_error(
        &actual,
        503,
        "unavailable",
        Some("Agent view was cancelled"),
        true,
    );
}

#[test]
fn terminal_prompt_and_fork_early_rejections() {
    let mut routes = Routes::new(false);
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
        routes.accepted(&input(valid), "terminal_input");
    }
    for bad in [
        json!("bad base64"),
        json!({"mouse":"!"}),
        json!({"mouse":"YQ=="}),
        json!({"mouse":"G1tNICEhYQ=="}),
    ] {
        routes.invalid(&input(bad), "invalid data");
    }
    let answer = |agent: Value, submission: Value| {
        post(
            "/api/agent/question/answer",
            json!({"agent":agent,"run":"r","submission":submission}),
        )
    };
    let permission = json!({"token":TOKEN,"decision":"allow"});
    let claude = json!({"id":"a","kind":"claude","session_id":"s"});
    routes.accepted(&answer(claude, permission), "answer_question");
    routes.accepted(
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
        routes.invalid(
            &answer(agent(), json!({"token":TOKEN,"answers":answers})),
            message,
        );
    }
    routes.invalid(
        &answer(
            json!({"id":"a","kind":"claude","session_id":"s"}),
            json!({"token":TOKEN,"answers":[{"id":"color","choices":[0],"text":" \t"}]}),
        ),
        "Enter text for the custom answer or clear it if you selected a choice.",
    );
    let fork = post(
        "/api/agent/fork",
        json!({"agent":agent(),"kind":"codex","submission_id":format!("{TOKEN}.retry")}),
    );
    let message = "Choose a different provider";
    routes.invalid(&fork, message);

    routes.owns_read = false;
    routes.rejected(
        &raw("/api/agent/term/stream", "{"),
        403,
        "stream_refused",
        None,
    );
}

#[test]
fn launch_admission_checks_stateless_inputs() {
    let mut routes = Routes::new(false);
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
            routes.invalid(&request, "Use a server-qualified launch submission ID.");
        }
        routes.invalid(
            &status(&bad),
            "Use a server-qualified launch submission ID.",
        );
    }
    // The decoder forwards the original ID so the native owner can check receipts or staleness.
    routes.accepted(&dupe(&format!("{TOKEN}.")), "dupe");
    for (request, op) in [
        (launch(&qualified, "codex", existing.clone()), "launch"),
        (dupe(&qualified), "dupe"),
        (fork(&qualified, "custom_provider-2"), "fork"),
        (status(&qualified), "launch_status"),
    ] {
        assert_eq!(routes.accepted(&request, op)["submission_id"], qualified);
    }

    for kind in ["bad kind", "Codex", &"a".repeat(33)] {
        for request in [
            launch(&qualified, kind, existing.clone()),
            fork(&qualified, kind),
        ] {
            routes.invalid(&request, "Choose an offered provider.");
        }
    }

    routes.invalid(
        &launch(
            &qualified,
            "codex",
            json!({"type":"existing","path":"/tmp/bad\u{0}checkout"}),
        ),
        "Choose a valid absolute checkout path.",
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
            routes.accepted(&branch(valid), "launch")["checkout"]["branch"],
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
        routes.invalid(&branch(bad), "Enter a valid Git branch name.");
    }
}

#[test]
fn file_and_move_admission_leave_live_checks_to_owners() {
    let mut routes = Routes::new(false);
    let file = |path| post("/api/file", json!({"run":"r","path":path}));
    for valid in ["./notes.txt", "/tmp/run/notes.txt"] {
        routes.accepted(&file(valid), "file");
    }
    for bad in ["../notes.txt", "a/../notes.txt", "/tmp/../notes.txt", "."] {
        routes.invalid(
            &file(bad),
            "Choose a file inside the run’s working directory.",
        );
    }
    let move_tab = |incarnation| {
        post(
            "/api/agent/move",
            json!({"agent":agent(),"destination":{"type":"tab","group":0,"tab":1,"incarnation":incarnation}}),
        )
    };
    routes.accepted(&move_tab(TOKEN), "move");
    for bad in ["not-a-uuid"].into_iter().chain(UNISSUABLE_INCARNATIONS) {
        routes.invalid(&move_tab(bad), "Invalid destination tab incarnation.");
    }
}

#[test]
fn question_admission_checks_token_variant_and_typed_size() {
    let mut routes = Routes::new(false);
    let answer = |agent, submission| {
        post(
            "/api/agent/question/answer",
            json!({"agent":agent,"run":"r","submission":submission}),
        )
    };
    let claude = json!({"id":"a","kind":"claude","session_id":"s"});
    routes.invalid(
        &answer(
            agent(),
            json!({"token":"not-a-uuid","answers":[{"id":"color","choices":[0]}]}),
        ),
        "Invalid prompt token.",
    );
    let submission = json!({"token":TOKEN,"answers":[{"id":"color","choices":[0]}]});
    // The registered request decides, whichever agent it belongs to.
    routes.accepted(
        &answer(
            json!({"id":"a","kind":"my-agent","session_id":"s"}),
            submission.clone(),
        ),
        "answer_question",
    );
    routes.accepted(&answer(claude.clone(), submission), "answer_question");
    for decision in ["allow", "deny"] {
        routes.accepted(
            &answer(
                json!({"id":"a","kind":"my-agent","session_id":"s"}),
                json!({"token":TOKEN,"decision":decision}),
            ),
            "answer_question",
        );
    }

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
            routes.accepted(&request, "answer_question");
        } else {
            routes.invalid(
                &request,
                "Answers exceed 64 KiB. Shorten the text and try again.",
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

/// The host sends requests below `/api/plugins/<id>` to that section's plugin.
#[test]
fn web_section_prefix_holds_no_standard_route() {
    assert!(!ROUTES.is_empty());
    for route in ROUTES {
        assert!(
            !route.segments.starts_with(&["api", "plugins"]),
            "{:?}",
            route.segments
        );
    }
}
