//! Read Codex prose and usage only on the reporting host. Resume at the last complete
//! record delivered to this pane, retaining the turn across large tool outputs.
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::time::Instant;
use yinz_types::agent::{
    message_sha256, AgentSettings, CapturedMessage, SessionUsage, MESSAGE_STREAM_BYTES,
};

fn verified_transcript(hook: &Value) -> Option<(File, std::fs::Metadata)> {
    let session = hook["session_id"].as_str().filter(|id| !id.is_empty())?;
    let path = hook["transcript_path"].as_str()?;
    let mut options = OpenOptions::new();
    options.read(true);
    // A substituted FIFO must not block the reporting process before the file-type check.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut first = Vec::new();
    BufReader::new((&mut file).take(METADATA_BYTES))
        .read_until(b'\n', &mut first)
        .ok()?;
    if first.last() != Some(&b'\n') {
        return None;
    }
    let first: Value = serde_json::from_slice(&first).ok()?;
    if first["type"] != "session_meta" || first["payload"]["id"].as_str() != Some(session) {
        return None;
    }

    Some((file, metadata))
}

fn reviewer(hook: &Value, file: &mut File, len: u64, deadline: Option<Instant>) -> Option<String> {
    // Reviewer evidence has a separate, fail-closed read budget.
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    (&mut *file).take(len - start).read_to_end(&mut tail).ok()?;
    if tail.len() as u64 != len - start {
        return None;
    }
    if start > 0 {
        let first_end = tail.iter().position(|byte| *byte == b'\n')? + 1;
        return transcript_reviewer(
            hook,
            start + first_end as u64,
            &tail[first_end..],
            file,
            deadline,
        );
    }
    transcript_reviewer(hook, start, &tail, file, deadline)
}

fn transcript_reviewer(
    hook: &Value,
    start: u64,
    tail: &[u8],
    file: &mut File,
    deadline: Option<Instant>,
) -> Option<String> {
    let turn = hook["turn_id"].as_str().filter(|id| !id.is_empty())?;
    if tail.last() != Some(&b'\n') {
        return None;
    }
    let mut end = start;
    let mut remaining = REVIEWER_BYTES.saturating_sub(tail.len() as u64);
    let mut records = std::borrow::Cow::Borrowed(tail);
    loop {
        for line in records.split_inclusive(|byte| *byte == b'\n').rev() {
            if expired(deadline) {
                return None;
            }
            let record: Value = serde_json::from_slice(line).ok()?;
            if record["type"] == "turn_context"
                && record["payload"]["turn_id"].as_str() == Some(turn)
            {
                // The newest matching context is authoritative even when its reviewer is absent.
                return record["payload"]["approvals_reviewer"]
                    .as_str()
                    .filter(|reviewer| !reviewer.is_empty())
                    .map(str::to_owned);
            }
        }
        if end == 0 || remaining == 0 {
            return None;
        }
        // Scan older complete records on the same identity-verified file.
        // ponytail: scan at most 64 MiB in 4 MiB windows; prefer a native reviewer hook
        // field if larger transcripts need support. Oversized records fail closed.
        let bytes = end.min(TAIL_BYTES).min(remaining);
        let begin = end - bytes;
        file.seek(SeekFrom::Start(begin)).ok()?;
        let mut older = Vec::new();
        (&mut *file).take(bytes).read_to_end(&mut older).ok()?;
        if older.len() as u64 != bytes || older.last() != Some(&b'\n') {
            return None;
        }
        remaining -= bytes;
        let first = if begin == 0 {
            0
        } else {
            older.iter().position(|byte| *byte == b'\n')? + 1
        };
        if first == older.len() {
            return None;
        }
        end = begin + first as u64;
        older.drain(..first);
        records = std::borrow::Cow::Owned(older);
    }
}

