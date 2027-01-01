//! Host-side hook enrichment, before state mapping and broadcast pruning.
use serde_json::Value;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
};
use yinz_types::agent::hook_model::{AgentHook, HookField};
use yinz_types::agent::HOOK_BROADCAST_MAX_BYTES;

#[path = "claude_notifications.rs"]
mod claude_notifications;

#[path = "codex_transcript.rs"]
mod codex_transcript;
pub use codex_transcript::{
    codex_item_reports, codex_reports, codex_reports_until, TranscriptCursor,
};

const METADATA_BYTES: u64 = 64 * 1024;
const TAIL_BYTES: u64 = 4 * 1024 * 1024;
const REVIEWER_BYTES: u64 = 64 * 1024 * 1024;

/// Preserve small hooks verbatim; bound larger hooks without losing turn or prompt identity.
pub fn prune_for_forward(kind: &str, raw: String) -> serde_json::Result<String> {
    if kind != "claude" && raw.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES {
        return Ok(raw);
    }
    let (event, json) = parse_hook_event(kind, raw)?;
    Ok(event.broadcast_json(json))
}

/// Parse a hook on the machine running the agent. Preserve unknown JSON fields when adding
/// Codex's reviewer and assistant messages. Unreadable transcripts leave reporting functional.
pub fn parse_hook_event(kind: &str, json: String) -> serde_json::Result<(AgentHook, String)> {
    let bytes = json.len();
    let (mut event, mut json) = parse_provider_hook_event(kind, json).map_err(|error| {
        // Serde's type errors can quote the rejected value. Report only size and location.
        <serde_json::Error as serde::de::Error>::custom(format!(
            "invalid hook JSON ({bytes} bytes, line {}, column {})",
            error.line(),
            error.column()
        ))
    })?;
    let (mut raw, recovered) = match serde_json::from_str::<Value>(&json) {
        Ok(value) => (value, false),
        Err(error) => {
            // A price such as 1e400 can pass the hook parser but exceed Value's range.
            let mut fields: std::collections::BTreeMap<String, &serde_json::value::RawValue> =
                serde_json::from_str(&json)?;
            let removed_usage = fields.remove("session_usage").is_some();
            let removed_cost = kind == "claude"
                && serde_json::from_str::<ClaudeWrapper>(&json).is_err()
                && fields.remove("cost").is_some();
            if !removed_usage && !removed_cost {
                return Err(error);
            }
            (serde_json::to_value(fields)?, true)
        },
    };
    if kind == "claude" {
        match claude_notifications::normalize(&event, &raw) {
            Some(evidence) => event.claude_mut().notifications = HookField::Set(evidence.into()),
            None => {
                if let Some(claude) = event.evidence.claude.as_mut() {
                    claude.notifications = HookField::Absent;
                }
            },
        }
        super::history::enrich(&mut event);
        // Validate before forwarding: Value alone silently keeps the last duplicate price.
        if let Some(cost) = raw.get_mut("cost").and_then(Value::as_object_mut)
            && cost.contains_key("total_cost_usd")
            && serde_json::from_str::<ClaudeWrapper>(&json).is_err()
        {
            cost.remove("total_cost_usd");
        }
        super::history::enrich_usage(&mut event, &raw);
        event.write_claude_enrichment(&mut raw)?;
    }
    let capture = match event.tool_capture().cloned() {
        Some(mut capture) => {
            capture.normalize()?;
            Some(capture)
        },
        None => yinz_types::agent::tool_capture::prepare(kind, &event),
    };
    if let Some(capture) = &capture {
        event.tool_mut().tool_capture = HookField::Set(capture.clone().into());
    }
    let write_capture = capture.is_some() || raw.get("tool_capture").is_some();
    if write_capture {
        raw["tool_capture"] = serde_json::to_value(&capture)?;
    }
    if kind == "claude" || recovered || write_capture {
        write_session_usage(&event, &mut raw)?;
        json = serde_json::to_string(&raw)?;
    }
    if kind == "codex" {
        // When the text alone exceeds the frame, include the marker in
        // the first size search so the reporter still has time to stream it.
        if event.hook_event_name() == "Stop"
            && event
                .last_assistant_message()
                .is_some_and(|text| text.len() >= HOOK_BROADCAST_MAX_BYTES)
        {
            event.message_mut().message_incomplete = Some(true);
        }
        let (bounded, json) = event.broadcast(json);
        // A Stop may arrive without a readable transcript or after its cursor
        // caught up. Mark a clipped copy wherever Codex is first bounded.
        if event.hook_event_name() == "Stop"
            && !bounded.message_incomplete()
            && event.last_assistant_message() != bounded.last_assistant_message()
        {
            let mut bounded = bounded.into_owned();
            bounded.message_mut().message_incomplete = Some(true);
            let (bounded, json) = bounded.broadcast(serde_json::to_string(&bounded)?);
            return Ok((bounded.into_owned(), json));
        }
        return Ok((bounded.into_owned(), json));
    }
    Ok((event, json))
}

