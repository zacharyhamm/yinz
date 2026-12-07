//! The opt-in Linux clipboard publisher: a separate process that owns the window's desktop
//! selections, so offers are served from a process the window controls only through an
//! inherited private socket pair. The window maps decoded clipboard writes to `Write`
//! frames; nothing from panes, OSC content or the network can reach the channel.
//!
//! The publisher serves X11 ([`x11`]) or Wayland data-control ([`wayland`]) for exactly the
//! context the window was bound to (see [`super::clipboard_context`]). Outgoing transfers,
//! retained offers and its lifetime are bounded; it exits when its controller shuts it down
//! after an acknowledged `Idle`, when the control channel closes, or when a handoff is not
//! adopted in time.
use self::protocol::{Frame, FrameReader, Kind, Next, Outcome, FRAME_DEADLINE, OFFER_LIMIT};
use super::clipboard::ClipboardTarget;
use super::clipboard_context::DesktopContext;
use nix::{
    poll::{PollFd, PollFlags, PollTimeout},
    sys::{
        signal::{kill, Signal},
        wait::{waitpid, WaitPidFlag, WaitStatus},
    },
    unistd::Pid,
};
use std::{
    io::Read as _,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use yinz_runtime::errors::prelude::*;

#[cfg(feature = "attachment-test-support")]
pub(crate) mod fixture_clients;
pub(crate) mod protocol;
mod wayland;
mod x11;

pub const ARG: &str = "--native-clipboard-publisher";
/// Concurrent outgoing transfers; further requests are refused at once.
pub(crate) const MAX_TRANSFERS: usize = 16;
/// Absolute deadline of one outgoing transfer.
pub(crate) const TRANSFER_DEADLINE: Duration = Duration::from_secs(5);
/// How long a paste waits for the window's own earlier copies to be acknowledged.
pub(crate) const PASTE_SETTLE_DEADLINE: Duration = Duration::from_secs(2);
/// How long a publisher may take to exit after Shutdown before it is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
/// Address space of the publisher process: offers, transfers and the display connection.
const ADDRESS_SPACE: u64 = 256 << 20;

const TARGETS: [ClipboardTarget; 2] = [ClipboardTarget::Regular, ClipboardTarget::Primary];

fn index(target: ClipboardTarget) -> usize {
    protocol::target_byte(target) as usize
}

/// One desktop provider serving the publisher's offers. Every method returns promptly:
/// transfers progress from [`Server::service`] as their descriptors become ready.
pub(crate) trait Server {
    /// Process buffered display events, progress transfers, expire deadlines and flush.
    /// `ready` lists the descriptors poll reported since the last call.
    fn service(
        &mut self,
        ready: &[(RawFd, PollFlags)],
        now: Instant,
        lost: &mut Vec<ClipboardTarget>,
    ) -> Result<()>;
    /// The descriptors to poll and their events.
    fn descriptors(&self) -> Vec<(RawFd, PollFlags)>;
    /// Replace the offer for `target` once ownership is confirmed; a failed acquisition
    /// leaves the earlier offer as it was.
    fn offer(
        &mut self,
        target: ClipboardTarget,
        data: Arc<[u8]>,
        lost: &mut Vec<ClipboardTarget>,
    ) -> Outcome;
    fn release(&mut self, target: ClipboardTarget);
    /// The targets this publisher currently owns, as a mask.
    fn owned(&self) -> u8;
    fn transfers(&self) -> usize;
    fn next_deadline(&self) -> Option<Instant>;
    /// Release every selection before exiting.
    fn release_all(&mut self);
}

/// The publisher's control state machine around one server.
pub(crate) struct Publisher<S> {
    server: S,
    control: UnixStream,
    reader: FrameReader,
    /// The id of the last Write fully processed; 0 before any.
    last_id: u32,
    idle_sent: bool,
    /// Set while no controller is attached, until this deadline.
    handoff: Option<Instant>,
    /// A canceled partial frame left the channel unreadable; serve until it closes.
    desynced: bool,
}

enum Flow {
    Continue,
    Exit,
}

impl<S: Server> Publisher<S> {
    pub(crate) fn new(server: S, control: UnixStream) -> Result<Self> {
        control
            .set_nonblocking(true)
            .context("make clipboard control nonblocking")?;
        Ok(Self {
            server,
            control,
            reader: FrameReader::default(),
            last_id: 0,
            idle_sent: false,
            handoff: None,
            desynced: false,
        })
    }

    /// Serve until an exit rule applies, then release every selection.
    pub(crate) fn serve(mut self) -> Result<()> {
        let result = self.serve_until_exit();
        self.server.release_all();
        result
    }

    fn reply(&mut self, frame: Frame) -> Result<()> {
        protocol::write_frame(&mut self.control, &frame, Instant::now() + FRAME_DEADLINE)
    }

    fn idle(&self) -> bool {
        self.server.owned() == 0 && self.server.transfers() == 0
    }

    fn serve_until_exit(&mut self) -> Result<()> {
        let mut ready: Vec<(RawFd, PollFlags)> = Vec::new();
        loop {
            let mut lost = Vec::new();
            self.server
                .service(&ready, Instant::now(), &mut lost)
                .context("serve clipboard offers")?;
            for target in lost {
                self.reply(Frame::new(
                    Kind::Lost,
                    protocol::target_byte(target),
                    0,
                    vec![],
                ))?;
            }
            let now = Instant::now();
            if !self.desynced && self.reader.expired(now) {
                // A canceled write never touches the current offers.
                log::warn!("discarding a clipboard control frame that missed its deadline");
                self.reader.cancel();
                self.desynced = true;
            }
            match self.handoff {
                Some(deadline) if now >= deadline => return Ok(()),
                Some(_) if self.idle() => return Ok(()),
                Some(_) => {},
                None => {
                    // While a controller is attached the publisher never exits on its own:
                    // it reports Idle and waits for an acknowledging Shutdown.
                    if !self.desynced && !self.idle_sent && self.idle() {
                        self.reply(Frame::new(Kind::Idle, 0, self.last_id, vec![]))?;
                        self.idle_sent = true;
                    }
                },
            }
            let deadline = [
                (!self.desynced).then(|| self.reader.deadline()).flatten(),
                self.handoff,
                self.server.next_deadline(),
            ]
            .into_iter()
            .flatten()
            .min();
            let descriptors = self.server.descriptors();
            let control_fd = self.control.as_raw_fd();
            let polled = poll_descriptors(
                std::iter::once((control_fd, PollFlags::POLLIN))
                    .chain(descriptors.iter().copied())
                    .collect(),
                deadline,
            )?;
            let control_ready = polled
                .iter()
                .any(|(fd, events)| *fd == control_fd && !events.is_empty());
            ready = polled
                .into_iter()
                .filter(|(fd, events)| *fd != control_fd && !events.is_empty())
                .collect();
            if control_ready && let Flow::Exit = self.read_control()? {
                return Ok(());
            }
        }
    }

    fn read_control(&mut self) -> Result<Flow> {
        if self.desynced {
            let mut discard = [0u8; 64 * 1024];
            loop {
                match self.control.read(&mut discard) {
                    Ok(0) => return Ok(Flow::Exit),
                    Ok(_) => {},
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {},
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        return Ok(Flow::Continue)
                    },
                    Err(_) => return Ok(Flow::Exit),
                }
            }
        }
        loop {
            match self.reader.poll(&mut self.control, Instant::now())? {
                Next::Frame(frame) => {
                    if let Flow::Exit = self.handle(frame)? {
                        return Ok(Flow::Exit);
                    }
                },
                Next::Partial => return Ok(Flow::Continue),
                // Control EOF: a partial frame is canceled and everything is released.
                Next::Closed => return Ok(Flow::Exit),
            }
        }
    }

    fn handle(&mut self, frame: Frame) -> Result<Flow> {
        match frame.kind {
            Kind::Write => {
                let mut lost = Vec::new();
                let outcome = match protocol::decode_target(frame.target) {
                    Some(target) => self.server.offer(target, frame.payload.into(), &mut lost),
                    None => Outcome::Failed,
                };
                for target in lost {
                    self.reply(Frame::new(
                        Kind::Lost,
                        protocol::target_byte(target),
                        0,
                        vec![],
                    ))?;
                }
                self.last_id = frame.id;
                self.idle_sent = false;
                self.reply(Frame::new(
                    Kind::Written,
                    frame.target,
                    frame.id,
                    vec![outcome as u8],
                ))?;
            },
            Kind::Settle => {
                let owned = self.server.owned();
                self.reply(Frame::new(Kind::Settled, 0, frame.id, vec![owned]))?;
            },
            Kind::Handoff => {
                self.handoff = Some(Instant::now() + Duration::from_millis(frame.id.into()));
            },
            Kind::Adopt => {
                self.handoff = None;
                self.idle_sent = false;
                // The adopting controller numbers its writes from 1: a later Idle names only
                // writes it sent.
                self.last_id = 0;
                self.reply(ready_frame())?;
            },
            Kind::Release => {
                if let Some(target) = protocol::decode_target(frame.target) {
                    self.server.release(target);
                }
            },
            Kind::Shutdown => return Ok(Flow::Exit),
            other => log::warn!("ignoring unexpected clipboard control frame {other:?}"),
        }
        Ok(Flow::Continue)
    }
}