fn token_usage(payload: &Value) -> Option<SessionUsage> {
    let counts = &payload["info"]["total_token_usage"];
    // Codex includes both subsets in the parent counts. Ignore last_token_usage and limits.
    SessionUsage::parse(
        &json!({
            "total_tokens": counts["total_tokens"],
            "input_tokens": counts["input_tokens"],
            "output_tokens": counts["output_tokens"],
            "cached_input_tokens": counts["cached_input_tokens"],
            "reasoning_tokens": counts["reasoning_output_tokens"],
        })
        .to_string(),
    )
}

fn latest_usage(mut incoming: SessionUsage, saved: Option<SessionUsage>) -> SessionUsage {
    if let Some(saved) = saved {
        if saved.total_tokens > incoming.total_tokens {
            return saved;
        }
        if saved.total_tokens == incoming.total_tokens {
            incoming.cost = incoming.cost.or(saved.cost);
            if incoming.input_tokens.is_none() {
                return SessionUsage {
                    cost: incoming.cost,
                    ..saved
                };
            }
        }
    }
    incoming
}

/// A restart without a cursor replays the same provider ids and offsets.
#[derive(Default, Serialize, Deserialize)]
pub struct TranscriptCursor {
    session: String,
    #[cfg(unix)]
    file: (u64, u64),
    offset: u64,
    // Resume skipping a record already known to exceed the per-line cap.
    #[serde(default)]
    skipping: bool,
    turn: Option<String>,
    settings: AgentSettings,
    // Intermediate replay windows deliver only archives. Keep usage for the native hook.
    #[serde(default, deserialize_with = "SessionUsage::deserialize_optional")]
    pub(super) usage: Option<SessionUsage>,
    /// More complete records may be available in this snapshot.
    #[serde(skip)]
    pub more: bool,
}

pub(super) enum Replay {
    /// A direct, single-report caller can only carry a recent snapshot.
    Latest,
    /// The installed router drains successive windows and checkpoints each.
    From(Option<TranscriptCursor>, Option<Instant>),
}

