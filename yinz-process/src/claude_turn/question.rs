//! Correlate a session-wide picker record with the native call that owns it.
use super::*;
use std::collections::HashSet;
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;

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
        })
    }

    /// None permanently retires the hook. False waits for a complete tool-use record.
    pub fn current(&mut self) -> Option<bool> {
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
            if let Some(call) = self.candidates.iter().next()
                && self
                    .question_picker
                    .as_ref()
                    .is_none_or(|picker| picker == call)
            {
                self.id = Some(call.clone());
                self.candidates.clear();
                self.active = true;
            }
        }
        Some(self.active && self.line.is_empty())
    }

    fn observe(&mut self, row: &Value) -> Option<()> {
        for block in row["message"]["content"].as_array().into_iter().flatten() {
            if row["type"] == "assistant"
                && block["type"] == "tool_use"
                && block["name"] == self.tool
            {
                let call = block["id"].as_str().filter(|id| !id.is_empty())?;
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
