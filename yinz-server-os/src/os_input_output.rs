use crate::{ClientId, PaneId, TerminalId};
use yinz_bus::os_input_output::{
    ClientTransport, RemotePanes, ServerEnvironment, SupervisorThemeHooks, TerminalIo,
    TerminalProcesses, TerminalSourceRef, TerminalSupervision,
};
use yinz_types::internal_ids::{ProcessId, SessionName};
use yinz_types::style::default_palette;

use interprocess::local_socket::Stream as LocalSocketStream;

use crate::os_input_output_unix::UnixPtyBackend as PtyBackendImpl;
use crate::pty_host::client::{AgentReportCb, ChildStateCb, ReleasedPane};
use crate::pty_host::remote::{
    conn::RemoteGitProbe,
    protocol::ChildSignal,
    ssh::{RemoteHosts, SshOptions},
    RemoteConn, RemoteStatus,
};
use yinz_bus::os_input_output::{
    AdoptedTerminal, AsyncReader, RemoteEndpoint, RenderBacklog, RenderReady, ResolvedSpawn,
};
use yinz_types::command::PaneTarget;
use yinz_types::data::RemotePaneHandoff;

use nix::{
    sys::signal::{killpg, Signal},
    unistd::Pid,
};
use rustix::net::{shutdown, Shutdown};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tempfile::tempfile;
use yinz_runtime::errors::prelude::*;
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::ExitReason,
    yinz_ipc::ipc::IpcReceiverWithContext, yinz_ipc::ipc::IpcSenderWithContext,
    yinz_ipc::ipc::ServerToClientMsg, yinz_types::data::Palette,
    yinz_types::input::command::RunCommand, yinz_types::input::command::TerminalAction,
};

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    env,
    fs::File,
    io::{self, Read, Seek, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, LockResult, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard,
    },
    time::{Duration, Instant},
};

pub(crate) use yinz_process::command::command_exists;
use yinz_process::command::editor_program_and_args;

/// If a [`TerminalAction::OpenFile(file)`] is given, the text editor specified by environment variable `EDITOR`
/// (or `VISUAL`, if `EDITOR` is not set) will be started in the new terminal, with the given
/// file open.
/// If [`TerminalAction::RunCommand(RunCommand)`] is given, the command will be started
/// in the new terminal.
fn build_command(
    terminal_action: TerminalAction,
    default_editor: Option<PathBuf>,
) -> Result<RunCommand> {
    Ok(match terminal_action {
        TerminalAction::OpenFile(mut payload) => {
            if let Some(cwd) = payload.cwd.as_mut() {
                if cwd.is_relative() {
                    *cwd = env::current_dir()
                        .context("failed to get server working directory for editor")?
                        .join(&*cwd);
                }
                if payload.path.is_relative() {
                    payload.path = cwd.join(payload.path);
                }
            }
            let editor = yinz_bus::pty::default_editor_command(default_editor);
            let (command, mut args) = editor_program_and_args(editor);
            let file_to_open = payload
                .path
                .into_os_string()
                .into_string()
                .map_err(|path| anyhow!("editor file path is not valid UTF-8: {path:?}"))?;
            if let Some(line_number) = payload.line_number {
                if command.ends_with("vim")
                    || command.ends_with("nvim")
                    || command.ends_with("emacs")
                    || command.ends_with("nano")
                    || command.ends_with("kak")
                {
                    args.push(format!("+{}", line_number));
                    args.push(file_to_open);
                } else if command.ends_with("hx") || command.ends_with("helix") {
                    // at the time of writing, helix only supports this syntax
                    // and it might be a good idea to leave this here anyway
                    // to keep supporting old versions
                    args.push(format!("{}:{}", file_to_open, line_number));
                } else {
                    args.push(file_to_open);
                }
            } else {
                args.push(file_to_open);
            }
            RunCommand {
                command,
                args,
                cwd: payload.cwd,
                hold_on_close: false,
                hold_on_start: false,
                ..Default::default()
            }
        },
        TerminalAction::RunCommand(command) => command,
    })
}

// How many ordered messages a client's send queue holds before the server
// gives up on the client. Render deltas and control messages must be delivered
// in order; disconnecting beats buffering without bound (and possibly having
// the whole session OOM-killed on its behalf).
#[cfg(not(test))]
const SEND_QUEUE_CONTROL_CAPACITY: usize = 5000;
// A healthy client may not get a writer turn until an entire notification
// batch has been published. The small model queue below cannot check this.
#[cfg(not(test))]
const _: () = assert!(
    SEND_QUEUE_CONTROL_CAPACITY >= yinz_bus::server_instruction::MAX_PENDING_NOTIFICATIONS,
    "the client send queue must hold a full notification burst"
);
/// Small enough that the sequential-model property test reaches the full arm in a
/// handful of pushes.
#[cfg(test)]
const SEND_QUEUE_CONTROL_CAPACITY: usize = 8;

// Bound retained render allocations as well as message count: graphics uploads
// can make a single render several MiB. The writer may hold one more in flight.
#[cfg(not(test))]
const SEND_QUEUE_RENDER_BYTE_CAPACITY: usize = 64 * 1024 * 1024;
// A viewer's un-ACKed chunk bytes are one chunk-window frame plus whole transfers of at
// most one more frame allowance. Both fit the production queue, with room for cells and
// records, even when the screen keeps rendering for the viewer's healthier tab peers.
#[cfg(not(test))]
const _: () = assert!(
    2 * yinz_runtime::native_media::PORTABLE_FRAME_MEDIA_BYTES
        + yinz_runtime::native_media::PORTABLE_FRAME_HEADROOM_BYTES
        <= SEND_QUEUE_RENDER_BYTE_CAPACITY
);
#[cfg(test)]
const SEND_QUEUE_RENDER_BYTE_CAPACITY: usize = 1024;

/// `Render` carries incremental terminal commands, including graphics uploads
/// and title changes. Every frame must arrive in order, before a later Exit or
/// SwitchSession. Only non-initial `PaneRenderUpdate`s without scrollback are
/// replaceable snapshots; those keep one pending update per pane.
///
/// The screen paces itself against `render_backlog_and_notify`, skipping frames while
/// every client has renders queued, so a slow client on its own sees fewer,
/// larger frames. A slow client among healthy ones is not waited for. The caps
/// below are the last resort for it, and for a client that stops reading: ordered
/// messages are bounded by `SEND_QUEUE_CONTROL_CAPACITY`, and queued render
/// allocations by `SEND_QUEUE_RENDER_BYTE_CAPACITY`. A client that hits them is
/// disconnected so it can reattach with a complete repaint.
/// A pending pane render may be delivered after a `SubscribedPaneClosed` for
/// the same pane; clients must tolerate that race anyway, since pane closure
/// always races in-flight updates.
enum QueuedWrite {
    Ordinary(ServerToClientMsg),
    Provisional(yinz_bus::native_update::WriteWork),
}

struct CoalescingSendQueue {
    state: Mutex<SendQueueState>,
    message_available: Condvar,
}

#[derive(Default)]
struct SendQueueState {
    #[cfg(test)]
    before_wait: Option<std::sync::mpsc::Sender<()>>,
    provisional: bool,
    provisional_work: Option<yinz_bus::native_update::WriteWork>,
    control: VecDeque<ServerToClientMsg>,
    last_native: u64,
    writable_prefix: u64,
    last_ack: u64,
    drain: Option<(u64, Instant)>,
    terminal_reason: Option<String>,
    refusal_wake: Option<RenderReady>,
    render_bytes: usize,
    /// `Render`s in `control`.
    queued_renders: usize,
    render_ready: Option<(usize, RenderReady)>,
    pending_pane_renders: BTreeMap<yinz_types::data::PaneId, ServerToClientMsg>,
    in_flight: Option<InFlightSend>,
    closed: bool,
}

#[derive(Clone, Copy, Debug)]
struct InFlightSend {
    kind: &'static str,
    render_bytes: usize,
    started: Instant,
}

#[derive(Debug)]
struct QueueOverflow {
    reason: &'static str,
    ordered: usize,
    pending_pane_renders: usize,
    render_bytes: usize,
    rejected_render_len: usize,
    rejected_render_capacity: usize,
    in_flight: Option<InFlightSend>,
}

impl SendQueueState {
    /// The registered readiness callback, once the backlog has fallen below its threshold or
    /// the queue has closed. The caller runs it after unlocking: it re-enters the screen.
    fn take_render_ready(&mut self) -> Option<RenderReady> {
        let threshold = self.render_ready.as_ref()?.0;
        if self.closed || self.queued_renders + self.pending_pane_renders.len() < threshold {
            self.render_ready.take().map(|(_, ready)| ready)
        } else {
            None
        }
    }
    fn overflow(&self, reason: &'static str, msg: &ServerToClientMsg) -> QueueOverflow {
        let (rejected_render_len, rejected_render_capacity) = match msg {
            ServerToClientMsg::Render { content } => (content.len(), content.capacity()),
            ServerToClientMsg::RenderFrame { frame } => (frame.len(), frame.capacity()),
            _ => (0, 0),
        };
        QueueOverflow {
            reason,
            ordered: self.control.len(),
            pending_pane_renders: self.pending_pane_renders.len(),
            render_bytes: self.render_bytes,
            rejected_render_len,
            rejected_render_capacity,
            in_flight: self.in_flight,
        }
    }
}

fn message_size_and_kind(msg: &ServerToClientMsg) -> (&'static str, usize) {
    let kind = msg.into();
    let render_bytes = match msg {
        ServerToClientMsg::Render { content } => content.len(),
        ServerToClientMsg::RenderFrame { frame } => frame.len(),
        ServerToClientMsg::PaneRenderUpdate {
            viewport,
            scrollback,
            ..
        } => viewport
            .iter()
            .chain(scrollback.iter().flatten())
            .map(String::len)
            .sum(),
        _ => 0,
    };
    (kind, render_bytes)
}

fn render_capacity(message: &ServerToClientMsg) -> usize {
    match message {
        ServerToClientMsg::Render { content } => content.capacity(),
        ServerToClientMsg::RenderFrame { frame } => frame.capacity(),
        _ => 0,
    }
}

/// Which slot of the queue a message belongs in.
enum SendQueueSlot {
    PaneRender(yinz_types::data::PaneId),
    Control,
}

fn slot_for(msg: &ServerToClientMsg) -> SendQueueSlot {
    match msg {
        ServerToClientMsg::PaneRenderUpdate {
            pane_id,
            is_initial: false,
            scrollback: None,
            ..
        } => SendQueueSlot::PaneRender(*pane_id),
        _ => SendQueueSlot::Control,
    }
}

/// What `CoalescingSendQueue::push` did with the message.
enum SendQueuePush {
    Queued,
    /// The message was a render and replaced an older pending one.
    CoalescedRender,
    NativeSealed,
    /// The message was dropped: the ordered FIFO hit its count or render-byte limit.
    ControlQueueFull(QueueOverflow),
}

