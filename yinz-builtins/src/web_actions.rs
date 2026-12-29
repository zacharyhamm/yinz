//! Standard web agent actions after route admission.
//!
//! A web app has no render owner, so the host never sends it `RetireClient`. A request belongs
//! to a browser, not to the terminal client it ran under, and can still complete after that
//! client detaches. Each request is therefore fenced where its answer is delivered: only a reply
//! for its view under its original actor settles it, once. The HTTP deadline, the 40 second view
//! cap and unload release the rest, and the host drops answers from a replaced generation.

use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
    time::{Duration, Instant},
};
use yinz_errors::prelude::*;
use yinz_plugin_sdk::{Actor, Event, Host, PluginCommand, TaskId, WaitSetupError};

const MAX_ACTIVE: usize = 64;
const MAX_RECENT: usize = 1024;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const MAX_JSON_ITEMS: usize = 100_000;
const VIEW_CAP: Duration = Duration::from_secs(40);
const VIEW_REPLY: &str = "agent-view-response";

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl Response {
    fn json(status: u16, body: String) -> Self {
        Self {
            status,
            headers: [
                (
                    "content-type".into(),
                    "application/json; charset=utf-8".into(),
                ),
                ("cache-control".into(), "no-store".into()),
            ]
            .into(),
            body,
        }
    }
}

pub fn response(status: u16, code: &str, message: Option<&str>) -> Response {
    let error = match message {
        Some(message) => json!({"code":code,"message":message}),
        None => json!({"code":code}),
    };
    let mut response = Response::json(status, json!({"error":error}).to_string());
    if status == 503 && matches!(code, "paused" | "unavailable") {
        response.headers.insert("retry-after".into(), "5".into());
    }
    response
}

#[derive(Clone, Copy)]
pub enum ViewFailure<'a> {
    Native(&'a str, &'a str),
    Timeout,
    Cancel,
    Sdk,
}

pub fn agent_error(op: &str, failure: ViewFailure<'_>) -> Response {
    let (code, message) = match failure {
        ViewFailure::Native(code, message) => (code, message),
        ViewFailure::Timeout => ("unavailable", "Agent view timed out"),
        ViewFailure::Cancel => ("unavailable", "Agent view was cancelled"),
        ViewFailure::Sdk => ("failed", "Agent view failed"),
    };
    let code = code.chars().take(64).collect::<String>();
    let message = message.chars().take(2000).collect::<String>();
    let status = match code.as_str() {
        "invalid" => 400,
        "not_found" => 404,
        "target_changed" | "launch_conflict" | "launch_rejected" | "destination_closed"
        | "question_closed" => 409,
        "unavailable" if op == "focus" && matches!(failure, ViewFailure::Native(..)) => 409,
        "paused" | "unavailable" | "launch_unknown" => 503,
        _ => 502,
    };
    response(status, &code, Some(&message))
}

fn internal() -> Response {
    response(500, "internal", None)
}

#[derive(Clone, Copy)]
pub struct ClockSample {
    pub epoch_ms: i64,
    pub monotonic: Instant,
}

/// UTF-8 bytes available for the contents of a JSON string, after escaping.
#[derive(Clone, Copy)]
pub struct Budget {
    pub remaining: usize,
    pub force_plain: bool,
}

