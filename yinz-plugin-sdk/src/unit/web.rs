use super::*;
use crate::{
    testing::{parent, Harness},
    types::data::PluginCommand as C,
    v1::{Operation, Value, Web},
    Actor, Capabilities, Plugin, TypedReply,
};
use std::collections::BTreeMap;

fn guest() -> Json {
    json!({
        "id": 7, "method": "POST", "path": "/api/plugins/lab/runs/a%20b",
        "segments": ["api", "plugins", "lab", "runs", "a b"],
        "query": {"x": "2"}, "query_pairs": [["x", "1"], ["x", "2"]],
        "headers": {"accept": "application/json"}, "body": "{}",
        "auth": {"session": "public", "label": "phone"},
        "client": 3, "attached": true, "server": {"session": "main"}, "deadline_ms": 90,
    })
}

fn section(id: &str) -> Section {
    Section {
        id: id.into(),
        label: "Lab".into(),
        module: "main.js".into(),
        directory: "web".into(),
    }
}

fn command(id: &str) -> C {
    C::HttpSection {
        id: id.into(),
        label: "Lab".into(),
        module: "main.js".into(),
        directory: "web".into(),
    }
}

/// Registers two sections and answers with what it was asked.
#[derive(Default)]
struct Lab(Vec<Result<(), String>>);
impl Plugin for Lab {
    const CAPABILITIES: Capabilities = Capabilities {
        web: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        for id in ["lab", "taken"] {
            self.0.push(
                host.register_web_section(section(id))
                    .map_err(|e| e.to_string()),
            );
        }
    }
    fn web(&mut self, request: Json, host: &mut Host<'_>) {
        let request = Request::parse(&request).unwrap();
        let (id, rest) = request.section().unwrap();
        let body = json!({"section": id, "rest": rest, "registered": self.0});
        host.respond_web(request.id, Response::json(200, &body))
            .unwrap();
    }
}

#[test]
fn a_section_registers_and_answers_its_requests() {
    let actor = Actor {
        id: 1,
        generation: None,
    };
    let mut test = Harness::start(Lab::default(), parent()).unwrap();
    test.expect(command("lab"), TypedReply::Unit(())).unwrap();
    test.expect_raw(
        crate::protocol::encode_command(command("taken")).unwrap(),
        Err("section taken belongs to another plugin".into()),
    );
    test.load(actor.clone(), BTreeMap::new(), false).unwrap();
    let body = json!({"section": "lab", "rest": ["runs", "a b"], "registered": [
        {"Ok": null}, {"Err": "host: section taken belongs to another plugin"},
    ]});
    test.expect(
        C::HttpRespond {
            request_id: 7,
            response: json!({
                "status": 200,
                "headers": {"content-type": "application/json; charset=utf-8"},
                "body": body.to_string(),
            })
            .to_string(),
        },
        TypedReply::Unit(()),
    )
    .unwrap();
    let done = test
        .call(Some(actor), Operation::Web(Web { request: guest() }))
        .unwrap();
    assert_eq!(done.value, Ok(Value::Unit));
    test.verify().unwrap();
}

#[test]
fn a_request_keeps_ordered_queries_and_optional_fields() {
    let request = Request::parse(&guest()).unwrap();
    assert_eq!(request.method, Method::Post);
    assert_eq!(
        request.query,
        [("x".into(), "1".into()), ("x".into(), "2".into())]
    );
    assert_eq!(
        request.headers,
        [("accept".into(), "application/json".into())]
    );
    assert_eq!(request.body.as_deref(), Some("{}"));
    assert_eq!(request.auth.label, "phone");
    assert_eq!((request.client, request.deadline_ms), (Some(3), 90));
    let mut detached = guest();
    detached["client"] = Json::Null;
    detached["body"] = Json::Null;
    let detached = Request::parse(&detached).unwrap();
    assert_eq!((detached.client, detached.body), (None, None));
}

#[test]
fn only_section_routes_have_a_section() {
    let section = |segments: &[&str]| {
        let mut request = Request::parse(&guest()).unwrap();
        request.segments = segments.iter().map(|&s| s.into()).collect();
        request
            .section()
            .map(|(id, rest)| (id.to_owned(), rest.to_vec()))
    };
    assert_eq!(
        section(&["api", "plugins", "lab"]),
        Some(("lab".into(), vec![]))
    );
    for other in [
        &["api", "plugins"][..],
        &["api", "agents", "lab"],
        &["plugins", "lab", "x"],
        &[],
    ] {
        assert_eq!(section(other), None);
    }
}

#[test]
fn a_malformed_request_names_the_field_without_its_value() {
    for (field, invalid) in [
        ("id", json!(-1)),
        ("method", json!("PUT secret")),
        ("path", Json::Null),
        ("segments", json!(["api", 1])),
        ("query_pairs", json!([["secret"]])),
        ("headers", json!({"accept": 1})),
        ("body", json!(["secret"])),
        ("auth", json!({"label": "secret"})),
        ("client", json!("secret")),
        ("deadline_ms", json!("secret")),
    ] {
        let mut request = guest();
        request[field] = invalid;
        let error = Request::parse(&request).unwrap_err().to_string();
        assert_eq!(error, format!("SDK: invalid web request field {field}"));
    }
    let printed = format!("{:?}", Request::parse(&guest()).unwrap());
    assert!(printed.contains("body_len"), "{printed}");
    assert!(!printed.contains("phone"), "{printed}");
}

#[test]
fn section_action_is_host_metadata_and_never_parsed_from_the_body() {
    let mut raw = guest();
    let action = json!({"id":"comment","card":"issue","agent":{"id":"t1","kind":"codex","session_id":"c1"},
        "event":{"run":"r1","revision":3,"kind":"message","reply":"private selected reply"}});
    raw["body"] = json!(action.to_string());
    assert!(Request::parse(&raw).unwrap().agent_action.is_none());
    raw["agent_action"] = action;
    raw["body"] = Json::Null;
    let request = Request::parse(&raw).unwrap();
    assert!(!format!("{request:?}").contains("private"));
    let selected = request.agent_action.unwrap();
    assert_eq!(selected.session_id, "c1");
    let event = selected.event.unwrap();
    assert_eq!(event.revision, 3);
    assert_eq!(event.reply.as_deref(), Some("private selected reply"));
    raw["agent_action"]["event"]["revision"] = Json::Null;
    assert!(Request::parse(&raw).is_err());
}