pub(super) fn read(
    hook: &AgentHook,
    raw: &mut Value,
    replay: Replay,
) -> Option<(Vec<CapturedMessage>, AgentSettings, TranscriptCursor)> {
    let (mut file, metadata) = verified_transcript(raw)?;
    let len = metadata.len();
    let incremental = matches!(replay, Replay::From(..));
    let window = 2 * TAIL_BYTES;
    let (previous, deadline) = match replay {
        Replay::From(previous, deadline) => (previous, deadline),
        Replay::Latest => (None, None),
    };
    if hook.hook_event_name() == "PermissionRequest"
        && hook.approvals_reviewer().is_none()
        && let Some(reviewer) = reviewer(raw, &mut file, len, deadline)
    {
        raw["approvals_reviewer"] = reviewer.into();
    }
    let session = hook.session_id();
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    };
    let cursor = previous
        .filter(|c| {
            #[cfg(unix)]
            if c.file != identity {
                return false;
            }
            c.session == session && c.offset <= len
        })
        .unwrap_or_default();
    let mut usage = cursor.usage;
    let valid_session = !session.trim().is_empty();
    // A Stop can arrive before its cumulative count has been flushed.
    if let Some(native) = hook.session_usage() {
        usage = Some(latest_usage(native.clone(), usage));
    }
    let mut skipping = cursor.skipping;
    let mut turn = cursor.turn;
    let mut context = cursor.settings;
    let mut settings = if turn.is_some() && turn.as_deref() == hook.turn_id() {
        context.clone()
    } else {
        AgentSettings::default()
    };
    let mut offset = if incremental {
        cursor.offset
    } else {
        len.saturating_sub(window)
    };
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut reader = BufReader::new(file.take(len - offset));
    if !incremental && offset != 0 {
        offset += reader.skip_until(b'\n').ok()? as u64;
    }
    let start = offset;
    let mut more = false;
    let mut prose_bytes = 0;
    let mut messages = Vec::new();
    let mut line = Vec::new();
    // Keep a single record in memory. Tool output can span many windows.
    while offset < len {
        if incremental
            && (offset - start >= window
                || prose_bytes >= 2 * HOOK_BROADCAST_MAX_BYTES
                || messages.len() >= 512
                || expired(deadline))
        {
            more = true;
            break;
        }
        let record_offset = offset;
        line.clear();
        let bytes = (&mut reader)
            .take(TAIL_BYTES)
            .read_until(b'\n', &mut line)
            .ok()?;
        if bytes == 0 {
            // The file shrank during this read. Revalidate on the next hook.
            return None;
        }
        let terminated = line.last() == Some(&b'\n');
        if skipping || !terminated {
            if !skipping && (bytes as u64) < TAIL_BYTES {
                // Retry an ordinary partial line from its start on the next hook.
                break;
            }
            // A tool output can span many windows. Never seek unboundedly
            // for a newline or parse a continuation as a new record.
            skipping = !terminated;
            offset += bytes as u64;
            continue;
        }
        offset += bytes as u64;
        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            turn = None;
            continue;
        };
        let payload = &record["payload"];
        match record["type"].as_str() {
            Some("turn_context") => {
                turn = payload["turn_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                context = AgentSettings::new(payload["model"].as_str(), payload["effort"].as_str());
                if turn.is_some() && turn.as_deref() == hook.turn_id() {
                    settings = context.clone();
                }
            },
            Some("event_msg") => match payload["type"].as_str() {
                // Workers advance the same verified transcript cursor as the root.
                Some("token_count") if valid_session => {
                    if let Some(snapshot) = token_usage(payload) {
                        usage = Some(latest_usage(snapshot, usage));
                    }
                },
                Some("task_started") => {
                    context = AgentSettings::default();
                    turn = payload["turn_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned);
                },
                Some("task_complete" | "task_interrupted") => turn = None,
                _ => {},
            },
            Some("response_item")
                if payload["type"] == "message" && payload["role"] == "assistant" =>
            {
                let Some(turn_id) = turn.as_ref() else {
                    continue;
                };
                if !visible_prose(payload) {
                    continue;
                }
                let Some(content) = payload["content"].as_array() else {
                    continue;
                };
                let text: String = content
                    .iter()
                    .filter(|part| part["type"] == "output_text")
                    .filter_map(|part| part["text"].as_str())
                    .collect();
                if text.is_empty() {
                    continue;
                }
                let id = payload["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("offset:{record_offset}"));
                prose_bytes += text.len();
                messages.push(CapturedMessage {
                    source_id: format!("{session}:{id}"),
                    worker_id: None,
                    created_at_ms: record["timestamp"]
                        .as_str()
                        .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                        .map(|time| time.as_millisecond()),
                    turn_id: turn_id.clone(),
                    text,
                    incomplete: false,
                });
            },
            _ => {},
        }
    }
    if valid_session
        && !hook.is_worker()
        && let Some(snapshot) = &usage
    {
        raw["session_usage"] = json!(snapshot);
    }
    Some((
        messages,
        settings,
        TranscriptCursor {
            session: session.to_owned(),
            #[cfg(unix)]
            file: identity,
            offset,
            skipping,
            turn,
            settings: context,
            usage,
            more,
        },
    ))
}

/// The last report carries the native hook exactly once. Earlier reports carry
/// only archive data and cannot change pane state or satisfy a prompt wait.
pub fn codex_reports(
    json: &str,
    previous: Option<TranscriptCursor>,
) -> serde_json::Result<(Vec<String>, Option<TranscriptCursor>)> {
    codex_reports_until(json, previous, None)
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|end| Instant::now() >= end)
}