impl CoalescingSendQueue {
    fn new() -> Self {
        CoalescingSendQueue {
            state: Mutex::new(SendQueueState::default()),
            message_available: Condvar::new(),
        }
    }
    fn recover_state<'a>(
        &self,
        locked: LockResult<MutexGuard<'a, SendQueueState>>,
    ) -> MutexGuard<'a, SendQueueState> {
        locked.unwrap_or_else(|poisoned| {
            let mut state = poisoned.into_inner();
            // A panic may interrupt queue accounting or lose a render delta.
            // Disconnect instead of resuming with inconsistent terminal contents.
            let render_ready = state.render_ready.take();
            *state = SendQueueState {
                closed: true,
                render_ready,
                ..Default::default()
            };
            self.state.clear_poison();
            self.message_available.notify_all();
            log::warn!("closed poisoned client send queue");
            state
        })
    }
    /// Returns readiness work for the caller to run after releasing the sender registry.
    fn push_deferred(&self, msg: ServerToClientMsg) -> (SendQueuePush, Option<RenderReady>) {
        let mut state = self.recover_state(self.state.lock());
        if state.provisional || state.drain.is_some() {
            return (SendQueuePush::NativeSealed, None);
        }
        if let ServerToClientMsg::RenderFrame { frame } = &msg
            && frame.capacity() > SEND_QUEUE_RENDER_BYTE_CAPACITY
        {
            state.terminal_reason = Some(format!("native frame of {} bytes charged {} bytes exceeds the send queue limit of {} bytes", frame.len(), frame.capacity(), SEND_QUEUE_RENDER_BYTE_CAPACITY));
            state.drain = Some((state.last_native, Instant::now()));
            state.closed = true;
            self.message_available.notify_one();
            return (SendQueuePush::NativeSealed, state.take_render_ready());
        }
        if state.closed {
            // the writer is gone; pretend-queue so late senders don't error
            let ready = state.take_render_ready();
            return (SendQueuePush::Queued, ready);
        }
        let outcome = match slot_for(&msg) {
            SendQueueSlot::PaneRender(pane_id) => {
                match state.pending_pane_renders.insert(pane_id, msg) {
                    Some(_) => SendQueuePush::CoalescedRender,
                    None => SendQueuePush::Queued,
                }
            },
            SendQueueSlot::Control => {
                if state.control.len() >= SEND_QUEUE_CONTROL_CAPACITY {
                    return (
                        SendQueuePush::ControlQueueFull(state.overflow("message_count", &msg)),
                        None,
                    );
                }
                if matches!(
                    &msg,
                    ServerToClientMsg::Render { .. } | ServerToClientMsg::RenderFrame { .. }
                ) {
                    let content_capacity = render_capacity(&msg);
                    if content_capacity > SEND_QUEUE_RENDER_BYTE_CAPACITY {
                        return (
                            SendQueuePush::ControlQueueFull(
                                state.overflow("single_oversized_render", &msg),
                            ),
                            None,
                        );
                    }
                    if content_capacity > SEND_QUEUE_RENDER_BYTE_CAPACITY - state.render_bytes {
                        return (
                            SendQueuePush::ControlQueueFull(
                                state.overflow("render_allocation_bytes", &msg),
                            ),
                            None,
                        );
                    }
                    state.render_bytes += content_capacity;
                    state.queued_renders += 1;
                }
                if let ServerToClientMsg::PaneRenderUpdate { pane_id, .. } = &msg {
                    // This response includes a newer viewport. A pending snapshot
                    // must not repaint older contents after it is delivered.
                    state.pending_pane_renders.remove(pane_id);
                }
                if let ServerToClientMsg::RenderFrame { frame } = &msg {
                    state.last_native =
                        yinz_types::structured_render::frame_sequence(frame).unwrap_or(0);
                }
                state.control.push_back(msg);
                SendQueuePush::Queued
            },
        };
        self.message_available.notify_one();
        let ready = state.take_render_ready();
        (outcome, ready)
    }
    #[cfg(test)]
    fn push(&self, msg: ServerToClientMsg) -> SendQueuePush {
        let (outcome, ready) = self.push_deferred(msg);
        notify(ready);
        outcome
    }
    fn push_provisional(&self, work: yinz_bus::native_update::WriteWork) -> bool {
        let permit = work.permit.clone();
        permit.enqueue(work.slot, || {
            let mut state = self.recover_state(self.state.lock());
            if state.closed || !state.provisional || state.provisional_work.is_some() {
                return false;
            }
            state.provisional_work = Some(work);
            self.message_available.notify_one();
            true
        })
    }

    /// Blocks until a message is available; `None` once closed and drained.
    fn next(&self) -> Option<QueuedWrite> {
        let mut state = self.recover_state(self.state.lock());
        loop {
            if let Some(work) = state.provisional_work.take() {
                return Some(QueuedWrite::Provisional(work));
            }
            if let Some(msg) = state.control.pop_front() {
                if matches!(
                    &msg,
                    ServerToClientMsg::Render { .. } | ServerToClientMsg::RenderFrame { .. }
                ) {
                    let content_capacity = render_capacity(&msg);
                    state.render_bytes -= content_capacity;
                    state.queued_renders -= 1;
                }
                let (kind, render_bytes) = message_size_and_kind(&msg);
                state.in_flight = Some(InFlightSend {
                    kind,
                    render_bytes,
                    started: Instant::now(),
                });
                let ready = state.take_render_ready();
                drop(state);
                notify(ready);
                return Some(QueuedWrite::Ordinary(msg));
            }
            if let Some((_, msg)) = state.pending_pane_renders.pop_first() {
                let (kind, render_bytes) = message_size_and_kind(&msg);
                state.in_flight = Some(InFlightSend {
                    kind,
                    render_bytes,
                    started: Instant::now(),
                });
                let ready = state.take_render_ready();
                drop(state);
                notify(ready);
                return Some(QueuedWrite::Ordinary(msg));
            }
            if state.closed {
                let ready = state.take_render_ready();
                drop(state);
                notify(ready);
                return None;
            }
            #[cfg(test)]
            if let Some(ready) = state.before_wait.take() {
                let _ = ready.send(());
            }
            state = self.recover_state(self.message_available.wait(state));
        }
    }
    #[cfg(test)]
    fn pop(&self) -> Option<ServerToClientMsg> {
        match self.next()? {
            QueuedWrite::Ordinary(message) => Some(message),
            QueuedWrite::Provisional(_) => panic!("expected an ordinary queued message"),
        }
    }
    fn close(&self) {
        let mut state = self.recover_state(self.state.lock());
        state.closed = true;
        self.message_available.notify_all();
        let ready = state.take_render_ready();
        let abandoned = state.provisional_work.take();
        drop(state);
        if let Some(work) = abandoned {
            work.completion
                .finish(yinz_bus::native_update::WriteResult::Failed);
        }
        notify(ready);
    }
    fn finish_send(&self) {
        let mut state = self.recover_state(self.state.lock());
        state.in_flight = None;
        let ready = state.take_render_ready();
        drop(state);
        notify(ready);
    }
    #[cfg(test)]
    fn render_backlog(&self) -> RenderBacklog {
        self.render_backlog_and_notify(usize::MAX, None)
    }
    fn render_backlog_and_notify(
        &self,
        threshold: usize,
        ready: Option<&RenderReady>,
    ) -> RenderBacklog {
        let mut state = self.recover_state(self.state.lock());
        let backlog = if state.closed {
            RenderBacklog::default()
        } else {
            RenderBacklog {
                queued_renders: state.queued_renders + state.pending_pane_renders.len(),
            }
        };
        if backlog.queued_renders >= threshold
            && let Some(ready) = ready
        {
            state.render_ready = Some((threshold, ready.clone()));
        }
        let ready = state.take_render_ready();
        drop(state);
        notify(ready);
        backlog
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        let state = self.recover_state(self.state.lock());
        state.control.len() + state.pending_pane_renders.len()
    }
}

/// Runs a readiness callback taken under the queue lock, once that lock is released.
fn notify(ready: Option<RenderReady>) {
    if let Some(ready) = ready {
        ready();
    }
}

// The ClientSender is in charge of sending messages to the client on a special thread
// This is done so that when the unix socket buffer is full, we won't block the entire router
// thread.
// Pane snapshots are coalesced (see CoalescingSendQueue); if the bounded
// ordered-message FIFO fills up, we bubble up an error so that the router thread
// will give up on this client and we'll stop sending messages to it.
// If the client ever becomes responsive again, we'll send one final Disconnect message so it
// knows what happened.
/// How many client writer threads are still draining.
///
/// The count has to live outside `client_senders`, because `remove_client`
/// drops the `ClientSender` — by the time the server is shutting down there is
/// no handle left to join. Each writer registers here at birth and deregisters
/// once it has written everything it was given, which is the only signal that
/// a queued `Exit` actually reached the socket.
#[derive(Default)]
struct LiveWriters {
    count: Mutex<usize>,
    drained: Condvar,
    #[cfg(any(test, feature = "native-update-test-support"))]
    provisional_observer: std::sync::OnceLock<Box<dyn Fn(ProvisionalWriterEvent) + Send + Sync>>,
}

#[cfg(any(test, feature = "native-update-test-support"))]
#[derive(Clone, Debug)]
pub enum ProvisionalWriterEvent {
    #[cfg(feature = "native-update-test-support")]
    GrantWritten(yinz_types::update_client::NativeGrant),
    PrefixWritten,
    RefusalPrefixWritten(yinz_types::update_client::NativeProjectionRefusal),
    #[cfg(feature = "native-update-test-support")]
    BeforeCompletion(yinz_bus::native_update::WriteResult),
    #[cfg(feature = "native-update-test-support")]
    ShutdownDrain(bool),
}

#[cfg(any(test, feature = "native-update-test-support"))]
impl ServerOsInputOutput {
    /// Per-server barriers at the real socket write and its completion.
    pub fn observe_provisional_writer(
        &self,
        observe: impl Fn(ProvisionalWriterEvent) + Send + Sync + 'static,
    ) -> bool {
        self.live_writers
            .provisional_observer
            .set(Box::new(observe))
            .is_ok()
    }
}

impl LiveWriters {
    // A panic in a writer must not make another writer panic while it drops
    // its registration. The count is a single value with no dependent state.
    fn count(&self) -> MutexGuard<'_, usize> {
        self.count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn register(&self) {
        *self.count() += 1;
    }

    fn deregister(&self) {
        let mut count = self.count();
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.drained.notify_all();
        }
    }

    /// Wait for every writer to finish, up to `deadline`. Returns whether they
    /// all did. Bounded on purpose: a client whose socket buffer is full and
    /// which is not reading would otherwise hold the server open forever.
    fn wait_until_drained(&self, deadline: Duration) -> bool {
        let started = Instant::now();
        let mut count = self.count();
        while *count > 0 {
            let remaining = match deadline.checked_sub(started.elapsed()) {
                Some(remaining) if !remaining.is_zero() => remaining,
                _ => return false,
            };
            let (next, timeout) = self
                .drained
                .wait_timeout(count, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            count = next;
            if timeout.timed_out() && *count > 0 {
                return false;
            }
        }
        true
    }
}

#[derive(Default)]
struct DrainRegistration {
    active: std::sync::atomic::AtomicBool,
    writers: Arc<LiveWriters>,
}

