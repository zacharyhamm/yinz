//! Typed sections, requests and responses for the web interface.
//!
//! A loaded plugin adds a section to the builtin web app with [Host::register_web_section].
//! The browser imports the section's module, and authenticated requests at
//! `/api/plugins/<id>` and below arrive in [Plugin::web](crate::Plugin::web).
//!
//! ```
//! use std::collections::BTreeMap;
//! use yinz_plugin_sdk::{
//!     json, web::{Request, Response, Section}, Capabilities, Host, Json, Plugin,
//! };
//!
//! struct Lab;
//! impl Plugin for Lab {
//!     const CAPABILITIES: Capabilities = Capabilities { web: true, ..Capabilities::NONE };
//!     fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
//!         if let Err(error) = host.register_web_section(Section {
//!             id: "lab".into(),
//!             label: "Lab".into(),
//!             module: "main.js".into(),
//!             directory: "web".into(),
//!         }) {
//!             host.log(&error.to_string());
//!         }
//!     }
//!     fn web(&mut self, request: Json, host: &mut Host<'_>) {
//!         let sent = Request::parse(&request).and_then(|request| {
//!             let response = match request.section() {
//!                 Some(("lab", [path])) if path == "status" => {
//!                     Response::json(200, &json!({"ready": true}))
//!                 },
//!                 _ => Response::json(404, &json!({"error": {"code": "not_found"}})),
//!             };
//!             host.respond_web(request.id, response)
//!         });
//!         if let Err(error) = sent {
//!             host.log(&error.to_string());
//!         }
//!     }
//! }
//! ```
use crate::{json, Error, Host, Json, PluginCommand};
pub use yinz_types::data::{
    WebAgentCard as AgentCard, WebAgentCardField as AgentCardField,
    WebAgentCardLink as AgentCardLink, WebAgentTimeline as AgentTimeline,
    WebCardAction as CardAction, WebEventAction as EventAction,
};
pub use yinz_types::web::{WebAuth as Auth, WebMethod as Method};

/// A section of the builtin web app. The host checks every field; see `HttpSection` in the
/// protocol reference for the rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// Names the section's page, its files below `/static/plugins/<id>/` and its requests
    /// below `/api/plugins/<id>`. The first plugin to register an ID keeps it until it unloads.
    pub id: String,
    pub label: String,
    /// The `.js` file inside `directory` that exports `mount`.
    pub module: String,
    /// Relative to the plugin's directory. Its files are public, even signed out.
    pub directory: String,
}

/// A host-validated invocation. Only the host supplies this field, never the HTTP body.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentAction {
    pub card: String,
    pub id: String,
    pub agent: String,
    pub kind: String,
    pub session_id: String,
    pub event: Option<SelectedEvent>,
    /// Present only on explicit submission of a comment draft.
    pub comment: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SelectedEvent {
    pub run: String,
    pub revision: u64,
    pub kind: String,
    /// The exact retained reply for an assistant-only action.
    pub reply: Option<String>,
}

impl AgentAction {
    fn parse(value: &Json) -> Option<Self> {
        let text = |v: &Json| v.as_str().map(str::to_owned);
        let optional = |v: &Json| {
            if v.is_null() {
                Some(None)
            } else {
                text(v).map(Some)
            }
        };
        let agent = &value["agent"];
        let event = &value["event"];
        Some(Self {
            card: text(&value["card"])?,
            id: text(&value["id"])?,
            agent: text(&agent["id"])?,
            kind: text(&agent["kind"])?,
            session_id: text(&agent["session_id"])?,
            event: if event.is_null() {
                None
            } else {
                Some(SelectedEvent {
                    run: text(&event["run"])?,
                    revision: event["revision"].as_u64()?,
                    kind: text(&event["kind"])?,
                    reply: optional(&event["reply"])?,
                })
            },
            comment: optional(&value["comment"])?,
        })
    }
}

/// One authenticated request, as the host delivers it to [Plugin::web](crate::Plugin::web).
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    /// Answer this ID once with [Host::respond_web], now or from a later callback.
    pub id: u64,
    pub method: Method,
    pub path: String,
    /// The percent-decoded path segments.
    pub segments: Vec<String>,
    /// Decoded query pairs in request order, including repeated names.
    pub query: Vec<(String, String)>,
    /// The forwarded headers, with lowercase names.
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub agent_action: Option<AgentAction>,
    /// The browser session's public ID and label.
    pub auth: Auth,
    /// The attached client that the plugin acts for, or `None` in a detached session.
    pub client: Option<u32>,
    /// Unix milliseconds after which the host no longer waits for a response.
    pub deadline_ms: i64,
}

/// Bodies and queries can carry user text, so they are not printed.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("id", &self.id)
            .field("method", &self.method)
            .field("path", &self.path)
            .field("body_len", &self.body.as_ref().map(String::len))
            .finish_non_exhaustive()
    }
}

