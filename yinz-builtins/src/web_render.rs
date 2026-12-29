//! Pure rendering for the standard web app. Contexts and payloads use the public JSON shapes.

use serde_json::{json, Value};
use std::{cmp::Reverse, io};
use yinz_errors::prelude::*;
use yinz_tile_markdown::html::render_chat_bounded;

const MAX_HTML: usize = 4 * 1024 * 1024;
const MAX_HTML_DEPTH: usize = 64;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const MAX_MARKDOWN: usize = 1024 * 1024;
const MAX_JSON_DEPTH: usize = 64;
const MAX_JSON_ITEMS: usize = 100_000;
const MAX_JSON_BYTES: usize = 64 * 1024 * 1024;
const MARKDOWN_WRAP: &str = "<div class=\"markdown\"></div>";

/// Safe markup produced by a renderer or supplied by the caller after validation.
#[derive(Debug, Default)]
pub struct Html {
    markup: String,
    depth: usize,
}

impl PartialEq for Html {
    fn eq(&self, other: &Self) -> bool {
        self.markup == other.markup
    }
}

impl Eq for Html {}

impl Html {
    /// Accept markup from a trusted renderer or an already-validated hook result.
    /// The caller is responsible for its safety. This checks the fragment size
    /// and treats the markup as opaque. Use [Self::append] to keep rendered depth.
    pub fn from_trusted(markup: String) -> Result<Self> {
        if markup.len() > MAX_HTML {
            bail!("HTML exceeds 4 MiB");
        }
        Ok(Self { markup, depth: 0 })
    }

    pub fn as_str(&self) -> &str {
        &self.markup
    }

    pub fn into_string(self) -> String {
        self.markup
    }

    /// Append sibling markup and keep the recorded depth of both fragments.
    pub fn append(&mut self, fragment: &Self) -> Result<()> {
        self.push(fragment.as_str())?;
        self.depth = self.depth.max(fragment.depth);
        Ok(())
    }

    fn push(&mut self, markup: &str) -> Result<()> {
        if markup.len() > MAX_HTML - self.markup.len() {
            bail!("HTML exceeds 4 MiB");
        }
        self.markup.push_str(markup);
        Ok(())
    }

    fn escape(&mut self, text: &str, entity: impl Fn(char) -> Option<&'static str>) -> Result<()> {
        let mut start = 0;
        for (at, c) in text.char_indices() {
            if let Some(replacement) = entity(c) {
                self.push(&text[start..at])?;
                self.push(replacement)?;
                start = at + c.len_utf8();
            }
        }
        self.push(&text[start..])
    }

    fn text(&mut self, text: &str) -> Result<()> {
        self.escape(text, |c| match c {
            '&' => Some("&amp;"),
            '<' => Some("&lt;"),
            '>' => Some("&gt;"),
            '"' => Some("&quot;"),
            '\'' => Some("&#39;"),
            _ => None,
        })
    }

    fn element(&mut self, open: &str, text: &str, close: &str) -> Result<()> {
        self.push(open)?;
        self.text(text)?;
        self.push(close)
    }
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .with_context(|| format!("missing web render field {name}"))
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    string(&value[name])
}

/// Construct the standard page context. Section descriptors are validated by the caller.
pub fn standard_context(page: &str, configuration: &Value, sections: &[Value]) -> Value {
    let title = text(configuration, "title");
    let title = if title.len() <= 256
        && title.chars().count() <= 64
        && !title.chars().any(char::is_control)
        && !title.trim().is_empty()
    {
        title
    } else {
        "yinz"
    };
    let mut config = json!({
        "title": title,
        "poll": {"list_ms": 3000, "tail_ms": 2000, "usage_ms": 60000, "screen_ms": 250},
        "quick_keys": ["1", "2", "3", "enter", "esc", "up", "down"],
        "timeouts": {"get_ms": 10000, "post_ms": 45000},
    });
    if !sections.is_empty() {
        config["sections"] = json!(sections);
    }
    let (styles, script) = if page == "login" {
        (&["/static/app.css"][..], "/static/login.js")
    } else {
        (
            &["/static/vendor/xterm.css", "/static/app.css"][..],
            "/static/app.js",
        )
    };
    json!({"page": page, "title": title, "config": config, "styles": styles, "scripts": [script]})
}