impl DrainRegistration {
    fn finish(&self) {
        if self.active.swap(false, std::sync::atomic::Ordering::AcqRel) {
            self.writers.deregister();
        }
    }
}

struct ClientSender {
    queue: Arc<CoalescingSendQueue>,
    drain_registration: Arc<DrainRegistration>,
    /// The connection's socket, kept only so that `remove_client` can shut its
    /// read half down. See `shutdown_reads`.
    stream_fd: std::os::fd::OwnedFd,
}

#[derive(Default)]
struct SlowWarnings {
    last_logged: Option<Instant>,
    suppressed: usize,
    max_suppressed: Duration,
}

impl SlowWarnings {
    fn record(&mut self, now: Instant, elapsed: Duration) -> Option<(usize, Duration)> {
        if elapsed < Duration::from_millis(100) {
            return None;
        }
        if self
            .last_logged
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            self.suppressed += 1;
            self.max_suppressed = self.max_suppressed.max(elapsed);
            return None;
        }
        self.last_logged = Some(now);
        let summary = (self.suppressed, self.max_suppressed);
        self.suppressed = 0;
        self.max_suppressed = Duration::ZERO;
        Some(summary)
    }

    fn finish(&self) -> Option<(usize, Duration)> {
        (self.suppressed > 0).then_some((self.suppressed, self.max_suppressed))
    }
}

impl ClientSender {
    /// Stop the router thread reading this connection.
    ///
    /// Dropping a `ClientSender` unregisters the write half, but the router
    /// thread is blocked in `recv_client_msg` on a `dup` of the same socket with
    /// no read deadline, and it only leaves on EOF. Nothing else produced that
    /// EOF: a peer that connected and then held its fd open — which every
    /// liveness probe does for the moment between `ConnStatus` and the reply,
    /// and which a buggy or killed one does forever — left the router and its
    /// socket alive for the life of the process. That is what let one server
    /// here reach 131,085 threads and 65,538 open connections.
    ///
    /// `shutdown(2)` acts on the socket rather than on the file descriptor, so
    /// shutting it down here unblocks the router's `dup` too. Only the read
    /// half: the writer thread still has a final `Exit { Disconnect }` to
    /// deliver, and closing writes here would lose it.
    fn shutdown_reads(&self) {
        // A failure means the peer already went away, which is the outcome we
        // wanted anyway.
        let abandoned = {
            let state = self.queue.recover_state(self.queue.state.lock());
            state.provisional || state.drain.is_some()
        };
        let how = if abandoned {
            Shutdown::Both
        } else {
            Shutdown::Read
        };
        let _ = shutdown(&self.stream_fd, how);
    }
}

impl ClientSender {
    pub fn new(
        client_id: ClientId,
        sender: IpcSenderWithContext<ServerToClientMsg>,
        live_writers: Arc<LiveWriters>,
        stream_fd: std::os::fd::OwnedFd,
    ) -> io::Result<Self> {
        Self::with_queue(
            client_id,
            sender,
            live_writers,
            stream_fd,
            Arc::new(CoalescingSendQueue::new()),
            yinz_ipc::MAX_IPC_FRAME_LEN,
        )
    }

    fn with_queue(
        client_id: ClientId,
        mut sender: IpcSenderWithContext<ServerToClientMsg>,
        live_writers: Arc<LiveWriters>,
        stream_fd: std::os::fd::OwnedFd,
        queue: Arc<CoalescingSendQueue>,
        wire_limit: usize,
    ) -> io::Result<Self> {
        let writer_queue = queue.clone();
        let writer_fd = stream_fd.try_clone()?;
        // Return partial writes to the progress observer even when the peer cannot
        // drain one complete IPC packet. Idle expiry is owned by the server loop.
        sender.set_send_timeout(Some(Duration::from_secs(1)))?;
        live_writers.register();
        let drain_registration = Arc::new(DrainRegistration {
            active: std::sync::atomic::AtomicBool::new(true),
            writers: live_writers,
        });
        let writer_registration = drain_registration.clone();
        let worker = std::thread::Builder::new().name(format!("client-writer-{client_id}")).spawn(move || {
            let err_context = || format!("failed to send message to client {client_id}");
            let mut first_message = true;
            let mut first_render = true;
            let mut slow_warnings = SlowWarnings::default();
            // The peer may already have gone.
            let shutdown = |how| { let _ = shutdown(&writer_fd, how); };
            let mut written_prefix = 0;
            let mut broken = false;
            while let Some(work) = writer_queue.next() {
                let msg = match work {
                    QueuedWrite::Ordinary(message) => message,
                    QueuedWrite::Provisional(work) => {
                        use yinz_bus::native_update::{SendStart, WriteResult};
                        #[cfg(any(test, feature = "native-update-test-support"))]
                        let observe = writer_registration.writers.provisional_observer.get();
                        #[cfg(feature = "native-update-test-support")]
                        let is_baseline = matches!(&work.message, ServerToClientMsg::NativeUpdateBaseline { .. });
                        #[cfg(any(test, feature = "native-update-test-support"))]
                        let mut prefix_written = observe.and_then(|observe| {
                            let event = match &work.message {
                                ServerToClientMsg::NativeUpdateBaseline { .. } => ProvisionalWriterEvent::PrefixWritten,
                                ServerToClientMsg::NativeUpdateProjectionRefused(refusal) => ProvisionalWriterEvent::RefusalPrefixWritten(refusal.clone()),
                                _ => return None,
                            };
                            Some(move || observe(event.clone()))
                        });
                        let mut gate = SendStart::Revoked;
                        let result = sender.send_provisional_until(
                            work.message,
                            wire_limit.min(yinz_types::update_client::NATIVE_BASELINE_BYTE_LIMIT),
                            work.permit.deadline,
                            || {
                                gate = work.permit.start(work.slot);
                                gate == SendStart::Proceed
                            },
                            #[cfg(any(test, feature = "native-update-test-support"))]
                            prefix_written.as_mut().map(|hook| hook as &mut dyn FnMut()),
                            #[cfg(not(any(test, feature = "native-update-test-support")))]
                            None,
                        );
                        let result = match result {
                            Ok(true) if work.permit.live() => WriteResult::Written,
                            Ok(false) if gate == SendStart::Superseded => WriteResult::SupersededBeforeWrite,
                            _ => WriteResult::Failed,
                        };
                        let terminal = work.close_after || result == WriteResult::Failed;
                        if terminal {
                            work.permit.abort();
                        }
                        #[cfg(feature = "native-update-test-support")]
                        if let Some(observe) = observe.filter(|_| is_baseline) {
                            observe(ProvisionalWriterEvent::BeforeCompletion(result));
                        }
                        work.completion.finish(result);
                        #[cfg(feature = "native-update-test-support")]
                        if let Some(observe) = observe
                            && work.slot == (0, 0) && !work.close_after && result == WriteResult::Written
                            && let Some(grant) = &work.permit.grant
                        {
                            observe(ProvisionalWriterEvent::GrantWritten(grant.clone()));
                        }
                        if terminal {
                            break;
                        }
                        continue;
                    },
                };
                let started_at = Instant::now();
                let (message_kind, render_bytes) = message_size_and_kind(&msg);
                let is_render = matches!(&msg, ServerToClientMsg::Render { .. } | ServerToClientMsg::RenderFrame { .. });
                let trace_write = first_message || (first_render && is_render);
                if trace_write {
                    let kind = match &msg {
                        ServerToClientMsg::Render { content } => {
                            format!("first Render(bytes={})", content.len())
                        },
                        ServerToClientMsg::Connected { .. } => "Connected".to_owned(),
                        ServerToClientMsg::QueryTerminalSize => "QueryTerminalSize".to_owned(),
                        ServerToClientMsg::Exit { .. } => "Exit".to_owned(),
                        _ => "other".to_owned(),
                    };
                    log::info!(
                        "attach trace: server client writer client_id={client_id} socket write begin message={kind}"
                    );
                }
                let mandatory_native = matches!(&msg, ServerToClientMsg::RenderFrame { .. } | ServerToClientMsg::NativeRenderResult(_));
                let native_seq = match &msg { ServerToClientMsg::RenderFrame { frame } => yinz_types::structured_render::frame_sequence(frame), _ => None };
                let result = sender.send_server_msg_observing(msg, wire_limit, || {
                    if let Some(seq) = native_seq { writer_queue.recover_state(writer_queue.state.lock()).writable_prefix = seq; }
                }, || {
                    if let Some((_, progress)) = &mut writer_queue.recover_state(writer_queue.state.lock()).drain { *progress = Instant::now(); }
                }).with_context(err_context);
                let elapsed = started_at.elapsed();
                writer_queue.finish_send();
                if let Some((suppressed, max_suppressed)) = slow_warnings.record(Instant::now(), elapsed) {
                    log::warn!(
                        "output pressure: server pid={} client_id={client_id} stage=ipc_serialization_plus_socket_delivery kind={message_kind} render_bytes={render_bytes} elapsed_ms={} suppressed={suppressed} max_suppressed_ms={} result={}",
                        std::process::id(), elapsed.as_millis(), max_suppressed.as_millis(),
                        if result.is_ok() { "ok" } else { "error" }
                    );
                }
                if trace_write {
                    log::info!(
                        "attach trace: server client writer client_id={client_id} socket write finished after {:?} ({})",
                        started_at.elapsed(),
                        if result.is_ok() { "ok" } else { "error" }
                    );
                }
                first_message = false;
                if is_render {
                    first_render = false;
                }
                if let Err(error) = result {
                    // The encoder builds a complete packet before its first write. An ordinary
                    // message that fails preflight leaves both directions available.
                    if !mandatory_native && !error.is::<io::Error>() {
                        log::warn!("skipped unencodable {message_kind} for client {client_id}: {error:#}");
                        continue;
                    }
                    if let Some(oversize) = error.downcast_ref::<yinz_ipc::ipc::NativeEnvelopeTooLarge>() && native_seq.is_some() {
                        let (wake, ready) = {
                            let mut s = writer_queue.recover_state(writer_queue.state.lock());
                            s.control.clear();
                            s.pending_pane_renders.clear();
                            s.render_bytes = 0;
                            s.queued_renders = 0;
                            s.closed = true;
                            s.drain = Some((written_prefix, Instant::now()));
                            s.terminal_reason = Some(oversize.to_string());
                            (s.refusal_wake.clone(), s.take_render_ready())
                        };
                        notify(ready);
                        notify(wake);
                    } else {
                        log::warn!("client {client_id} transport failed: {error:#}");
                        broken = true;
                        shutdown(Shutdown::Both);
                    }
                    break;
                }
                if let Some(seq) = native_seq { written_prefix = seq; }
            }
            let started_at = Instant::now();
            let provisional = writer_queue.recover_state(writer_queue.state.lock()).provisional;
            if !broken && !provisional {
                let reason = writer_queue.recover_state(writer_queue.state.lock()).terminal_reason.take();
                let draining = reason.is_some();
                let result = sender.send_server_msg_observing(ServerToClientMsg::Exit { exit_reason: reason.map_or(ExitReason::Disconnect, ExitReason::Error) }, yinz_ipc::MAX_IPC_FRAME_LEN, || {}, || {});
                if draining { shutdown(if result.is_ok() { Shutdown::Write } else { Shutdown::Both }); }
            }
            let elapsed = started_at.elapsed();
            if let Some((suppressed, max_suppressed)) = slow_warnings.record(Instant::now(), elapsed) {
                log::warn!("output pressure: server pid={} client_id={client_id} stage=ipc_serialization_plus_socket_delivery kind=Exit render_bytes=0 elapsed_ms={} suppressed={suppressed} max_suppressed_ms={}", std::process::id(), elapsed.as_millis(), max_suppressed.as_millis());
            }
            if let Some((suppressed, max_suppressed)) = slow_warnings.finish() {
                log::warn!("output pressure: server pid={} client_id={client_id} stage=ipc_serialization_plus_socket_delivery final suppressed={suppressed} max_suppressed_ms={}", std::process::id(), max_suppressed.as_millis());
            }
            // Last thing this thread does: from here on the socket has
            // everything it was ever going to get.
            writer_registration.finish();
        });
        if let Err(error) = worker {
            drain_registration.finish();
            return Err(error);
        }
        Ok(ClientSender {
            queue,
            stream_fd,
            drain_registration,
        })
    }
}

