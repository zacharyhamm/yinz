use crate::v1::{Finished, Group, Port, PortLimits};
use std::io::{self, Write};

pub(crate) struct Buffer {
    bytes: Vec<u8>,
    remaining: usize,
    overflow: bool,
}
impl Buffer {
    pub fn new(remaining: usize) -> Self {
        Self {
            bytes: vec![],
            remaining,
            overflow: false,
        }
    }
    pub fn append(&mut self, data: &[u8]) {
        if let Some(left) = self.remaining.checked_sub(data.len()) {
            self.remaining = left;
            self.bytes.extend_from_slice(data);
        } else {
            self.remaining = 0;
            self.overflow = true;
        }
    }
    fn publish(self, port: &mut Port) -> bool {
        if !self.overflow
            && let Ok(text) = String::from_utf8(self.bytes)
        {
            *port = Port::Text(text);
            return true;
        }
        false
    }
}
impl Write for Buffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.append(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub(crate) trait Display: Write {
    fn drain(self) -> io::Result<Buffer>;
}
impl Display for Buffer {
    fn drain(self) -> io::Result<Buffer> {
        Ok(self)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Budget {
    pub display: usize,
    pub log: usize,
}
impl Budget {
    pub fn full(limits: PortLimits) -> Self {
        Self {
            display: limits.display,
            log: limits.log,
        }
    }
    pub fn begin(self, group: Group, limits: PortLimits) -> Self {
        match group {
            Group::Start => Self::full(limits),
            Group::Continue => self,
            Group::ResetDisplay => Self {
                display: limits.display,
                ..self
            },
        }
    }
    /// Report capture success independently of any existing terminal error.
    pub fn publish(&mut self, display: Buffer, log: Buffer, f: &mut Finished) -> bool {
        self.display = display.remaining;
        self.log = log.remaining;
        let problem = match (
            display.publish(&mut f.output),
            log.publish(&mut f.diagnostics),
        ) {
            (true, true) => return true,
            (false, true) => "output",
            (true, false) => "diagnostics",
            (false, false) => "output and diagnostics",
        };
        fail(
            f,
            format!("{problem} exceeded the group budget or contained invalid UTF-8"),
        );
        false
    }
}
pub(crate) fn fail(f: &mut Finished, message: String) {
    f.value = Err(message);
    f.busy = f.busy.map(|_| false);
    f.loaded = false;
    f.render_requested = false;
}
#[cfg(test)]
#[path = "unit/capture.rs"]
mod tests;
