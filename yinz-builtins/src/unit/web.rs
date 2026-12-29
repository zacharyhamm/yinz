use super::*;
use crate::web_actions::response;
use std::{cell::Cell, rc::Rc, time::Duration};
use yinz_plugin_sdk::{
    protocol,
    testing::{parent, Harness},
    types::{data::WebSection, units::FractionalSeconds},
    v1::{self, Port},
    Actor, PluginCommand as C, TypedReply,
};

/// Stands in for the plugin host's route decoder, which has its own tests.
fn decode(request: &Value) -> std::result::Result<Value, Response> {
    match request["path"].as_str().unwrap().strip_prefix("/api/") {
        Some("refused") => Err(response(400, "invalid", Some("fixture refusal"))),
        Some(op) => Ok(json!({"op": op})),
        None => Err(response(404, "not_found", None)),
    }
}

fn actor(id: u32) -> Actor {
    Actor {
        id,
        generation: None,
    }
}

fn configuration(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).into(), (*value).into()))
        .collect()
}

fn pages(configuration: &BTreeMap<String, String>, sections: &[WebSection]) -> [C; 2] {
    let sections: Vec<_> = sections.iter().map(|section| json!(section)).collect();
    [("/", "app"), ("/login", "login")].map(|(path, page)| C::HttpPublish {
        path: path.into(),
        content_type: "text/html; charset=utf-8".into(),
        body: web_render::document(&web_render::standard_context(
            page,
            &json!(configuration),
            &sections,
        ))
        .unwrap()
        .into_string(),
    })
}

/// The commands of a load that finds no sections. Its pages are those of an app without them.
fn publication(configuration: &BTreeMap<String, String>) -> Vec<C> {
    let mut commands = vec![
        C::Subscribe([EventType::CustomMessage].into()),
        C::GetHttpSections,
        C::HttpAssets {
            prefix: "/static/".into(),
            directory: "builtin:web/static".into(),
        },
    ];
    commands.extend(pages(configuration, &[]));
    commands
}

fn section(id: &str, label: &str) -> WebSection {
    WebSection {
        id: id.into(),
        label: label.into(),
        module: format!("/static/plugins/{id}/main.js"),
        registration: "a".repeat(32),
    }
}

struct App {
    sdk: Harness<Web>,
    clock: Rc<Cell<ClockSample>>,
    views: u64,
}

impl App {
    fn start() -> Self {
        let clock = Rc::new(Cell::new(ClockSample {
            epoch_ms: 0,
            monotonic: Instant::now(),
        }));
        let sample = clock.clone();
        let web = Web::with_clock(decode, move || sample.get());
        Self {
            sdk: Harness::start(web, parent()).unwrap(),
            clock,
            views: 0,
        }
    }

    fn open(pairs: &[(&str, &str)]) -> Self {
        let mut app = Self::start();
        let configuration = configuration(pairs);
        for command in publication(&configuration) {
            app.unit(command);
        }
        let loaded = app.sdk.load(actor(1), configuration, false).unwrap();
        assert_eq!(loaded.value, Ok(v1::Value::Unit));
        assert!(!loaded.render_requested);
        assert_eq!(loaded.diagnostics, Port::default());
        app.sdk.verify().unwrap();
        app
    }

    fn unit(&mut self, command: C) {
        let reply = match command {
            C::GetHttpSections => TypedReply::WebSections(vec![]),
            _ => TypedReply::Unit(()),
        };
        self.sdk.expect(command, reply).unwrap();
    }

    fn sections_changed(&mut self) -> v1::Finished {
        let event = Event::CustomMessage("web-sections-changed".into(), String::new());
        let done = self.sdk.update(actor(1), event).unwrap();
        assert_eq!(done.value, Ok(v1::Value::Unit), "{done:?}");
        assert!(!done.render_requested);
        done
    }

