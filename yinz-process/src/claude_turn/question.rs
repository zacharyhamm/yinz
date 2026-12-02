//! Correlate a session-wide picker record with the native call that owns it.
use super::*;
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;

pub(super) struct Request<'a> {
    path: &'a Path,
    session: &'a str,
    id: &'a str,
    reader: BufReader<std::fs::File>,
    offset: u64,
    line: Vec<u8>,
    active: bool,
}

impl<'a> Request<'a> {
    pub fn open(hook: &'a HookEvent) -> Option<Self> {
        let path = Path::new(hook.transcript_path.as_deref()?);
        let id = hook.tool_use_id.as_deref().filter(|id| !id.is_empty())?;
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
            id,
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
                return Some(false);
            }
            let row: Value = serde_json::from_slice(&self.line).ok()?;
            self.line.clear();
            if row["sessionId"] != self.session || row["isSidechain"] == true {
                continue;
            }
            for block in row["message"]["content"].as_array().into_iter().flatten() {
                if row["type"] == "assistant"
                    && block["type"] == "tool_use"
                    && block["name"] == "AskUserQuestion"
                {
                    if block["id"] == self.id {
                        self.active = true;
                    } else if self.active {
                        return None;
                    }
                }
                if row["type"] == "user"
                    && block["type"] == "tool_result"
                    && block["tool_use_id"] == self.id
                {
                    return None;
                }
            }
        }
        Some(self.active && self.line.is_empty())
    }
}
