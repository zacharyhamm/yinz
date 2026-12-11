//! Instruction context for panic and error reports, independent of logging and thread-local
//! state.
//!
//! A call names the receiving thread and the instruction's variant. The label comes from the
//! instruction enum's `strum_macros::IntoStaticStr` derive in the crate that owns it, so adding or
//! renaming an instruction variant needs no edit here.

const MAX_THREAD_CALL_STACK: usize = 6;

/// Different types of calls that form an [`ErrorContext`] call stack.
///
/// The `&'static str` payload is the variant name of the instruction the thread received, for
/// example `"Render"` for `ScreenInstruction::Render`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ContextType {
    /// A screen-related call.
    Screen(&'static str),
    /// A PTY-related call.
    Pty(&'static str),
    /// A plugin-related call.
    Plugin(&'static str),
    /// An app-related call.
    Client(&'static str),
    /// A server-related call.
    IPCServer(&'static str),
    StdinHandler,
    AsyncTask,
    PtyWrite(&'static str),
    BackgroundJob(&'static str),
    /// An empty, placeholder call. This should be thought of as representing no call at all.
    /// A call stack representation filled with these is the representation of an empty call stack.
    Empty,
}

/// A representation of the call stack.
#[derive(Clone, Copy, Debug)]
pub struct ErrorContext {
    calls: [ContextType; MAX_THREAD_CALL_STACK],
}

impl ErrorContext {
    /// Returns a new, blank [`ErrorContext`] containing only [`Empty`](ContextType::Empty)
    /// calls.
    pub fn new() -> Self {
        Self {
            calls: [ContextType::Empty; MAX_THREAD_CALL_STACK],
        }
    }

    /// Returns `true` if the calls has all [`Empty`](ContextType::Empty) calls.
    pub fn is_empty(&self) -> bool {
        self.calls.iter().all(|c| c == &ContextType::Empty)
    }

    pub fn calls(&self) -> &[ContextType] {
        &self.calls
    }

    /// Adds a call to this [`ErrorContext`]'s call stack representation.
    pub fn add_call(&mut self, call: ContextType) {
        for ctx in &mut self.calls {
            if let ContextType::Empty = ctx {
                *ctx = call;
                break;
            }
        }
    }
}

impl Default for ErrorContext {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "unit/diagnostics_tests.rs"]
mod tests;