#[derive(serde::Deserialize)]
struct ClaudeWrapper {
    #[serde(rename = "cost")]
    _cost: ClaudeCost,
}

#[derive(serde::Deserialize)]
struct ClaudeCost {
    #[serde(rename = "total_cost_usd")]
    _usd: f64,
}

fn write_session_usage(event: &AgentHook, raw: &mut Value) -> serde_json::Result<()> {
    // Value keeps the last duplicate key, which can revive rejected counts or prices.
    if let Some(usage) = event.session_usage() {
        raw["session_usage"] = serde_json::to_value(usage)?;
    } else if let Some(fields) = raw.as_object_mut() {
        fields.remove("session_usage");
    }
    Ok(())
}

fn parse_provider_hook_event(
    kind: &str,
    mut json: String,
) -> serde_json::Result<(AgentHook, String)> {
    if kind == "muse" {
        return parse_muse_hook_event(json);
    }
    if kind == "agy" {
        let mut value: serde_json::Value = serde_json::from_str(&json)?;
        let json = if value.is_array() {
            // The installed shell hook streams [event argument, unchanged native JSON].
            let (event_name, mut payload): (String, serde_json::Map<String, Value>) =
                serde_json::from_value(value)?;
            payload
                .entry("hook_event_name")
                .or_insert(Value::String(event_name));
            value = Value::Object(payload);
            serde_json::to_string(&value)?
        } else {
            json
        };
        // Detached confirmations and broker deliveries already use the flat hook JSON.
        // Re-translating them as native hooks drops conversation and prompt identities.
        if value.get("session_id").is_some() {
            return Ok((serde_json::from_value(value)?, json));
        }
        let mut event = yinz_types::agent::agy::to_hook_event(&value);
        if let Some(path) = event.transcript_path().map(str::to_owned) {
            enrich_agy_transcript(&mut event, &path);
        }
        let translated = serde_json::to_string(&event)?;
        return Ok((event, translated));
    }
    let mut event = AgentHook::from_json(&json)?;
    if kind != "codex" {
        return Ok((event, json));
    }
    let mut raw: Value = serde_json::from_str(&json)?;
    write_session_usage(&event, &mut raw)?;
    if event.tool_name() == Some("request_user_input")
        && event
            .tool_input()
            .and_then(|i| i["questions"].as_array())
            .is_some_and(|qs| {
                qs.iter()
                    .any(|q| q["isSecret"] == true || q["is_secret"] == true)
            })
    {
        // Native tool results can echo a password verbatim. Drop the result before
        // normalization builds a second (archive) preview of it.
        for key in ["tool_response", "tool_capture", "error"] {
            if let Some(fields) = raw.as_object_mut() {
                fields.remove(key);
            }
        }
        if let Some(tool) = event.tool.as_mut() {
            tool.tool_response = HookField::Absent;
            tool.tool_capture = HookField::Absent;
            tool.error = HookField::Absent;
        }
        json = serde_json::to_string(&raw)?;
    }
    let Some((messages, settings, cursor)) =
        codex_transcript::read(&event, &mut raw, codex_transcript::Replay::Latest)
    else {
        return Ok((event, json));
    };
    let mut changed = false;
    if cursor.usage.is_some() && !event.is_worker() {
        event.envelope.session_usage = HookField::Set(cursor.usage.into());
        changed = true;
    }
    if event.approvals_reviewer().is_none()
        && let Some(reviewer) = raw["approvals_reviewer"].as_str()
    {
        event.notification_mut().approvals_reviewer = HookField::Set(reviewer.to_owned());
        changed = true;
    }
    if let Some(model) = settings.model {
        raw["model"] = model.clone().into();
        event.envelope.model = HookField::Set(model.into());
        changed = true;
    }
    if let Some(effort) = settings.effort {
        raw["effort"] = effort.clone().into();
        event.envelope.effort = HookField::Set(effort.into());
        changed = true;
    }
    if !messages.is_empty() {
        raw["assistant_messages"] = serde_json::to_value(&messages)?;
        event.message_mut().assistant_messages = Some(messages.into());
        changed = true;
    }
    if !changed {
        return Ok((event, json));
    }
    // The typed hook already carries every value just written to the raw JSON, so it is
    // returned as it stands rather than parsed a second time from the rewritten text.
    Ok((event.canonical(), serde_json::to_string(&raw)?))
}

