//! Bounded call evidence shared by the local Claude hook processes.
use super::*;
use anyhow::ensure;
use sha2::{Digest, Sha256};
use std::fs::Metadata;
use std::os::unix::fs::OpenOptionsExt;
use yinz_types::agent::CLAUDE_QUESTION_TIMEOUT_SECONDS;

const FILE: &str = "claude-tool-calls.json";
const CALL_LIMIT: usize = 256;
const METADATA_LIMIT: usize = 512;
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
pub(super) const DISCOVERY_AGE_MS: u64 = 5 * 60 * 1000;
// A responder can bind just before discovery closes and wait for the full hook timeout.
const RETENTION_AGE_MS: u64 = DISCOVERY_AGE_MS + CLAUDE_QUESTION_TIMEOUT_SECONDS * 1000;

pub(super) type DigestBytes = [u8; 32];

pub(super) fn input_digest(input: &Value) -> DigestBytes {
    // Hook and transcript objects can serialize their keys in different orders.
    let mut input = input.clone();
    input.sort_all_objects();
    Sha256::digest(input.to_string()).into()
}

pub(super) fn scope(
    process: (u32, u64),
    reference: &str,
    hook: &HookEvent,
    file: &Metadata,
) -> Option<DigestBytes> {
    if hook.session_id.is_empty() || !file.is_file() {
        return None;
    }
    let identity = serde_json::to_vec(&(
        process,
        reference,
        &hook.session_id,
        hook.transcript_path.as_deref()?,
        file.dev(),
        file.ino(),
    ))
    .ok()?;
    Some(Sha256::digest(identity).into())
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Call {
    scope: DigestBytes,
    pub id: String,
    tool: String,
    pub input: DigestBytes,
    pub prompt: Option<String>,
    pub recorded_ms: u64,
}

impl Call {
    pub fn matches_request(&self, tool: &str, prompt: Option<&str>) -> bool {
        self.tool == tool
            && prompt
                .zip(self.prompt.as_deref())
                .is_none_or(|(request, original)| request == original)
    }

    pub fn is_fresh(&self, now: u64) -> bool {
        now.checked_sub(self.recorded_ms)
            .is_some_and(|age| age < DISCOVERY_AGE_MS)
    }

    fn could_be_fresh(&self, now: u64) -> bool {
        now.saturating_sub(self.recorded_ms) < DISCOVERY_AGE_MS
    }
}

pub(super) enum ScopedCall {
    Absent,
    Unique(Call),
    Ambiguous,
}

#[derive(Default, Deserialize, Serialize)]
struct Snapshot {
    calls: Vec<Call>,
    fences: Vec<Fence>,
    global_fence_ms: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct Fence {
    scope: DigestBytes,
    dropped_ms: u64,
}

impl Snapshot {
    fn is_fenced(&self, scope: DigestBytes) -> bool {
        self.global_fence_ms.is_some() || self.fences.iter().any(|fence| fence.scope == scope)
    }

    fn record_drop(&mut self, scope: DigestBytes, now: u64) {
        if let Some(fence) = self.fences.iter_mut().find(|fence| fence.scope == scope) {
            fence.dropped_ms = fence.dropped_ms.max(now);
        } else if self.fences.len() < CALL_LIMIT {
            self.fences.push(Fence {
                scope,
                dropped_ms: now,
            });
        } else {
            // The global fence covers every discarded scope through its original expiry.
            self.global_fence_ms = self
                .fences
                .drain(..)
                .map(|fence| fence.dropped_ms)
                .chain(self.global_fence_ms)
                .chain([now])
                .max();
        }
    }
}

pub(super) fn now_ms() -> Result<u64> {
    unix_ms(SystemTime::now())
}

fn unix_ms(time: SystemTime) -> Result<u64> {
    time.duration_since(UNIX_EPOCH)
        .context("read Claude hook clock")?
        .as_millis()
        .try_into()
        .context("convert Claude hook time")
}

fn read(directory: &Path, now: u64) -> Result<Snapshot> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(directory.join(FILE))
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Snapshot::default())
        },
        Err(error) => return Err(error).context("open Claude call evidence"),
    };
    ensure!(
        file.metadata()
            .context("stat Claude call evidence")?
            .is_file(),
        "Claude call evidence is not a regular file"
    );
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .context("read Claude call evidence")?;
    ensure!(
        bytes.len() as u64 <= FILE_LIMIT,
        "Claude call evidence exceeds size limit"
    );
    let first = bytes
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace());
    let mut snapshot: Snapshot = if first == Some(b'[') {
        serde_json::from_slice(&bytes).map(|calls| Snapshot {
            calls,
            ..Snapshot::default()
        })
    } else {
        serde_json::from_slice(&bytes)
    }
    .context("parse Claude call evidence")?;
    ensure!(
        snapshot.calls.len() <= CALL_LIMIT && snapshot.fences.len() <= CALL_LIMIT,
        "Claude call evidence exceeds record limit"
    );
    // A clock rollback must leave evidence and fences available through their retention window.
    let retained = |at| now.saturating_sub(at) < RETENTION_AGE_MS;
    snapshot.calls.retain(|call| retained(call.recorded_ms));
    snapshot.fences.retain(|fence| retained(fence.dropped_ms));
    snapshot.global_fence_ms = snapshot.global_fence_ms.filter(|&at| retained(at));
    Ok(snapshot)
}

