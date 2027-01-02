//! How the server ended an attachment whose write failed.
//!
//! To detach a client the server queues its `Exit`, stops reading the connection and only
//! then lets its writer drain. Any write the window makes in between, such as a frame
//! acknowledgement or a key, fails while the reason is still on its way to the reader.
use super::*;

/// Whether `error`, from a write, says the peer closed the connection. A write that timed out
/// does not: a stalled peer has nothing to say.
fn peer_closed(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionReset};
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| matches!(error.kind(), BrokenPipe | ConnectionReset))
}

/// After a write failed with `error`, read on until the server's reason for ending the
/// attachment, the end of the stream, or [`session::CLOSED_WRITE_EXIT_GRACE`]. A connection
/// that really dropped ends its stream at once. Renames on the way go to `renamed`.
pub(super) fn end_after_failed_write(
    messages: &ReaderMessages,
    error: &anyhow::Error,
    renamed: impl FnMut(String),
) -> Option<Result<ExitReason>> {
    if !peer_closed(error) {
        return None;
    }
    end_of_stream(messages, renamed)
}

/// The same once the connection is known to be over.
fn end_of_stream(
    messages: &ReaderMessages,
    mut renamed: impl FnMut(String),
) -> Option<Result<ExitReason>> {
    let deadline = Instant::now() + session::CLOSED_WRITE_EXIT_GRACE;
    while let Some(message) = messages.recv_until(deadline) {
        if let Some(ended) = attachment_end(message, &mut renamed) {
            return Some(ended);
        }
    }
    // Close admission, so handling the same failure again does not wait again.
    messages
        .retire()
        .into_iter()
        .find_map(|message| attachment_end(message, &mut renamed))
}

impl App {
    /// How the server ended the active attachment, if a write on it failed with `error`
    /// because the server had closed it. A signal's exit status and an error already on
    /// screen take precedence.
    pub(super) fn server_end_after(&mut self, error: &anyhow::Error) -> Option<Result<ExitReason>> {
        // Another write, such as a recording's, can fail the same way.
        if !error.is::<session::SendFailed>()
            || self.startup_error.is_some()
            || self.recovery_cancelled_status().is_some()
            || !peer_closed(error)
        {
            return None;
        }
        self.server_end_in_stream()
    }

    /// How the server ended the active attachment, if it did so before the connection, which
    /// is over, ended.
    pub(super) fn server_end_in_stream(&mut self) -> Option<Result<ExitReason>> {
        let mut names = Vec::new();
        let ended = end_of_stream(self.messages.as_ref()?, |name| names.push(name));
        for name in names {
            self.session_renamed(name);
        }
        ended
    }

    /// A queued exit or protocol error ends this attachment, even if another can take over.
    pub(super) fn finish_server_end(&mut self, ended: Result<ExitReason>) -> Result<()> {
        #[cfg(target_os = "linux")]
        self.close_apps_of_ended_session(&ended);
        if self.resume_after_disconnect(Some(&ended)) {
            return Ok(());
        }
        if self.recovery.is_some() && self.connection_geometry.received_frame {
            self.requests.detach();
            self.finish_recovery_end(ended);
            return Ok(());
        }
        self.finish_attachment(ended?)?;
        self.exit_requested = true;
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[path = "../unit/window_tests/closing.rs"]
mod tests;