fn ready_frame() -> Frame {
    Frame::new(
        Kind::Ready,
        0,
        std::process::id(),
        protocol::PROTOCOL.to_be_bytes().to_vec(),
    )
}

/// Poll `descriptors` until one is ready or `deadline` passes; returns the reported events.
pub(crate) fn poll_descriptors(
    descriptors: Vec<(RawFd, PollFlags)>,
    deadline: Option<Instant>,
) -> Result<Vec<(RawFd, PollFlags)>> {
    let timeout = match deadline {
        None => PollTimeout::NONE,
        Some(deadline) => {
            let remaining = deadline.saturating_duration_since(Instant::now());
            // Round up so a deadline is never polled as a busy loop of zero timeouts.
            PollTimeout::try_from(remaining + Duration::from_micros(999))
                .unwrap_or(PollTimeout::MAX)
        },
    };
    // SAFETY: every descriptor is owned by the caller and stays open across this call.
    let borrowed: Vec<BorrowedFd<'_>> = descriptors
        .iter()
        .map(|(fd, _)| unsafe { BorrowedFd::borrow_raw(*fd) })
        .collect();
    let mut fds: Vec<PollFd<'_>> = borrowed
        .iter()
        .zip(&descriptors)
        .map(|(fd, (_, events))| PollFd::new(*fd, *events))
        .collect();
    match nix::poll::poll(&mut fds, timeout) {
        Ok(_) | Err(nix::errno::Errno::EINTR) => {},
        Err(error) => return Err(error).context("wait on clipboard publisher descriptors"),
    }
    Ok(descriptors
        .iter()
        .zip(&fds)
        .map(|((fd, _), polled)| (*fd, polled.revents().unwrap_or(PollFlags::empty())))
        .collect())
}