pub(super) fn scoped(directory: &Path, now: u64, scope: DigestBytes) -> ScopedCall {
    let Ok(snapshot) = read(directory, now) else {
        return ScopedCall::Ambiguous;
    };
    if snapshot.is_fenced(scope) {
        return ScopedCall::Ambiguous;
    }
    let mut calls = snapshot
        .calls
        .into_iter()
        .filter(|call| call.scope == scope && call.could_be_fresh(now));
    match (calls.next(), calls.next()) {
        (None, _) => ScopedCall::Absent,
        (Some(call), None) if call.is_fresh(now) => ScopedCall::Unique(call),
        _ => ScopedCall::Ambiguous,
    }
}

pub(super) fn by_id(
    directory: &Path,
    now: u64,
    scope: DigestBytes,
    tool: &str,
    id: &str,
    prompt: Option<&str>,
) -> Option<Call> {
    let mut calls = read(directory, now).ok()?.calls.into_iter().filter(|call| {
        call.scope == scope
            && call.id == id
            && call.matches_request(tool, prompt)
            && call.is_fresh(now)
    });
    let call = calls.next()?;
    calls.next().is_none().then_some(call)
}

pub(super) fn bound_is_live(directory: &Path, now: u64, original: &Call) -> bool {
    let Ok(snapshot) = read(directory, now) else {
        return false;
    };
    !snapshot.is_fenced(original.scope)
        && original.recorded_ms <= now
        && snapshot.calls.contains(original)
        && !snapshot.calls.iter().any(|call| {
            call.scope == original.scope && call != original && call.could_be_fresh(now)
        })
}

pub(super) fn observe(
    directory: &Path,
    reference: &str,
    hook: &HookEvent,
    received_at: SystemTime,
    process: impl FnOnce() -> Option<(u32, u64)>,
) -> Result<()> {
    observe_with_clock(
        directory,
        reference,
        hook,
        unix_ms(received_at)?,
        process,
        now_ms,
    )
}

pub(super) fn observe_with_clock(
    directory: &Path,
    reference: &str,
    hook: &HookEvent,
    recorded_ms: u64,
    process: impl FnOnce() -> Option<(u32, u64)>,
    clock: impl Fn() -> Result<u64>,
) -> Result<()> {
    let before = match hook.hook_event_name.as_str() {
        "PreToolUse" => true,
        "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => false,
        _ => return Ok(()),
    };
    if hook.is_worker() || hook.archive_only {
        return Ok(());
    }
    let Some(id) = hook
        .tool_use_id
        .as_deref()
        .filter(|id| !id.trim().is_empty() && id.len() <= METADATA_LIMIT)
    else {
        return Ok(());
    };
    let Some((process, path)) = process().zip(hook.transcript_path.as_deref()) else {
        return Ok(());
    };
    let Ok(file) = std::fs::metadata(path) else {
        return Ok(());
    };
    let Some(scope) = scope(process, reference, hook, &file) else {
        return Ok(());
    };
    let new = if before {
        let Some((tool, input)) = hook.tool_name.as_deref().zip(hook.tool_input.as_ref()) else {
            return Ok(());
        };
        let prompt = hook.prompt_id.clone().filter(|id| !id.is_empty());
        if tool.len() > METADATA_LIMIT
            || prompt.as_ref().is_some_and(|id| id.len() > METADATA_LIMIT)
            || !input.is_object()
        {
            return Ok(());
        }
        Some(Call {
            scope,
            id: id.to_owned(),
            tool: tool.to_owned(),
            input: input_digest(input),
            prompt,
            recorded_ms,
        })
    } else {
        None
    };

    yinz_runtime::shared::ensure_secure_dir(directory)
        .context("secure Claude call evidence directory")?;
    // Serialize updates on a stable lock inode. Readers see a complete snapshot across renames.
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join("claude-tool-calls.lock"))
        .context("open Claude call evidence lock")?;
    lock.lock().context("lock Claude call evidence")?;
    let now = clock()?;
    let mut snapshot = read(directory, now)?;
    if let Some(call) = new {
        if snapshot.calls.iter().any(|other| {
            other.scope == scope
                && other.id == id
                && other.tool == call.tool
                && other.input == call.input
                && other.prompt == call.prompt
        }) {
            return Ok(());
        }
        if snapshot.calls.len() < CALL_LIMIT {
            snapshot.calls.push(call);
        } else {
            snapshot.record_drop(scope, now);
        }
    } else {
        snapshot
            .calls
            .retain(|call| call.scope != scope || call.id != id);
    }
    let mut file =
        tempfile::NamedTempFile::new_in(directory).context("stage Claude call evidence")?;
    serde_json::to_writer(file.as_file_mut(), &snapshot).context("write Claude call evidence")?;
    file.persist(directory.join(FILE))
        .context("publish Claude call evidence")?;
    Ok(())
}

#[cfg(test)]
#[path = "../unit/claude_tool_call_tests.rs"]
mod tests;
