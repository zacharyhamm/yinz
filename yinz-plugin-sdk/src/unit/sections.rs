//! A plugin that only adds sections to the builtin web app, through the typed API.
use yinz_plugin_sdk::{
    json,
    types::data::EventType,
    web::{
        AgentCard, AgentCardField, AgentCardLink, AgentTimeline, CardAction, EventAction, Request,
        Response, Section,
    },
    Capabilities, Error, Event, Host, Json, Plugin, PluginCommand as C,
};

/// The label and module of a fixture section. The browser checks expect these labels.
pub fn describe(id: &str) -> (String, &'static str) {
    match id {
        "lab" => ("Lab".into(), "main.js"),
        "fixture" => ("Fixture".into(), "main.js"),
        "fixture-broken" => ("Broken fixture".into(), "broken.js"),
        _ => match id.strip_prefix("filler-") {
            Some(n) => (format!("Fixture section with long name {n}"), "main.js"),
            None => (id.to_owned(), "main.js"),
        },
    }
}

fn issue_cards(section: &str) -> [AgentCard; 3] {
    let field = |id: &str, prefix: &str| AgentCard {
        id: id.into(),
        section: section.into(),
        key: "swamp.issue".into(),
        label: vec![AgentCardField {
            prefix: prefix.into(),
            field: id.into(),
        }],
        badge: false,
        link: None,
        action: None,
        inspector_label: None,
        timeline: None,
    };
    let mut issue = field("id", "#");
    issue.id = "issue".into();
    issue.label.push(AgentCardField {
        prefix: " · ".into(),
        field: "status".into(),
    });
    issue.badge = true;
    issue.inspector_label = Some(if section == "lab" { "Lab" } else { "Rival" }.into());
    issue.action = Some(CardAction {
        id: "inspect".into(),
        label: "Check issue".into(),
    });
    issue.timeline = Some(AgentTimeline {
        action: Some(EventAction {
            id: "comment".into(),
            label: "Draft comment".into(),
            assistant_reply: true,
        }),
        run_link: true,
        event_field: Some("note".into()),
    });
    issue.link = Some(AgentCardLink {
        page: "issues".into(),
        field: "id".into(),
    });
    [issue, field("title", ""), field("assignees", "Assignees: ")]
}

#[derive(Default)]
pub struct Sections {
    /// Panic in `load`, after registering.
    pub fail: bool,
    /// Ignore the configured IDs, like a version without its sections.
    pub without: bool,
    ids: Vec<String>,
    registrations: Vec<Json>,
    comments: Vec<Json>,
}

fn outcome<T>(result: Result<T, Error>) -> Json {
    match result {
        Ok(_) => Json::Null,
        Err(error) => error.to_string().into(),
    }
}

impl Sections {
    fn register(&self, h: &mut Host<'_>) -> Vec<Json> {
        self.ids
            .iter()
            .map(|id| {
                let (label, module) = describe(id);
                let result = h.register_web_section(Section {
                    id: id.clone(),
                    label,
                    module: module.into(),
                    directory: "sections".into(),
                });
                let result = result.and_then(|()| {
                    if matches!(id.as_str(), "lab" | "rival") {
                        issue_cards(id)
                            .into_iter()
                            .try_for_each(|card| h.register_web_agent_card(card))
                    } else {
                        Ok(())
                    }
                });
                json!({"id": id, "error": outcome(result)})
            })
            .collect()
    }
}

/// Leave a file beside the peer for the test to read.
fn leave(name: &str, text: &str) {
    let peer = std::env::current_exe().unwrap();
    std::fs::write(peer.with_file_name(name), text).unwrap();
}

/// Commands that stay reserved for the web app.
fn refusals(h: &mut Host<'_>) -> Json {
    let assets = h.command(C::HttpAssets {
        prefix: "/static/plugins/".into(),
        directory: "sections".into(),
    });
    let page = h.command(C::HttpPublish {
        path: "/".into(),
        content_type: "text/html; charset=utf-8".into(),
        body: "forbidden".into(),
    });
    let view = h.command(C::AgentView {
        id: "forbidden".into(),
        request: r#"{"op":"list"}"#.into(),
    });
    let sections = h.command(C::GetHttpSections);
    json!({"HttpAssets": outcome(assets), "HttpPublish": outcome(page),
        "AgentView": outcome(view), "GetHttpSections": outcome(sections)})
}

