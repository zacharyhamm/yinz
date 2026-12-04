//! Correlate a session-wide picker record with the native call that owns it.
use super::*;
use std::collections::HashSet;
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use tool_calls::{Call, DigestBytes, ScopedCall};

struct Evidence<'a> {
    directory: &'a Path,
    scope: DigestBytes,
    prompt: Option<&'a str>,
    opened: ScopedCall,
    clock: &'a dyn Fn() -> Result<u64>,
}

impl Evidence<'_> {
    fn original(&self, tool: &str) -> Option<&Call> {
        match &self.opened {
            ScopedCall::Unique(call) if call.matches_request(tool, self.prompt) => Some(call),
            _ => None,
        }
    }

    fn bound_is_live(&self, tool: &str) -> bool {
        self.original(tool).is_some_and(|original| {
            (self.clock)().is_ok_and(|now| tool_calls::bound_is_live(self.directory, now, original))
        })
    }
}

#[derive(Default)]
struct Rewrite {
    outstanding: HashSet<String>,
    corroborated: bool,
    bound: bool,
}

pub(super) struct Request<'a> {
    path: &'a Path,
    session: &'a str,
    tool: &'a str,
    id: Option<String>,
    input: &'a Value,
    candidates: HashSet<String>,
    question_picker: Option<String>,
    reader: BufReader<std::fs::File>,
    offset: u64,
    line: Vec<u8>,
    active: bool,
    evidence: Option<Evidence<'a>>,
    recorded_ms: Option<u64>,
    rewrite: Option<Rewrite>,
}

impl<'a> Request<'a> {
    pub fn open(hook: &'a HookEvent, tool: &'a str, input: &'a Value) -> Option<Self> {
        let path = Path::new(hook.transcript_path.as_deref()?);
        let id = hook
            .tool_use_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() {
            return None;
        }
        // The triggering tool use is recent. Limit startup work on long conversations.
        let start = metadata.len().saturating_sub(16 * 1024 * 1024);
        let mut reader = BufReader::new(file);
        let mut offset = start;
        if start > 0 {
            reader.seek(SeekFrom::Start(start - 1)).ok()?;
            offset = start - 1
                + reader
                    .by_ref()
                    .take(metadata.len() - start + 1)
                    .skip_until(b'\n')
                    .ok()? as u64;
        }
        Some(Self {
            path,
            session: &hook.session_id,
            tool,
            id,
            input,
            candidates: HashSet::new(),
            question_picker: None,
            reader,
            offset,
            line: vec![],
            active: false,
            evidence: None,
            recorded_ms: None,
            rewrite: None,
        })
    }

    pub fn with_evidence(
        mut self,
        directory: &'a Path,
        reference: &str,
        process: (u32, u64),
        hook: &'a HookEvent,
        clock: &'a dyn Fn() -> Result<u64>,
    ) -> Self {
        if let Ok(metadata) = self.reader.get_ref().metadata()
            && let Some(scope) = tool_calls::scope(process, reference, hook, &metadata)
        {
            let prompt = hook.prompt_id.as_deref().filter(|id| !id.is_empty());
            let mut evidence = Evidence {
                directory,
                scope,
                prompt,
                opened: ScopedCall::Absent,
                clock,
            };
            if let Some(id) = &self.id {
                self.recorded_ms = clock()
                    .ok()
                    .and_then(|now| tool_calls::by_id(directory, now, scope, self.tool, id, prompt))
                    .map(|call| call.recorded_ms);
            } else {
                evidence.opened = clock().map_or(ScopedCall::Ambiguous, |now| {
                    tool_calls::scoped(directory, now, scope)
                });
                self.rewrite = evidence.original(self.tool).map(|_| Rewrite::default());
            }
            self.evidence = Some(evidence);
        }
        self
    }

    pub fn recorded_ms(&self) -> Option<u64> {
        self.recorded_ms
    }

