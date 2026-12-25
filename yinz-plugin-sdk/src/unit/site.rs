use super::external::{answer, publish};
use yinz_plugin_sdk::{
    json, types::data::EventType, Capabilities, Event, Host, Json, Plugin, PluginCommand as C,
};

pub struct Site {
    pub mode: String,
    pub pending: std::collections::BTreeMap<String, u64>,
}

fn permission_pages(h: &mut Host<'_>) {
    h.raw_json(json!({"HttpAssets":{"prefix":"/static/","directory":"static"}}))
        .unwrap();
    publish(
        h,
        "/",
        r#"<main>selected permission app</main><script type="module" src="/static/app.js"></script>"#,
    );
    publish(h, "/login", "<main>selected permission login</main>");
}

fn pages(h: &mut Host<'_>, sections: bool) {
    let mut config = json!({"title":"yinz","poll":{"list_ms":3000,"tail_ms":2000,"usage_ms":60000,"screen_ms":250},"quick_keys":["1","2","3","enter","esc","up","down"],"timeouts":{"get_ms":10000,"post_ms":45000}});
    h.raw_json(json!({"HttpAssets":{"prefix":"/static/","directory":"static"}}))
        .unwrap();
    if sections {
        h.raw_json(
            json!({"HttpAssets":{"prefix":"/static/plugins/fixture/","directory":"sections"}}),
        )
        .unwrap();
        config["sections"]=Json::Array((1..=8).map(|n|{
            let id=match n{1=>"fixture".into(),2=>"fixture-broken".into(),_=>format!("filler-{n}")};
            let (label,module)=super::sections::describe(&id);
            json!({"id":id,"label":label,"module":format!("/static/plugins/fixture/{module}")})
        }).collect());
    }
    for (path, module, html) in [
        ("/", "app", r#"<div id="app"></div>"#),
        (
            "/login",
            "login",
            r#"<main class="login"><form id="login-form" action="/api/login" method="post"><label for="password">Password</label><input id="password" type="password" required><label for="label">Device name</label><input id="label"><label><input id="remember" type="checkbox">Remember this device</label><button id="login-submit">Sign in</button><p id="login-status" role="status"></p></form></main>"#,
        ),
    ] {
        publish(
            h,
            path,
            &format!(
                r#"<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><title>yinz</title><link rel="stylesheet" href="/static/app.css">{html}<script type="application/json" id="yinz-config">{config}</script><script type="module" src="/static/{module}.js"></script>"#
            ),
        );
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
fn component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
fn decorate(row: &mut Json) -> Option<String> {
    let annotations = row.as_object_mut()?.remove("pane_annotations")?;
    let issue = annotations["swamp.issue"]["id"].as_str()?;
    let href = format!(
        "#/a/{}?run={}&tab=timeline",
        component(row["id"].as_str()?),
        component(row["run"].as_str()?)
    );
    row["timeline_href"] = json!(href);
    row["badges"] = json!([{"text":issue,"tone":"info"}]);
    Some(format!(
        r#"<a href="{}">{}</a>"#,
        escape(&href),
        escape(issue)
    ))
}
fn present(mut data: Json, custom: bool) -> Json {
    if let Some(rows) = data["agents"].as_array_mut() {
        if custom {
            rows.retain(|row| row.get("fixture-hidden").is_none());
            rows.reverse();
        }
        for row in rows {
            let mut html = decorate(row).unwrap_or_default();
            if custom {
                row["badges"] = json!([{"text":"<new>","tone":"info"}]);
                html = format!(r#"<div class="custom-row">{}</div>"#, escape("<new>"));
            }
            let copies = json!({"source_row":row,"list":[row],"vector":[row],"label":"copy"});
            row["copies"] = copies;
            row["html"] = html.into();
        }
    } else if data.get("live").is_some() || data.get("run").is_some() {
        data["header_html"] = decorate(&mut data["live"]).unwrap_or_default().into();
    }
    data
}
impl Plugin for Site {
    const CAPABILITIES: Capabilities = Capabilities {
        web: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe([EventType::CustomMessage].into()))
            .unwrap();
        match self.mode.as_str() {
            "permission-peer" | "permission-selected" => {
                if self.mode == "permission-selected"
                    || h.raw_json(json!({"GetClientTimezone":{}})).unwrap() == "Asia/Kolkata"
                {
                    let selected = self.mode == "permission-selected";
                    h.wait_for_permissions(
                        vec![yinz_plugin_sdk::types::data::PermissionType::ReadFiles],
                        move |h, result| {
                            match result.unwrap() {
                                yinz_plugin_sdk::PermissionStatus::Denied if selected => {
                                    std::fs::write(
                                        std::env::current_exe().unwrap().with_file_name("denied"),
                                        "ReadFiles",
                                    )
                                    .unwrap();
                                },
                                yinz_plugin_sdk::PermissionStatus::Denied => {
                                    h.raw_json(json!({"RenameTab":[0,"permission-denied"]}))?;
                                },
                                yinz_plugin_sdk::PermissionStatus::Granted => permission_pages(h),
                            }
                            Ok(())
                        },
                    )
                    .unwrap();
                } else {
                    permission_pages(h);
                }
            },
            "unpublished" => {},
            "unpublishable" => publish(
                h,
                "/api/private",
                "private startup fixture /secret/path token",
            ),
            "publisher" => {
                publish(h, "/", "home");
                publish(h, "/login", "login");
            },
            _ => pages(h, self.mode == "sections"),
        }
    }
    fn web(&mut self, r: Json, h: &mut Host<'_>) {
        let id = r["id"].as_u64().unwrap();
        // A custom app also receives the routes that the builtin app gives to sections.
        if self.mode == "sections"
            && let [api, plugins, _, status] = r["segments"].as_array().unwrap().as_slice()
            && api == "api"
            && plugins == "plugins"
            && status == "status"
        {
            return answer(h, id, json!({"label":r["auth"]["label"]}).to_string());
        }
        let mut op = match (r["method"].as_str().unwrap(), r["path"].as_str().unwrap()) {
            ("GET", "/api/probe") if self.mode == "permission-peer" => {
                return answer(h, id, "selected authenticated app".into())
            },
            ("GET", "/api/fixture-section/status") if self.mode == "sections" => {
                return answer(h, id, json!({"label":r["auth"]["label"]}).to_string())
            },
            ("GET", "/api/agents") => json!({"op":"list"}),
            ("GET", "/api/agent/launch-choices") => json!({"op":"launch_choices"}),
            ("POST", "/api/agent/dupe") => {
                let body: Json = r["body"].as_str().unwrap().parse().unwrap();
                json!({"op":"dupe","agent":body["agent"],"submission_id":body["submission_id"]})
            },
            ("GET", "/api/history") => json!({"op":"history","run":r["query"]["run"]}),
            ("GET", "/api/hit") => {
                json!({"op":"hit","run":r["query"]["run"],"revision":r["query"]["revision"].as_str().and_then(|v|v.parse::<u64>().ok())})
            },
            _ => return error(h, id, 404),
        };
        if r["query"].get("pane_annotation_keys").is_some() {
            return error(h, id, 400);
        }
        if self.mode == "annotations" && op["op"] != "hit" {
            op["pane_annotation_keys"] = json!(["swamp.issue"]);
            if let Some(agent) = r["query"].get("agent") {
                op["agent"] = agent.clone();
            }
        }
        let key = format!("request-{id}");
        self.pending.insert(key.clone(), id);
        h.raw_json(json!({"AgentView":{"id":key,"request":op.to_string()}}))
            .unwrap();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if let Event::CustomMessage(name, body) = event
            && name == "agent-view-response"
        {
            let mut result: Json = body.parse().unwrap();
            if let Some(id) = result["id"]
                .as_str()
                .and_then(|key| self.pending.remove(key))
            {
                if let Some(ok) = result["reply"].get_mut("ok") {
                    answer(h, id, present(ok.take(), self.mode == "custom").to_string());
                } else {
                    error(h, id, 500);
                }
            }
        }
        false
    }
}
fn error(h: &mut Host<'_>, id: u64, status: u16) {
    let body = json!({"error":{"code":"invalid","message":"request failed"}});
    let response = json!({"status":status,"headers":{"content-type":"application/json"},"body":body.to_string()});
    h.raw_json(json!({"HttpRespond":{"request_id":id,"response":response.to_string()}}))
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        external::{Agent, Agents, Transport},
        testing::{parent, Harness},
        Actor,
    };

    #[test]
    fn external_fixture_callbacks_load() {
        fn check<P: Plugin>(plugin: P, count: usize) {
            let mut test = Harness::start(plugin, parent()).unwrap();
            test.respond_with(|_| Ok(json!(null)));
            assert!(
                test.load(
                    Actor {
                        id: 1,
                        generation: None
                    },
                    Default::default(),
                    false
                )
                .unwrap()
                .loaded
            );
            assert_eq!(test.commands().len(), count);
            test.verify().unwrap();
        }
        check(Agent::default(), 2);
        check(Agents::default(), 2);
        check(Transport::default(), 0);
    }

    #[test]
    fn external_fixture_custom_agent_order_escaping_and_correlation() {
        let plugin = Site {
            mode: "custom".into(),
            pending: [("expected".into(), 42)].into(),
        };
        let mut test = Harness::start(plugin, parent()).unwrap();
        test.respond_with(|_| Ok(json!(null)));
        let actor = Actor {
            id: 1,
            generation: None,
        };
        test.load(actor.clone(), Default::default(), false).unwrap();
        let count = test.commands().len();
        for key in ["stale", "expected", "expected"] {
            let reply = json!({"id":key,"reply":{"ok":{"agents":[{"id":"first"},{"fixture-hidden":true},{"id":"last","pane_annotations":{"secret":"private"}}]}}});
            test.update(
                actor.clone(),
                Event::CustomMessage("agent-view-response".into(), reply.to_string()),
            )
            .unwrap();
        }
        assert_eq!(test.commands().len(), count + 1);
        let response = json!(test.commands()[count].decoded);
        assert_eq!(response["HttpRespond"]["request_id"], 42);
        let wire: Json = response["HttpRespond"]["response"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let body: Json = wire["body"].as_str().unwrap().parse().unwrap();
        let rows = body["agents"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "last");
        assert_eq!(rows[1]["id"], "first");
        assert!(rows[0]["html"].as_str().unwrap().contains("&lt;new&gt;"));
        assert!(!body.to_string().contains("private"));
        test.verify().unwrap();
    }
}