/// Finish an enqueue after releasing the sender registry, including readiness callbacks.
fn finish_enqueue(
    client_id: ClientId,
    (outcome, ready): (SendQueuePush, Option<RenderReady>),
) -> Result<()> {
    notify(ready);
    let err_context = || format!("failed to send or buffer message for client {client_id}");

    match outcome {
        SendQueuePush::Queued | SendQueuePush::CoalescedRender => Ok(()),
        SendQueuePush::NativeSealed => Err(YinzError::NativeOutputSealed { client_id }.into()),
        SendQueuePush::ControlQueueFull(overflow) => {
            let in_flight = overflow
                .in_flight
                .map(|send| {
                    format!(
                        "kind={} render_bytes={} elapsed_ms={}",
                        send.kind,
                        send.render_bytes,
                        send.started.elapsed().as_millis()
                    )
                })
                .unwrap_or_else(|| "none".to_owned());
            log::warn!(
                "output pressure: server pid={} client_id={} queue overflow reason={} queued_messages={} ordered={}/{} pending_pane_renders={} render_allocation_bytes={}/{} rejected_render_len={} rejected_render_capacity={} in_flight={}",
                std::process::id(), client_id, overflow.reason,
                overflow.ordered + overflow.pending_pane_renders, overflow.ordered,
                SEND_QUEUE_CONTROL_CAPACITY, overflow.pending_pane_renders,
                overflow.render_bytes, SEND_QUEUE_RENDER_BYTE_CAPACITY,
                overflow.rejected_render_len, overflow.rejected_render_capacity, in_flight
            );
            Err(YinzError::ClientTooSlow { client_id }).with_context(err_context)
        },
    }
}

impl ClientSender {
    /// Stop accepting messages and let the writer thread finish what it has.
    /// Idempotent. Shutdown closes the queues themselves, outside the registry lock.
    #[cfg(test)]
    fn close(&self) {
        self.queue.close();
    }
}

impl Drop for ClientSender {
    fn drop(&mut self) {
        // lets the writer thread drain what's queued and send the final
        // Disconnect message
        self.queue.close();
    }
}

/// A resize held back while resizes are being cached: columns, rows, and the pixel width
/// and height when the client reported them.
type CachedResize = (u16, u16, Option<u16>, Option<u16>);

#[cfg(feature = "native-update-test-support")]
type PtyResizeObserver = Arc<std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>>;

#[derive(Clone)]
pub struct ServerOsInputOutput {
    pty_backend: PtyBackendImpl,
    // Sends share the registry. Lifecycle transitions must exclude in-flight enqueues.
    client_senders: Arc<RwLock<HashMap<ClientId, ClientSender>>>,
    /// Writer threads that have not finished draining yet. See `LiveWriters`.
    live_writers: Arc<LiveWriters>,
    cached_resizes: Arc<Mutex<Option<BTreeMap<TerminalId, CachedResize>>>>,
    #[cfg(feature = "native-update-test-support")]
    pty_resize_observer: PtyResizeObserver,
    /// The session's paths and host identity, with the ssh forwards that live under its socket
    /// dir. Set once by `set_runtime_context` at session init, before any pane exists.
    runtime: Arc<std::sync::OnceLock<SessionRuntime>>,
    detected_themes: Arc<Mutex<HashMap<TerminalId, yinz_process::agent_theme::detected::Detector>>>,
}

struct SessionRuntime {
    context: Arc<yinz_runtime::RuntimeContext>,
    /// ssh forwards to the machines this session has remote panes on. One per
    /// host and option set, shared by every matching pane.
    remote_hosts: Arc<RemoteHosts>,
}

impl ServerOsInputOutput {
    #[cfg(feature = "native-update-test-support")]
    pub fn observe_pty_resizes(&self, observe: impl Fn() + Send + Sync + 'static) -> bool {
        self.pty_resize_observer.set(Box::new(observe)).is_ok()
    }

    fn runtime(&self) -> Result<&SessionRuntime> {
        self.runtime
            .get()
            .ok_or_else(|| anyhow!("server OS has no runtime context"))
    }

    fn remote_hosts(&self) -> Result<Arc<RemoteHosts>> {
        Ok(self.runtime()?.remote_hosts.clone())
    }
}

#[cfg(not(windows))]
impl ServerOsInputOutput {
    fn lock_cached_resizes(&self) -> MutexGuard<'_, Option<BTreeMap<TerminalId, CachedResize>>> {
        self.cached_resizes.lock().unwrap_or_else(|poisoned| {
            // Each completed resize stands alone. Preserve the entries the
            // writer finished so the end of the batch can still apply them.
            self.cached_resizes.clear_poison();
            log::warn!("recovered interrupted terminal resize batch");
            poisoned.into_inner()
        })
    }

    fn read_client_senders(&self) -> RwLockReadGuard<'_, HashMap<ClientId, ClientSender>> {
        self.recover_client_senders(self.client_senders.read())
    }
    fn write_client_senders(&self) -> RwLockWriteGuard<'_, HashMap<ClientId, ClientSender>> {
        self.recover_client_senders(self.client_senders.write())
    }
    fn recover_client_senders<G>(&self, result: LockResult<G>) -> G {
        result.unwrap_or_else(|poisoned| {
            // HashMap remains valid after an interrupted operation. Each sender
            // recovers its own queue before using its possibly interrupted state.
            let senders = poisoned.into_inner();
            self.client_senders.clear_poison();
            log::warn!("recovered poisoned client sender registry");
            senders
        })
    }
    /// The client's writer queue, cloned out so the registry is not held while it is inspected.
    fn client_queue(&self, client_id: ClientId) -> Option<Arc<CoalescingSendQueue>> {
        self.read_client_senders()
            .get(&client_id)
            .map(|sender| sender.queue.clone())
    }
    /// Resolve a local launcher, SSH endpoint, or checked Bubblewrap environment.
    fn resolve_target(
        &self,
        mut cmd: RunCommand,
        report_progress: Option<&mut dyn FnMut(&str)>,
    ) -> Result<(RunCommand, RunCommand, Option<RemoteEndpoint>)> {
        // Only a saved agent's resume reads the installation's paths.
        if cmd.resume_agent.is_some() {
            let env = self
                .runtime()
                .context("restore saved agent")?
                .context
                .paths
                .agent_environment();
            yinz_agent_runtime::restart::restore_command(&mut cmd, &env)
                .map_err(|error| anyhow!("{error}"))
                .context("restore saved agent")?;
        }
        let rerun_cmd = cmd.clone();
        match &cmd.target {
            PaneTarget::Local => {
                yinz_process::command::resolve_agent_launcher(
                    yinz_runtime::own_binary::server_binary()
                        .context("find this Yinz binary for the agent launcher")?,
                    &mut cmd.command,
                    &mut cmd.args,
                )?;
                Ok((cmd, rerun_cmd, None))
            },
            PaneTarget::Ssh { host } => {
                let endpoint = RemoteEndpoint {
                    host: host.clone(),
                    ssh_options: SshOptions::default(),
                };
                Ok((cmd, rerun_cmd, Some(endpoint)))
            },
            // The command is left as asked for: the sandbox is entered where it is exec'd
            // (`exec_program_and_args`). What happens here is everything that can refuse
            // the launch, so the refusal is this spawn's answer rather than text in a pane.
            PaneTarget::Bubblewrap { root } => {
                if let Some(report_progress) = report_progress {
                    report_progress("running launch checks");
                }
                check_bubblewrap_launch(root, &cmd, &self.runtime()?.context.paths)?;
                Ok((cmd, rerun_cmd, None))
            },
        }
    }

    fn resolve_spawn(
        &self,
        terminal_id: TerminalId,
        terminal_action: TerminalAction,
        default_editor: Option<PathBuf>,
        report_progress: &mut dyn FnMut(&str),
    ) -> Result<ResolvedSpawn> {
        let command = build_command(terminal_action, default_editor)
            .map_err(|error| YinzError::PaneStartFailed {
                terminal_id,
                message: format!("could not build terminal command: {error:#}"),
            })
            .context("build terminal command")?;
        let target = command.target.clone();
        let (command, rerun_command, endpoint) = self
            .resolve_target(command, Some(report_progress))
            .map_err(|error| resolve_failed(terminal_id, &target, error))?;
        Ok(ResolvedSpawn {
            terminal_id,
            initial_size: None,
            command,
            rerun_command,
            endpoint,
        })
    }

    fn spawn_resolved(
        &self,
        resolved: ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        let terminal_id = resolved.terminal_id;
        if resolved.endpoint.is_none() {
            let (reader, child_pid) = self.spawn_resolved_here(resolved, quit_cb)?;
            return Ok((terminal_id, reader, Some(child_pid)));
        }
        let reader = self.open_remote(resolved, quit_cb)?;
        // Deliberately no pid. The child's pid is meaningful only on its own
        // machine, and handing one back here would put it in
        // `id_to_child_pid`, where every consumer would treat it as local —
        // `kill`, `sysinfo`, and the plugin-facing `GetPanePid` alike.
        // `None` makes those paths skip the pane instead, which is what the
        // remote-aware replacements rely on.
        Ok((terminal_id, reader, None))
    }

    /// Start a resolved command that has no endpoint - one that runs on this machine,
    /// which a deferred spawn does only for a Bubblewrap environment.
    fn spawn_resolved_here(
        &self,
        resolved: ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, ProcessId)> {
        let ResolvedSpawn {
            terminal_id,
            initial_size,
            command,
            rerun_command,
            ..
        } = resolved;
        let quit_cb = if command != rerun_command {
            Box::new(move |pane_id, status, _| quit_cb(pane_id, status, rerun_command.clone()))
                as Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>
        } else {
            quit_cb
        };
        self.pty_backend
            .spawn_terminal(command, quit_cb, terminal_id, initial_size)
            .context("failed to spawn terminal")
    }

    /// Open a pane on a resolved endpoint's broker and register its transport
    /// here: the one sequence every remote spawn and rerun ends with.
    fn open_remote(
        &self,
        resolved: ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<Box<dyn AsyncReader>> {
        let ResolvedSpawn {
            terminal_id,
            initial_size,
            command,
            rerun_command,
            endpoint,
        } = resolved;
        let RemoteEndpoint { host, ssh_options } =
            endpoint.context("a local command has no endpoint to open")?;
        let (conn, reader_socket) = self
            .remote_hosts()
            .map_err(|e| pane_start_failed(terminal_id, &host, e))?
            .open_pane_with_ssh_options(
                &host,
                &command,
                self.pty_backend
                    .terminal_size(terminal_id)?
                    .or(initial_size)
                    .map(Into::into),
                terminal_id,
                ssh_options,
            )
            .map_err(|error| pane_start_failed(terminal_id, &host, error))?;
        self.pty_backend
            .register_remote_terminal(terminal_id, conn, reader_socket, quit_cb, rerun_command)
            .with_context(|| format!("failed to open a pane on {host}"))
    }

    fn resolve_rerun(
        &self,
        terminal_id: TerminalId,
        command: RunCommand,
        report_progress: &mut dyn FnMut(&str),
    ) -> Result<ResolvedSpawn> {
        let target = command.target.clone();
        let (command, rerun_command, endpoint) = self
            .resolve_target(command, Some(report_progress))
            .map_err(|error| resolve_failed(terminal_id, &target, error))?;
        Ok(ResolvedSpawn {
            terminal_id,
            initial_size: None,
            command,
            rerun_command,
            endpoint,
        })
    }

    fn rerun_resolved(
        &self,
        resolved: ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        // The pane being re-run is held, not closed, so the broker still holds
        // the session it was held from. Registering over it would drop this
        // side's only handle on it and leave it to the orphan timeout; and the
        // id has to be reserved again once cleared, or the next spawn takes it.
        self.pty_backend
            .reset_terminal_id(resolved.terminal_id)
            .context("prepare terminal rerun")
            .non_fatal();
        if resolved.endpoint.is_none() {
            let (reader, child_pid) = self.spawn_resolved_here(resolved, quit_cb)?;
            return Ok((reader, Some(child_pid)));
        }
        self.pty_backend.reserve_terminal_id(resolved.terminal_id)?;
        let reader = self.open_remote(resolved, quit_cb)?;
        // No pid, for the same reason `spawn_resolved` gives none.
        Ok((reader, None))
    }

    /// Resume a warped-in remote pane on the broker holding it, and give this
    /// session a reader for it.
    ///
    /// Split out from `adopt_remote_terminal` so that the id reservation there
    /// has a single fallible body to clean up after, the way `adopt_terminal`
    /// and `adopt_into_terminal_id` are split for the local case.
    fn resume_remote_pane(
        &self,
        terminal_id: TerminalId,
        handoff: &RemotePaneHandoff,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        let remote_hosts = self
            .remote_hosts()
            .map_err(|e| pane_start_failed(terminal_id, &handoff.host, e))?;
        let reconnector = remote_hosts.adopting_reconnector(&handoff.host);
        let resumed = reconnector
            .reconnect(&handoff.host, &handoff.pane_token, handoff.received)
            .map_err(|e| pane_start_failed(terminal_id, &handoff.host, e))?;

        let conn = Arc::new(
            RemoteConn::new(
                resumed.write_socket,
                handoff.host.clone(),
                handoff.pane_token.clone(),
                handoff.cmd.clone(),
                Some(reconnector),
            )
            .context("failed to build a connection for an adopted remote pane")?,
        );
        // The stream is already this far in. Left at zero, a later reconnect
        // would ask the broker to replay from the beginning, on top of a grid
        // that already shows it.
        conn.restore_received(handoff.received, resumed.dropped);
        conn.set_input_window(resumed.windows_input);

        let reader = self
            .pty_backend
            .register_remote_terminal(
                terminal_id,
                conn,
                resumed.read_socket,
                quit_cb,
                handoff.cmd.clone(),
            )
            .context("failed to register an adopted remote pane")?;

        Ok(AdoptedTerminal {
            terminal_id,
            reader,
            // No pid, for the same reason `spawn_terminal` gives none for a
            // remote pane: a pid from another machine names an unrelated local
            // process rather than nothing at all.
            child_pid: None,
            cmd: handoff.cmd.clone(),
            // A replay with a hole cannot be spliced silently into the screen
            // the pane arrives with. Say so where the pane will show it, the way
            // `RemoteReader::on_reconnected` does for an outage.
            buffered: warp_replay_notice(resumed.dropped, resumed.at_least),
            // The broker reports an exit that happened while nobody was attached
            // as part of the resume, so it arrives through the reader rather
            // than being known here.
            child_exit_status: None,
        })
    }
}

