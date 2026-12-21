use std::{
    io,
    os::fd::AsRawFd,
    panic::{catch_unwind, AssertUnwindSafe},
};
const MAX_ERRORS: usize = 65536;
type Sink = Box<dyn FnMut(&[u8]) -> io::Result<()> + Send>;

/// Neither a reporter nor its destructor may unwind through worker cleanup.
#[derive(Default)]
pub(super) struct Reporter(Option<Sink>);

fn best_effort(f: impl FnOnce()) -> bool {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(payload) => {
            // A user panic payload can itself panic in Drop.
            if let Err(secondary) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
                std::mem::forget(secondary);
            }
            false
        },
    }
}

impl Reporter {
    pub(super) fn new(sink: Sink) -> Self {
        Self(Some(sink))
    }

    fn close(&mut self) {
        if let Some(sink) = self.0.take() {
            best_effort(|| drop(sink));
        }
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.close();
    }
}

// Retain a bounded prefix across calls, including the final drain after exit.
#[derive(Default)]
pub(super) struct Diagnostics {
    truncated: bool,
    finalized: bool,
    ordinary: Vec<u8>,
    attempted: usize,
    raw_line_end: usize,
    reporter: Reporter,
    retiring: bool,
    eof: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Drain {
    Live,
    Status,
}

pub(super) fn queued(pipe: &impl AsRawFd) -> usize {
    let mut count: libc::c_int = 0;
    if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut count) } == 0 {
        count.max(0) as usize
    } else {
        0
    }
}

impl Diagnostics {
    pub(super) fn retained(&self) -> String {
        if self.ordinary.is_empty() {
            return "<empty>".into();
        }
        let bytes = self.ordinary.escape_ascii();
        let suffix = if self.truncated { " (truncated)" } else { "" };
        format!("\"{bytes}\"{suffix}")
    }
    pub(super) fn new(reporter: Reporter) -> Self {
        Self {
            reporter,
            ..Self::default()
        }
    }
    pub(super) fn offer(&mut self) {
        if !self.retiring {
            self.report(self.eof);
        }
    }

    // Ordinary runners can split a line (even a UTF-8 code point) across
    // responses. Leave its suffix in the bounded capture until LF or retirement.
    pub(super) fn offer_lines(&mut self) {
        if self.eof {
            self.offer();
        } else if !self.retiring {
            self.report_through(self.raw_line_end);
        }
    }

    fn report(&mut self, final_input: bool) {
        self.report_through(self.ordinary.len());
        if final_input {
            self.reporter.close();
        }
    }

    fn report_through(&mut self, end: usize) {
        if let Some(sink) = &mut self.reporter.0
            && self.attempted < end
        {
            let bytes = &self.ordinary[self.attempted..end];
            self.attempted = end;
            if !best_effort(|| drop(sink(bytes))) {
                self.reporter.close();
            }
        }
    }

    pub(super) fn retire(&mut self, pipe: &mut std::process::ChildStderr, last: bool) {
        if self.finalized || (!last && self.retiring) {
            return;
        }
        let available = if self.eof { 0 } else { queued(pipe) };
        self.retire_with(last, available, |buffer| io::Read::read(pipe, buffer));
    }

    fn retire_with(
        &mut self,
        last: bool,
        available: usize,
        read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    ) {
        self.retiring = true;
        self.finalized = last;
        if !self.eof {
            // The initiating fault has already been selected. Keep any progress.
            let _ = self.drain(Drain::Status, available, read);
        }
        self.report(last || self.eof);
    }
    fn feed(&mut self, bytes: &[u8]) {
        let count = bytes.len().min(MAX_ERRORS - self.ordinary.len());
        if let Some(last) = bytes[..count].iter().rposition(|&b| b == b'\n') {
            self.raw_line_end = self.ordinary.len() + last + 1;
        }
        self.ordinary.extend_from_slice(&bytes[..count]);
        self.truncated |= count < bytes.len();
    }
    pub(super) fn drain(
        &mut self,
        site: Drain,
        queued: usize,
        mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    ) -> io::Result<()> {
        let mut buffer = [0; 4096];
        let mut remaining = queued.max(MAX_ERRORS);
        let mut attempts = 0;
        let mut interruptions = 0;
        while remaining > 0 && interruptions < 16 {
            if site == Drain::Live && attempts == 16 {
                break;
            }
            attempts += 1;
            let limit = remaining.min(buffer.len());
            match read(&mut buffer[..limit]) {
                Ok(0) => {
                    self.eof = true;
                    break;
                },
                Ok(n) => {
                    self.feed(&buffer[..n]);
                    remaining -= n;
                },
                Err(e) if e.kind() == io::ErrorKind::Interrupted => interruptions += 1,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../unit/diagnostics.rs"]
mod tests;
