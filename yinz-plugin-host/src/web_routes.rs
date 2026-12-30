//! Request admission for the standard app at the normalized WebRequest boundary.
//! The SDK builtin calls this in its runner process, so decoding holds no session state.
use super::{invalid, screen_lines, Checkout, MoveDestination, Operation, WebLaunch};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    path::{Component, Path as FilePath},
};
use uuid::{Uuid, Variant, Version};
use yinz_builtins::web_actions::{agent_error, response, Response as WebResponse, ViewFailure};
use yinz_process::questions::PromptSubmission;
use yinz_types::{
    agent::{
        control::{valid_web_identity, validate_submission_id, WebTerminalInput, WEB_KEYS},
        provider::valid_kind,
    },
    web::{
        decode_terminal_bytes, json_has_unique_keys, WebAuth, WebMethod, WebRequest,
        MAX_REQUEST_BODY,
    },
};

type Fields = Map<String, Value>;

#[derive(Clone, Copy)]
enum Field {
    Identity,
    Agent,
    Text(usize),
    /// Text to find in a prompt, which can hold tabs.
    PromptFilter(usize),
    Decimal(i64),
    Revisions,
    Cursor,
    Range,
    Object,
    Path,
    Id(usize),
    Prompt,
    Integer(u64, u64),
    TerminalData,
    Keys,
}
use Field::*;

enum Check {
    Required(&'static [&'static str]),
    History,
    Tools,
    Screen,
}
use Check::*;

struct Route {
    segments: &'static [&'static str],
    method: WebMethod,
    op: &'static str,
    fields: &'static [(&'static str, Field)],
    check: Check,
}

const AGENT: &[(&str, Field)] = &[("agent", Agent)];
const SUBMISSION: (&str, Field) = ("submission_id", Id(64));
const LAUNCH_ID: (&str, Field) = ("submission_id", Id(128));
const READER: &[(&str, Field)] = &[
    ("run", Identity),
    ("revision", Decimal(1)),
    ("tz", Text(64)),
];
const TERMINAL: &[(&str, Field)] = &[("agent", Agent), ("after", Identity)];

macro_rules! route {
    ($method:ident, [$($segment:literal),+], $op:literal, $fields:expr, $check:expr) => {
        Route { segments: &[$($segment),+], method: WebMethod::$method, op: $op, fields: $fields, check: $check }
    };
}