/// What to put on a warped-in pane's screen about output lost in transit.
///
/// Empty in the ordinary case: a handoff measured in milliseconds does not
/// overrun a 4 MiB ring, and a pane that says nothing is the right amount to say
/// about a move that worked.
#[cfg(not(windows))]
fn warp_replay_notice(dropped: u64, at_least: bool) -> Vec<u8> {
    if dropped == 0 {
        return Vec::new();
    }
    let bound = if at_least { "at least " } else { "" };
    format!("\x1b[33m── {bound}{dropped} bytes of output were lost moving this pane ──\x1b[0m\r\n")
        .into_bytes()
}

/// Turn a failure to open a pane on another machine into one the pty thread can
/// show the user instead of dying on.
///
/// The terminal id is the reserved one, which only this side knows: a
/// `CommandNotFound` rebuilt from the broker's answer carries a placeholder id
/// (the far machine has never heard of ours), and everything else arrives as
/// plain `anyhow`, which the pty thread treats as fatal. Both become a
/// `YinzError` naming the pane the message belongs in.
fn pane_start_failed(terminal_id: TerminalId, host: &str, err: anyhow::Error) -> anyhow::Error {
    if let Some(YinzError::CommandNotFound { command, .. }) = err.downcast_ref::<YinzError>() {
        return YinzError::CommandNotFound {
            terminal_id,
            command: command.clone(),
        }
        .into();
    }
    YinzError::PaneStartFailed {
        terminal_id,
        message: format!("could not open a pane on {host}: {err:#}"),
    }
    .into()
}

/// As [`pane_start_failed`], for a failure to resolve `target` itself.
fn resolve_failed(
    terminal_id: TerminalId,
    target: &PaneTarget,
    err: anyhow::Error,
) -> anyhow::Error {
    if !target.is_bubblewrap() {
        return pane_start_failed(
            terminal_id,
            target.display().as_deref().unwrap_or("remote"),
            err,
        );
    }
    if let Some(YinzError::CommandNotFound { command, .. }) = err.downcast_ref::<YinzError>() {
        return YinzError::CommandNotFound {
            terminal_id,
            command: command.clone(),
        }
        .into();
    }
    YinzError::PaneStartFailed {
        terminal_id,
        message: format!("could not start the Bubblewrap environment: {err:#}"),
    }
    .into()
}

/// Run a Bubblewrap launch's checks for the environment of the checkout at `root`.
///
/// A project program missing
/// from the sandbox's `PATH` becomes the `CommandNotFound` a missing
/// local command already is. Its terminal id is a placeholder, as a broker's is:
/// [`resolve_failed`] names the pane.
#[cfg(unix)]
fn check_bubblewrap_launch(
    root: &Path,
    cmd: &RunCommand,
    paths: &yinz_runtime::RuntimePaths,
) -> Result<()> {
    use yinz_project_config::bubblewrap::{Environment, ProgramNotFound};
    let cwd = cmd
        .cwd
        .as_deref()
        .context("a Bubblewrap pane needs a working directory")?;
    let (program, _) = yinz_types::agent::unwrapped_program_and_args(&cmd.command, &cmd.args)
        .unwrap_or((&cmd.command, &cmd.args));
    let program = program.to_path_buf();
    Environment::at_root(root, paths)
        .check_launch(cwd, &program)
        .map_err(|error| {
            if error.downcast_ref::<ProgramNotFound>().is_some() {
                YinzError::CommandNotFound {
                    terminal_id: TerminalId::new(0),
                    command: program.to_string_lossy().into_owned(),
                }
                .into()
            } else {
                error
            }
        })
}

#[cfg(not(unix))]
fn check_bubblewrap_launch(
    _root: &Path,
    _cmd: &RunCommand,
    _paths: &yinz_runtime::RuntimePaths,
) -> Result<()> {
    Err(anyhow!("Bubblewrap agent environments require Linux"))
}

impl ServerOsInputOutput {
    fn theme_foreground_pid(&self, terminal_id: TerminalId, child_pid: ProcessId) -> u32 {
        self.pty_backend
            .tcgetpgrp(terminal_id)
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid > 0)
            .unwrap_or(child_pid.get())
    }
}

impl SupervisorThemeHooks for ServerOsInputOutput {
    fn retain_agent_theme(
        &self,
        terminal_id: TerminalId,
        event: yinz_types::agent::theme::AgentThemeEvent,
    ) -> Result<()> {
        if event.launch_id.starts_with("local:") {
            self.detected_themes
                .lock()
                .to_anyhow()?
                .entry(terminal_id)
                .or_default()
                .request_local_theme(&event);
        }
        self.pty_backend.retain_agent_theme(terminal_id, event)
    }
    fn poll_agent_theme(
        &self,
        terminal_id: TerminalId,
        child_pid: Option<ProcessId>,
    ) -> Option<Option<yinz_types::agent::theme::DetectedAgentTheme>> {
        if let Some(theme) = self.pty_backend.take_resolved_theme(terminal_id) {
            return Some(Some(theme));
        }
        let Some(child_pid) = child_pid else {
            return self.pty_backend.take_remote_theme_change(terminal_id);
        };
        let pid = self.theme_foreground_pid(terminal_id, child_pid);
        let mut detectors = self.detected_themes.lock().ok()?;
        let detector = detectors.entry(terminal_id).or_default();
        if let Ok(runtime) = self.runtime()
            && let Some(theme) = detector.take_local_theme(runtime.context.paths.socket_dir())
        {
            return Some(Some(theme));
        }
        detector
            .needs_poll(pid)
            .then(|| detector.poll(Some(pid), yinz_process::agent_theme::ExecutionTarget::Local))
    }
    fn detected_agent_theme(
        &self,
        terminal_id: TerminalId,
        child_pid: ProcessId,
    ) -> Option<yinz_types::agent::theme::DetectedAgentTheme> {
        let pid = self.theme_foreground_pid(terminal_id, child_pid);
        self.detected_themes
            .lock()
            .ok()?
            .entry(terminal_id)
            .or_default()
            .poll(Some(pid), yinz_process::agent_theme::ExecutionTarget::Local)
    }
}

