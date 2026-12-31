//! The read half of a remote pane, as an `AsyncReader`.
//!
//! `TerminalBytes` sees only `Box<dyn AsyncReader>`, so a remote pane needs no
//! changes anywhere downstream of here — the grid, the parser and the renderer
//! cannot tell the difference. What this type owes them is one rule:
//!
//! **`Ok(0)` means the child exited, and nothing else may produce it.**
//!
//! `TerminalBytes::listen` has exactly two exits, `Ok(0)` and `Err`, and both
//! unwind to `close_pane`, which kills the child and tears the pane down. For a
//! local pty that is right: the master closing *is* the child going away. Over a
//! network it is not — a dropped connection would close a pane whose process is
//! still running perfectly well on the other machine. So a transport failure is
//! reported distinctly and never as EOF.

use std::collections::VecDeque;
use std::io;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use yinz_types::internal_ids::TerminalId;

use tokio::io::unix::AsyncFd;
use tokio::time::Instant;
use yinz_runtime::errors::prelude::{Context as _, FatalError as _};
use yinz_types::input::command::RunCommand;

use super::conn::{RemoteConn, RemoteGitProbe, RemoteStatus, ResumeRefusedError};
use super::protocol::{self, BrokerToServerMsg, Frame, ResumeRefusal};
use crate::pty_host::client::{AgentReportCb, QuitCb};
use crate::AsyncReader;

pub use async_trait::async_trait;

const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(250);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(10);
/// How long to go on trying before leaving the next try to the user.
///
/// The broker reclaims the pane after the same time, unless it has not heard that the link is
/// down. In that case the pane is still there, however long the outage was.
const RECONNECT_FOR: Duration = super::session::ORPHAN_TIMEOUT;

/// Ends the tries after this many instead of after `RECONNECT_FOR`.
///
/// A test seam: a test that wants to see what comes after them cannot wait for half an hour.
pub const RECONNECT_ATTEMPTS_ENV: &str = "YINZ_REMOTE_RECONNECT_ATTEMPTS";

fn reconnect_attempts() -> Option<u32> {
    let attempts = std::env::var(RECONNECT_ATTEMPTS_ENV).ok()?;
    match attempts.trim().parse::<u32>() {
        Ok(attempts) if attempts > 0 => Some(attempts),
        _ => {
            log::warn!("ignoring {RECONNECT_ATTEMPTS_ENV}={attempts:?}: expected a positive count");
            None
        },
    }
}

/// A lost connection, and how far the way back has got.
///
/// Kept in the reader rather than in the future that `read` returns, which is dropped when a
/// migration pauses the reader.
struct Outage {
    since: Instant,
    attempts: u32,
    delay: Duration,
    /// When to try next. `None` leaves it to the user, or is the end of it if no retry is offered.
    retry_at: Option<Instant>,
    /// Why the last try failed, or why there was no point in one.
    error: String,
}

impl Outage {
    fn retrying_after(delay: Duration) -> Self {
        let now = Instant::now();
        Self {
            since: now,
            attempts: 0,
            delay,
            retry_at: Some(now + delay),
            error: String::new(),
        }
    }

    /// Record a failed try and schedule the next one, unless there have been enough.
    fn failed(&mut self, error: String) {
        self.attempts += 1;
        self.error = error;
        self.delay = (self.delay * 2).clamp(RECONNECT_INITIAL_DELAY, RECONNECT_MAX_DELAY);
        let now = Instant::now();
        let exhausted = match reconnect_attempts() {
            Some(limit) => self.attempts >= limit,
            None => now + self.delay > self.since + RECONNECT_FOR,
        };
        self.retry_at = (!exhausted).then_some(now + self.delay);
    }
}