/// Stop preparing backfill when the installed hook needs to deliver its native report.
pub fn codex_reports_until(
    json: &str,
    previous: Option<TranscriptCursor>,
    deadline: Option<Instant>,
) -> serde_json::Result<(Vec<String>, Option<TranscriptCursor>)> {
    let mut raw: Value = serde_json::from_str(json)?;
    let hook = AgentHook::from_json(json)?;
    write_session_usage(&hook, &mut raw)?;
    let (messages, cursor, json) = match read(&hook, &mut raw, Replay::From(previous, deadline)) {
        Some((messages, settings, cursor)) => {
            // The forwarding child must not replay the transcript on top of this batch.
            raw.as_object_mut().unwrap().remove("transcript_path");
            if let Some(model) = settings.model {
                raw["model"] = model.into();
            }
            if let Some(effort) = settings.effort {
                raw["effort"] = effort.into();
            }
            (messages, Some(cursor), serde_json::to_string(&raw)?)
        },
        None if json.len() <= HOOK_BROADCAST_MAX_BYTES || hook.hook_event_name() != "Stop" => {
            return Ok((vec![prune_for_forward("codex", json.to_owned())?], None));
        },
        None => (Vec::new(), None, json.to_owned()),
    };
    // Account for the tool preview and JSON escaping before deciding what fits.
    let (bounded, mut native) = parse_hook_event("codex", json)?;
    let more = cursor.as_ref().is_some_and(|cursor| cursor.more);
    // Standalone Codex can go idle before the last JSONL line is flushed.
    // Keep the original prose separately from the one bounded lifecycle hook.
    let fallback = hook
        .turn_id()
        .zip(hook.last_assistant_message())
        .filter(|(turn, text)| {
            hook.hook_event_name() == "Stop"
                && !hook.is_worker()
                && !hook.message_incomplete()
                && !turn.is_empty()
                && !more
                && bounded.last_assistant_message() != Some(*text)
                && !messages
                    .iter()
                    .any(|m| m.turn_id == *turn && m.text.trim() == text.trim())
        });
    let mut reports = Vec::new();
    let session = hook.session_id();
    let mut archive = json!({"hook_event_name":"MessageDisplay", "archive_only":true,
            "session_id":session, "assistant_messages":[]});
    let overhead = serde_json::to_vec(&archive)?.len();
    let mut batch = Vec::new();
    let mut size = overhead;
    for message in messages {
        if expired(deadline) {
            return Ok((vec![native], None));
        }
        let bytes = serde_json::to_vec(&message)?.len() + 1;
        if !batch.is_empty() && size + bytes > HOOK_BROADCAST_MAX_BYTES {
            archive["assistant_messages"] = serde_json::to_value(&batch)?;
            reports.push(serde_json::to_string(&archive)?);
            batch.clear();
            size = overhead;
        }
        if overhead + bytes > HOOK_BROADCAST_MAX_BYTES {
            let id = &message.source_id[session.len() + 1..];
            let Ok(batches) = display_batches(
                session,
                &message.turn_id,
                id,
                &message.text,
                None,
                message.created_at_ms,
                deadline,
            ) else {
                // An unencodable archive identity must not swallow the native hook.
                return Ok((vec![native], None));
            };
            reports.extend(batches.iter().map(Value::to_string));
        } else {
            size += bytes;
            batch.push(message);
        }
    }
    if !batch.is_empty() {
        let mut raw: Value = serde_json::from_str(&native)?;
        raw["assistant_messages"] = serde_json::to_value(&batch)?;
        // Only a root Stop can carry the last batch. In particular a late
        // tool hook can be acknowledged and then ignored after Interrupt.
        if hook.hook_event_name() != "Stop"
            || fallback.is_some()
            || more
            || hook.is_worker()
            || serde_json::to_vec(&raw)?.len() > HOOK_BROADCAST_MAX_BYTES
        {
            archive["assistant_messages"] = raw["assistant_messages"].take();
            reports.push(serde_json::to_string(&archive)?);
        } else {
            native = serde_json::to_string(&raw)?;
        }
    }
    if let Some((turn, text)) = fallback
        && !expired(deadline)
        && let Ok(batches) = display_batches(
            session,
            turn,
            &message_sha256(text),
            text,
            Some("codex-stop"),
            None,
            deadline,
        )
    {
        reports.extend(batches.iter().map(Value::to_string));
    }
    reports.push(native);
    Ok((reports, cursor))
}