const ROUTES: &[Route] = &[
    route!(Get, ["api", "agents"], "list", &[], Required(&[])),
    route!(
        Get,
        ["api", "history"],
        "history",
        &[
            ("run", Identity),
            ("agent", Identity),
            ("query", Text(1024)),
            ("from", Decimal(0)),
            ("worker", Identity),
            ("before", Cursor),
            ("after_revision", Decimal(0)),
            ("tz", Text(64)),
        ],
        History
    ),
    route!(
        Get,
        ["api", "hit"],
        "hit",
        READER,
        Required(&["run", "revision"])
    ),
    route!(
        Get,
        ["api", "event"],
        "event",
        READER,
        Required(&["run", "revision"])
    ),
    route!(
        Post,
        ["api", "file"],
        "file",
        &[("run", Identity), ("path", Path)],
        Required(&["run", "path"])
    ),
    route!(
        Get,
        ["api", "tools"],
        "tools",
        &[
            ("run", Identity),
            ("revisions", Revisions),
            ("range", Range),
            ("before", Cursor),
            ("tz", Text(64)),
        ],
        Tools
    ),
    route!(
        Get,
        ["api", "usage"],
        "usage",
        &[("agent", Identity)],
        Required(&["agent"])
    ),
    route!(
        Post,
        ["api", "agent", "assistant-reply"],
        "assistant_reply",
        &[("agent", Agent), ("run", Identity), ("filter", Object),],
        Required(&["agent", "run", "filter"])
    ),
    route!(
        Get,
        ["api", "prompts"],
        "prompts",
        &[("query", PromptFilter(1024))],
        Required(&[])
    ),
    route!(
        Get,
        ["api", "agent", "launch-choices"],
        "launch_choices",
        &[("project", Identity)],
        Required(&[])
    ),
    route!(
        Post,
        ["api", "agent", "launch"],
        "launch",
        &[
            ("kind", Identity),
            ("project", Identity),
            ("checkout", Object),
            ("group", Integer(0, u32::MAX as u64)),
            LAUNCH_ID,
        ],
        Required(&["kind", "project", "checkout", "submission_id"])
    ),
    route!(
        Post,
        ["api", "agent", "dupe"],
        "dupe",
        &[("agent", Agent), LAUNCH_ID],
        Required(&["agent", "submission_id"])
    ),
    route!(
        Post,
        ["api", "agent", "fork"],
        "fork",
        &[("agent", Agent), LAUNCH_ID, ("kind", Identity)],
        Required(&["agent", "submission_id", "kind"])
    ),
    route!(
        Post,
        ["api", "agent", "launch-status"],
        "launch_status",
        &[("agent", Agent), LAUNCH_ID],
        Required(&["agent", "submission_id"])
    ),
    route!(
        Post,
        ["api", "agent", "destinations"],
        "destinations",
        AGENT,
        Required(&["agent"])
    ),
    route!(
        Post,
        ["api", "agent", "move"],
        "move",
        &[("agent", Agent), ("destination", Object)],
        Required(&["agent", "destination"])
    ),
    route!(
        Post,
        ["api", "agent", "close"],
        "close",
        AGENT,
        Required(&["agent"])
    ),
    route!(
        Post,
        ["api", "agent", "submission-status"],
        "submission_status",
        &[("agent", Agent), SUBMISSION],
        Required(&["agent", "submission_id"])
    ),
    route!(
        Post,
        ["api", "agent", "discard-submission"],
        "discard_submission",
        &[("agent", Agent), SUBMISSION],
        Required(&["agent", "submission_id"])
    ),
    route!(
        Post,
        ["api", "agent", "prompt"],
        "prompt",
        &[("agent", Agent), SUBMISSION, ("text", Prompt)],
        Required(&["agent", "submission_id", "text"])
    ),
    route!(
        Post,
        ["api", "agent", "focus"],
        "focus",
        AGENT,
        Required(&["agent"])
    ),
    route!(
        Post,
        ["api", "agent", "question", "answer"],
        "answer_question",
        &[("agent", Agent), ("run", Identity), ("submission", Object),],
        Required(&["agent", "run", "submission"])
    ),
    route!(
        Post,
        ["api", "agent", "term"],
        "terminal",
        TERMINAL,
        Required(&["agent"])
    ),
    route!(
        Post,
        ["api", "agent", "term", "input"],
        "terminal_input",
        &[("agent", Agent), ("data", TerminalData)],
        Required(&["agent", "data"])
    ),
    route!(
        Post,
        ["api", "agent", "term", "stream"],
        "terminal_stream",
        TERMINAL,
        Required(&["agent"])
    ),
    route!(
        Post,
        ["api", "agent", "screen"],
        "screen",
        &[("agent", Agent), ("lines", Integer(1, 200))],
        Screen
    ),
    route!(
        Post,
        ["api", "agent", "keys"],
        "keys",
        &[("agent", Agent), ("keys", Keys)],
        Required(&["agent", "keys"])
    ),
];

/// The parts of [`crate::web_requests::guest_request`] that admission reads.
#[derive(Deserialize)]
struct GuestRequest {
    id: u64,
    method: WebMethod,
    path: String,
    segments: Vec<String>,
    /// Ordered, with repeated keys. The guest's `query` map keeps only one value per key.
    query_pairs: Vec<(String, String)>,
    headers: BTreeMap<String, String>,
    body: Option<String>,
    auth: WebAuth,
    deadline_ms: i64,
}

impl From<GuestRequest> for WebRequest {
    fn from(guest: GuestRequest) -> Self {
        Self {
            id: guest.id,
            method: guest.method,
            path: guest.path,
            segments: guest.segments,
            query: guest.query_pairs,
            headers: guest.headers.into_iter().collect(),
            body: guest.body,
            auth: guest.auth,
            deadline_ms: guest.deadline_ms,
        }
    }
}

/// Admit one guest web request to the builtin app, which owns every standard route and asks for
/// no pane annotations. Returns the native agent-view operation, or the response that refuses it.
pub fn decode_web_request(guest: &Value) -> Result<Value, WebResponse> {
    decode_guest(guest, &[], true)
}

fn decode_guest(
    guest: &Value,
    annotation_keys: &[String],
    owns_terminal_read: bool,
) -> Result<Value, WebResponse> {
    let guest = GuestRequest::deserialize(guest).map_err(|_| internal())?;
    decode(&guest.into(), annotation_keys, owns_terminal_read)
}