/// The publisher process: `--native-clipboard-publisher` with one end of a socket pair as
/// stdin and the window's display pinned in its environment.
pub fn run() -> Result<()> {
    let fd = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .context("open private clipboard control descriptor")?;
    let mut control = UnixStream::from(fd);
    control
        .peer_addr()
        .context("clipboard publisher requires a connected private Unix socket")?;
    nix::sys::resource::setrlimit(
        nix::sys::resource::Resource::RLIMIT_AS,
        ADDRESS_SPACE,
        ADDRESS_SPACE,
    )
    .context("bound clipboard publisher memory")?;
    control
        .set_nonblocking(true)
        .context("make clipboard control nonblocking")?;
    let mut reader = FrameReader::default();
    let hello = protocol::read_frame(&mut control, &mut reader, Instant::now() + FRAME_DEADLINE)?;
    anyhow::ensure!(
        hello.kind == Kind::Hello,
        "clipboard publisher expected Hello"
    );
    let context: DesktopContext =
        serde_json::from_slice(&hello.payload).context("decode clipboard publisher context")?;
    let refuse = |control: &mut UnixStream, error: anyhow::Error| -> Result<()> {
        let reason = format!("{error:#}").into_bytes();
        let _ = protocol::write_frame(
            control,
            &Frame::new(Kind::Refused, 0, 0, reason),
            Instant::now() + FRAME_DEADLINE,
        );
        Err(error)
    };
    if let Err(error) = pinned_environment(&context) {
        return refuse(&mut control, error);
    }
    match context {
        DesktopContext::X11 { .. } => match x11::X11Server::connect() {
            Ok(server) => serve(server, control),
            Err(error) => refuse(&mut control, error),
        },
        DesktopContext::Wayland { seat, primary, .. } => {
            match wayland::WaylandServer::connect(&seat, primary) {
                Ok(server) => serve(server, control),
                Err(error) => refuse(&mut control, error),
            }
        },
    }
}

fn serve(server: impl Server, mut control: UnixStream) -> Result<()> {
    protocol::write_frame(
        &mut control,
        &ready_frame(),
        Instant::now() + FRAME_DEADLINE,
    )?;
    Publisher::new(server, control)?.serve()
}