/// Parse a Muse hook, translating its `Notification` to the wait it names.
///
/// The payload is otherwise the Claude Code shape, so it parses as one. But a Muse
/// `Notification` fires when the agent needs approval, where Claude Code's
/// notification kinds are mostly not waits - and neither `hook_state`, the daemon's
/// feed, nor prompt observation can tell one agent's notification from another's.
/// Renaming it to `Elicitation`, the unconditional wait, keeps one reading everywhere:
/// the record, the feed and a waited prompt all see the wait.
fn parse_muse_hook_event(json: String) -> serde_json::Result<(AgentHook, String)> {
    let mut event = AgentHook::from_json(&json)?;
    if event.hook_event_name() != "Notification" {
        return Ok((event, json));
    }
    event.envelope.hook_event_name = "Elicitation".to_owned();
    event.notification_mut().notification_type = HookField::Set("permission_prompt".into());
    let mut raw: Value = serde_json::from_str(&json)?;
    raw["hook_event_name"] = "Elicitation".into();
    raw["notification_type"] = "permission_prompt".into();
    Ok((event, serde_json::to_string(&raw)?))
}

fn enrich_agy_transcript(event: &mut AgentHook, path: &str) {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(mut file) = options.open(path) else {
        return;
    };
    let Ok(metadata) = file.metadata() else {
        return;
    };
    if !metadata.is_file() {
        return;
    }

    let start = metadata.len().saturating_sub(TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut tail = Vec::new();
    if file.read_to_end(&mut tail).is_err() {
        return;
    }

    if event.hook_event_name() == "UserPromptSubmit"
        && event.prompt_text().is_none()
        && let Some(prompt) = extract_agy_prompt(&tail, event.turn_id())
    {
        let fields = event.prompt_mut();
        fields.prompt_sha256 = HookField::Set(yinz_types::agent::control::prompt_sha256(&prompt));
        fields.prompt = HookField::Set(prompt);
    }

    if matches!(event.hook_event_name(), "Stop" | "StopFailure")
        && event.last_assistant_message().is_none()
        && let Some(last_msg) = extract_agy_last_assistant_message(&tail)
    {
        event.message_mut().last_assistant_message = HookField::Set(last_msg);
    }
}

fn extract_agy_prompt(tail: &[u8], initial_steps: Option<&str>) -> Option<String> {
    let expected = initial_steps?.parse::<u64>().ok()?.checked_sub(1)?;
    for line in tail.split_inclusive(|byte| *byte == b'\n').rev() {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if record.get("type").and_then(Value::as_str) == Some("USER_INPUT") {
            if record["step_index"].as_u64() != Some(expected) {
                return None;
            }
            let content = record.get("content").and_then(Value::as_str)?;
            let text = if let Some(start) = content.find("<USER_REQUEST>") {
                let rest = &content[start + "<USER_REQUEST>".len()..];
                // Find the outer wrapper's closing delimiter from the end so that literal
                // `</USER_REQUEST>` delimiters within user prompt content are preserved.
                if let Some(end) = rest.rfind("</USER_REQUEST>") {
                    &rest[..end]
                } else {
                    rest
                }
            } else {
                content
            };
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Only the latest finished, tool-free response can supply the turn's answer.
pub fn agy_answer(record: &Value) -> Option<String> {
    if record["type"] != "PLANNER_RESPONSE"
        || record["status"] != "DONE"
        || !(record["tool_calls"].is_null()
            || record["tool_calls"].as_array().is_some_and(Vec::is_empty))
    {
        return None;
    }
    record["content"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn extract_agy_last_assistant_message(tail: &[u8]) -> Option<String> {
    let last = tail
        .rsplit(|byte| *byte == b'\n')
        .find(|line| !line.is_empty())?;
    agy_answer(&serde_json::from_slice(last).ok()?)
}

#[cfg(test)]
#[path = "unit/agent_hooks_tests.rs"]
mod tests;