pub struct RemoteReader {
    conn: Arc<RemoteConn>,
    /// Holds the socket before reactor registration; `None` after promotion.
    /// Deferred for the same reason `RawFdAsyncReader` defers it: this is built
    /// on the pty thread, outside the Tokio runtime.
    pending: Option<UnixStream>,
    async_fd: Option<AsyncFd<UnixStream>>,
    /// Bytes received but not yet handed to the caller, because its buffer was
    /// smaller than the frame we decoded.
    decoded: VecDeque<u8>,
    /// A partially-received frame. Frames are split across reads routinely.
    inbuf: Vec<u8>,
    /// Set once `ChildExited` has been seen and the decoded backlog is drained.
    finished: bool,
    /// Set while the connection is lost.
    outage: Option<Outage>,
    /// Set once the broker has said that it no longer has the pane.
    gone: Option<String>,
    /// How many bytes at the front of `decoded` this side made up rather than
    /// received.
    ///
    /// They must not count towards `received`, or the broker would replay from
    /// the wrong place and silently skip real output. Injection only happens
    /// while `decoded` is empty: the read loop hands back buffered output before touching
    /// the socket, and gap notices wait for preceding output to drain. Synthetic bytes are
    /// therefore always a contiguous prefix.
    synthetic_prefix: usize,
    /// What to tell the pty thread when the pane ends, and what it needs to
    /// hear: `HoldPane` or `ClosePane`, and `CommandPaneExited` for a plugin
    /// that is waiting on this pane.
    ///
    /// A `Mutex` because `AsyncReader` is `Sync` but a `QuitCb` is not, and
    /// because taking the callback out of the `Option` is what makes it fire
    /// exactly once.
    on_exit: Mutex<Option<QuitCb>>,
    /// Passed back to the callback, which reports it to the plugin that asked
    /// for the pane and uses it to re-run a held one.
    cmd: RunCommand,
    terminal_id: TerminalId,
    /// Where a coding agent's hook reports from this pane go. One closure for
    /// every pane, registered on the backend; `None` on a reader nobody asked.
    agent_report_cb: Option<AgentReportCb>,
    migration_pause_safe: tokio::sync::watch::Sender<bool>,
}