/// The controller pins exactly the display it was bound to; anything else is refused.
fn pinned_environment(context: &DesktopContext) -> Result<()> {
    anyhow::ensure!(
        std::env::var_os("WAYLAND_SOCKET").is_none(),
        "the clipboard publisher must not inherit a Wayland connection"
    );
    match context {
        DesktopContext::X11 { display } => anyhow::ensure!(
            std::env::var_os("DISPLAY").as_deref() == Some(std::ffi::OsStr::new(display))
                && std::env::var_os("WAYLAND_DISPLAY").is_none(),
            "the clipboard publisher's X11 display is not the pinned one"
        ),
        DesktopContext::Wayland { socket, .. } => anyhow::ensure!(
            std::env::var_os("WAYLAND_DISPLAY").as_deref() == Some(socket.as_os_str())
                && socket.is_absolute()
                && std::env::var_os("DISPLAY").is_none(),
            "the clipboard publisher's Wayland socket is not the pinned one"
        ),
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Controller

/// What a whole-handle settle found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SettleOutcome {
    /// Every write was acknowledged; the publisher owns these targets.
    Settled { owned: Vec<ClipboardTarget> },
    /// These targets still had unacknowledged writes at the deadline.
    TimedOut { pending: Vec<ClipboardTarget> },
    /// The controller has stopped.
    Unavailable,
}

/// A publisher that keeps serving without a controller until it is adopted or its
/// handoff deadline passes. Passing the descriptor across exec belongs to #333.
#[derive(Debug)]
pub(crate) struct PublisherHandoff {
    pub control: OwnedFd,
    pub pid: u32,
}

#[derive(Default)]
enum Stop {
    #[default]
    Running,
    Shutdown,
    Detach(Duration),
}

#[derive(Default)]
struct State {
    /// The newest write per target not yet sent; a newer one replaces it.
    pending: [Option<(u64, Arc<[u8]>)>; 2],
    submitted: [u64; 2],
    acknowledged: [u64; 2],
    owned: u8,
    /// A settle roundtrip: requested, then answered with the owned mask.
    settle_requested: bool,
    settle_reply: Option<u8>,
    stop: Stop,
    handoff: Option<PublisherHandoff>,
    worker_gone: bool,
    pid: Option<u32>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn acknowledge(&self, target: ClipboardTarget, generation: u64) {
        let mut state = self.lock();
        let slot = &mut state.acknowledged[index(target)];
        *slot = (*slot).max(generation);
        self.changed.notify_all();
    }

    /// Wait until `predicate` holds or `deadline` passes; returns whether it held.
    fn wait_until(&self, deadline: Instant, predicate: impl Fn(&State) -> bool) -> bool {
        let mut state = self.lock();
        loop {
            if predicate(&state) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }
}

/// What a paste waits for: every write the window made to `target` before the paste.
#[derive(Clone)]
pub(crate) struct WriteWaiter {
    shared: Arc<Shared>,
    target: ClipboardTarget,
    generation: u64,
}

impl WriteWaiter {
    /// Whether those writes were acknowledged before `deadline`.
    pub(crate) fn wait(&self, deadline: Instant) -> bool {
        let target = index(self.target);
        self.shared.wait_until(deadline, |state| {
            state.acknowledged[target] >= self.generation
        })
    }
}

/// The window's controller for one publisher process, spawned lazily on the first write and
/// again after an acknowledged Idle shut the previous one down.
pub(crate) struct PublisherHandle {
    shared: Arc<Shared>,
    wake: UnixStream,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl PublisherHandle {
    pub(crate) fn new(executable: PathBuf, context: DesktopContext) -> Result<Self> {
        Self::start(Worker::new(
            Launcher::Executable(executable),
            context,
            None,
        )?)
    }

    /// A controller whose publishers are scripted threads on the returned channels.
    #[cfg(test)]
    pub(crate) fn scripted(
        context: DesktopContext,
        launch: impl Fn() -> UnixStream + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::start(Worker::new(
            Launcher::Scripted(Arc::new(launch)),
            context,
            None,
        )?)
    }

    #[cfg(test)]
    pub(crate) fn adopt_scripted(
        context: DesktopContext,
        handoff: PublisherHandoff,
    ) -> Result<Self> {
        let launch =
            Launcher::Scripted(Arc::new(|| panic!("an adopted controller must not spawn")));
        Self::start(Worker::new(launch, context, Some(handoff))?)
    }

    fn start(worker: Worker) -> Result<Self> {
        let shared = worker.shared.clone();
        let wake = worker
            .wake_sender
            .try_clone()
            .context("clone publisher wake")?;
        let thread = std::thread::Builder::new()
            .name("native-clipboard-publish".into())
            .spawn(move || worker.run())
            .context("start the clipboard publisher controller")?;
        Ok(Self {
            shared,
            wake,
            worker: Some(thread),
        })
    }

    fn wake(&self) {
        use std::io::Write as _;
        // A full wake pipe already holds a wake.
        let _ = (&self.wake).write(&[1]);
    }

    /// Queue `text` for `target` without blocking. Copies above [`OFFER_LIMIT`] are refused
    /// and the earlier offer stays.
    pub(crate) fn submit(&self, target: ClipboardTarget, text: &str) {
        if text.len() > OFFER_LIMIT {
            report!(
                "the copied text ({} bytes) exceeds the {} byte clipboard limit; the clipboard \
                 keeps its earlier contents",
                text.len(),
                OFFER_LIMIT
            );
            return;
        }
        {
            let mut state = self.shared.lock();
            let slot = index(target);
            state.submitted[slot] += 1;
            let generation = state.submitted[slot];
            state.pending[slot] = Some((generation, Arc::from(text.as_bytes())));
        }
        self.wake();
    }

    /// The waiter for every write submitted to `target` so far.
    pub(crate) fn waiter(&self, target: ClipboardTarget) -> WriteWaiter {
        WriteWaiter {
            shared: self.shared.clone(),
            target,
            generation: self.shared.lock().submitted[index(target)],
        }
    }

    /// The running publisher's process id.
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "observed by the publisher fixtures")
    )]
    pub(crate) fn pid(&self) -> Option<u32> {
        self.shared.lock().pid
    }

    /// Wait for every submitted write, then confirm the owned targets with the publisher.
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "settle seam for the #333 restart coordinator")
    )]
    pub(crate) fn settle(&self, deadline: Instant) -> SettleOutcome {
        let settled = self.shared.wait_until(deadline, |state| {
            state.worker_gone || state.acknowledged == state.submitted
        });
        if !settled {
            let state = self.shared.lock();
            return SettleOutcome::TimedOut {
                pending: TARGETS
                    .into_iter()
                    .filter(|target| {
                        state.acknowledged[index(*target)] < state.submitted[index(*target)]
                    })
                    .collect(),
            };
        }
        {
            let mut state = self.shared.lock();
            if state.worker_gone {
                return SettleOutcome::Unavailable;
            }
            state.settle_reply = None;
            state.settle_requested = true;
        }
        self.wake();
        if !self.shared.wait_until(deadline, |state| {
            state.worker_gone || state.settle_reply.is_some()
        }) {
            return SettleOutcome::TimedOut { pending: vec![] };
        }
        let mut state = self.shared.lock();
        match state.settle_reply.take() {
            Some(owned) => SettleOutcome::Settled {
                owned: protocol::targets(owned),
            },
            None => SettleOutcome::Unavailable,
        }
    }

    /// Settle, then leave the publisher serving without a controller. It must be adopted
    /// within `deadline`, or it releases its offers and exits.
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "handoff seam for the #333 restart coordinator")
    )]
    pub(crate) fn detach_for_handoff(mut self, deadline: Duration) -> Result<PublisherHandoff> {
        match self.settle(Instant::now() + PASTE_SETTLE_DEADLINE) {
            SettleOutcome::Settled { .. } => {},
            other => bail!("the clipboard publisher did not settle before handoff: {other:?}"),
        }
        self.shared.lock().stop = Stop::Detach(deadline);
        self.wake();
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| anyhow!("clipboard publisher controller panicked"))?;
        }
        self.shared
            .lock()
            .handoff
            .take()
            .context("no clipboard publisher was running to hand off")
    }

    /// Take over a publisher another controller handed off. Unit tests adopt through
    /// `adopt_scripted`; the graphical fixtures use this.
    #[cfg_attr(
        not(feature = "attachment-test-support"),
        expect(dead_code, reason = "handoff seam for the #333 restart coordinator")
    )]
    pub(crate) fn adopt(
        executable: PathBuf,
        context: DesktopContext,
        handoff: PublisherHandoff,
    ) -> Result<Self> {
        Self::start(Worker::new(
            Launcher::Executable(executable),
            context,
            Some(handoff),
        )?)
    }
}