/// A successful stream response must reselect POST /api/agent/term/input on the owning
/// app at reply time and grant input only if the standard handler is still selected.
fn decode(
    request: &WebRequest,
    annotation_keys: &[String],
    owns_terminal_read: bool,
) -> Result<Value, WebResponse> {
    let route = ROUTES
        .iter()
        .find(|route| request.segments == route.segments)
        .ok_or_else(|| response(404, "not_found", None))?;
    let method = if request.method == WebMethod::Head {
        WebMethod::Get
    } else {
        request.method
    };
    if route.method != method {
        return Err(response(405, "method_not_allowed", None));
    }
    if route.op == "terminal_stream" && !owns_terminal_read {
        return Err(response(403, "stream_refused", None));
    }
    let mut fields = if method == WebMethod::Post {
        let fields = body(request)?;
        for (name, value) in &fields {
            let field = route.field(name)?;
            if !field.valid(value) {
                return Err(invalid_response(&format!("invalid {name}")));
            }
        }
        fields
    } else {
        let mut fields = Fields::new();
        for (name, text) in &request.query {
            let field = route.field(name)?;
            if fields.contains_key(name) {
                return Err(invalid_response("duplicate parameter"));
            }
            let value = field
                .query(text)
                .ok_or_else(|| invalid_response(&format!("invalid {name}")))?;
            fields.insert(name.clone(), value);
        }
        fields
    };
    route.check.apply(&mut fields).map_err(invalid_response)?;
    if !annotation_keys.is_empty() && matches!(route.op, "list" | "history") {
        fields.insert("pane_annotation_keys".into(), json!(annotation_keys));
    }
    fields.insert("op".into(), json!(route.op));
    let value = Value::Object(fields);
    let encoded = serde_json::to_string(&value).map_err(|_| internal())?;
    if encoded.len() > 64 * 1024 {
        return Err(agent_error(route.op, ViewFailure::Sdk));
    }
    let operation = Operation::parse_with(&encoded, |_| invalid("invalid operation"))
        .map_err(|error| agent_error(route.op, ViewFailure::Native(error.code, &error.message)))?;
    // Stateless failures that the active app currently delegates to the live owners.
    match operation {
        Operation::TerminalInput { data, .. } => {
            let decoded = match data {
                WebTerminalInput::Bytes(bytes) => decode_terminal_bytes(&bytes, false).is_some(),
                WebTerminalInput::Mouse { mouse } => decode_terminal_bytes(&mouse, true).is_some(),
                WebTerminalInput::Key(_) => true,
            };
            if !decoded {
                return Err(invalid_response("invalid data"));
            }
        },
        Operation::Launch(WebLaunch {
            ref submission_id, ..
        })
        | Operation::Dupe {
            ref submission_id, ..
        }
        | Operation::Fork {
            ref submission_id, ..
        }
        | Operation::LaunchStatus {
            ref submission_id, ..
        } if !submission_id
            .split_once('.')
            .is_some_and(|(instance, _)| valid_incarnation(instance)) =>
        {
            return Err(invalid_response(
                "Use a server-qualified launch submission ID.",
            ));
        },
        Operation::Launch(WebLaunch { ref kind, .. }) | Operation::Fork { ref kind, .. }
            if !valid_kind(kind) =>
        {
            return Err(invalid_response("Choose an offered provider."));
        },
        Operation::Launch(WebLaunch { checkout, .. }) => match checkout {
            Checkout::Existing { path } if path.as_os_str().as_encoded_bytes().contains(&0) => {
                return Err(invalid_response("Choose a valid absolute checkout path."));
            },
            Checkout::New { branch } if !valid_checkout_branch(branch.trim()) => {
                return Err(invalid_response("Enter a valid Git branch name."));
            },
            _ => {},
        },
        Operation::Fork { agent, kind, .. } if agent.kind == kind => {
            return Err(invalid_response("Choose a different provider"));
        },
        Operation::Move {
            destination: MoveDestination::Tab { incarnation, .. },
            ..
        } if !valid_incarnation(&incarnation) => {
            return Err(invalid_response("Invalid destination tab incarnation."));
        },
        Operation::File { path, .. }
            if FilePath::new(&path).file_name().is_none()
                || FilePath::new(&path)
                    .components()
                    .any(|part| part == Component::ParentDir) =>
        {
            return Err(invalid_response(
                "Choose a file inside the run’s working directory.",
            ));
        },
        Operation::AnswerQuestion {
            agent, submission, ..
        } => {
            if Uuid::parse_str(submission.token()).is_err() {
                return Err(invalid_response("Invalid prompt token."));
            }
            if !submission.fits().map_err(|_| internal())? {
                return Err(invalid_response(
                    "Answers exceed 64 KiB. Shorten the text and try again.",
                ));
            }
            match submission {
                PromptSubmission::Permission(_) if agent.kind != "claude" => {
                    return Err(invalid_response(
                        "Only Claude supports permission responses.",
                    ));
                },
                PromptSubmission::Question(submission) => {
                    if !matches!(agent.kind.as_str(), "claude" | "codex") {
                        return Err(invalid_response(
                            "Only Claude and Codex support question responses.",
                        ));
                    }
                    if submission.answers.iter().any(|answer| {
                        answer
                            .text
                            .as_ref()
                            .is_some_and(|text| text.trim().is_empty())
                    }) {
                        return Err(invalid_response(
                            "Enter text for the custom answer or clear it if you selected a choice.",
                        ));
                    }
                    if submission.answers.is_empty()
                        || !submission.answers.iter().all(|answer| answer.valid_shape())
                    {
                        return Err(invalid_response(
                            "Choose a valid response for the open prompt.",
                        ));
                    }
                },
                _ => {},
            }
        },
        _ => {},
    }
    Ok(value)
}