#[derive(Clone, Copy)]
pub enum Fragment<'a> {
    Row(&'a Value),
    Header { live: &'a Value, header: &'a Value },
    Details(&'a Value),
    Event(&'a Value, Budget),
    Reader(&'a Value, Budget),
    Screen(&'a str),
}

pub struct Rendered {
    pub html: String,
    pub used_markdown: bool,
}

pub trait Fragments {
    fn decorate_list(&self, rows: Value) -> Result<Value>;
    fn render(&self, fragment: Fragment<'_>) -> Result<Rendered>;
}

pub struct WebActions(Rc<Instance>);

struct Instance {
    state: RefCell<State>,
    clock: Box<dyn Fn() -> ClockSample>,
    fragments: Box<dyn Fragments>,
    owns_input: Box<dyn Fn() -> bool>,
}

#[derive(Default)]
struct State {
    pending: BTreeMap<String, Request>,
    recent: VecDeque<u64>,
    retired: Vec<TaskId>,
    serial: u64,
}

impl State {
    fn remember(&mut self, id: u64) {
        if self.recent.len() == MAX_RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(id);
    }

    fn take(&mut self, view: &str, actor: &Actor) -> Option<Request> {
        if self.pending.get(view)?.actor != *actor {
            return None;
        }
        let request = self.pending.remove(view)?;
        self.remember(request.id);
        Some(request)
    }
}

struct Request {
    id: u64,
    actor: Actor,
    op: String,
    annotations: bool,
    deadline_ms: i64,
    start: Instant,
    http_remaining: Duration,
    timer: Option<TaskId>,
}

impl Request {
    fn http_expired(&self, now: ClockSample) -> bool {
        now.epoch_ms >= self.deadline_ms
            || now.monotonic.saturating_duration_since(self.start) >= self.http_remaining
    }

    fn view_expired(&self, now: ClockSample) -> bool {
        now.monotonic.saturating_duration_since(self.start) >= VIEW_CAP
    }
}

enum Outcome {
    Reply(Value),
    ViewFailure(ViewFailure<'static>),
    TimerFailed,
    Wake,
    Abandon,
}

impl WebActions {
    pub fn new(
        clock: impl Fn() -> ClockSample + 'static,
        fragments: impl Fragments + 'static,
        owns_input: impl Fn() -> bool + 'static,
    ) -> Self {
        Self(Rc::new(Instance {
            state: RefCell::default(),
            clock: Box::new(clock),
            fragments: Box::new(fragments),
            owns_input: Box::new(owns_input),
        }))
    }

    /// Admit the validated route operation or send the decoder's rejection.
    pub fn web(
        &self,
        id: u64,
        deadline_ms: i64,
        operation: std::result::Result<Value, Response>,
        host: &mut Host<'_>,
    ) {
        self.0.release_retired(host);
        let now = (self.0.clock)();
        let mut state = self.0.state.borrow_mut();
        if state.recent.contains(&id) || state.pending.values().any(|request| request.id == id) {
            return;
        }
        if now.epoch_ms >= deadline_ms {
            state.remember(id);
            return;
        }
        let operation = if state.pending.len() >= MAX_ACTIVE {
            Err(response(503, "busy", None))
        } else {
            operation
        };
        let operation = match operation {
            Ok(operation) => operation,
            Err(response) => {
                state.remember(id);
                drop(state);
                if (self.0.clock)().epoch_ms < deadline_ms {
                    send(id, response, host);
                }
                return;
            },
        };
        let encoded = operation.to_string();
        let (Some(op), Some(serial)) = (operation["op"].as_str(), state.serial.checked_add(1))
        else {
            state.remember(id);
            drop(state);
            send(id, internal(), host);
            return;
        };
        if encoded.len() > 65536 {
            state.remember(id);
            drop(state);
            send(id, agent_error(op, ViewFailure::Sdk), host);
            return;
        }
        state.serial = serial;
        let view = format!("web:{}:{serial}", host.context().plugin.generation);
        let http_remaining = Duration::from_millis(deadline_ms.saturating_sub(now.epoch_ms) as u64);
        state.pending.insert(
            view.clone(),
            Request {
                id,
                actor: host.actor().clone(),
                op: op.into(),
                annotations: operation["pane_annotation_keys"]
                    .as_array()
                    .is_some_and(|keys| !keys.is_empty()),
                deadline_ms,
                start: now.monotonic,
                http_remaining,
                timer: None,
            },
        );
        drop(state);

        let instance = self.0.clone();
        let timer_view = view.clone();
        let elapsed = (self.0.clock)()
            .monotonic
            .saturating_duration_since(now.monotonic);
        let delay = http_remaining.min(VIEW_CAP).saturating_sub(elapsed);
        match host.sleep_with_result(delay, move |host, result| {
            let outcome = if result.is_ok() {
                Outcome::Wake
            } else {
                Outcome::TimerFailed
            };
            instance.settle(&timer_view, outcome, host);
            Ok(())
        }) {
            Ok(timer) => {
                let mut state = self.0.state.borrow_mut();
                let Some(request) = state.pending.get_mut(&view) else {
                    let _ = host.cancel(timer);
                    return;
                };
                request.timer = Some(timer);
                let now = (self.0.clock)();
                if request.http_expired(now) || request.view_expired(now) {
                    drop(state);
                    self.0.settle(&view, Outcome::Wake, host);
                    return;
                }
            },
            Err(error) => {
                let outcome = match error {
                    WaitSetupError::Command(_) if VIEW_CAP < http_remaining => {
                        Outcome::ViewFailure(ViewFailure::Sdk)
                    },
                    _ => Outcome::TimerFailed,
                };
                self.0.settle(&view, outcome, host);
                return;
            },
        }
        if host
            .command(PluginCommand::AgentView {
                id: view.clone(),
                request: encoded,
            })
            .is_err()
        {
            self.0
                .settle(&view, Outcome::ViewFailure(ViewFailure::Sdk), host);
        }
    }

    pub fn update(&self, event: Event, host: &mut Host<'_>) {
        self.0.release_retired(host);
        if let Event::CustomMessage(name, payload) = event
            && name == VIEW_REPLY
            && let Ok(Value::Object(mut envelope)) = serde_json::from_str(&payload)
            && let Some(Value::String(view)) = envelope.remove("id")
        {
            let reply = envelope.remove("reply").unwrap_or(Value::Null);
            self.0.settle(&view, Outcome::Reply(reply), host);
        }
    }

    /// Cancel an HTTP delivery or its live view, under the original actor.
    pub fn cancel(&self, id: u64, abandon_http: bool, host: &mut Host<'_>) {
        self.0.release_retired(host);
        let view = self
            .0
            .state
            .borrow()
            .pending
            .iter()
            .find(|(_, request)| request.id == id && request.actor == *host.actor())
            .map(|(view, _)| view.clone());
        if let Some(view) = view {
            let outcome = if abandon_http {
                Outcome::Abandon
            } else {
                Outcome::ViewFailure(ViewFailure::Cancel)
            };
            self.0.settle(&view, outcome, host);
        }
    }

    pub fn retire_client(&self, actor: &Actor) {
        let mut state = self.0.state.borrow_mut();
        let views: Vec<_> = state
            .pending
            .iter()
            .filter(|(_, request)| request.actor == *actor)
            .map(|(view, _)| view.clone())
            .collect();
        // Further admissions must release these handles before adding any waits.
        for view in views {
            if let Some(timer) = state.take(&view, actor).and_then(|request| request.timer) {
                state.retired.push(timer);
            }
        }
    }

    pub fn unload(&self, host: &mut Host<'_>) {
        self.0.release_retired(host);
        let mut state = self.0.state.borrow_mut();
        for (_, request) in std::mem::take(&mut state.pending) {
            state.remember(request.id);
            if let Some(timer) = request.timer {
                let _ = host.cancel(timer);
            }
        }
    }
}

impl Instance {
    fn release_retired(&self, host: &mut Host<'_>) {
        for timer in std::mem::take(&mut self.state.borrow_mut().retired) {
            let _ = host.cancel(timer);
        }
    }

    fn settle(&self, view: &str, outcome: Outcome, host: &mut Host<'_>) {
        let Some(request) = self.state.borrow_mut().take(view, host.actor()) else {
            return;
        };
        if let Some(timer) = request.timer {
            let _ = host.cancel(timer);
        }
        let now = (self.clock)();
        if request.http_expired(now) || matches!(outcome, Outcome::Abandon) {
            return;
        }
        let timeout = agent_error(&request.op, ViewFailure::Timeout);
        let response = if request.view_expired(now) {
            timeout
        } else {
            match outcome {
                Outcome::Reply(reply) => self.reply(&request, reply),
                Outcome::ViewFailure(failure) => agent_error(&request.op, failure),
                Outcome::TimerFailed => internal(),
                Outcome::Wake if request.http_remaining <= VIEW_CAP => return,
                Outcome::Wake => timeout,
                Outcome::Abandon => return,
            }
        };
        let now = (self.clock)();
        if !request.http_expired(now) {
            let response = if request.view_expired(now) {
                agent_error(&request.op, ViewFailure::Timeout)
            } else {
                response
            };
            send(request.id, response, host);
        }
    }

    fn reply(&self, request: &Request, reply: Value) -> Response {
        if let Value::Object(mut fields) = reply
            && fields.len() == 1
        {
            if let Some(payload) = fields.remove("ok") {
                return self.enrich(request, payload).unwrap_or_else(|_| internal());
            }
            if let Some(error) = fields.get("error")
                && let (Some(code), Some(message)) =
                    (error["code"].as_str(), error["message"].as_str())
            {
                return agent_error(&request.op, ViewFailure::Native(code, message));
            }
        }
        agent_error(&request.op, ViewFailure::Sdk)
    }

    fn enrich(&self, request: &Request, mut payload: Value) -> Result<Response> {
        match request.op.as_str() {
            "list" => {
                let slot = member(&mut payload, "agents")?;
                let mut rows = self
                    .fragments
                    .decorate_list(slot.take())
                    .context("decorate agent list")?;
                walk_json(
                    &mut rows,
                    request.annotations,
                    0,
                    &mut JsonBudget::default(),
                )?;
                for row in rows.as_array_mut().context("expected agent rows")? {
                    let html = self
                        .fragments
                        .render(Fragment::Row(row))
                        .context("render agent row")?
                        .html;
                    object(row)?.insert("html".into(), html.into());
                }
                *slot = rows;
            },
            "history" | "hit" => {
                self.page(&mut payload, request.op == "history" && request.annotations)?
            },
            "event" | "tools" => {
                let reader = json!({
                    "header": payload.get("header").context("expected reader header")?,
                    "markdown": payload.get("markdown").context("expected reader markdown")?,
                    "tool": payload.get("tool").context("expected reader tool")?,
                });
                object(&mut payload)?.insert("html".into(), "".into());
                let mut budget = response_budget(&payload)?;
                let html = self
                    .fit(|budget| Fragment::Reader(&reader, budget), &mut budget)?
                    .html;
                payload["html"] = html.into();
            },
            "screen" => {
                let text = payload
                    .get("response")
                    .context("expected screen response")?["output"]
                    .as_str()
                    .unwrap_or_default();
                let html = self
                    .fragments
                    .render(Fragment::Screen(text))
                    .context("render screen")?
                    .html;
                object(&mut payload)?.insert("html".into(), html.into());
            },
            "focus" => payload = json!({"ok":payload}),
            "terminal_stream" => {
                object(&mut payload)?.insert("input".into(), (self.owns_input)().into());
            },
            _ => (),
        }
        walk_json(&mut payload, false, 0, &mut JsonBudget::default())?;
        let body = payload.to_string();
        if body.len() > MAX_RESPONSE {
            bail!("web action response exceeds 4 MiB");
        }
        Ok(Response::json(200, body))
    }

    fn page(&self, payload: &mut Value, annotations: bool) -> Result<()> {
        // Keep optional display data out of fragment selection and Markdown budgets.
        let display = object(payload)?.remove("plugin_timeline");
        let live = payload.get("live").context("expected live row")?;
        let header = payload.get("header").context("expected page header")?;
        let header_html = self
            .fragments
            .render(Fragment::Header { live, header })
            .context("render agent header")?
            .html;
        let details_html = self
            .fragments
            .render(Fragment::Details(
                header.get("details").context("expected header details")?,
            ))
            .context("render agent details")?
            .html;
        if annotations && let Some(row) = payload["live"].as_object_mut() {
            row.remove("pane_annotations");
        }
        walk_json(payload, false, 0, &mut JsonBudget::default())?;
        let events = member(payload, "events")?.take();
        let events = events.as_array().context("expected page events")?;
        let mut public_events = events.clone();
        for event in &mut public_events {
            object(event)?.insert("html".into(), "".into());
        }
        payload["events"] = public_events.into();
        payload["header_html"] = header_html.into();
        payload["details_html"] = details_html.into();
        let mut budget = response_budget(payload)?;
        let mut fragments = Vec::with_capacity(events.len());
        for event in events {
            fragments.push(self.fit(|budget| Fragment::Event(event, budget), &mut budget)?);
        }
        if budget < 0 {
            let mut candidates: Vec<_> = fragments
                .iter()
                .enumerate()
                .filter(|(_, fragment)| fragment.used_markdown)
                .map(|(index, fragment)| (std::cmp::Reverse(fragment.cost), index))
                .collect();
            candidates.sort_unstable();
            for (_, index) in candidates {
                let fallback = self.plain(|budget| Fragment::Event(&events[index], budget))?;
                let fragment = &mut fragments[index];
                if fallback.cost < fragment.cost {
                    budget += fragment.cost - fallback.cost;
                    *fragment = fallback;
                }
                if budget >= 0 {
                    break;
                }
            }
        }
        if budget < 0 {
            bail!("page fragments exceed response budget");
        }
        for (index, fragment) in fragments.into_iter().enumerate() {
            payload["events"][index]["html"] = fragment.html.into();
        }
        if let Some(display) = display
            && display.to_string().len() + r#","plugin_timeline":"#.len() <= budget as usize
        {
            payload["plugin_timeline"] = display;
            if walk_json(payload, false, 0, &mut JsonBudget::default()).is_err() {
                object(payload)?.remove("plugin_timeline");
            }
        }
        Ok(())
    }

    fn fit<'a>(
        &self,
        fragment: impl Fn(Budget) -> Fragment<'a>,
        budget: &mut i64,
    ) -> Result<Fitted> {
        let mut rendered = Fitted::new(
            self.fragments
                .render(fragment(Budget {
                    remaining: (*budget).max(0) as usize,
                    force_plain: false,
                }))
                .context("render budgeted web fragment")?,
        )?;
        if rendered.used_markdown && rendered.cost > *budget {
            let fallback = self.plain(fragment)?;
            if fallback.cost < rendered.cost {
                rendered = fallback;
            } else {
                rendered.used_markdown = false;
            }
        }
        *budget -= rendered.cost;
        Ok(rendered)
    }

    fn plain<'a>(&self, fragment: impl Fn(Budget) -> Fragment<'a>) -> Result<Fitted> {
        Fitted::new(
            self.fragments
                .render(fragment(Budget {
                    remaining: 0,
                    force_plain: true,
                }))
                .context("render plain web fragment")?,
        )
    }
}

struct Fitted {
    html: String,
    cost: i64,
    used_markdown: bool,
}

impl Fitted {
    fn new(rendered: Rendered) -> Result<Self> {
        let cost = serde_json::to_string(&rendered.html)
            .context("serialize web fragment")?
            .len()
            - 2;
        Ok(Self {
            html: rendered.html,
            cost: cost as i64,
            used_markdown: rendered.used_markdown,
        })
    }
}

fn response_budget(payload: &Value) -> Result<i64> {
    let used = payload.to_string().len();
    if used > MAX_RESPONSE {
        bail!("web action payload exceeds 4 MiB");
    }
    Ok((MAX_RESPONSE - used) as i64)
}

fn object(value: &mut Value) -> Result<&mut serde_json::Map<String, Value>> {
    value.as_object_mut().context("expected web action object")
}

fn member<'a>(value: &'a mut Value, key: &str) -> Result<&'a mut Value> {
    object(value)?
        .get_mut(key)
        .with_context(|| format!("missing {key}"))
}

#[derive(Default)]
struct JsonBudget {
    projection_values: usize,
    visits: usize,
    bytes: usize,
}

impl JsonBudget {
    fn visit(&mut self, bytes: usize) -> Result<()> {
        self.visits += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        if self.visits > MAX_JSON_ITEMS || self.bytes > 64 * 1024 * 1024 {
            bail!("web action JSON exceeds traversal limits");
        }
        Ok(())
    }
}

fn walk_json(
    value: &mut Value,
    strip_annotations: bool,
    depth: usize,
    budget: &mut JsonBudget,
) -> Result<()> {
    if depth > 64 {
        bail!("web action JSON exceeds traversal limits");
    }
    budget.visit(0)?;
    if strip_annotations {
        budget.projection_values += 1;
        let width = match value {
            Value::Object(fields) => fields.len(),
            Value::Array(values) => values.len(),
            _ => 0,
        };
        // Check container width before discarding annotations.
        if budget.projection_values.saturating_add(width) > MAX_JSON_ITEMS {
            bail!("web action JSON exceeds traversal limits");
        }
    }
    // Public-row validation charges object keys and string bytes as additional visits.
    match value {
        Value::Object(fields) => {
            if strip_annotations {
                fields.remove("pane_annotations");
            }
            for (key, value) in fields {
                if strip_annotations {
                    budget.visit(key.len())?;
                }
                walk_json(value, strip_annotations, depth + 1, budget)?;
            }
        },
        Value::Array(values) => {
            for value in values {
                walk_json(value, strip_annotations, depth + 1, budget)?;
            }
        },
        Value::String(text) if strip_annotations => budget.visit(text.len())?,
        _ => (),
    }
    Ok(())
}

fn send(id: u64, response: Response, host: &mut Host<'_>) {
    let command = PluginCommand::HttpRespond {
        request_id: id,
        response: json!({"status":response.status,"headers":response.headers,"body":response.body})
            .to_string(),
    };
    if host.command(command).is_err() {
        host.log("web response send failed");
    }
}

#[cfg(test)]
#[path = "unit/web_actions.rs"]
mod tests;