impl Plugin for Sections {
    const CAPABILITIES: Capabilities = Capabilities {
        web: true,
        ..Capabilities::NONE
    };
    fn load(
        &mut self,
        configuration: std::collections::BTreeMap<String, String>,
        h: &mut Host<'_>,
    ) {
        h.command(C::Subscribe([EventType::BeforeClose].into()))
            .unwrap();
        if !self.without {
            self.ids = configuration
                .get("sections")
                .map(|ids| ids.split(',').map(str::to_owned).collect())
                .unwrap_or_default();
        }
        self.registrations = self.register(h);
        assert!(!self.fail, "fixture load failure");
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if matches!(event, Event::BeforeClose) {
            let late = json!(self.register(h));
            leave("before-close", &late.to_string());
        }
        false
    }
    fn web(&mut self, request: Json, h: &mut Host<'_>) {
        let request = Request::parse(&request).unwrap();
        let (section, rest) = request.section().expect("a section route");
        let body = match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["yinz-agent-action"] => {
                let action = request.agent_action.as_ref().expect("host action");
                let receipt = json!({"section":section,"agent":action.agent,"conversation":action.session_id,
                    "card":action.card,"action":action.id,"client":request.client,"session":request.auth.session});
                match (&*action.id, &action.event, &action.comment) {
                    ("inspect", None, None) => receipt,
                    ("comment", Some(event), None) => {
                        let response = Response::comment_draft(event.reply.as_deref().unwrap());
                        return h.respond_web(request.id, response).unwrap();
                    },
                    ("comment", Some(event), Some(comment)) => {
                        assert!(event.reply.is_none());
                        self.comments.push(
                            json!({"run":event.run,"revision":event.revision,"comment":comment}),
                        );
                        receipt
                    },
                    _ => {
                        return h
                            .respond_web(
                                request.id,
                                Response::json(400, &json!({"error":{"code":"invalid"}})),
                            )
                            .unwrap()
                    },
                }
            },
            ["issues", id] => json!({
                "description":format!("Discussion of {section} #{id}"),
                "comments":["Check the affected agent", "Review the result"]
            }),
            ["comments"] => json!(self.comments),
            ["replace-card"] if request.method == yinz_plugin_sdk::web::Method::Post => {
                h.register_web_agent_card(issue_cards(section)[0].clone())
                    .unwrap();
                json!({"replaced":true})
            },
            ["status"] => json!({"section": section, "label": request.auth.label}),
            ["registrations"] => json!(self.registrations),
            ["refusals"] => refusals(h),
            // The host answers these when the instance goes away.
            ["held"] => return leave("held", ""),
            ["crash"] => panic!("fixture section crash"),
            _ => {
                let missing = json!({"error": {"code": "section_route"}});
                return h
                    .respond_web(request.id, Response::json(404, &missing))
                    .unwrap();
            },
        };
        h.respond_web(request.id, Response::json(200, &body))
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        testing::{parent, Harness},
        v1::{Operation, Web},
        Actor,
    };

    #[test]
    fn section_fixture_registers_its_configuration_and_answers_below_its_prefix() {
        let actor = Actor {
            id: 1,
            generation: None,
        };
        let mut test = Harness::start(Sections::default(), parent()).unwrap();
        test.respond_with(|_| Ok(Json::Null));
        let configuration = [("sections".into(), "fixture,filler-3,lab".into())].into();
        test.load(actor.clone(), configuration, false).unwrap();
        let commands = test.commands();
        let cards = issue_cards("lab");
        assert_eq!(commands.len(), 4 + cards.len());
        for (command, card) in commands[4..].iter().zip(cards) {
            assert_eq!(command.decoded, Some(C::HttpAgentCard(card)));
        }
        assert_eq!(
            commands[2].decoded,
            Some(C::HttpSection {
                id: "filler-3".into(),
                label: "Fixture section with long name 3".into(),
                module: "main.js".into(),
                directory: "sections".into(),
            })
        );
        for (segments, expected) in [
            (vec!["api", "plugins", "filler-3", "status"], 200),
            (vec!["api", "plugins", "fixture"], 404),
        ] {
            let request = json!({"id": 5, "method": "GET", "path": "", "segments": segments,
                "query_pairs": [], "headers": {}, "body": null, "client": null,
                "auth": {"session": "public", "label": "phone"}, "deadline_ms": 1});
            test.call(Some(actor.clone()), Operation::Web(Web { request }))
                .unwrap();
            let Some(C::HttpRespond {
                request_id: 5,
                response,
            }) = &test.commands().last().unwrap().decoded
            else {
                panic!("expected a response")
            };
            assert_eq!(response.parse::<Json>().unwrap()["status"], expected);
        }
        test.verify().unwrap();
    }
}