/// Only assistant prose directed to the user belongs in history.
fn visible_prose(item: &Value) -> bool {
    (item["phase"].is_null()
        || matches!(item["phase"].as_str(), Some("commentary" | "final_answer")))
        && (item["recipient"].is_null() || item["recipient"] == "all")
        && (item["channel"].is_null()
            || matches!(
                item["channel"].as_str(),
                Some("commentary" | "final" | "final_answer")
            ))
}

/// Bridge notifications can precede the transcript flush or follow the last
/// native hook. A completed display item is never evidence of turn completion.
pub fn codex_item_reports(
    session: &str,
    turn: &str,
    item: &Value,
) -> serde_json::Result<Vec<Value>> {
    if item["type"] != "agentMessage" || !visible_prose(item) {
        return Ok(Vec::new());
    }
    let (Some(id), Some(text)) = (
        item["id"].as_str().filter(|id| !id.is_empty()),
        item["text"].as_str().filter(|text| !text.trim().is_empty()),
    ) else {
        return Ok(Vec::new());
    };
    // The bridge queues these frames independently of the native Stop.
    let observed = jiff::Timestamp::now().as_millisecond();
    display_batches(
        session,
        turn,
        id,
        text,
        Some("codex-item"),
        Some(observed),
        None,
    )
}

/// A single long reply uses the existing ordered stream protocol. Keep the
/// source identical to a one-shot transcript replay, including offset ids.
fn display_batches(
    session: &str,
    turn: &str,
    id: &str,
    text: &str,
    source: Option<&str>,
    created_at_ms: Option<i64>,
    deadline: Option<Instant>,
) -> serde_json::Result<Vec<Value>> {
    // Longer messages need distinct streams: otherwise the first overflow
    // closes the entire source and later batches are ignored as replays.
    let mut reports = Vec::new();
    let mut remaining = text;
    let mut part = 0;
    while !remaining.is_empty() {
        let end = remaining.floor_char_boundary(MESSAGE_STREAM_BYTES);
        let (mut rest, next) = remaining.split_at(end);
        remaining = next;
        let message_id = if part == 0 {
            id.to_owned()
        } else {
            format!("{id}:part:{part}")
        };
        part += 1;
        let mut batch = json!({"hook_event_name":"MessageDisplay", "archive_only":true,
            "session_id":session, "turn_id":turn, "message_id":message_id,
            "index":u64::MAX, "final":false, "delta":""});
        if let Some(source) = source {
            batch["source"] = source.into();
        }
        if let Some(time) = created_at_ms {
            batch["message_created_at_ms"] = time.into();
        }
        // Include the same digest on every fragment. The receiver can be
        // displaced after any batch, including a late final batch on its own.
        let mut overhead = serde_json::to_vec(&batch)?.len();
        if rest.len() + overhead > HOOK_BROADCAST_MAX_BYTES
            || serde_json::to_vec(&rest)?.len() + overhead > HOOK_BROADCAST_MAX_BYTES + 2
        {
            batch["message_sha256"] = message_sha256(rest).into();
            overhead = serde_json::to_vec(&batch)?.len();
        }
        let capacity = HOOK_BROADCAST_MAX_BYTES.saturating_sub(overhead);
        let start = reports.len();
        while !rest.is_empty() {
            if expired(deadline) {
                return Err(<serde_json::Error as serde::ser::Error>::custom(
                    "archive time budget exhausted",
                ));
            }
            // Measure the escaped string, leaving room for the widest index.
            let mut end = rest.floor_char_boundary(capacity);
            while serde_json::to_vec(&rest[..end])?.len() > capacity + 2 {
                end = rest.floor_char_boundary(end / 2);
            }
            if end == 0 {
                return Err(<serde_json::Error as serde::ser::Error>::custom(
                    "oversized message identity",
                ));
            }
            batch["delta"] = rest[..end].into();
            rest = &rest[end..];
            batch["index"] = (reports.len() - start).into();
            batch["final"] = rest.is_empty().into();
            reports.push(batch.clone());
        }
    }
    Ok(reports)
}