impl Drop for PublisherHandle {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.shared.lock().stop = Stop::Shutdown;
            self.wake();
            let _ = worker.join();
        }
    }
}

/// A running publisher as its controller sees it.
struct Running {
    /// None only for a scripted test publisher, which has no process to reap.
    pid: Option<Pid>,
    control: UnixStream,
    reader: FrameReader,
    /// Sent writes awaiting Written: frame id, target and generation.
    in_flight: Vec<(u32, ClipboardTarget, u64)>,
    last_sent: u32,
    idle: Option<u32>,
    settle_sent: bool,
}

impl Running {
    /// The publisher reported Idle for the last write sent, and every sent write is answered.
    fn idle_after_last_write(&self) -> bool {
        self.idle == Some(self.last_sent) && self.in_flight.is_empty()
    }
}

/// How the controller starts a publisher.
enum Launcher {
    Executable(PathBuf),
    /// A scripted publisher on the other end of the returned channel.
    #[cfg(test)]
    Scripted(Arc<dyn Fn() -> UnixStream + Send + Sync>),
}

struct Worker {
    launcher: Launcher,
    context: DesktopContext,
    shared: Arc<Shared>,
    wake_sender: UnixStream,
    wake_receiver: UnixStream,
    running: Option<Running>,
    next_id: u32,
}