fn root_url(url: &str) -> bool {
    url.starts_with('/')
        && !url.starts_with("//")
        && !url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        && !url.as_bytes().windows(3).any(|w| {
            w[0] == b'%'
                && std::str::from_utf8(&w[1..])
                    .ok()
                    .and_then(|s| u8::from_str_radix(s, 16).ok())
                    .is_some_and(|b| b.is_ascii_control() || matches!(b, b'/' | b'\\'))
        })
}

fn assets(out: &mut Html, urls: &Value, open: &str, close: &str) -> Result<()> {
    for url in urls.as_array().context("web assets must be a list")? {
        let url = string(url);
        if !root_url(url) {
            bail!("unsafe HTML URL");
        }
        out.element(open, url, close)?;
    }
    Ok(())
}

// Count depth from the standalone head or login fragment's outer list.
fn title_child(out: &mut Html, value: &Value, depth: usize) -> Result<()> {
    if depth > MAX_HTML_DEPTH {
        bail!("HTML depth exceeds {MAX_HTML_DEPTH}");
    }
    out.depth = out.depth.max(depth);
    match value {
        Value::Null | Value::Bool(false) => Ok(()),
        Value::String(text) => out.text(text),
        Value::Number(number) => {
            let text = if number.is_f64() {
                number.as_f64().context("invalid title number")?.to_string()
            } else {
                number.to_string()
            };
            out.text(&text)
        },
        Value::Array(children) => {
            for child in children {
                title_child(out, child, depth + 1)?;
            }
            Ok(())
        },
        _ => bail!("HTML children must be text, numbers, fragments or native markup"),
    }
}

pub fn head(context: &Value) -> Result<Html> {
    let mut out = Html::default();
    out.push(concat!(
        "<meta charset=\"utf-8\">",
        "<meta content=\"width=device-width, initial-scale=1, viewport-fit=cover\" name=\"viewport\">",
        "<meta content=\"#0a0a0a\" name=\"theme-color\">",
        "<meta content=\"yes\" name=\"apple-mobile-web-app-capable\">",
        "<link href=\"/static/icon-192.png\" rel=\"apple-touch-icon\">",
        "<meta content=\"dark\" name=\"color-scheme\">",
    ))?;
    out.push("<title>")?;
    title_child(&mut out, field(context, "title")?, 2)?;
    out.push("</title>")?;
    out.push(concat!(
        "<link href=\"/static/manifest.webmanifest\" rel=\"manifest\">",
        "<link href=\"/static/icon.svg\" rel=\"icon\" type=\"image/svg+xml\">",
    ))?;
    assets(
        &mut out,
        field(context, "styles")?,
        "<link href=\"",
        "\" rel=\"stylesheet\">",
    )?;
    Ok(out)
}

fn charge(remaining: &mut usize, bytes: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(bytes)
        .context("JSON script exceeds 4 MiB")?;
    Ok(())
}

fn charge_json_items(value: &Value, items: &mut usize) -> Result<()> {
    let visits = match value {
        Value::String(_) => 2,
        Value::Object(fields) => 1 + fields.len(),
        _ => 1,
    };
    charge_json_bridge(items, visits)
}

fn charge_json_bridge(remaining: &mut usize, amount: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(amount)
        .context("JSON bridge value exceeds size limit")?;
    Ok(())
}

// Apply the preflight and JSON bridge limits before copying or sorting the config.
fn bootstrap_budget(
    value: &Value,
    depth: usize,
    bytes: &mut usize,
    items: &mut usize,
) -> Result<()> {
    if depth > MAX_JSON_DEPTH {
        bail!("JSON script depth exceeds {MAX_JSON_DEPTH}");
    }
    charge_json_items(value, items)?;
    charge(
        bytes,
        value.as_str().map_or(32, |s| s.len().saturating_add(2)),
    )?;
    match value {
        Value::Array(values) => {
            for child in values {
                bootstrap_budget(child, depth + 1, bytes, items)?;
            }
        },
        Value::Object(fields) => {
            for (key, child) in fields {
                charge(bytes, key.len().saturating_add(2))?;
                bootstrap_budget(child, depth + 1, bytes, items)?;
            }
        },
        _ => {},
    }
    Ok(())
}

struct JsonBuffer(Vec<u8>);