impl RemoteReader {
    pub fn new(conn: Arc<RemoteConn>, socket: UnixStream) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self {
            conn,
            pending: Some(socket),
            async_fd: None,
            decoded: VecDeque::new(),
            inbuf: Vec::new(),
            finished: false,
            outage: None,
            gone: None,
            synthetic_prefix: 0,
            on_exit: Mutex::new(None),
            cmd: RunCommand::default(),
            terminal_id: TerminalId::new(0),
            agent_report_cb: None,
            migration_pause_safe: tokio::sync::watch::channel(true).0,
        })
    }

    /// Say where a coding agent's hook reports from this pane go.
    pub fn on_agent_report(mut self, cb: AgentReportCb) -> Self {
        self.agent_report_cb = Some(cb);
        self
    }

    /// Say what to do when the pane ends.
    ///
    /// Without this a remote pane never closes itself: `TerminalBytes::listen`
    /// only breaks its loop, and the instruction that actually retires a pane —
    /// `ClosePane`, or `HoldPane` — comes from nowhere else.
    pub fn on_exit(mut self, terminal_id: TerminalId, cmd: RunCommand, quit_cb: QuitCb) -> Self {
        self.on_exit = Mutex::new(Some(quit_cb));
        self.cmd = cmd;
        self.terminal_id = terminal_id;
        self
    }

    /// Tell the pty thread the pane is over. Taking the callback out is what
    /// keeps it to once.
    fn report_exit(&self, status: Option<i32>) {
        let cb = match self.on_exit.lock() {
            Ok(mut slot) => slot.take(),
            Err(_) => None,
        };
        if let Some(cb) = cb {
            cb(self.terminal_id, status, self.cmd.clone());
        }
    }

    fn get_async_fd(&mut self) -> io::Result<&AsyncFd<UnixStream>> {
        if let Some(ref registered) = self.async_fd {
            return Ok(registered);
        }
        let socket = self
            .pending
            .take()
            .ok_or_else(|| io::Error::other("a remote pane has no connection to read"))?;
        // Registration failure follows the same reconnect path as a failed read.
        Ok(self.async_fd.insert(AsyncFd::new(socket)?))
    }

    fn drain_into(&mut self, buf: &mut [u8]) -> usize {
        let n = self.decoded.len().min(buf.len());
        for (slot, byte) in buf.iter_mut().zip(self.decoded.drain(..n)) {
            *slot = byte;
        }
        let synthetic = self.synthetic_prefix.min(n);
        self.synthetic_prefix -= synthetic;
        self.conn.note_received(n - synthetic);
        n
    }

    /// Put bytes of our own into the stream, excluded from delivery accounting.
    fn inject(&mut self, bytes: &[u8]) {
        self.decoded.extend(bytes);
        self.synthetic_prefix += bytes.len();
    }

    /// Note that the connection is gone, and start getting it back.
    ///
    /// This is not the end of the pane. `TerminalBytes::listen` has exactly two exits, `Ok(0)` and
    /// `Err`, and both report the pane's command as exited: the pane closes, or offers to run the
    /// command again. For a local pty that is right, because the master closing *is* the child
    /// going away. Over a network the process is still running, however long the link stays down,
    /// and running the command again would start a second copy of it.
    ///
    /// Fails if this pane has no way to reconnect.
    fn lose_connection(&mut self, error: io::Error) -> io::Result<()> {
        // Whatever was mid-flight belongs to a socket that no longer exists; a
        // partial frame would resume mid-length and read payload as a header.
        self.inbuf.clear();
        self.async_fd = None;
        self.pending = None;
        if self.conn.child_exit().is_some() {
            // Nothing is left to come back for.
            self.finished = true;
            return Ok(());
        }
        self.conn.mark_transport_lost();
        if !self.conn.can_reconnect() {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "lost the connection to {} while its pane was still running, and this pane \
                     has no way to reconnect: {error}",
                    self.conn.display_host()
                ),
            ));
        }
        // There is no "pane disconnected" render path in this codebase, and adding one is a
        // Screen/Tab/Pane change out of proportion to the need. Synthetic bytes go through the
        // ordinary output path, so nothing else has to know.
        let host = self.conn.display_host();
        if error.kind() == io::ErrorKind::InvalidData {
            // The replay would bring the same bytes again, so do not go round in circles.
            log::error!("cannot read the remote pane {}: {error}", self.pane());
            self.outage = Some(Outage {
                retry_at: None,
                error: error.to_string(),
                ..Outage::retrying_after(Duration::ZERO)
            });
            self.offer_retry();
        } else {
            log::warn!(
                "lost the remote pane {}, reconnecting: {error}",
                self.pane()
            );
            self.outage = Some(Outage::retrying_after(RECONNECT_INITIAL_DELAY));
            self.inject_line(33, &format!("disconnected from {host} — reconnecting"));
        }
        Ok(())
    }

    /// Take the next step out of an outage: wait until it is time, then try once.
    ///
    /// The waits may be dropped at any point and started over, which lets a migration pause a pane
    /// that is disconnected.
    async fn recover(&mut self) {
        let Some(outage) = &self.outage else {
            return;
        };
        match outage.retry_at {
            Some(at) => tokio::time::sleep_until(at).await,
            None => {
                self.conn.retry_requested().await;
                self.outage = Some(Outage::retrying_after(Duration::ZERO));
                let host = self.conn.display_host();
                self.inject_line(33, &format!("reconnecting to {host}"));
                return;
            },
        }

        // Dropped from here on, the blocking worker would go on to change the connection with
        // nobody left to take its socket. Migration must wait before pausing the reader.
        self.migration_pause_safe.send_replace(false);
        // `reconnect` runs ssh, so it must not run on the async runtime.
        let conn = self.conn.clone();
        let result = tokio::task::spawn_blocking(move || {
            let resumed = conn.reconnect()?;
            resumed
                .socket
                .set_nonblocking(true)
                .context("failed to make a reconnected socket non-blocking")?;
            anyhow::Ok(resumed)
        })
        .await
        .context("a reconnect task failed")
        .and_then(|result| result);
        match result {
            Ok(resumed) => {
                self.outage = None;
                self.pending = Some(resumed.socket);
                self.on_reconnected(resumed.dropped, resumed.at_least);
            },
            Err(e) => self.reconnect_failed(e),
        }
        self.migration_pause_safe.send_replace(true);
    }

    fn reconnect_failed(&mut self, e: anyhow::Error) {
        // It can fail after it has replaced the socket.
        self.conn.mark_transport_lost();
        let refusal = e
            .downcast_ref::<ResumeRefusedError>()
            .map(|refused| refused.kind);
        let error = format!("{e:#}");
        match refusal {
            Some(ResumeRefusal::Unknown) => {
                log::warn!("the remote pane {} is gone: {error}", self.pane());
                self.outage = None;
                self.inject_line(31, &error);
                self.gone = Some(error);
                return;
            },
            Some(ResumeRefusal::AdoptedElsewhere) => {
                self.lose_to_another_session(error);
                return;
            },
            Some(ResumeRefusal::AlreadyAttached) | None => {},
        }
        let pane = self.pane();
        let Some(outage) = &mut self.outage else {
            return;
        };
        // One host that is down fails every pane on it for as long as it is, in the same way.
        if outage.error != error {
            log::warn!("reconnecting the remote pane {pane} failed, and will be retried: {error}");
        }
        outage.failed(error);
        if outage.retry_at.is_none() {
            log::warn!("no longer reconnecting the remote pane {pane} by itself");
            self.offer_retry();
        }
    }

    /// Stop for good, and say why.
    ///
    /// The process is running for the other session, so this is no exit: the pane would close
    /// without a word, or offer to run the command a second time.
    fn lose_to_another_session(&mut self, error: String) {
        log::warn!(
            "the remote pane {} belongs to another session: {error}",
            self.pane()
        );
        self.inject_line(33, &error);
        let hint = format!(
            "Close this pane; the process keeps running. If the other session is gone, recover it \
             with: yinz pty-host adopt --host {} {}",
            self.conn.host(),
            self.conn.pane_token()
        );
        self.inject_line(33, &hint);
        self.conn.set_adopted_elsewhere();
        if let Some(outage) = &mut self.outage {
            outage.retry_at = None;
        }
    }

    /// Leave the next try to the user, and say so.
    fn offer_retry(&mut self) {
        let host = self.conn.display_host();
        let error = self.outage.as_ref().map_or("", |outage| &outage.error);
        let state = format!("still disconnected from {host}: {error}");
        let hint = format!(
            "The process may still be running there. Press Enter to try again. After closing this \
             pane, recover it with: yinz pty-host adopt --host {} {}",
            self.conn.host(),
            self.conn.pane_token()
        );
        self.inject_line(33, &state);
        self.inject_line(33, &hint);
        self.conn.offer_retry();
    }

    fn pane(&self) -> String {
        format!("{} on {}", self.conn.pane_token(), self.conn.display_host())
    }

    /// Show a line of our own, in the ANSI color `color`.
    fn inject_line(&mut self, color: u8, text: &str) {
        // Text from ssh or the far machine must not be able to control the terminal.
        let text = text.replace(char::is_control, " ");
        self.inject(format!("\r\n\x1b[{color}m── {text} ──\x1b[0m\r\n").as_bytes());
    }

    fn on_reconnected(&mut self, dropped: u64, at_least: bool) {
        let input = match self.conn.take_lost_input() {
            0 => String::new(),
            bytes => format!("; {} of input may not have arrived", count_bytes(bytes)),
        };
        if dropped == 0 {
            let color = if input.is_empty() { 32 } else { 33 };
            let notice = format!("\x1b[{color}m── reconnected{input} ──\x1b[0m\r\n");
            self.inject(notice.as_bytes());
            // A resize during the outage never reached the broker — the send
            // failed on a broken connection and the queues were cleared behind
            // it — so the pane on the far machine is still the shape it was
            // before. Nothing else will say so: the size only goes out when it
            // changes, and from here it never changes again.
            self.conn.resend_size();
            return;
        }
        // A replay with a hole cannot simply be continued: splicing a torn
        // middle into the grid produces a corrupt screen that looks like real
        // output. Clear it, say so, and make the application repaint.
        let bound = if at_least { "at least " } else { "" };
        let output = count_bytes(dropped);
        let were = if dropped == 1 { "was" } else { "were" };
        let notice = format!(
            "\x1b[2J\x1b[H\x1b[33m── reconnected; {bound}{output} of output {were} lost{input} ──\x1b[0m\r\n"
        );
        self.inject(notice.as_bytes());
        self.conn.nudge_for_redraw();
    }

    /// Pull whole frames out of `inbuf`, routing each by kind. Returns whether
    /// the child's exit has now been reported.
    ///
    /// Keeps going after the exit rather than returning on it. The broker sends
    /// the output before the exit, but the two can land in one read, and
    /// stopping at the exit would drop whatever shared the buffer with it.
    fn consume_frames(&mut self) -> io::Result<bool> {
        let mut ended = false;
        loop {
            let decoded = protocol::try_decode_frame(&self.inbuf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:#}")))?;
            let (frame, consumed) = match decoded {
                Some(pair) => pair,
                None => return Ok(ended),
            };
            match frame {
                Frame::Output(bytes) => self.decoded.extend(bytes),
                // Only the broker sends on this connection, and it never sends
                // input. Treat it as a protocol violation rather than guessing.
                Frame::Input(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "a broker sent an input frame on a remote pane's connection",
                    ))
                },
                Frame::Control(_) => {
                    let msg: BrokerToServerMsg = frame.decode_control().map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidData, format!("{e:#}"))
                    })?;
                    if matches!(msg, BrokerToServerMsg::OutputGap { .. })
                        && !self.decoded.is_empty()
                    {
                        // Preserve both delivery order and the contiguous synthetic prefix.
                        // Leave this frame buffered until all preceding bytes are handed out.
                        return Ok(ended);
                    }
                    if self.handle_control(msg) {
                        ended = true;
                    }
                },
            }
            self.inbuf.drain(..consumed);
        }
    }

    /// Returns true if this message ends the pane.
    fn handle_control(&mut self, msg: BrokerToServerMsg) -> bool {
        match msg {
            BrokerToServerMsg::OutputGap { dropped } => {
                if dropped > 0 {
                    self.conn.restore_received(self.conn.received(), dropped);
                    self.on_reconnected(dropped, false);
                }
                false
            },
            BrokerToServerMsg::ChildExited { status } => {
                self.conn.set_child_exit(status);
                true
            },
            BrokerToServerMsg::GitProbe {
                refresh_token,
                cwd,
                exit_code,
                metadata_base64,
                config_base64,
            } => {
                use crate::pty_host::protocol::decode_buffered;
                let metadata = decode_buffered(&metadata_base64).unwrap_or_default();
                let config = decode_buffered(&config_base64).unwrap_or_default();
                self.conn.set_git_probe(RemoteGitProbe {
                    refresh_token,
                    host: self.conn.host().to_owned(),
                    cwd,
                    exit_code,
                    metadata,
                    config,
                });
                false
            },
            BrokerToServerMsg::StatusReport {
                resolved_theme,
                detected_theme,
                child_group_terminated,
                cwd,
                shell_argv,
                foreground_argv,
            } => {
                if let Some(reply) = resolved_theme {
                    self.conn.queue_theme_reply(*reply);
                }
                self.conn.set_status(RemoteStatus {
                    detected_theme,
                    child_group_terminated,
                    cwd,
                    shell_argv,
                    foreground_argv,
                });
                child_group_terminated && self.conn.child_exit().is_some()
            },
            // An event, not state: handed on at once rather than cached, or a
            // burst of them would collapse to whichever came last.
            BrokerToServerMsg::AgentReport { kind, json } => {
                match &self.agent_report_cb {
                    Some(cb) => cb(self.terminal_id, kind, json),
                    None => log::warn!(
                        "pane {} reported an agent hook event but nothing is listening",
                        self.terminal_id
                    ),
                }
                false
            },
            BrokerToServerMsg::InputWritten { bytes } => {
                self.conn
                    .note_input_written(bytes)
                    .context("failed to send more input to a remote pane")
                    .non_fatal();
                false
            },
            BrokerToServerMsg::Ping => {
                self.conn
                    .answer_ping()
                    .context("failed to answer a remote pane broker")
                    .non_fatal();
                false
            },
            BrokerToServerMsg::QuestionOffered { question } => {
                self.conn.questions().offer(question);
                false
            },
            BrokerToServerMsg::QuestionsCurrent => {
                self.conn.questions().set_current();
                false
            },
            BrokerToServerMsg::QuestionClosed { token } => {
                self.conn.questions().withdraw(&token);
                false
            },
            BrokerToServerMsg::QuestionAnswered { token, delivered } => {
                self.conn.question_answered(&token, delivered).non_fatal();
                false
            },
            // Handshake and spawn results are consumed before the pane is handed
            // a reader; seeing one here means the broker is confused, but it is
            // not worth killing a working pane over.
            other => {
                log::warn!("unexpected control message on a live remote pane: {other:?}");
                false
            },
        }
    }
}