impl Worker {
    fn new(
        launcher: Launcher,
        context: DesktopContext,
        handoff: Option<PublisherHandoff>,
    ) -> Result<Self> {
        let (wake_sender, wake_receiver) =
            UnixStream::pair().context("create clipboard publisher wake")?;
        wake_sender
            .set_nonblocking(true)
            .context("make publisher wake nonblocking")?;
        wake_receiver
            .set_nonblocking(true)
            .context("make publisher wake nonblocking")?;
        let mut worker = Self {
            launcher,
            context,
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
            }),
            wake_sender,
            wake_receiver,
            running: None,
            next_id: 1,
        };
        if let Some(handoff) = handoff {
            worker.adopt(handoff)?;
        }
        Ok(worker)
    }

    fn adopt(&mut self, handoff: PublisherHandoff) -> Result<()> {
        let mut control = UnixStream::from(handoff.control);
        control
            .set_nonblocking(true)
            .context("make clipboard control nonblocking")?;
        // A scripted test publisher hands off pid 0, which has no process to reap.
        let pid = (handoff.pid != 0).then(|| Pid::from_raw(handoff.pid as i32));
        let until = Instant::now() + FRAME_DEADLINE;
        let result = (|| {
            protocol::write_frame(&mut control, &Frame::new(Kind::Adopt, 0, 0, vec![]), until)?;
            let mut reader = FrameReader::default();
            loop {
                let frame = protocol::read_frame(&mut control, &mut reader, until)?;
                // Lost and Idle replies may have queued while no controller was attached.
                if frame.kind == Kind::Ready {
                    anyhow::ensure!(
                        frame.id == handoff.pid,
                        "the adopted clipboard publisher reported another process"
                    );
                    return Ok(reader);
                }
            }
        })();
        match result {
            Ok(reader) => {
                self.shared.lock().pid = Some(handoff.pid);
                self.running = Some(Running {
                    pid,
                    control,
                    reader,
                    in_flight: Vec::new(),
                    last_sent: 0,
                    idle: None,
                    settle_sent: false,
                });
                Ok(())
            },
            Err(error) => {
                reap(pid, Duration::ZERO);
                Err(error.context("adopt the clipboard publisher"))
            },
        }
    }

    fn launch(&self) -> Result<(UnixStream, Option<Pid>)> {
        #[cfg_attr(
            not(test),
            expect(
                clippy::infallible_destructuring_match,
                reason = "the scripted launcher exists only in unit tests"
            )
        )]
        let executable = match &self.launcher {
            Launcher::Executable(executable) => executable,
            #[cfg(test)]
            Launcher::Scripted(launch) => return Ok((launch(), None)),
        };
        let (control, peer) = UnixStream::pair().context("create clipboard publisher channel")?;
        let mut command = Command::new(executable);
        command
            .arg(ARG)
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_remove("WAYLAND_SOCKET");
        match &self.context {
            DesktopContext::X11 { display } => {
                command
                    .env("DISPLAY", display)
                    .env_remove("WAYLAND_DISPLAY");
            },
            DesktopContext::Wayland { socket, .. } => {
                command.env("WAYLAND_DISPLAY", socket).env_remove("DISPLAY");
            },
        }
        // Its own session: signals aimed at the launcher's process group do not reach it.
        // SAFETY: setsid is async-signal-safe and touches only the forked child.
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid()
                    .map(drop)
                    .map_err(std::io::Error::from)
            });
        }
        let child = command.spawn().context("start the clipboard publisher")?;
        let pid = Pid::from_raw(child.id() as i32);
        // The controller reaps by pid, as an adopting controller must.
        drop(child);
        Ok((control, Some(pid)))
    }

    fn spawn(&mut self) -> Result<()> {
        let (mut control, pid) = self.launch()?;
        let until = Instant::now() + FRAME_DEADLINE;
        let started = (|| -> Result<FrameReader> {
            control
                .set_nonblocking(true)
                .context("make clipboard control nonblocking")?;
            protocol::write_frame(&mut control, &protocol::hello(&self.context)?, until)?;
            let mut reader = FrameReader::default();
            let frame = protocol::read_frame(&mut control, &mut reader, until)?;
            match frame.kind {
                Kind::Ready if protocol::payload_u32(&frame) == Some(protocol::PROTOCOL) => {
                    Ok(reader)
                },
                Kind::Refused => bail!(
                    "the clipboard publisher refused its context: {}",
                    String::from_utf8_lossy(&frame.payload)
                ),
                other => bail!("unexpected clipboard publisher reply {other:?}"),
            }
        })();
        match started {
            Ok(reader) => {
                self.shared.lock().pid = pid.map(|pid| pid.as_raw() as u32);
                self.running = Some(Running {
                    pid,
                    control,
                    reader,
                    in_flight: Vec::new(),
                    last_sent: 0,
                    idle: None,
                    settle_sent: false,
                });
                Ok(())
            },
            Err(error) => {
                drop(control);
                reap(pid, SHUTDOWN_GRACE);
                Err(error)
            },
        }
    }

    /// The publisher is gone: every write it had not answered failed.
    fn lost_publisher(&mut self, why: &str) {
        let Some(running) = self.running.take() else {
            return;
        };
        reap(running.pid, SHUTDOWN_GRACE);
        let failed = !running.in_flight.is_empty();
        for (_, target, generation) in running.in_flight {
            self.shared.acknowledge(target, generation);
        }
        let mut state = self.shared.lock();
        let owned = state.owned != 0;
        state.owned = 0;
        state.pid = None;
        if state.settle_requested {
            state.settle_requested = false;
            state.settle_reply = Some(0);
        }
        self.shared.changed.notify_all();
        drop(state);
        if failed || owned {
            report!(
                "the clipboard publisher stopped ({}); its clipboard offers are gone",
                why
            );
        }
    }

    fn send_write(&mut self, target: ClipboardTarget, generation: u64, data: Arc<[u8]>) {
        if self.running.is_none()
            && let Err(error) = self.spawn()
        {
            report!("could not start the clipboard publisher: {:#}", error);
            self.shared.acknowledge(target, generation);
            return;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let Some(running) = self.running.as_mut() else {
            return;
        };
        let header =
            protocol::encode_header(Kind::Write, protocol::target_byte(target), id, data.len());
        let sent = protocol::write_parts(
            &mut running.control,
            &[&header, &data],
            Instant::now() + FRAME_DEADLINE,
        );
        // A write the publisher saw is answered; an unfinished one is canceled there.
        running.in_flight.push((id, target, generation));
        running.last_sent = id;
        running.idle = None;
        if let Err(error) = sent {
            self.lost_publisher(&format!("{error:#}"));
        }
    }

    fn handle_reply(&mut self, frame: Frame) {
        let Some(running) = self.running.as_mut() else {
            return;
        };
        match frame.kind {
            Kind::Written => {
                let Some(position) = running
                    .in_flight
                    .iter()
                    .position(|(id, ..)| *id == frame.id)
                else {
                    return;
                };
                let (_, target, generation) = running.in_flight.remove(position);
                // A valid Idle for this write follows its Written; one received before it is
                // stale, such as a publisher's Idle naming an earlier controller's write.
                running.idle = None;
                let outcome = Outcome::decode(frame.payload.first().copied().unwrap_or(2));
                {
                    let mut state = self.shared.lock();
                    if outcome == Outcome::Owned {
                        state.owned |= protocol::mask([target]);
                    }
                }
                self.shared.acknowledge(target, generation);
                match outcome {
                    Outcome::Owned => {},
                    Outcome::Unsupported => report!(
                        "this desktop has no {:?} selection; the copy was not published",
                        target
                    ),
                    Outcome::Failed => report!(
                        "the clipboard publisher could not take the {:?} selection; it keeps \
                         its earlier offer",
                        target
                    ),
                }
            },
            Kind::Lost => {
                if let Some(target) = protocol::decode_target(frame.target) {
                    self.shared.lock().owned &= !protocol::mask([target]);
                    log::info!("another application took the {target:?} selection");
                }
            },
            Kind::Settled => {
                running.settle_sent = false;
                let mut state = self.shared.lock();
                state.settle_requested = false;
                state.settle_reply = Some(frame.payload.first().copied().unwrap_or(0));
                self.shared.changed.notify_all();
            },
            Kind::Idle => running.idle = Some(frame.id),
            other => log::warn!("ignoring unexpected clipboard publisher reply {other:?}"),
        }
    }

    fn read_replies(&mut self) {
        loop {
            let Some(running) = self.running.as_mut() else {
                return;
            };
            match running.reader.poll(&mut running.control, Instant::now()) {
                Ok(Next::Frame(frame)) => self.handle_reply(frame),
                Ok(Next::Partial) => return,
                Ok(Next::Closed) => return self.lost_publisher("its channel closed"),
                Err(error) => return self.lost_publisher(&format!("{error:#}")),
            }
        }
    }

    fn shutdown(&mut self) {
        if let Some(mut running) = self.running.take() {
            let _ = protocol::write_frame(
                &mut running.control,
                &Frame::new(Kind::Shutdown, 0, 0, vec![]),
                Instant::now() + SHUTDOWN_GRACE,
            );
            let in_flight = std::mem::take(&mut running.in_flight);
            drop(running.control);
            reap(running.pid, SHUTDOWN_GRACE);
            for (_, target, generation) in in_flight {
                self.shared.acknowledge(target, generation);
            }
        }
        let mut state = self.shared.lock();
        state.pid = None;
        state.owned = 0;
    }

    fn run(mut self) {
        loop {
            let (writes, settle, stop) = {
                let mut state = self.shared.lock();
                let writes: Vec<_> = TARGETS
                    .into_iter()
                    .filter_map(|target| {
                        state.pending[index(target)]
                            .take()
                            .map(|(generation, data)| (target, generation, data))
                    })
                    .collect();
                let stop = std::mem::take(&mut state.stop);
                (writes, state.settle_requested, stop)
            };
            match stop {
                Stop::Running => {},
                Stop::Shutdown => {
                    self.shutdown();
                    break;
                },
                Stop::Detach(deadline) => {
                    self.detach(deadline);
                    break;
                },
            }
            for (target, generation, data) in writes {
                self.send_write(target, generation, data);
            }
            if settle {
                match self.running.as_mut() {
                    None => {
                        let mut state = self.shared.lock();
                        state.settle_requested = false;
                        state.settle_reply = Some(0);
                        self.shared.changed.notify_all();
                    },
                    Some(running) if !running.settle_sent => {
                        running.settle_sent = true;
                        if let Err(error) = protocol::write_frame(
                            &mut running.control,
                            &Frame::new(Kind::Settle, 0, 0, vec![]),
                            Instant::now() + FRAME_DEADLINE,
                        ) {
                            self.lost_publisher(&format!("{error:#}"));
                        }
                    },
                    Some(_) => {},
                }
            }
            // Shut down only for an Idle that names the last write sent while nothing is
            // queued: a stale Idle is ignored and the newer write is served.
            let idle = self
                .running
                .as_ref()
                .is_some_and(Running::idle_after_last_write);
            if idle {
                let queued = {
                    let state = self.shared.lock();
                    state.pending.iter().any(Option::is_some) || state.settle_requested
                };
                if !queued {
                    self.shutdown();
                    continue;
                }
            }
            let wake = self.wake_receiver.as_raw_fd();
            let mut descriptors = vec![(wake, PollFlags::POLLIN)];
            if let Some(running) = &self.running {
                descriptors.push((running.control.as_raw_fd(), PollFlags::POLLIN));
            }
            let Ok(ready) = poll_descriptors(descriptors, None) else {
                break;
            };
            for (fd, events) in ready {
                if events.is_empty() {
                    continue;
                }
                if fd == wake {
                    let mut drain = [0u8; 64];
                    while matches!((&self.wake_receiver).read(&mut drain), Ok(count) if count > 0) {
                    }
                } else {
                    self.read_replies();
                }
            }
        }
        let mut state = self.shared.lock();
        state.worker_gone = true;
        self.shared.changed.notify_all();
    }

    fn detach(&mut self, deadline: Duration) {
        let Some(mut running) = self.running.take() else {
            return;
        };
        let millis = u32::try_from(deadline.as_millis()).unwrap_or(u32::MAX);
        if let Err(error) = protocol::write_frame(
            &mut running.control,
            &Frame::new(Kind::Handoff, 0, millis, vec![]),
            Instant::now() + FRAME_DEADLINE,
        ) {
            report!("could not hand off the clipboard publisher: {:#}", error);
            drop(running.control);
            reap(running.pid, SHUTDOWN_GRACE);
            return;
        }
        let mut state = self.shared.lock();
        state.pid = None;
        state.handoff = Some(PublisherHandoff {
            control: running.control.into(),
            pid: running.pid.map_or(0, |pid| pid.as_raw() as u32),
        });
    }
}

/// Wait up to `grace` for `pid` to exit, then kill it; always reaps it.
fn reap(pid: Option<Pid>, grace: Duration) {
    let Some(pid) = pid else {
        return;
    };
    let deadline = Instant::now() + grace;
    loop {
        match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) => {
                if Instant::now() >= deadline {
                    let _ = kill(pid, Signal::SIGKILL);
                    let _ = waitpid(pid, None);
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            },
            Err(nix::errno::Errno::EINTR) => {},
            // Exited (or already reaped).
            _ => return,
        }
    }
}

/// The executable that serves a window's publisher: the running image.
pub(crate) fn running_image() -> PathBuf {
    Path::new("/proc/self/exe").to_owned()
}

#[cfg(test)]
#[path = "unit/clipboard_publisher_tests.rs"]
mod tests;