impl io::Write for JsonBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_HTML - self.0.len() {
            return Err(io::Error::other("JSON script exceeds 4 MiB"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn boot(out: &mut Html, context: &Value) -> Result<()> {
    let config = field(context, "config")?;
    let mut bytes = MAX_HTML;
    let mut items = MAX_JSON_ITEMS;
    bootstrap_budget(config, 0, &mut bytes, &mut items)?;
    let mut config = config.clone();
    config.sort_all_objects();
    let mut encoded = JsonBuffer(Vec::new());
    serde_json::to_writer(&mut encoded, &config).context("encode web bootstrap")?;
    let encoded = std::str::from_utf8(&encoded.0).context("web bootstrap must be UTF-8")?;
    out.push("<script type=\"application/json\" id=\"yinz-config\">")?;
    out.escape(encoded, |c| match c {
        '<' => Some("\\u003c"),
        '>' => Some("\\u003e"),
        '&' => Some("\\u0026"),
        '\u{2028}' => Some("\\u2028"),
        '\u{2029}' => Some("\\u2029"),
        _ => None,
    })?;
    out.push("</script>")?;
    assets(
        out,
        field(context, "scripts")?,
        "<script src=\"",
        "\" type=\"module\"></script>",
    )
}

pub fn shell(context: &Value) -> Result<Html> {
    let mut out = Html::default();
    out.push("<div id=\"app\"></div><noscript>JavaScript is required to use this app.</noscript>")?;
    boot(&mut out, context)?;
    Ok(out)
}

pub fn login(context: &Value) -> Result<Html> {
    let mut out = Html::default();
    out.push("<main class=\"login\"><h1>")?;
    title_child(&mut out, field(context, "title")?, 3)?;
    out.push(concat!(
        "</h1>",
        "<form action=\"/api/login\" id=\"login-form\" method=\"post\">",
        "<label for=\"password\">Password</label>",
        "<input autocomplete=\"current-password\" id=\"password\" name=\"password\" required type=\"password\">",
        "<label for=\"label\">Device name</label>",
        "<input autocomplete=\"off\" id=\"label\" maxlength=\"128\" name=\"label\" type=\"text\">",
        "<div class=\"remember\"><input id=\"remember\" name=\"remember\" type=\"checkbox\">",
        "<label for=\"remember\">Remember this device</label></div>",
        "<button id=\"login-submit\" type=\"submit\">Sign in</button>",
        "<p aria-live=\"polite\" id=\"login-status\" role=\"status\"></p>",
        "</form></main><noscript>JavaScript is required to sign in.</noscript>",
    ))?;
    boot(&mut out, context)?;
    Ok(out)
}

pub fn document(context: &Value) -> Result<Html> {
    document_with(context, head, shell, login)
}

/// Assemble a document from the caller's rendered head and selected body.
pub fn document_with(
    context: &Value,
    head: impl FnOnce(&Value) -> Result<Html>,
    shell: impl FnOnce(&Value) -> Result<Html>,
    login: impl FnOnce(&Value) -> Result<Html>,
) -> Result<Html> {
    let head = head(context)?;
    let body = if field(context, "page")? == "login" {
        login(context)?
    } else {
        shell(context)?
    };
    // Insert each fragment under head or body, then under html.
    let depth = head.depth.max(body.depth) + 2;
    if depth > MAX_HTML_DEPTH {
        bail!("HTML depth exceeds {MAX_HTML_DEPTH}");
    }
    let mut out = Html {
        depth,
        ..Html::default()
    };
    out.push("<!doctype html><html lang=\"en\"><head>")?;
    out.push(head.as_str())?;
    out.push("</head><body>")?;
    out.push(body.as_str())?;
    out.push("</body></html>")?;
    Ok(out)
}

fn write_badge(out: &mut Html, badge: &Value) -> Result<()> {
    if badge.is_object() {
        out.element(
            "<span class=\"badge\" data-tone=\"",
            text(badge, "tone"),
            "\">",
        )?;
        out.element("", text(badge, "text"), "</span>")?;
    }
    Ok(())
}

pub fn badge(input: &Value) -> Result<Html> {
    let mut out = Html::default();
    write_badge(&mut out, input)?;
    Ok(out)
}

fn joined(out: &mut Html, fields: &[&str]) -> Result<()> {
    for (index, field) in fields.iter().filter(|field| !field.is_empty()).enumerate() {
        if index != 0 {
            out.push(" · ")?;
        }
        out.text(field)?;
    }
    Ok(())
}

pub fn row(row: &Value) -> Result<Html> {
    let mut out = Html::default();
    let state = text(row, "state");
    let status = text(row, "status");
    let provider = text(row, "provider");
    let pane = text(row, "pane");
    let title = text(row, "title");
    out.element(
        "<div class=\"agent-row\" data-state=\"",
        state,
        "\"><div class=\"agent-row-heading\">",
    )?;
    out.element(
        "<span aria-hidden=\"true\" class=\"agent-glyph\">",
        text(row, "glyph"),
        "</span>",
    )?;
    out.push("<strong class=\"agent-title\">")?;
    if !pane.trim().is_empty() {
        out.element("[", pane, "] ")?;
    }
    out.text(if title.trim().is_empty() {
        provider
    } else {
        title
    })?;
    out.push("</strong><span class=\"agent-status\"")?;
    if matches!(
        (state, status),
        ("waiting", "needs input") | ("busy", "working") | ("idle", "idle")
    ) {
        out.element(" data-redundant-state=\"", state, "\"")?;
    }
    out.element(">", status, "</span></div><div class=\"agent-meta\">")?;
    joined(
        &mut out,
        &[
            provider,
            text(row, "model").trim(),
            text(row, "effort").trim(),
            text(row, "project"),
            text(row, "branch"),
        ],
    )?;
    out.push("</div>")?;
    if let Some(badges) = row["badges"].as_array().filter(|badges| !badges.is_empty()) {
        out.push("<div class=\"badges\">")?;
        for badge in badges {
            write_badge(&mut out, badge)?;
        }
        out.push("</div>")?;
    }
    let reply = &row["last_reply"];
    let preview = text(reply, "text");
    if !preview.trim().is_empty() {
        let end = preview
            .char_indices()
            .nth(160)
            .map_or(preview.len(), |(at, _)| at);
        out.element("<p class=\"agent-reply\">", &preview[..end], "")?;
        if end < preview.len() || reply["truncated"] == true {
            out.push("…")?;
        }
        out.push("</p>")?;
    }
    out.push("</div>")?;
    Ok(out)
}

pub fn header(context: &Value) -> Result<Html> {
    fn dash(text: &str) -> &str {
        if text.is_empty() {
            "—"
        } else {
            text
        }
    }

    let mut out = Html::default();
    let header = field(context, "header")?;
    let live = &context["live"];
    let cell = |name| text(live, name).trim();
    let field = |name| text(header, name).trim();
    out.push("<header class=\"agent-header\">")?;
    if live.is_object() {
        let provider = cell("provider");
        out.element(
            "<p class=\"agent-header-identity\" data-state=\"",
            cell("state"),
            "\">",
        )?;
        out.push("<span class=\"agent-header-agent\">")?;
        out.element(
            "<span aria-hidden=\"true\" class=\"agent-header-glyph\">",
            cell("glyph"),
            "</span> ",
        )?;
        out.element(
            "<strong class=\"agent-header-provider\">",
            if provider.is_empty() {
                "agent"
            } else {
                provider
            },
            "</strong> ",
        )?;
        out.element(
            "<span class=\"agent-header-state\">",
            cell("status"),
            "</span>",
        )?;
        let host = cell("host");
        if !host.is_empty() {
            out.element("<span class=\"agent-header-host\"> @", host, "</span>")?;
        }
        out.element(
            "</span><span class=\"agent-header-pane\">[",
            cell("pane"),
            "]</span></p>",
        )?;
    } else {
        let status = field("status");
        out.element(
            "<p class=\"agent-header-identity\">",
            if status.is_empty() {
                "Agent · —"
            } else {
                status
            },
            "</p>",
        )?;
    }
    let settings = if live.is_object() { live } else { header };
    let activity = cell("activity");
    let task = if activity.is_empty() {
        field("task")
    } else {
        activity
    };
    let branch = field("branch");
    let branch = if branch == "no branch" { "" } else { branch };
    let project = field("project");
    let id = text(header, "session_id");
    let (label, id) = match id.strip_prefix("run ") {
        Some(id) => ("Run", id),
        None => ("Session", id.strip_prefix("session ").unwrap_or(id)),
    };
    out.push("<dl class=\"agent-header-fields\">")?;
    for (class, name, fields) in [
        ("task", "Task", [dash(task), ""]),
        ("model", "Model", [text(settings, "model").trim(), ""]),
        ("effort", "Effort", [text(settings, "effort").trim(), ""]),
        (
            "project",
            "Project",
            [
                if branch.is_empty() {
                    dash(project)
                } else {
                    project
                },
                branch,
            ],
        ),
        ("location", "Location", [dash(field("location")), ""]),
        ("started", "Started", [dash(field("started")), ""]),
        ("id", label, [dash(id.trim()), ""]),
    ] {
        if fields.iter().all(|s| s.is_empty()) {
            continue;
        }
        out.push("<div class=\"agent-header-")?;
        out.push(class)?;
        out.element("\"><dt>", name, "</dt><dd>")?;
        joined(&mut out, &fields)?;
        out.push("</dd></div>")?;
    }
    out.push("</dl></header>")?;
    Ok(out)
}

pub fn details(context: &Value) -> Result<Html> {
    let mut out = Html::default();
    out.element(
        "<pre class=\"details\">",
        string(field(context, "details")?),
        "</pre>",
    )?;
    Ok(out)
}

/// Render a captured terminal screen.
pub fn screen(text: &str) -> Result<Html> {
    let mut out = Html::default();
    out.element("<pre class=\"screen\">", text, "</pre>")?;
    Ok(out)
}

/// Completed hook markup and whether the attempt rendered rich Markdown.
#[derive(Debug)]
pub struct Rendered {
    pub html: Html,
    pub used_markdown: bool,
}

fn json_cost(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

fn markdown(
    out: &mut Html,
    text: &str,
    budget: Option<usize>,
    force_plain: bool,
    suffix: &str,
) -> Result<bool> {
    let raw_chrome = out.markup.len() + suffix.len();
    let raw_limit = MAX_HTML.saturating_sub(raw_chrome + MARKDOWN_WRAP.len());
    let remaining =
        budget.map(|budget| budget.saturating_sub(json_cost(out.as_str()) + json_cost(suffix)));
    let limit = remaining.map_or(raw_limit, |left| {
        raw_limit.min(left.saturating_sub(json_cost(MARKDOWN_WRAP)))
    });
    if !force_plain
        && text.len() <= MAX_MARKDOWN
        && limit > 0
        && let Some(rich) = render_chat_bounded(text, limit)
        && remaining.is_none_or(|left| json_cost(&rich) + json_cost(MARKDOWN_WRAP) <= left)
    {
        out.push("<div class=\"markdown\">")?;
        out.push(&rich)?;
        out.push("</div>")?;
        return Ok(true);
    }
    out.element("<pre class=\"markdown\">", text, "</pre>")?;
    Ok(false)
}

/// Render an event with an optional JSON string-interior budget for the rich attempt.
pub fn event(input: &Value, budget: Option<usize>, force_plain: bool) -> Result<Rendered> {
    let mut html = Html::default();
    let source = text(input, "markdown");
    let used_markdown = if matches!(text(input, "kind"), "tool_call" | "tool_result")
        || !input["range"].is_null()
    {
        html.element("<pre class=\"event-tool\">", source, "</pre>")?;
        false
    } else {
        markdown(&mut html, source, budget, force_plain, "")?
    };
    Ok(Rendered {
        html,
        used_markdown,
    })
}

/// Render reader chrome and Markdown under the same budget as one fragment.
pub fn reader(input: &Value, budget: Option<usize>, force_plain: bool) -> Result<Rendered> {
    let mut html = Html::default();
    html.element(
        "<article class=\"reader\"><h2>",
        string(field(input, "header")?),
        "</h2>",
    )?;
    let tool = string(field(input, "tool")?);
    let mut suffix = Html::default();
    if !tool.is_empty() {
        suffix.element("<pre class=\"reader-tool\">", tool, "</pre>")?;
    }
    suffix.push("</article>")?;
    let used_markdown = markdown(
        &mut html,
        string(field(input, "markdown")?),
        budget,
        force_plain,
        suffix.as_str(),
    )?;
    html.push(suffix.as_str())?;
    Ok(Rendered {
        html,
        used_markdown,
    })
}

#[derive(Default)]
struct JsonSize(usize);

impl io::Write for JsonSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("JSON size overflow"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn skeleton_budget(
    value: &Value,
    depth: usize,
    items: &mut usize,
    bytes: &mut usize,
) -> Result<()> {
    if depth > MAX_JSON_DEPTH {
        bail!("JSON bridge nesting exceeds {MAX_JSON_DEPTH}");
    }
    charge_json_items(value, items)?;
    match value {
        Value::String(text) => charge_json_bridge(bytes, text.len())?,
        Value::Array(values) => {
            for child in values {
                skeleton_budget(child, depth + 1, items, bytes)?;
            }
        },
        Value::Object(fields) => {
            for (key, child) in fields {
                charge_json_bridge(bytes, key.len())?;
                skeleton_budget(child, depth + 1, items, bytes)?;
            }
        },
        _ => {},
    }
    Ok(())
}

fn remaining(payload: &Value) -> Result<i128> {
    let mut items = MAX_JSON_ITEMS;
    let mut bytes = MAX_JSON_BYTES;
    skeleton_budget(payload, 0, &mut items, &mut bytes)?;
    let mut size = JsonSize::default();
    serde_json::to_writer(&mut size, payload).context("measure web response skeleton")?;
    Ok(MAX_RESPONSE as i128 - size.0 as i128)
}

fn attempt(
    input: &Value,
    remaining: i128,
    render: &mut impl FnMut(&Value, Option<usize>, bool) -> Result<Rendered>,
) -> Result<Rendered> {
    let mut result = render(input, Some(remaining.max(0) as usize), false)?;
    let cost = json_cost(result.html.as_str());
    if result.used_markdown && cost as i128 > remaining {
        let fallback = render(input, Some(0), true)?.html;
        if json_cost(fallback.as_str()) < cost {
            result.html = fallback;
        }
        result.used_markdown = false;
    }
    Ok(result)
}

/// Enrich a public history payload with caller-composed header and details.
/// The callback renders one completed event fragment per attempt.
pub fn enrich_history(
    payload: &Value,
    header: Html,
    details: Html,
    mut render: impl FnMut(&Value, Option<usize>, bool) -> Result<Rendered>,
) -> Result<Value> {
    let events = field(payload, "events")?
        .as_array()
        .context("history events must be a list")?;
    let mut result = payload.clone();
    let display = result
        .as_object_mut()
        .and_then(|page| page.remove("plugin_timeline"));
    result["header_html"] = Value::String(header.markup);
    result["details_html"] = Value::String(details.markup);
    for event in result["events"]
        .as_array_mut()
        .context("history events must be a list")?
    {
        event
            .as_object_mut()
            .context("history event must be an object")?
            .insert("html".into(), json!(""));
    }
    let mut left = remaining(&result)?;
    let mut candidates = Vec::new();
    for (index, event) in events.iter().enumerate() {
        let rendered = attempt(event, left, &mut render)?;
        let cost = json_cost(rendered.html.as_str());
        if rendered.used_markdown {
            candidates.push((index, cost));
        }
        result["events"][index]["html"] = Value::String(rendered.html.markup);
        left -= cost as i128;
    }
    // A tie goes to the earlier event for a stable sort.
    if left < 0 {
        candidates.sort_by_key(|&(_, cost)| Reverse(cost));
        for (index, old_cost) in candidates {
            let fallback = render(&events[index], Some(0), true)?.html;
            let cost = json_cost(fallback.as_str());
            if cost < old_cost {
                result["events"][index]["html"] = Value::String(fallback.markup);
                left += (old_cost - cost) as i128;
                if left >= 0 {
                    break;
                }
            }
        }
    }
    if let Some(display) = display {
        result["plugin_timeline"] = display;
        if !remaining(&result).is_ok_and(|bytes| bytes >= 0) {
            result
                .as_object_mut()
                .context("expected history page")?
                .remove("plugin_timeline");
        }
    }
    Ok(result)
}

/// Enrich a public reader payload. HTTP response validation belongs to the caller.
pub fn enrich_reader(
    payload: &Value,
    mut render: impl FnMut(&Value, Option<usize>, bool) -> Result<Rendered>,
) -> Result<Value> {
    let context = json!({
        "header": field(payload, "header")?,
        "markdown": field(payload, "markdown")?,
        "tool": field(payload, "tool")?,
    });
    let mut result = payload.clone();
    result["html"] = json!("");
    let rendered = attempt(&context, remaining(&result)?, &mut render)?;
    result["html"] = Value::String(rendered.html.markup);
    Ok(result)
}

#[cfg(test)]
#[path = "unit/web_render.rs"]
mod tests;