impl TerminalIo for ServerOsInputOutput {
    fn set_terminal_size_using_terminal_id(
        &self,
        id: TerminalId,
        cols: u16,
        rows: u16,
        width_in_pixels: Option<u16>,
        height_in_pixels: Option<u16>,
    ) -> Result<()> {
        if let Some(cached_resizes) = self.lock_cached_resizes().as_mut() {
            cached_resizes.insert(id, (cols, rows, width_in_pixels, height_in_pixels));
            return Ok(());
        }
        let resized =
            self.pty_backend
                .set_terminal_size(id, cols, rows, width_in_pixels, height_in_pixels);
        #[cfg(feature = "native-update-test-support")]
        if let Some(observe) = self.pty_resize_observer.get() {
            observe();
        }
        resized
    }
    fn write_to_tty_stdin(&self, terminal_id: TerminalId, buf: &[u8]) -> Result<usize> {
        self.pty_backend.write_to_tty_stdin(terminal_id, buf)
    }
    fn tcdrain(&self, terminal_id: TerminalId) -> Result<()> {
        self.pty_backend.tcdrain(terminal_id)
    }
    fn cache_resizes(&mut self) {
        self.lock_cached_resizes().get_or_insert_with(BTreeMap::new);
    }
    fn apply_cached_resizes(&mut self) -> Vec<(TerminalId, u16, u16)> {
        let mut applied = Vec::new();
        let mut cached_resizes = self.lock_cached_resizes().take();
        if let Some(cached_resizes) = cached_resizes.as_mut() {
            for (terminal_id, (cols, rows, width_in_pixels, height_in_pixels)) in
                cached_resizes.iter()
            {
                // Report only the resizes that reached the pane.
                match self.set_terminal_size_using_terminal_id(
                    *terminal_id,
                    *cols,
                    *rows,
                    *width_in_pixels,
                    *height_in_pixels,
                ) {
                    Ok(()) => applied.push((*terminal_id, *cols, *rows)),
                    Err(e) => Err::<(), _>(e)
                        .context("failed to apply a cached resize")
                        .non_fatal(),
                }
            }
        }
        applied
    }
}

impl TerminalProcesses for ServerOsInputOutput {
    fn spawn_terminal(
        &self,
        terminal_action: TerminalAction,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        default_editor: Option<PathBuf>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        let err_context = || "failed to spawn terminal".to_string();

        let terminal_id = self
            .pty_backend
            .next_terminal_id()
            .context("no more terminal IDs left to allocate")?;

        self.pty_backend.reserve_terminal_id(terminal_id)?;

        let cmd = build_command(terminal_action, default_editor)
            .map_err(|error| YinzError::PaneStartFailed {
                terminal_id,
                message: format!("could not build terminal command: {error:#}"),
            })
            .context("build terminal command")?;
        let target = cmd.target.clone();
        let (cmd, rerun_cmd, endpoint) = self
            .resolve_target(cmd, None)
            .map_err(|e| resolve_failed(terminal_id, &target, e))?;

        if endpoint.is_some() {
            let async_reader = self.open_remote(
                ResolvedSpawn {
                    terminal_id,
                    initial_size: None,
                    command: cmd,
                    rerun_command: rerun_cmd,
                    endpoint,
                },
                quit_cb,
            )?;
            return Ok((terminal_id, async_reader, None));
        }

        let (async_reader, child_pid) = self
            .spawn_resolved_here(
                ResolvedSpawn {
                    terminal_id,
                    initial_size: None,
                    command: cmd,
                    rerun_command: rerun_cmd,
                    endpoint,
                },
                quit_cb,
            )
            .with_context(err_context)?;

        Ok((terminal_id, async_reader, Some(child_pid)))
    }
    fn resolve_spawn(
        &self,
        terminal_id: TerminalId,
        terminal_action: TerminalAction,
        default_editor: Option<PathBuf>,
        report_progress: &mut dyn FnMut(&str),
    ) -> Result<ResolvedSpawn> {
        ServerOsInputOutput::resolve_spawn(
            self,
            terminal_id,
            terminal_action,
            default_editor,
            report_progress,
        )
    }
    fn spawn_resolved(
        &self,
        resolved: ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        ServerOsInputOutput::spawn_resolved(self, resolved, quit_cb)
    }
    fn reserve_terminal_id(&self) -> Result<TerminalId> {
        let terminal_id = self
            .pty_backend
            .next_terminal_id()
            .context("no more terminal IDs available")?;
        self.pty_backend.reserve_terminal_id(terminal_id)?;
        Ok(terminal_id)
    }
    fn give_terminal_to_app(&self, terminal_id: TerminalId) -> Result<()> {
        self.pty_backend.give_terminal_to_app(terminal_id)
    }
    fn kill(&self, pid: ProcessId) -> Result<()> {
        self.pty_backend.kill(pid)
    }
    fn force_kill(&self, pid: ProcessId) -> Result<()> {
        self.pty_backend.force_kill(pid)
    }
    fn send_sigint(&self, pid: ProcessId) -> Result<()> {
        self.pty_backend.send_sigint(pid)
    }
    fn send_sigcont(&self, pid: ProcessId) -> Result<()> {
        self.pty_backend.send_sigcont(pid)
    }
    fn re_run_command_in_terminal(
        &self,
        terminal_id: TerminalId,
        run_command: RunCommand,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        // A held remote pane re-runs on the machine it was held on. Without this
        // the command would quietly run *here* under the same pane, and the pane
        // still open on the far machine would be left to the orphan timeout.
        let target = run_command.target.clone();
        let (run_command, rerun_command, endpoint) = self
            .resolve_target(run_command, None)
            .map_err(|e| resolve_failed(terminal_id, &target, e))?;
        if endpoint.is_some() {
            return self.rerun_resolved(
                ResolvedSpawn {
                    terminal_id,
                    initial_size: None,
                    command: run_command,
                    rerun_command,
                    endpoint,
                },
                quit_cb,
            );
        }

        self.pty_backend
            .reset_terminal_id(terminal_id)
            .context("prepare terminal rerun")
            .non_fatal();
        let (async_reader, child_pid) = self.spawn_resolved_here(
            ResolvedSpawn {
                terminal_id,
                initial_size: None,
                command: run_command,
                rerun_command,
                endpoint,
            },
            quit_cb,
        )?;
        Ok((async_reader, Some(child_pid)))
    }
    fn resolve_rerun(
        &self,
        terminal_id: TerminalId,
        run_command: RunCommand,
        report_progress: &mut dyn FnMut(&str),
    ) -> Result<ResolvedSpawn> {
        ServerOsInputOutput::resolve_rerun(self, terminal_id, run_command, report_progress)
    }
    fn rerun_resolved(
        &self,
        resolved: ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        ServerOsInputOutput::rerun_resolved(self, resolved, quit_cb)
    }
    fn clear_terminal_id_confirmed(
        &self,
        terminal_id: TerminalId,
        child: Option<ProcessId>,
    ) -> Result<bool> {
        self.detected_themes
            .lock()
            .to_anyhow()?
            .remove(&terminal_id);
        self.pty_backend
            .clear_terminal_id_confirmed(terminal_id, child)
    }
    fn clear_terminal_id(&self, terminal_id: TerminalId) -> Result<()> {
        self.detected_themes
            .lock()
            .to_anyhow()?
            .remove(&terminal_id);
        self.pty_backend.clear_terminal_id(terminal_id)
    }
}

impl TerminalSupervision for ServerOsInputOutput {
    fn terminal_source_ref(&self, id: TerminalId) -> Option<TerminalSourceRef> {
        self.pty_backend.terminal_source_ref(id)
    }
    fn terminal_for_pane_ref(
        &self,
        reference: &yinz_types::internal_ids::SupervisorId,
    ) -> Result<Option<TerminalId>> {
        self.pty_backend.terminal_for_pane_ref(reference)
    }
    fn question_supervisor(&self, id: TerminalId) -> Option<String> {
        self.pty_backend.question_supervisor(id)
    }
    fn question_endpoint(&self, id: TerminalId) -> Option<String> {
        match self.pty_backend.remote_conn(id) {
            Some(conn) => conn.question_endpoint(self.runtime().ok()?.context.paths.socket_dir()),
            None => self.pty_backend.question_supervisor(id),
        }
    }
    fn set_session_state(&mut self, state: yinz_runtime::envs::SessionState) {
        self.pty_backend.set_session_state(state);
    }
    fn set_child_state_callback(&self, cb: ChildStateCb) {
        self.pty_backend.set_child_state_callback(cb)
    }
    fn set_agent_report_callback(&self, cb: AgentReportCb) {
        self.pty_backend.set_agent_report_callback(cb)
    }
    #[cfg(not(windows))]
    fn set_pty_host_enabled(&self, enabled: bool) {
        self.pty_backend.set_pty_host_enabled(enabled);
    }
    #[cfg(not(windows))]
    fn set_session_data_dir(&self, dir: std::path::PathBuf) {
        self.pty_backend.set_session_data_dir(dir);
    }
    fn set_runtime_context(&self, context: Arc<yinz_runtime::RuntimeContext>) {
        let remote_hosts = Arc::new(RemoteHosts::new(context.paths.socket_dir().to_path_buf()));
        if self
            .runtime
            .set(SessionRuntime {
                context,
                remote_hosts,
            })
            .is_err()
        {
            log::warn!("server OS runtime context was already set; keeping the first");
        }
    }
    #[cfg(not(windows))]
    fn begin_confirmed_pty_host_shutdown(&self) -> Result<()> {
        self.pty_backend.begin_confirmed_pty_host_shutdown()
    }
    fn confirm_pty_host_shutdown(&self) -> Result<()> {
        self.pty_backend.confirm_pty_host_shutdown()
    }
    fn shutdown_pty_hosts(&self) {
        self.pty_backend.shutdown_pty_hosts();
        if let Some(runtime) = self.runtime.get() {
            runtime.remote_hosts.shutdown();
        }
    }
    #[cfg(not(windows))]
    fn rename_pty_host_session(&self, old: &SessionName, new: &SessionName) -> Result<()> {
        let sockets = self.runtime()?.context.paths.socket_dir().to_path_buf();
        self.pty_backend.rename_pty_host_session(&sockets, old, new)
    }
    #[cfg(not(windows))]
    fn terminate_orphaned_pty_hosts(
        &self,
        session: &str,
        progress: &mut dyn FnMut(),
    ) -> Result<()> {
        let sockets = self.runtime()?.context.paths.socket_dir().to_path_buf();
        crate::pty_host::cli::terminate_orphans_of_session_with_progress(
            &sockets, session, progress,
        )
        .map(|_| ())
    }
    #[cfg(not(windows))]
    fn release_terminal_for_warp(
        &self,
        terminal_id: TerminalId,
        budget: Duration,
    ) -> Result<ReleasedPane> {
        let released = self
            .pty_backend
            .release_terminal_for_warp(terminal_id, budget)?;
        self.detected_themes
            .lock()
            .to_anyhow()?
            .remove(&terminal_id);
        Ok(released)
    }
    #[cfg(not(windows))]
    fn check_terminal_can_be_warped(&self, terminal_id: TerminalId) -> Result<()> {
        self.pty_backend.check_terminal_can_be_warped(terminal_id)
    }
    fn terminal_migration_address(&self, terminal_id: TerminalId) -> Result<ReleasedPane> {
        self.pty_backend.terminal_migration_address(terminal_id)
    }
    fn owns_terminal_for_migration(&self, terminal_id: TerminalId) -> Result<bool> {
        self.pty_backend.owns_terminal_for_migration(terminal_id)
    }
    fn released_supervisor_exited(&self, host_pid: ProcessId) -> Result<bool> {
        yinz_process::liveness::has_exited(host_pid.get())
    }
    fn process_incarnation(
        &self,
        pid: ProcessId,
    ) -> Result<yinz_types::session_migration::ProcessIncarnation> {
        yinz_process::liveness::incarnation(pid.get())
    }
    fn reserve_terminal_id_for_migration(&self, terminal_id: TerminalId) -> Result<()> {
        self.pty_backend
            .reserve_terminal_id_for_migration(terminal_id)
    }
    fn adopt_terminal_for_migration(
        &self,
        terminal_id: TerminalId,
        control_socket: &Path,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        self.pty_backend
            .adopt_terminal_for_migration(terminal_id, control_socket, quit_cb)
    }
    fn adopt_remote_terminal_for_migration(
        &self,
        terminal_id: TerminalId,
        handoff: &RemotePaneHandoff,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        self.pty_backend
            .reserve_terminal_id_for_migration(terminal_id)?;
        match self.resume_remote_pane(terminal_id, handoff, quit_cb) {
            Ok(adopted) => Ok(adopted),
            Err(error) => {
                self.pty_backend.forget_reserved_terminal_id(terminal_id);
                Err(error)
            },
        }
    }
    #[cfg(not(windows))]
    fn adopt_terminal(
        &self,
        control_socket: &Path,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        let adopted = self.pty_backend.adopt_terminal(control_socket, quit_cb)?;
        if let Some(launch) = adopted.cmd.agent_theme.clone().filter(|launch| {
            launch
                .launch_id
                .starts_with(yinz_types::agent::theme::DETECTED_LAUNCH_PREFIX)
        }) {
            self.detected_themes
                .lock()
                .to_anyhow()?
                .entry(adopted.terminal_id)
                .or_default()
                .adopt(launch);
        }
        Ok(adopted)
    }
    /// The remote half of `adopt_terminal`, and structurally the same operation:
    /// pick up a pane whose process someone else let go of.
    ///
    /// It lives here rather than on the backend because the reconnect belongs to
    /// *this server's* `RemoteHosts` — the adopting session builds its own ssh
    /// forward to the host rather than inheriting the releasing session's, which
    /// is what makes the two sessions independent afterwards.
    ///
    /// The resume is the same call the reader makes when a link drops, which is
    /// the reason this feature is small. The broker tells the two apart by the
    /// owner alone: this session is a new one, so it never takes a pane from a
    /// connection that still holds it.
    #[cfg(not(windows))]
    fn adopt_remote_terminal(
        &self,
        handoff: &RemotePaneHandoff,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        let terminal_id = self
            .pty_backend
            .next_terminal_id()
            .ok_or_else(|| anyhow!("failed to allocate a terminal id"))?;
        self.pty_backend.reserve_terminal_id(terminal_id)?;
        match self.resume_remote_pane(terminal_id, handoff, quit_cb) {
            Ok(adopted) => Ok(adopted),
            Err(e) => {
                // Undo the reservation, but *not* through `clear_terminal_id` —
                // there is no transport recorded to terminate, and a failed
                // adoption must leave the pane running for the next caller, or
                // the rollback has nothing to give back.
                self.pty_backend.forget_reserved_terminal_id(terminal_id);
                Err(e)
            },
        }
    }
}