fn valid_incarnation(text: &str) -> bool {
    Uuid::parse_str(text).is_ok_and(|id| {
        id.get_variant() == Variant::RFC4122
            && id.get_version() == Some(Version::Random)
            && id.hyphenated().to_string() == text
    })
}

fn valid_checkout_branch(branch: &str) -> bool {
    // Git can resolve previous-checkout shorthand against the selected repository.
    if let Some(index) = branch.strip_prefix("@{-").and_then(|s| s.strip_suffix('}')) {
        return index.parse::<i32>().is_ok_and(|index| index > 0);
    }
    // Literal branch syntax from git check-ref-format --branch.
    branch != "HEAD"
        && !branch.starts_with('-')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch
            .bytes()
            .any(|b| b <= b' ' || b == 127 || b"~^:?*[\\".contains(&b))
        && branch
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

impl Route {
    fn field(&self, name: &str) -> Result<Field, WebResponse> {
        self.fields
            .iter()
            .find_map(|&(key, field)| (key == name).then_some(field))
            .ok_or_else(|| invalid_response("unknown parameter"))
    }
}

impl Check {
    fn apply(&self, fields: &mut Fields) -> Result<(), &'static str> {
        let has = |name| fields.contains_key(name);
        match self {
            Required(names) if !names.iter().all(|name| has(*name)) => {
                Err("required field is missing")
            },
            History | Tools if !has("run") => Err("run is required"),
            History => {
                let cursor = has("before") || has("after_revision") || has("worker");
                if has("before") && has("after_revision") {
                    Err("before and after_revision are mutually exclusive")
                } else if has("from") && cursor {
                    Err("from cannot be combined with before, after_revision or worker")
                } else if fields
                    .get("query")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                    && cursor
                {
                    Err("query cannot be combined with before, after_revision or worker")
                } else {
                    Ok(())
                }
            },
            Tools if has("revisions") == has("range") => {
                Err("tools requires exactly one of revisions or range")
            },
            Tools if has("before") && !has("range") => Err("before requires range"),
            Screen if !has("agent") => Err("agent is required"),
            Screen => {
                fields
                    .entry("lines")
                    .or_insert_with(|| json!(screen_lines()));
                Ok(())
            },
            _ => Ok(()),
        }
    }
}

fn body(request: &WebRequest) -> Result<Fields, WebResponse> {
    let media = request
        .headers
        .iter()
        .rev()
        .find(|(name, _)| name == "content-type")
        .map(|(_, value)| value.split(';').next().unwrap_or_default().trim());
    let parsed = request
        .body
        .as_deref()
        .filter(|body| {
            body.len() <= MAX_REQUEST_BODY
                && media.is_some_and(|media| media.eq_ignore_ascii_case("application/json"))
        })
        .and_then(|body| serde_json::from_str(body).ok().map(|value| (body, value)))
        .ok_or_else(|| response(400, "bad_json", None))?;
    let (source, value) = parsed;
    if !bridge_depth(&value, 0) {
        return Err(internal());
    }
    let Value::Object(fields) = value else {
        return Err(invalid_response("request body must be a JSON object"));
    };
    if !json_has_unique_keys(source) {
        return Err(invalid_response("duplicate field"));
    }
    Ok(fields)
}