impl Drop for RemoteReader {
    /// Whoever hands the pane over reads the rest of the connection.
    fn drop(&mut self) {
        self.conn.return_unread(std::mem::take(&mut self.inbuf));
    }
}

#[async_trait]
impl AsyncReader for RemoteReader {
    fn migration_pause_safety(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        Some(self.migration_pause_safe.subscribe())
    }

    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, io::Error> {
        let result = self.read_inner(buf).await;
        // Both of `TerminalBytes::listen`'s exits, not just the clean one. A
        // reader whose broker no longer has the pane has ended it just as surely
        // — and leaving it unreported is what strands a dead pane on screen.
        // `child_exit` is `None` in that case, which is exactly what a supervisor
        // dying reports on the local path. A lost connection gets neither.
        if matches!(result, Ok(0) | Err(_)) {
            self.report_exit(self.conn.child_exit().flatten());
        }
        result
    }
}

fn count_bytes(bytes: u64) -> String {
    match bytes {
        1 => "1 byte".to_owned(),
        bytes => format!("{bytes} bytes"),
    }
}

impl RemoteReader {
    async fn read_inner(&mut self, buf: &mut [u8]) -> Result<usize, io::Error> {
        loop {
            // Always hand back buffered output first, even after the child has
            // exited: its last words matter as much as any others.
            if !self.decoded.is_empty() {
                return Ok(self.drain_into(buf));
            }
            if let Some(gone) = &self.gone {
                return Err(io::Error::new(io::ErrorKind::ConnectionReset, gone.clone()));
            }
            if self.outage.is_some() {
                self.recover().await;
                continue;
            }
            match self.consume_frames() {
                Ok(ended) => self.finished |= ended,
                Err(error) => {
                    self.lose_connection(error)?;
                    continue;
                },
            }
            if !self.decoded.is_empty() {
                continue;
            }
            // Keep receiving group status and accepting escalation after wrapper exit.
            if let Some(status) = self.conn.child_exit() {
                self.report_exit(status);
            }
            if self.finished {
                return Ok(0);
            }

            let conn = self.conn.clone();
            let has_pending = conn.has_pending_writes();
            let async_fd = match self.get_async_fd() {
                Ok(async_fd) => async_fd,
                Err(error) => {
                    self.lose_connection(error)?;
                    continue;
                },
            };
            let mut guard = tokio::select! {
                ready = async_fd.readable() => ready?,
                ready = async_fd.writable(), if has_pending => {
                    let mut ready = ready?;
                    match conn.flush_pending() {
                        Ok(true) => ready.clear_ready(),
                        Ok(false) => {},
                        Err(error) => {
                            drop(ready);
                            self.lose_connection(io::Error::new(
                                io::ErrorKind::ConnectionReset,
                                format!("{error:#}"),
                            ))?;
                        },
                    }
                    continue;
                },
                _ = conn.outbound_ready.notified() => continue,
            };
            let mut chunk = [0u8; 65536];
            let read = guard.try_io(|inner| {
                use std::io::Read;
                inner.get_ref().read(&mut chunk)
            });
            let n = match read {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => {
                    self.lose_connection(e)?;
                    continue;
                },
                Err(_would_block) => continue,
            };

            if n == 0 {
                // The socket hit EOF. Unless the broker told us why, the pane is
                // still running on the other machine; only the path to it is gone.
                self.lose_connection(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "the connection was closed",
                ))?;
                continue;
            }

            self.inbuf.extend_from_slice(&chunk[..n]);
        }
    }
}

#[cfg(test)]
#[path = "../../unit/pty_host_remote_reader_tests.rs"]
mod pty_host_remote_reader_tests;