impl RemotePanes for ServerOsInputOutput {
    fn is_remote_pane(&self, terminal_id: TerminalId) -> bool {
        self.pty_backend.is_remote(terminal_id)
    }
    fn remote_pane_status(&self, terminal_id: TerminalId) -> Option<RemoteStatus> {
        self.pty_backend.remote_status(terminal_id)
    }
    fn signal_remote_child(&self, terminal_id: TerminalId, signal: ChildSignal) -> Result<()> {
        self.pty_backend.signal_remote_child(terminal_id, signal)
    }
    fn remote_pane_ids(&self) -> Vec<TerminalId> {
        self.pty_backend.remote_pane_ids()
    }
    fn remote_pane_git_probe(
        &self,
        terminal_id: TerminalId,
        cwd: &str,
        refresh_token: Option<&str>,
    ) -> Result<Option<RemoteGitProbe>, String> {
        self.pty_backend
            .remote_git_probe(terminal_id, cwd, refresh_token)
    }
    fn remote_pane_host(&self, terminal_id: TerminalId) -> Option<String> {
        self.pty_backend.remote_host(terminal_id)
    }
}

impl ClientTransport for ServerOsInputOutput {
    fn send_to_client(&self, client_id: ClientId, msg: ServerToClientMsg) -> Result<()> {
        let err_context = || format!("failed to send message to client {client_id}");

        // Keep lookup and enqueue atomic with replacement/removal. Callbacks may
        // reenter the registry, so run them only after releasing its guard.
        let pending = self
            .read_client_senders()
            .get(&client_id)
            .map(|sender| sender.queue.push_deferred(msg));
        match pending {
            Some(pending) => finish_enqueue(client_id, pending).with_context(err_context),
            None => Ok(()),
        }
    }
    fn set_native_refusal_wake(&self, client: ClientId, wake: RenderReady) {
        if let Some(queue) = self.client_queue(client) {
            queue.recover_state(queue.state.lock()).refusal_wake = Some(wake);
        }
    }
    fn native_drain(&self, client: ClientId) -> Option<(u64, Instant)> {
        self.client_queue(client)
            .and_then(|q| q.recover_state(q.state.lock()).drain)
    }
    fn accept_native_ack(&self, client: ClientId, seq: u64) -> bool {
        let Some(queue) = self.client_queue(client) else {
            return false;
        };
        let mut state = queue.recover_state(queue.state.lock());
        if seq > state.writable_prefix || seq > state.drain.map_or(state.last_native, |(h, _)| h) {
            return false;
        }
        if seq > state.last_ack {
            state.last_ack = seq;
            if let Some((_, at)) = &mut state.drain {
                *at = Instant::now();
            }
        }
        true
    }
    fn abort_native_drain(&self, client: ClientId, observed: Option<Instant>) -> bool {
        let senders = self.write_client_senders();
        let Some(sender) = senders.get(&client) else {
            return true;
        };
        let state = sender.queue.recover_state(sender.queue.state.lock());
        if state
            .drain
            .is_some_and(|(_, at)| observed.is_none_or(|t| t == at))
        {
            // The peer may already have gone.
            let _ = shutdown(&sender.stream_fd, Shutdown::Both);
            return true;
        }
        false
    }
    fn classify_provisional(&self, client: ClientId) -> Result<yinz_bus::native_update::Transport> {
        let senders = self.write_client_senders();
        let sender = senders.get(&client).context("no provisional writer")?;
        let fd = sender.stream_fd.try_clone();
        let queue = sender.queue.clone();
        let mut state = queue.recover_state(queue.state.lock());
        anyhow::ensure!(!state.provisional, "writer already classified");
        let available = !state.closed
            && state.drain.is_none()
            && state.control.is_empty()
            && state.pending_pane_renders.is_empty()
            && state.in_flight.is_none();
        state.provisional = true;
        state.refusal_wake = None;
        state.render_ready = None;
        if !available {
            state.control.clear();
            state.pending_pane_renders.clear();
            state.render_bytes = 0;
            state.queued_renders = 0;
            state.closed = true;
            queue.message_available.notify_all();
        }
        drop(state);
        sender.drain_registration.finish();
        anyhow::ensure!(available, "writer has ordinary traffic");
        let fd = fd.context("duplicate provisional socket")?;
        Ok(yinz_bus::native_update::Transport::new(move || {
            // The descriptor is owned by this transport and can never designate a retry.
            let _ = shutdown(&fd, Shutdown::Both);
            queue.close();
        }))
    }
    fn write_provisional(&self, work: yinz_bus::native_update::WriteWork) -> bool {
        let capacity = match &work.message {
            ServerToClientMsg::NativeUpdateBaseline { frame, .. } => frame.capacity(),
            _ => 0,
        };
        if capacity > yinz_types::update_client::NATIVE_BASELINE_BYTE_LIMIT {
            return false;
        }
        let Some(queue) = self.client_queue(work.permit.owner) else {
            return false;
        };
        queue.push_provisional(work)
    }
    fn new_client(
        &mut self,
        client_id: ClientId,
        stream: LocalSocketStream,
    ) -> Result<IpcReceiverWithContext<ClientToServerMsg>> {
        let stream_fd = {
            use std::os::fd::AsFd;
            // The enum has no fd accessor of its own; the unix variant is the
            // only one that exists on this platform, and it does.
            match &stream {
                LocalSocketStream::UdSocket(uds) => uds.as_fd().try_clone_to_owned(),
            }
        }
        .context("failed to duplicate client socket for cleanup")?;
        let receiver = IpcReceiverWithContext::new(stream);
        let sender = ClientSender::new(
            client_id,
            receiver
                .get_sender()
                .context("failed to duplicate client socket for writing")?,
            self.live_writers.clone(),
            stream_fd,
        )
        .context("failed to start client writer")?;
        // A refused predecessor keeps its original read half and writer entry for its
        // cumulative ACKs. Other superseded readers must wake and retire their own state.
        let removed: Vec<_> = {
            let mut senders = self.write_client_senders();
            let mut removed: Vec<_> = senders
                .extract_if(|owner, sender| {
                    owner.get() == client_id.get()
                        && sender
                            .queue
                            .recover_state(sender.queue.state.lock())
                            .drain
                            .is_none()
                })
                .map(|(_, sender)| sender)
                .collect();
            removed.extend(senders.insert(client_id, sender));
            removed
        };
        for sender in removed {
            sender.shutdown_reads();
        }
        Ok(receiver)
    }
    fn remove_client(&mut self, client_id: ClientId) -> Result<()> {
        // Dropped after the registry is released: closing the queue runs any armed
        // render-ready callback.
        let sender = self.write_client_senders().remove(&client_id);
        if let Some(sender) = sender {
            // Order matters: dropping `sender` closes the queue so the writer
            // thread drains and sends its final `Exit`, and `shutdown_reads`
            // touches only the read half, so that write still lands. What it
            // does end is the router's blocked read, which nothing else here
            // could reach.
            sender.shutdown_reads();
        }
        Ok(())
    }
    fn client_render_backlog_and_notify(
        &self,
        client_id: ClientId,
        threshold: usize,
        ready: &RenderReady,
    ) -> Option<RenderBacklog> {
        self.client_queue(client_id)
            .map(|queue| queue.render_backlog_and_notify(threshold, Some(ready)))
    }
    fn flush_client_writers(&self, deadline: Duration) {
        // Provisional writers are hard-aborted by their owner and do not
        // participate in ordinary output drain.
        let queues: Vec<_> = self
            .write_client_senders()
            .values()
            .filter(|sender| {
                !sender
                    .queue
                    .recover_state(sender.queue.state.lock())
                    .provisional
            })
            .map(|sender| sender.queue.clone())
            .collect();
        for queue in queues {
            queue.close();
        }
        let drained = self.live_writers.wait_until_drained(deadline);
        #[cfg(feature = "native-update-test-support")]
        if let Some(observe) = self.live_writers.provisional_observer.get() {
            observe(ProvisionalWriterEvent::ShutdownDrain(drained));
        }
        if !drained {
            log::warn!("timed out waiting for client writer threads to drain; some clients may not have been told why the session ended");
        }
    }
}