    fn arm(&mut self, seconds: f64) {
        self.unit(C::Subscribe([EventType::Timer].into()));
        self.unit(C::SetTimeout(FractionalSeconds::new(seconds)));
    }

    fn disarm(&mut self) {
        self.unit(C::Unsubscribe([EventType::Timer].into()));
    }

    fn advance(&mut self, elapsed: Duration) {
        let mut sample = self.clock.get();
        sample.epoch_ms += elapsed.as_millis() as i64;
        sample.monotonic += elapsed;
        self.clock.set(sample);
        self.sdk.advance(elapsed).unwrap();
    }

    fn web(&mut self, client: &Actor, id: u64, path: &str, deadline_ms: i64) {
        let request = json!({"id": id, "path": path, "deadline_ms": deadline_ms});
        let done = self
            .sdk
            .call(
                Some(client.clone()),
                v1::Operation::Web(v1::Web { request }),
            )
            .unwrap();
        assert_eq!(done.value, Ok(v1::Value::Unit), "{done:?}");
    }

    /// Admit a request and return the agent view it waits for.
    fn view(&mut self, client: &Actor, id: u64, op: &str, deadline_ms: i64) -> String {
        self.views += 1;
        let view = format!("web:1:{}", self.views);
        self.unit(C::AgentView {
            id: view.clone(),
            request: json!({"op": op}).to_string(),
        });
        self.web(client, id, &format!("/api/{op}"), deadline_ms);
        view
    }

    fn reply(&mut self, client: &Actor, view: &str, reply: Value) {
        let event = Event::CustomMessage(
            "agent-view-response".into(),
            json!({"id": view, "reply": reply}).to_string(),
        );
        self.update(client, event);
    }

    fn update(&mut self, client: &Actor, event: Event) {
        let done = self.sdk.update(client.clone(), event).unwrap();
        assert_eq!(done.value, Ok(v1::Value::Unit), "{done:?}");
        assert!(!done.render_requested);
    }

    fn respond(&mut self, id: u64, status: u16, body: &Value) {
        let mut headers = json!({
            "cache-control": "no-store",
            "content-type": "application/json; charset=utf-8",
        });
        if status == 503 {
            headers["retry-after"] = "5".into();
        }
        self.unit(C::HttpRespond {
            request_id: id,
            response: json!({"status": status, "headers": headers, "body": body.to_string()})
                .to_string(),
        });
    }

    /// One request from admission to its enriched answer.
    fn answer(&mut self, id: u64, op: &str, native: Value, expected: &Value) {
        let client = actor(1);
        self.arm(40.0);
        let view = self.view(&client, id, op, i64::MAX);
        self.respond(id, 200, expected);
        self.disarm();
        self.reply(&client, &view, json!({"ok": native}));
        self.sdk.verify().unwrap();
    }
}