impl Request {
    /// Read the JSON passed to [Plugin::web](crate::Plugin::web). An error names the field and
    /// never quotes its value.
    pub fn parse(request: &Json) -> Result<Self, Error> {
        fn field<T>(name: &str, value: Option<T>) -> Result<T, Error> {
            value.ok_or_else(|| Error::Local(format!("invalid web request field {name}")))
        }
        let text = |name: &str| field(name, request[name].as_str().map(str::to_owned));
        let auth = |name: &str| field("auth", request["auth"][name].as_str().map(str::to_owned));
        Ok(Self {
            id: field("id", request["id"].as_u64())?,
            method: match request["method"].as_str() {
                Some("GET") => Method::Get,
                Some("HEAD") => Method::Head,
                Some("POST") => Method::Post,
                _ => return field("method", None),
            },
            path: text("path")?,
            segments: field(
                "segments",
                request["segments"].as_array().and_then(|segments| {
                    segments
                        .iter()
                        .map(|segment| segment.as_str().map(str::to_owned))
                        .collect()
                }),
            )?,
            query: field(
                "query_pairs",
                request["query_pairs"].as_array().and_then(|pairs| {
                    pairs
                        .iter()
                        .map(|pair| match pair.as_array()?.as_slice() {
                            [name, value] => {
                                Some((name.as_str()?.to_owned(), value.as_str()?.to_owned()))
                            },
                            _ => None,
                        })
                        .collect()
                }),
            )?,
            headers: field(
                "headers",
                request["headers"].as_object().and_then(|headers| {
                    headers
                        .iter()
                        .map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                        .collect()
                }),
            )?,
            agent_action: match &request["agent_action"] {
                Json::Null => None,
                action => Some(field("agent_action", AgentAction::parse(action))?),
            },
            body: match &request["body"] {
                Json::Null => None,
                body => Some(field("body", body.as_str().map(str::to_owned))?),
            },
            auth: Auth {
                session: auth("session")?,
                label: auth("label")?,
            },
            client: match &request["client"] {
                Json::Null => None,
                client => Some(field(
                    "client",
                    client.as_u64().and_then(|id| u32::try_from(id).ok()),
                )?),
            },
            deadline_ms: field("deadline_ms", request["deadline_ms"].as_i64())?,
        })
    }

    /// The section ID and the decoded segments after `/api/plugins/<id>`. `None` outside a
    /// section's routes, which only a configured web plugin receives.
    pub fn section(&self) -> Option<(&str, &[String])> {
        match self.segments.as_slice() {
            [api, plugins, id, rest @ ..] if api == "api" && plugins == "plugins" => {
                Some((id, rest))
            },
            _ => None,
        }
    }
}

/// A response to one request. The host checks the status, headers and size, and adds the
/// security headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    /// 200 to 599.
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}
impl Response {
    /// Open an editable draft. The app sends a second invocation only on Post comment.
    pub fn comment_draft(text: &str) -> Self {
        Self::json(200, &json!({"comment_draft":text}))
    }
    pub fn json(status: u16, body: &Json) -> Self {
        Self {
            status,
            headers: vec![(
                "content-type".into(),
                "application/json; charset=utf-8".into(),
            )],
            body: body.to_string(),
        }
    }
}

impl Host<'_> {
    /// Add a section to the builtin web app, or replace this plugin's section with the same ID.
    /// Register in `load` to keep the ID across a reload. A session without the builtin web app
    /// accepts and ignores a valid section.
    pub fn register_web_section(&mut self, section: Section) -> Result<(), Error> {
        self.call_unit(PluginCommand::HttpSection {
            id: section.id,
            label: section.label,
            module: section.module,
            directory: section.directory,
        })
    }

    /// Add or replace a mapping after [Self::register_web_section]. Register again on reload.
    /// The host reads only the named annotation and needs the publisher's ReadApplicationState
    /// grant. A missing field or invalid path omits the entire label.
    /// Set `inspector_label` and `link` to offer the section's `mountInspector` view
    /// on matching live agents. Set the annotation's `run` to the current recorded run
    /// or omit it for an agent without a run. The card ID identifies the tab in this plugin.
    pub fn register_web_agent_card(&mut self, card: AgentCard) -> Result<(), Error> {
        self.call_unit(PluginCommand::HttpAgentCard(card))
    }

    /// Answer a request delivered to this instance. The host ignores an ID that is unknown,
    /// already answered or past its deadline.
    pub fn respond_web(&mut self, request_id: u64, response: Response) -> Result<(), Error> {
        let headers: Json = response
            .headers
            .into_iter()
            .map(|(name, value)| (name, Json::from(value)))
            .collect();
        let response = json!({
            "status": response.status, "headers": headers, "body": response.body,
        });
        self.call_unit(PluginCommand::HttpRespond {
            request_id,
            response: response.to_string(),
        })
    }
}

#[cfg(test)]
#[path = "unit/web.rs"]
mod tests;