// Visit the retained JSON values from depth zero after serde has parsed the whole body.
fn bridge_depth(value: &Value, depth: usize) -> bool {
    depth <= 64
        && match value {
            Value::Array(values) => values.iter().all(|value| bridge_depth(value, depth + 1)),
            Value::Object(fields) => fields.values().all(|value| bridge_depth(value, depth + 1)),
            _ => true,
        }
}

fn bounded(text: &str, limit: usize, allowed: &[char]) -> bool {
    text.len() <= limit
        && text
            .chars()
            .all(|c| !c.is_control() || allowed.contains(&c))
}

fn identity(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.len() <= 512 && valid_web_identity(text))
}

fn exact_keys(value: &Value, keys: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
    })
}

fn cursor(value: &Value) -> bool {
    exact_keys(value, &["created_at_ms", "revision"])
        && value["revision"]
            .as_i64()
            .is_some_and(|revision| (1..i64::MAX).contains(&revision))
        && (value["created_at_ms"].is_null()
            || value["created_at_ms"]
                .as_i64()
                .is_some_and(|ms| (-377705116800000..=253402300799999).contains(&ms)))
}

fn decimal(text: &str, min: i64) -> Option<i64> {
    if text.is_empty() || text.len() > 19 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse()
        .ok()
        .filter(|value| (min..i64::MAX).contains(value))
}

impl Field {
    fn query(self, text: &str) -> Option<Value> {
        match self {
            Decimal(min) => decimal(text, min).map(Value::from),
            Revisions => {
                let revisions = text
                    .split(',')
                    .take(31)
                    .map(|part| decimal(part, 1))
                    .collect::<Option<Vec<_>>>()?;
                (revisions.len() <= 30).then(|| json!(revisions))
            },
            Cursor | Range if bounded(text, 4096, &[]) => serde_json::from_str(text)
                .ok()
                .filter(|value| self.valid(value)),
            _ => {
                let value = Value::from(text);
                self.valid(&value).then_some(value)
            },
        }
    }

    fn valid(self, value: &Value) -> bool {
        let text = |limit, allowed: &[char]| {
            value
                .as_str()
                .is_some_and(|text| bounded(text, limit, allowed))
        };
        match self {
            Identity => identity(value),
            Agent => {
                let keys = ["id", "kind", "session_id"];
                exact_keys(value, &keys) && keys.iter().all(|key| identity(&value[*key]))
            },
            Text(limit) => text(limit, &[]),
            PromptFilter(limit) => text(limit, &['\t']),
            Cursor => cursor(value),
            Range => {
                exact_keys(value, &["start", "end", "worker"])
                    && ["start", "end"]
                        .iter()
                        .all(|key| value[*key].is_null() || cursor(&value[*key]))
                    && (value["worker"].is_null() || identity(&value["worker"]))
            },
            Object => value.is_object(),
            Path => text(4096, &[]) && value.as_str().is_some_and(|text| !text.trim().is_empty()),
            Id(limit) => value
                .as_str()
                .is_some_and(|text| text.len() <= limit && validate_submission_id(text).is_ok()),
            Prompt => {
                text(32768, &['\n', '\t'])
                    && value.as_str().is_some_and(|text| !text.trim().is_empty())
            },
            Integer(min, max) => value.as_u64().is_some_and(|n| (min..=max).contains(&n)),
            TerminalData => {
                text(32768, &[])
                    || exact_keys(value, &["bare_key", "key_modifiers"])
                    || (exact_keys(value, &["mouse"])
                        && value["mouse"]
                            .as_str()
                            .is_some_and(|mouse| bounded(mouse, 32768, &[])))
            },
            Keys => value.as_array().is_some_and(|keys| {
                (1..=8).contains(&keys.len())
                    && keys
                        .iter()
                        .all(|key| key.as_str().is_some_and(|key| WEB_KEYS.contains(&key)))
            }),
            Decimal(_) | Revisions => false,
        }
    }
}

fn invalid_response(message: &str) -> WebResponse {
    response(400, "invalid", Some(message))
}

fn internal() -> WebResponse {
    response(500, "internal", None)
}

#[cfg(test)]
#[path = "unit/web_routes.rs"]
mod tests;