#[test]
fn load_publishes_assets_then_escaped_pages_with_a_whitelisted_bootstrap() {
    assert!(!Web::pane(&BTreeMap::new()));
    let app = App::open(&[
        ("title", "</title><script>x</script>"),
        ("secret", "do-not-publish"),
        ("sections", "[]"),
    ]);
    let pages: Vec<_> = app
        .sdk
        .commands()
        .iter()
        .filter_map(|command| match &command.decoded {
            Some(C::HttpPublish { path, body, .. }) => Some((path.as_str(), body)),
            _ => None,
        })
        .collect();
    let [("/", shell), ("/login", login)] = pages[..] else {
        panic!("unexpected pages {pages:?}");
    };
    for page in [shell, login] {
        for part in [
            "<!doctype html>",
            "<title>&lt;/title&gt;&lt;script&gt;x&lt;/script&gt;</title>",
            r"\u003c/title\u003e\u003cscript\u003ex\u003c/script\u003e",
            r#""list_ms":3000"#,
            r#""tail_ms":2000"#,
            r#""usage_ms":60000"#,
            r#""screen_ms":250"#,
            r#""quick_keys":["1","2","3","enter","esc","up","down"]"#,
            r#""get_ms":10000"#,
            r#""post_ms":45000"#,
        ] {
            assert!(page.contains(part), "{part} in {page}");
        }
        for part in ["<script>x", "do-not-publish", r#""sections""#] {
            assert!(!page.contains(part), "{part} in {page}");
        }
    }
    assert!(shell.contains(r#"<div id="app"></div>"#));
    assert!(shell.contains(r#"<script src="/static/app.js" type="module"></script>"#));
    assert!(login.contains(r#"<form action="/api/login" id="login-form" method="post">"#));
    assert!(login.contains(r#"<script src="/static/login.js" type="module"></script>"#));
}

#[test]
fn an_unusable_title_falls_back_to_the_product_name() {
    for title in ["", "  ", &"x".repeat(65), "a\nb"] {
        let app = App::open(&[("title", title)]);
        let commands = app.sdk.commands();
        let Some(C::HttpPublish { body, .. }) = &commands.last().unwrap().decoded else {
            panic!("expected the login page last");
        };
        assert!(body.contains("<title>yinz</title>"), "{title:?}: {body}");
        assert!(body.contains(r#""title":"yinz""#), "{title:?}: {body}");
    }
}

#[test]
fn a_refused_publication_step_fails_the_load_with_a_readable_diagnostic() {
    let configuration = configuration(&[("title", "private title"), ("secret", "private")]);
    let steps = [
        "subscribe to agent view replies",
        "read the plugin sections",
        "publish builtin:web/static",
        "publish page /",
        "publish page /login",
    ];
    for (failing, step) in steps.into_iter().enumerate() {
        let mut app = App::start();
        for (index, command) in publication(&configuration).into_iter().enumerate() {
            if index < failing {
                app.unit(command);
            } else if index == failing {
                app.sdk.expect_raw(
                    protocol::encode_command(command).unwrap(),
                    Err("fixture refusal".into()),
                );
            }
        }
        let loaded = app
            .sdk
            .load(actor(1), configuration.clone(), false)
            .unwrap();
        let error = format!("{:?}", loaded.value.unwrap_err());
        assert!(
            error.contains(&format!("web app: {step}: host: fixture refusal")),
            "{error}"
        );
        assert!(!error.contains("private"), "{error}");
        assert_eq!(app.sdk.commands().len(), failing + 1);
        app.sdk.verify_script().unwrap();
    }
}

#[test]
fn a_load_lists_the_sections_registered_before_it() {
    let mut app = App::start();
    let configuration = configuration(&[("title", "Lab")]);
    let sections = [section("lab", "Lab </script>"), section("runs", "Runs")];
    app.unit(C::Subscribe([EventType::CustomMessage].into()));
    app.sdk
        .expect(
            C::GetHttpSections,
            TypedReply::WebSections(sections.to_vec()),
        )
        .unwrap();
    app.unit(C::HttpAssets {
        prefix: "/static/".into(),
        directory: "builtin:web/static".into(),
    });
    for page in pages(&configuration, &sections) {
        let C::HttpPublish { body, .. } = &page else {
            unreachable!()
        };
        assert!(body.contains(r#""sections":[{"id":"lab""#), "{body}");
        assert!(!body.contains("Lab </script>"), "{body}");
        app.unit(page);
    }
    let loaded = app.sdk.load(actor(1), configuration, false).unwrap();
    assert_eq!(loaded.value, Ok(v1::Value::Unit));
    app.sdk.verify().unwrap();
}

#[test]
fn a_section_change_republishes_only_the_pages_with_the_loaded_configuration() {
    let pairs = [("title", "Kept title")];
    let mut app = App::open(&pairs);
    let configuration = configuration(&pairs);
    for sections in [vec![section("lab", "Lab")], vec![]] {
        app.sdk
            .expect(
                C::GetHttpSections,
                TypedReply::WebSections(sections.clone()),
            )
            .unwrap();
        for page in pages(&configuration, &sections) {
            app.unit(page);
        }
        assert_eq!(app.sections_changed().diagnostics, Port::default());
    }
    app.sdk.verify().unwrap();
}

#[test]
fn a_failed_section_change_is_logged_and_the_app_keeps_answering() {
    let mut app = App::open(&[]);
    app.sdk.expect_raw(
        protocol::encode_command(C::GetHttpSections).unwrap(),
        Err("fixture refusal".into()),
    );
    assert_eq!(
        app.sections_changed().diagnostics,
        Port::Text(
            "cannot update the app's sections: read the plugin sections: host: fixture refusal\n"
                .into()
        )
    );
    app.answer(1, "usage", json!({"usage":null}), &json!({"usage":null}));
    app.sdk.verify_script().unwrap();
}

#[test]
fn every_enriched_route_renders_the_standard_markup() {
    let mut app = App::open(&[]);
    let html = |html: Result<web_render::Html>| Value::String(html.unwrap().into_string());

    let row = json!({"id":"live:main:7","pane":"7","provider":"claude","state":"waiting",
        "model":"<opus>","effort":"high",
        "status":"needs input","glyph":"?","title":"<b>","project":"yinz","branch":"main"});
    let mut decorated = row.clone();
    decorated["html"] = html(web_render::row(&row));
    assert!(decorated["html"]
        .as_str()
        .unwrap()
        .contains("claude · &lt;opus&gt; · high"));
    app.answer(
        1,
        "list",
        json!({"session":"main","agents":[row]}),
        &json!({"session":"main","agents":[decorated]}),
    );

    let header = json!({"task":"<task>","status":"Waiting","project":"yinz","branch":"main",
        "session_id":"session s","details":"<details>"});
    let events = [
        json!({"kind":"assistant","markdown":"**bold** <img>","range":null}),
        json!({"kind":"tool_call","markdown":"<script>","range":null}),
    ];
    let page = json!({"live":row,"header":header,"events":events});
    let mut enriched = page.clone();
    for (event, input) in enriched["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(&events)
    {
        let rendered = web_render::event(input, None, false).unwrap();
        event["html"] = html(Ok(rendered.html));
    }
    enriched["header_html"] = html(web_render::header(&page));
    let fields = enriched["header_html"].as_str().unwrap();
    assert!(fields.contains("<dt>Model</dt><dd>&lt;opus&gt;</dd>"));
    assert!(fields.contains("<dt>Effort</dt><dd>high</dd>"));
    enriched["details_html"] = html(web_render::details(&header));
    assert_eq!(
        enriched["details_html"],
        "<pre class=\"details\">&lt;details&gt;</pre>"
    );
    app.answer(2, "history", page.clone(), &enriched);
    app.answer(3, "hit", page, &enriched);

    let reader = json!({"header":"<Tool>","markdown":"# Title","tool":"{\"cmd\":\"<rm>\"}"});
    let mut enriched = reader.clone();
    enriched["html"] = html(Ok(web_render::reader(&reader, None, false).unwrap().html));
    app.answer(4, "event", reader.clone(), &enriched);
    app.answer(5, "tools", reader, &enriched);

    let screen = json!({"response":{"outcome":"ok","output":"$ <b>&\n"}});
    let mut enriched = screen.clone();
    enriched["html"] = "<pre class=\"screen\">$ &lt;b&gt;&amp;\n</pre>".into();
    app.answer(6, "screen", screen, &enriched);

    // The app owns the input route, so an admitted terminal stream may send input.
    app.answer(
        7,
        "terminal_stream",
        json!({"response":{"outcome":"ok"}}),
        &json!({"response":{"outcome":"ok"},"input":true}),
    );
    app.answer(8, "usage", json!({"usage":null}), &json!({"usage":null}));
}

#[test]
fn refused_routes_answer_at_once_and_malformed_requests_are_dropped() {
    let mut app = App::open(&[]);
    let client = actor(1);
    app.respond(
        1,
        400,
        &json!({"error":{"code":"invalid","message":"fixture refusal"}}),
    );
    app.web(&client, 1, "/api/refused", i64::MAX);
    app.web(&client, 1, "/api/refused", i64::MAX);
    app.respond(2, 404, &json!({"error":{"code":"not_found"}}));
    app.web(&client, 2, "/elsewhere", i64::MAX);

    let request = json!({"path": "/api/usage"});
    let dropped = app
        .sdk
        .call(Some(client), v1::Operation::Web(v1::Web { request }))
        .unwrap();
    assert_eq!(dropped.value, Ok(v1::Value::Unit));
    assert_eq!(
        dropped.diagnostics,
        Port::Text("web request has no ID or deadline\n".into())
    );
    app.sdk.verify_script().unwrap();
}

#[test]
fn a_reply_settles_its_request_once_under_the_original_actor() {
    let mut app = App::open(&[]);
    let (origin, other) = (actor(2), actor(1));
    app.arm(40.0);
    let view = app.view(&origin, 1, "usage", i64::MAX);
    // Nothing here depends on the client that made the request still being attached.
    app.reply(&other, &view, json!({"ok": "stale"}));
    app.respond(1, 200, &json!({"usage": null}));
    app.disarm();
    let sent = app.sdk.commands().len();
    app.reply(&origin, &view, json!({"ok": {"usage": null}}));
    assert_eq!(
        app.sdk.commands()[sent].call.actor,
        Some(Some(origin.clone()))
    );
    app.reply(&origin, &view, json!({"ok": {"usage": null}}));
    app.web(&origin, 1, "/api/usage", i64::MAX);
    app.sdk.verify().unwrap();
}

#[test]
fn requests_without_a_reply_expire_and_release_their_slots_and_timers() {
    let mut app = App::open(&[]);
    let departed = actor(2);
    app.arm(40.0);
    let views: Vec<_> = (1..=64)
        .map(|id| app.view(&departed, id, "usage", 90_000))
        .collect();
    app.unit(C::HttpRespond {
        request_id: 65,
        response: serde_json::to_string(&json!({
            "status": 503,
            "headers": {
                "cache-control": "no-store",
                "content-type": "application/json; charset=utf-8",
            },
            "body": json!({"error":{"code":"busy"}}).to_string(),
        }))
        .unwrap(),
    });
    app.web(&departed, 65, "/api/usage", 90_000);

    app.advance(Duration::from_secs(40));
    let timeout = json!({"error":{"code":"unavailable","message":"Agent view timed out"}});
    for id in 1..=64 {
        app.respond(id, 503, &timeout);
    }
    app.disarm();
    app.update(&departed, Event::Timer(FractionalSeconds::new(40.0)));

    // Every slot is free again, and late replies are ignored.
    app.reply(&departed, &views[0], json!({"ok": {}}));
    app.arm(40.0);
    let view = app.view(&actor(1), 66, "usage", 90_000);
    app.respond(66, 200, &json!({"usage": null}));
    app.disarm();
    app.reply(&actor(1), &view, json!({"ok": {"usage": null}}));
    app.sdk.verify().unwrap();
}

#[test]
fn unload_drops_pending_requests_and_ignores_later_replies() {
    let mut app = App::open(&[]);
    let client = actor(1);
    app.arm(40.0);
    let view = app.view(&client, 1, "usage", i64::MAX);
    app.disarm();
    let done = app
        .sdk
        .call(Some(client.clone()), v1::Operation::Unload)
        .unwrap();
    assert_eq!(done.value, Ok(v1::Value::Unit));
    app.reply(&client, &view, json!({"ok": {"usage": null}}));
    app.sdk.verify().unwrap();
}