    /// None permanently retires the hook. False waits for a complete tool-use record.
    pub fn current(&mut self) -> Option<bool> {
        if self
            .evidence
            .as_ref()
            .is_some_and(|evidence| matches!(evidence.opened, ScopedCall::Ambiguous))
        {
            return None;
        }
        let file = self.reader.get_ref().metadata().ok()?;
        let path = std::fs::metadata(self.path).ok()?;
        if (path.dev(), path.ino()) != (file.dev(), file.ino()) || path.len() < self.offset {
            return None;
        }
        let mut remaining = path.len() - self.offset;
        while remaining > 0 {
            let limit = remaining.min((16 * 1024 * 1024 + 1 - self.line.len()) as u64);
            let read = self
                .reader
                .by_ref()
                .take(limit)
                .read_until(b'\n', &mut self.line)
                .ok()?;
            if read == 0 || self.line.len() > 16 * 1024 * 1024 {
                return None;
            }
            self.offset += read as u64;
            remaining -= read as u64;
            if self.line.last() != Some(&b'\n') {
                break;
            }
            let row: Value = serde_json::from_slice(&self.line).ok()?;
            self.line.clear();
            if row["sessionId"] != self.session || row["isSidechain"] == true {
                continue;
            }
            self.observe(&row)?;
        }
        // Scan the whole available batch before binding: completed calls may have identical input.
        if self.id.is_none() {
            if self.candidates.len() > 1 {
                return None;
            }
            let evidence = self.evidence.as_ref();
            let original = evidence.and_then(|e| e.original(self.tool));
            // A matching transcript row can belong to a different call after a hook rewrites input.
            let (fresh, original_ms) = if let Some(evidence) = evidence {
                let now = (evidence.clock)().ok()?;
                let fresh = match tool_calls::scoped(evidence.directory, now, evidence.scope) {
                    ScopedCall::Ambiguous => return None,
                    ScopedCall::Unique(call)
                        if call.matches_request(self.tool, evidence.prompt) =>
                    {
                        Some(call)
                    },
                    _ => None,
                };
                let original_ms = original
                    .filter(|call| call.is_fresh(now))
                    .map(|call| call.recorded_ms);
                (fresh, original_ms)
            } else {
                (None, None)
            };
            if let Some(call) = self.candidates.iter().next()
                && self
                    .question_picker
                    .as_ref()
                    .is_none_or(|picker| picker == call)
            {
                if original
                    .into_iter()
                    .chain(fresh.as_ref())
                    .any(|known| known.id != *call)
                {
                    return None;
                }
                self.recorded_ms = original_ms.or_else(|| fresh.map(|call| call.recorded_ms));
                self.id = Some(call.clone());
                self.candidates.clear();
                self.active = true;
                self.rewrite = None;
            } else if self.line.is_empty()
                && let Some(rewrite) = self.rewrite.as_mut()
                && let Some(original) = original
            {
                if rewrite.outstanding.len() > 1 || fresh.as_ref() != Some(original) {
                    self.rewrite = None;
                } else if rewrite.corroborated
                    && rewrite.outstanding.contains(&original.id)
                    && self
                        .question_picker
                        .as_ref()
                        .is_none_or(|picker| picker == &original.id)
                {
                    self.id = Some(original.id.clone());
                    self.active = true;
                    self.recorded_ms = Some(original.recorded_ms);
                    rewrite.bound = true;
                }
            }
        } else if self.rewrite.is_some() && !self.evidence.as_ref()?.bound_is_live(self.tool) {
            return None;
        }
        Some(self.active && self.line.is_empty())
    }

    fn observe(&mut self, row: &Value) -> Option<()> {
        let original = self.evidence.as_ref().and_then(|e| e.original(self.tool));
        for block in row["message"]["content"].as_array().into_iter().flatten() {
            if row["type"] == "assistant" && block["type"] == "tool_use" {
                if self.rewrite.is_none() && block["name"] != self.tool {
                    continue;
                }
                let call = block["id"].as_str().filter(|id| !id.is_empty())?;
                if let Some((rewrite, original)) = self.rewrite.as_mut().zip(original) {
                    let matches = call == original.id
                        && block["name"] == self.tool
                        && tool_calls::input_digest(&block["input"]) == original.input;
                    if rewrite.bound && !matches {
                        return None;
                    }
                    rewrite.outstanding.insert(call.to_owned());
                    if call == original.id {
                        if matches {
                            rewrite.corroborated = true;
                        } else {
                            self.rewrite = None;
                        }
                    }
                }
                if block["name"] != self.tool {
                    continue;
                }
                if let Some(id) = &self.id {
                    if call == id {
                        self.active = true;
                    } else if self.active
                        && (self.tool == "AskUserQuestion" || self.matches_input(&block["input"]))
                    {
                        return None;
                    }
                } else {
                    // AskUserQuestion pickers supersede each other during discovery too.
                    if self.tool == "AskUserQuestion" {
                        self.question_picker = Some(call.to_owned());
                    }
                    if self.matches_input(&block["input"]) {
                        self.candidates.insert(call.to_owned());
                    }
                }
            }
            if row["type"] == "user"
                && block["type"] == "tool_result"
                && let Some(call) = block["tool_use_id"].as_str()
            {
                if self.id.as_deref() == Some(call) {
                    return None;
                }
                self.candidates.remove(call);
                if let Some((rewrite, original)) = self.rewrite.as_mut().zip(original) {
                    rewrite.outstanding.remove(call);
                    if call == original.id {
                        self.rewrite = None;
                    }
                }
            }
        }
        Some(())
    }

    fn matches_input(&self, transcript: &Value) -> bool {
        if transcript == self.input {
            return true;
        }
        if self.tool != "ExitPlanMode"
            || transcript.get("plan").is_some()
            || transcript.get("planFilePath").is_some()
        {
            return false;
        }
        // Some Claude versions journal the model's input before injecting the plan.
        let mut input = self.input.clone();
        if let Some(input) = input.as_object_mut() {
            input.remove("plan");
            input.remove("planFilePath");
        }
        transcript == &input
    }
}