// Keep the foreground check next to publication so every sample revalidates
// the adopted terminal, including samples whose registry data is unavailable.
fn restored_claude_publisher(
    backend: PtyBackendImpl,
    terminal: TerminalId,
    root: u32,
    publish: Box<dyn Fn(Option<yinz_types::agent::AgentState>) -> bool + Send>,
) -> impl Fn(Option<yinz_types::agent::AgentState>) -> bool + Send {
    move |state| {
        backend
            .tcgetpgrp(terminal)
            .and_then(|pid| u32::try_from(pid).ok())
            == Some(root)
            && publish(state)
    }
}

impl ServerOsInputOutput {
    pub fn observe_restored_claude(
        &self,
        terminal: TerminalId,
        conversation: String,
        publish: Box<dyn Fn(Option<yinz_types::agent::AgentState>) -> bool + Send>,
    ) -> Result<()> {
        let Some(root) = self
            .pty_backend
            .tcgetpgrp(terminal)
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid > 0)
        else {
            return Ok(());
        };
        let publish = restored_claude_publisher(self.pty_backend.clone(), terminal, root, publish);
        std::thread::Builder::new()
            .name("restored-claude".into())
            .spawn(move || {
                yinz_process::claude_turn::observe_restored(root, &conversation, publish)
            })
            .context("start restored Claude observer")?;
        Ok(())
    }
}

/// Session saves and foreground polling run repeatedly. Query only the
/// requested processes, regardless of how many tasks the host is running.
fn pane_processes(pids: &[sysinfo::Pid], fields: ProcessRefreshKind) -> System {
    let mut system = System::new();
    if !pids.is_empty() {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(pids),
            false,
            fields.without_tasks(),
        );
    }
    system
}

impl ServerEnvironment for ServerOsInputOutput {
    fn load_palette(&self) -> Palette {
        default_palette()
    }
    fn get_cwd(&self, pid: ProcessId) -> Option<PathBuf> {
        let pid = sysinfo::Pid::from_u32(pid.get());
        let fields = ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always);
        let processes = pane_processes(&[pid], fields);
        Some(processes.process(pid)?.cwd()?.to_path_buf())
    }
    fn get_cwds(
        &self,
        pids: Vec<ProcessId>,
    ) -> (HashMap<ProcessId, PathBuf>, HashMap<ProcessId, Vec<String>>) {
        let mut cwds = HashMap::new();
        let mut cmds = HashMap::new();

        let sysinfo_pids: Vec<sysinfo::Pid> = pids
            .iter()
            .map(|&p| sysinfo::Pid::from_u32(p.get()))
            .collect();
        let refresh_kind = ProcessRefreshKind::nothing()
            .with_cwd(UpdateKind::Always)
            .with_cmd(UpdateKind::Always);
        let system_info = pane_processes(&sysinfo_pids, refresh_kind);

        for pid in pids {
            let sysinfo_pid = sysinfo::Pid::from_u32(pid.get());
            if let Some(process) = system_info.process(sysinfo_pid) {
                if let Some(cwd) = process.cwd() {
                    cwds.insert(pid, cwd.to_path_buf());
                }
                let cmd = process.cmd();
                if !cmd.is_empty() {
                    cmds.insert(
                        pid,
                        cmd.iter()
                            .map(|s| s.to_string_lossy().into_owned())
                            .collect(),
                    );
                }
            }
        }

        (cwds, cmds)
    }
    fn get_foreground_cmds(
        &self,
        panes: &[(TerminalId, ProcessId)],
    ) -> HashMap<TerminalId, Vec<String>> {
        let mut terminal_to_fg_pid: HashMap<TerminalId, ProcessId> = HashMap::new();
        for &(terminal_id, shell_pid) in panes {
            if let Some(fpgid) = self.pty_backend.tcgetpgrp(terminal_id)
                && let Ok(fpgid) = ProcessId::try_from(fpgid)
                && fpgid.get() > 0
                && fpgid != shell_pid
            {
                terminal_to_fg_pid.insert(terminal_id, fpgid);
            }
        }
        if terminal_to_fg_pid.is_empty() {
            return HashMap::new();
        }

        let sysinfo_pids: Vec<sysinfo::Pid> = terminal_to_fg_pid
            .values()
            .map(|&p| sysinfo::Pid::from_u32(p.get()))
            .collect();
        let refresh_kind = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
        let system_info = pane_processes(&sysinfo_pids, refresh_kind);

        let mut cmds = HashMap::new();
        for (terminal_id, fg_pid) in terminal_to_fg_pid {
            let Some(process) = system_info.process(sysinfo::Pid::from_u32(fg_pid.get())) else {
                continue;
            };
            let command: Vec<String> = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
            if command.is_empty() {
                continue;
            }
            cmds.insert(terminal_id, command);
        }
        cmds
    }
    fn filter_saved_commands(
        &self,
        commands: HashMap<TerminalId, Vec<String>>,
        hook: &str,
        deadline: Instant,
    ) -> HashMap<TerminalId, Vec<String>> {
        let session_name = self.pty_backend.session_name();
        let mut hook = Some(hook);
        commands
            .into_iter()
            .map(|(terminal_id, command)| {
                let command = apply_post_command_hook(command, &mut hook, &session_name, deadline);
                (terminal_id, command)
            })
            .collect()
    }
    fn write_to_file(&mut self, buf: String, name: Option<String>) -> Result<()> {
        let err_context = || "failed to write to file".to_string();

        let mut f: File = match name {
            Some(x) => File::create(x).with_context(err_context)?,
            None => tempfile().with_context(err_context)?,
        };
        write!(f, "{}", buf).with_context(err_context)
    }
    fn write_private_file(&mut self, buf: String, path: &Path) -> Result<()> {
        yinz_bus::scrollback_dump::write_private_file(path, buf.as_bytes())
            .context("server backend could not write a private file")
    }
}

pub fn get_server_os_input() -> Result<ServerOsInputOutput, std::io::Error> {
    server_os_input_with_backend(PtyBackendImpl::new()?)
}

/// An absent argument samples stdin; explicit JSON null uses OS PTY defaults.
pub fn get_server_os_input_from_termios_arg(
    arg: Option<&str>,
) -> Result<ServerOsInputOutput, std::io::Error> {
    match arg {
        None => get_server_os_input(),
        Some(json) => {
            let snapshot = serde_json::from_str(json).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("invalid --server-termios: {e}"),
                )
            })?;
            get_server_os_input_with_termios(snapshot)
        },
    }
}

pub fn get_server_os_input_with_termios(
    termios: Option<yinz_runtime::termios::WireTermios>,
) -> Result<ServerOsInputOutput, std::io::Error> {
    server_os_input_with_backend(PtyBackendImpl::with_termios(
        termios
            .as_ref()
            .map(yinz_runtime::termios::WireTermios::to_termios),
    )?)
}

fn server_os_input_with_backend(
    pty_backend: PtyBackendImpl,
) -> Result<ServerOsInputOutput, std::io::Error> {
    Ok(ServerOsInputOutput {
        pty_backend,
        runtime: Arc::default(),
        detected_themes: Default::default(),
        client_senders: Arc::default(),
        live_writers: Arc::new(LiveWriters::default()),
        cached_resizes: Arc::new(Mutex::new(None)),
        #[cfg(feature = "native-update-test-support")]
        pty_resize_observer: Default::default(),
    })
}

/// The command to save: what the hook prints for it, or `command` itself when the hook fails or
/// prints it back.
///
/// At `deadline` the hook is taken out of `post_hook`, and the commands that are left stay as they
/// are.
fn apply_post_command_hook(
    command: Vec<String>,
    post_hook: &mut Option<&str>,
    session_name: &SessionName,
    deadline: Instant,
) -> Vec<String> {
    let Some(script) = *post_hook else {
        return command;
    };
    let original = command.join(" ");
    let filtered = match run_command_hook(&original, script, session_name, deadline) {
        Ok(Some(filtered)) => filtered,
        Ok(None) => {
            *post_hook = None;
            Err::<(), _>(anyhow!("it did not finish all commands in time"))
                .context("stop the post command discovery hook and save the rest unfiltered")
                .non_fatal();
            return command;
        },
        Err(error) => {
            Err::<(), _>(error)
                .context("run the post command discovery hook")
                .non_fatal();
            return command;
        },
    };
    // The hook sees one line of text. Only a command it rewrote has lost its argument boundaries.
    if filtered
        .split_ascii_whitespace()
        .eq(original.split_ascii_whitespace())
    {
        return command;
    }
    filtered
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect()
}

/// What the hook prints for `original_command`, or `None` if it was still running at `deadline` and
/// has been killed, along with everything in its process group. It does not start after that.
fn run_command_hook(
    original_command: &str,
    hook_script: &str,
    session_name: &SessionName,
    deadline: Instant,
) -> Result<Option<String>> {
    if Instant::now() >= deadline {
        return Ok(None);
    }
    // Files rather than pipes: nothing has to drain them while the hook runs, and a process it
    // leaves behind cannot hold them open past its exit.
    let mut stdout = tempfile().context("create the hook's output file")?;
    let mut stderr = tempfile().context("create the hook's error file")?;
    let mut hook = Command::new("sh")
        .arg("-c")
        .arg(hook_script)
        .env("RESURRECT_COMMAND", original_command)
        .envs(yinz_runtime::envs::child_session_env(session_name))
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().context("share the hook's output file")?)
        .stderr(stderr.try_clone().context("share the hook's error file")?)
        .process_group(0)
        .spawn()
        .context("start the hook")?;
    let status = loop {
        if let Some(status) = hook.try_wait().context("wait for the hook")? {
            break status;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // The shell has not been reaped, so its pid still names the group it leads.
            killpg(Pid::from_raw(hook.id() as i32), Signal::SIGKILL)
                .context("kill the hook's process group")
                .non_fatal();
            hook.wait().context("reap the hook")?;
            return Ok(None);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(2)));
    };
    let read = |file: &mut File| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        file.rewind().context("rewind the hook's output")?;
        file.read_to_end(&mut bytes)
            .context("read the hook's output")?;
        Ok(bytes)
    };
    if !status.success() {
        bail!(
            "the hook failed with {status}: {}",
            String::from_utf8_lossy(&read(&mut stderr)?)
        );
    }
    let filtered = String::from_utf8(read(&mut stdout)?).context("decode the hook's output")?;
    Ok(Some(filtered.trim().to_owned()))
}

#[cfg(test)]
#[path = "./unit/os_input_output_tests.rs"]
mod os_input_output_tests;
