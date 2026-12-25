//! The opt-in Linux clipboard publisher: a separate process that owns the window's desktop
//! selections, so offers are served from a process the window controls only through an
//! inherited private socket pair. The window maps decoded clipboard writes to `Write`
//! frames; nothing from panes, OSC content or the network can reach the channel.
//!
//! The publisher serves X11 ([`x11`]) or Wayland data-control ([`wayland`]) for exactly the
//! context the window was bound to (see [`super::clipboard_context`]). Outgoing transfers,
//! retained offers and its lifetime are bounded; it exits when its controller shuts it down
//! after an acknowledged `Idle`, or when the control channel closes.
//!
//! Across a native executable replacement or rollback the same publisher changes controller
//! through one operation-bound lease ([`lease`], #333): the source prepares and releases it,
//! and a claimant for #361's current attempt claims and activates it. An unadopted lease
//! retires the orphan at its single grace deadline.
use self::lease::{
    ClaimRequest, ClaimedReply, DesktopIdentity, Endpoint, LeaseState, LeaseStatus, PrepareRequest,
    ProcessIdentity, PublisherLease, Refusal, ReleaseRequest, StatusRequest,
};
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
    collections::VecDeque,
    io::Read as _,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use yinz_client::update::resume::{AttemptTicket, AttemptWatch};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::ClientId;

#[cfg(feature = "attachment-test-support")]
pub(crate) mod fixture_clients;
pub mod lease;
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
    /// Start a barrier behind every request made so far and return its token. The barrier
    /// completes once the display server has processed those requests.
    fn sync(&mut self) -> Result<u64>;
    /// The newest completed barrier token.
    fn synced(&self) -> u64;
    /// The display server process, from `SO_PEERCRED` on the serving connection, or `None`
    /// when the connection cannot name one (TCP, another pid namespace).
    fn display_server(&self) -> Option<ProcessIdentity>;
    /// Release every selection before exiting.
    fn release_all(&mut self);
    /// Stop serving new requests without clearing any selection: an owner that took a
    /// selection, even at the retained offer's timestamp, keeps it. Accepted transfers keep
    /// their deadlines.
    fn retire_orphan(&mut self);
}

/// The display server behind a connected display socket, or `None` when it cannot be named.
pub(crate) fn display_server_of(fd: BorrowedFd<'_>) -> Option<ProcessIdentity> {
    use super::clipboard_context::{peer_of, Peer};
    match peer_of(fd).ok()? {
        Peer::Path(_) | Peer::Abstract(_) => {},
        Peer::Unnamed | Peer::Network => return None,
    }
    let (_, pid) = lease::peer_credentials(fd).ok()?;
    ProcessIdentity::of(pid).ok()
}

/// The publisher's control state machine around one server.
pub(crate) struct Publisher<S> {
    server: S,
    context: DesktopContext,
    /// The controller's channel; `None` while a released lease awaits its claimant.
    control: Option<UnixStream>,
    reader: FrameReader,
    /// The id of the last Write fully processed; 0 before any.
    last_id: u32,
    idle_sent: bool,
    /// A canceled partial frame left the channel unreadable; serve until it closes.
    desynced: bool,
    /// Barrier tokens of Settle requests not yet answered, oldest first.
    settles: VecDeque<u64>,
    lease: Option<Served>,
    /// The orphan was retired: serve accepted transfers, then exit without releasing.
    retired: bool,
}

/// The publisher's side of a lease.
struct Served {
    lease: PublisherLease,
    /// Closed (and removed) at expiry in Active, and with the lease.
    endpoint: Option<Endpoint>,
    phase: Phase,
    /// The single grace deadline, from ReleaseForExec; never restarted.
    deadline: Option<Instant>,
    watch: Option<AttemptWatch>,
    pending: Vec<Pending>,
}

enum Phase {
    Prepared,
    Released,
    Provisional(Claimant),
    Active(AttemptTicket),
}

struct Claimant {
    stream: UnixStream,
    reader: FrameReader,
    ticket: AttemptTicket,
}

/// An endpoint connection awaiting its first frame.
struct Pending {
    stream: UnixStream,
    reader: FrameReader,
    deadline: Instant,
}

enum Flow {
    Continue,
    Exit,
}

/// How the serve loop ended.
enum Exit {
    /// Release every selection, as for an ordinary exit.
    Release,
    /// The orphan was already retired; release nothing.
    Retired,
}

impl Served {
    fn state(&self, now: Instant) -> LeaseStatus {
        LeaseStatus {
            state: match &self.phase {
                Phase::Prepared => LeaseState::Prepared,
                Phase::Released => LeaseState::Released,
                Phase::Provisional(claimant) => LeaseState::Provisional(claimant.ticket.clone()),
                Phase::Active(ticket) => LeaseState::Active(ticket.clone()),
            },
            remaining_ms: self.deadline.map(|deadline| {
                u64::try_from(deadline.saturating_duration_since(now).as_millis())
                    .unwrap_or(u64::MAX)
            }),
        }
    }

    /// The deadline the serve loop must wake for: the grace deadline while it can still
    /// retire the orphan or close the endpoint.
    fn wake_deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::Released | Phase::Provisional(_) => self.deadline,
            Phase::Active(_) if self.endpoint.is_some() => self.deadline,
            Phase::Active(_) | Phase::Prepared => None,
        }
    }
}

/// Write one small reply to an endpoint stream; a peer that does not read loses it.
fn answer(stream: &mut UnixStream, frame: &Frame) {
    if let Err(error) = protocol::write_frame(stream, frame, Instant::now() + FRAME_DEADLINE) {
        log::warn!("could not answer a clipboard lease request: {error:#}");
    }
}

impl<S: Server> Publisher<S> {
    pub(crate) fn new(server: S, control: UnixStream, context: DesktopContext) -> Result<Self> {
        control
            .set_nonblocking(true)
            .context("make clipboard control nonblocking")?;
        Ok(Self {
            server,
            context,
            control: Some(control),
            reader: FrameReader::default(),
            last_id: 0,
            idle_sent: false,
            desynced: false,
            settles: VecDeque::new(),
            lease: None,
            retired: false,
        })
    }

    /// Serve until an exit rule applies, then release every selection unless the orphan was
    /// retired. A lease endpoint is removed on every exit.
    pub(crate) fn serve(mut self) -> Result<()> {
        let result = self.serve_until_exit();
        self.lease = None;
        match result {
            Ok(Exit::Retired) => Ok(()),
            Ok(Exit::Release) => {
                self.server.release_all();
                Ok(())
            },
            Err(error) => {
                if !self.retired {
                    self.server.release_all();
                }
                Err(error)
            },
        }
    }

    /// Reply on the controller's channel. A failed reply is a closed channel.
    fn reply(&mut self, frame: Frame) -> Result<Flow> {
        let Some(control) = self.control.as_mut() else {
            return Ok(Flow::Continue);
        };
        match protocol::write_frame(control, &frame, Instant::now() + FRAME_DEADLINE) {
            Ok(()) => Ok(Flow::Continue),
            Err(error) => match self.control_closed() {
                Flow::Exit => Err(error),
                Flow::Continue => {
                    log::warn!("the clipboard controller went away: {error:#}");
                    Ok(Flow::Continue)
                },
            },
        }
    }

    fn idle(&self) -> bool {
        self.server.owned() == 0 && self.server.transfers() == 0
    }

    fn leased(&self) -> bool {
        self.lease.is_some()
    }

    fn serve_until_exit(&mut self) -> Result<Exit> {
        let mut ready: Vec<(RawFd, PollFlags)> = Vec::new();
        loop {
            let mut lost = Vec::new();
            self.server
                .service(&ready, Instant::now(), &mut lost)
                .context("serve clipboard offers")?;
            for target in lost {
                if let Flow::Exit = self.reply(Frame::new(
                    Kind::Lost,
                    protocol::target_byte(target),
                    0,
                    vec![],
                ))? {
                    return Ok(Exit::Release);
                }
            }
            if let Flow::Exit = self.answer_settles()? {
                return Ok(Exit::Release);
            }
            let now = Instant::now();
            if self.retired {
                if self.server.transfers() == 0 {
                    return Ok(Exit::Retired);
                }
            } else {
                if self.control.is_some() && !self.desynced && self.reader.expired(now) {
                    // A canceled write never touches the current offers.
                    log::warn!("discarding a clipboard control frame that missed its deadline");
                    self.reader.cancel();
                    self.desynced = true;
                }
                self.expire_lease(now);
                if self.retired {
                    // Serve what remains, or exit, from the top.
                    continue;
                }
                self.expire_pending(now);
                // While a controller is attached and no lease exists, the publisher never
                // exits on its own: it reports Idle and waits for an acknowledging Shutdown.
                if !self.leased()
                    && self.control.is_some()
                    && !self.desynced
                    && !self.idle_sent
                    && self.idle()
                {
                    if let Flow::Exit =
                        self.reply(Frame::new(Kind::Idle, 0, self.last_id, vec![]))?
                    {
                        return Ok(Exit::Release);
                    }
                    self.idle_sent = true;
                }
            }
            let mut deadlines = vec![self.server.next_deadline()];
            if self.control.is_some() && !self.desynced {
                deadlines.push(self.reader.deadline());
            }
            if let Some(served) = &self.lease {
                deadlines.push(served.wake_deadline());
                deadlines.extend(served.pending.iter().map(|pending| Some(pending.deadline)));
                if let Phase::Provisional(claimant) = &served.phase {
                    deadlines.push(claimant.reader.deadline());
                }
            }
            let deadline = deadlines.into_iter().flatten().min();
            let (lease_fds, control_fd) = self.lease_descriptors();
            let descriptors = self.server.descriptors();
            let polled = poll_descriptors(
                control_fd
                    .map(|fd| (fd, PollFlags::POLLIN))
                    .into_iter()
                    .chain(lease_fds.iter().map(|fd| (*fd, PollFlags::POLLIN)))
                    .chain(descriptors.iter().copied())
                    .collect(),
                deadline,
            )?;
            let ready_fd = |fd: RawFd| {
                polled
                    .iter()
                    .any(|(polled, events)| *polled == fd && !events.is_empty())
            };
            let control_ready = control_fd.is_some_and(ready_fd);
            let lease_ready: Vec<RawFd> =
                lease_fds.into_iter().filter(|fd| ready_fd(*fd)).collect();
            ready = polled
                .iter()
                .filter(|(fd, events)| {
                    !events.is_empty()
                        && Some(*fd) != control_fd
                        && descriptors.iter().any(|(served, _)| served == fd)
                })
                .copied()
                .collect();
            if control_ready && let Flow::Exit = self.read_control()? {
                return Ok(Exit::Release);
            }
            if !lease_ready.is_empty() {
                self.service_lease(&lease_ready)?;
            }
        }
    }

    /// The lease descriptors to poll (listener, pending connections, provisional claimant)
    /// and the controller's channel.
    fn lease_descriptors(&self) -> (Vec<RawFd>, Option<RawFd>) {
        let control = self.control.as_ref().map(AsRawFd::as_raw_fd);
        let mut fds = Vec::new();
        if let Some(served) = &self.lease {
            if let Some(endpoint) = &served.endpoint {
                fds.push(endpoint.listener.as_raw_fd());
            }
            fds.extend(
                served
                    .pending
                    .iter()
                    .map(|pending| pending.stream.as_raw_fd()),
            );
            if let Phase::Provisional(claimant) = &served.phase {
                fds.push(claimant.stream.as_raw_fd());
            }
        }
        (fds, control)
    }

    fn answer_settles(&mut self) -> Result<Flow> {
        let synced = self.server.synced();
        while self.settles.front().is_some_and(|token| *token <= synced) {
            self.settles.pop_front();
            // The id names this process, so a controller can tell a Settled from a
            // publisher it did not start or adopt.
            let transfers = u8::try_from(self.server.transfers()).unwrap_or(u8::MAX);
            let frame = Frame::new(
                Kind::Settled,
                0,
                std::process::id(),
                vec![self.server.owned(), transfers],
            );
            if let Flow::Exit = self.reply(frame)? {
                return Ok(Flow::Exit);
            }
        }
        Ok(Flow::Continue)
    }

    /// Apply the grace deadline: in Released or Provisional, retire the orphan and remove the
    /// endpoint; in Active, only close the endpoint.
    fn expire_lease(&mut self, now: Instant) {
        let Some(served) = self.lease.as_mut() else {
            return;
        };
        if !served.deadline.is_some_and(|deadline| now >= deadline) {
            return;
        }
        match served.phase {
            Phase::Active(_) => {
                served.endpoint = None;
                served.pending.clear();
            },
            Phase::Released | Phase::Provisional(_) => {
                log::warn!("no claimant activated the clipboard publisher lease in time");
                self.lease = None;
                self.control = None;
                self.server.retire_orphan();
                self.retired = true;
            },
            Phase::Prepared => {},
        }
    }

    fn expire_pending(&mut self, now: Instant) {
        if let Some(served) = self.lease.as_mut() {
            served.pending.retain(|pending| now < pending.deadline);
            if let Phase::Provisional(claimant) = &served.phase
                && claimant.reader.expired(now)
            {
                served.phase = Phase::Released;
            }
        }
    }

    /// The controller's channel closed or failed.
    fn control_closed(&mut self) -> Flow {
        self.control = None;
        self.reader = FrameReader::default();
        self.desynced = false;
        let Some(served) = self.lease.as_mut() else {
            // Control EOF: a partial frame is canceled and everything is released.
            return Flow::Exit;
        };
        match served.phase {
            // EOF before a recorded ReleaseForExec aborts the lease.
            Phase::Prepared => {
                self.lease = None;
                Flow::Exit
            },
            // After ReleaseForExec, EOF means exec.
            Phase::Released | Phase::Provisional(_) => Flow::Continue,
            // The active controller died before CloseRecovery: wait for a recovery claimant
            // within the original deadline.
            Phase::Active(_) => {
                served.phase = Phase::Released;
                Flow::Continue
            },
        }
    }

    fn read_control(&mut self) -> Result<Flow> {
        if self.desynced {
            let Some(control) = self.control.as_mut() else {
                return Ok(Flow::Continue);
            };
            let mut discard = [0u8; 64 * 1024];
            loop {
                match control.read(&mut discard) {
                    Ok(0) => return Ok(self.control_closed()),
                    Ok(_) => {},
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {},
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        return Ok(Flow::Continue)
                    },
                    Err(_) => return Ok(self.control_closed()),
                }
            }
        }
        loop {
            let Some(control) = self.control.as_mut() else {
                return Ok(Flow::Continue);
            };
            match self.reader.poll(control, Instant::now()) {
                Ok(Next::Frame(frame)) => {
                    if let Flow::Exit = self.handle(frame)? {
                        return Ok(Flow::Exit);
                    }
                },
                Ok(Next::Partial) => return Ok(Flow::Continue),
                Ok(Next::Closed) => return Ok(self.control_closed()),
                Err(error) => {
                    log::warn!("closing a malformed clipboard control channel: {error:#}");
                    return Ok(self.control_closed());
                },
            }
        }
    }

    fn handle(&mut self, frame: Frame) -> Result<Flow> {
        match frame.kind {
            Kind::Write => {
                let released = self.lease.as_ref().is_some_and(|served| {
                    !matches!(served.phase, Phase::Prepared | Phase::Active(_))
                });
                let mut lost = Vec::new();
                let outcome = match protocol::decode_target(frame.target) {
                    // A released publisher takes no copy from the source it left.
                    Some(_) if released => Outcome::Failed,
                    Some(target) => self.server.offer(target, frame.payload.into(), &mut lost),
                    None => Outcome::Failed,
                };
                for target in lost {
                    if let Flow::Exit = self.reply(Frame::new(
                        Kind::Lost,
                        protocol::target_byte(target),
                        0,
                        vec![],
                    ))? {
                        return Ok(Flow::Exit);
                    }
                }
                self.last_id = frame.id;
                self.idle_sent = false;
                self.reply(Frame::new(
                    Kind::Written,
                    frame.target,
                    frame.id,
                    vec![outcome as u8],
                ))
            },
            Kind::Settle => {
                let token = self.server.sync().context("start a clipboard barrier")?;
                self.settles.push_back(token);
                Ok(Flow::Continue)
            },
            Kind::Prepare => {
                let reply = match self.prepare(&frame) {
                    Ok(lease) => lease::json_frame(Kind::Prepared, &lease)?,
                    Err(refusal) => lease::refused_frame(&refusal),
                };
                self.reply(reply)
            },
            Kind::Cancel => {
                let reply = match self.lease.as_ref().map(|served| &served.phase) {
                    None => Frame::new(Kind::Cancelled, 0, 0, vec![]),
                    Some(Phase::Prepared) => {
                        // Dropping the lease removes the verified endpoint and directory.
                        self.lease = None;
                        self.idle_sent = false;
                        Frame::new(Kind::Cancelled, 0, 0, vec![])
                    },
                    Some(_) => lease::refused_frame(&Refusal::Busy),
                };
                self.reply(reply)
            },
            Kind::ReleaseForExec => {
                let reply = match self.release_for_exec(&frame) {
                    Ok(()) => Frame::new(Kind::Released, 0, 0, vec![]),
                    Err(refusal) => lease::refused_frame(&refusal),
                };
                self.reply(reply)
            },
            Kind::CloseRecovery => {
                let reply = match self.lease.as_ref().map(|served| &served.phase) {
                    None => Frame::new(Kind::Closed, 0, 0, vec![]),
                    Some(Phase::Active(_)) => {
                        // Ordinary Idle and Shutdown resume.
                        self.lease = None;
                        self.idle_sent = false;
                        Frame::new(Kind::Closed, 0, 0, vec![])
                    },
                    Some(_) => lease::refused_frame(&Refusal::Busy),
                };
                self.reply(reply)
            },
            Kind::Release => {
                if let Some(target) = protocol::decode_target(frame.target) {
                    self.server.release(target);
                }
                Ok(Flow::Continue)
            },
            Kind::Shutdown => Ok(Flow::Exit),
            other => {
                log::warn!("ignoring unexpected clipboard control frame {other:?}");
                Ok(Flow::Continue)
            },
        }
    }

    fn prepare(&mut self, frame: &Frame) -> std::result::Result<PublisherLease, Refusal> {
        if self.lease.is_some() {
            return Err(Refusal::Busy);
        }
        let request: PrepareRequest = lease::decode(frame).map_err(|_| Refusal::Mismatch)?;
        if request.operation.is_nil()
            || !lease::valid_nonce(&request.nonce)
            || request.grace_ms == 0
            || u128::from(request.grace_ms) > lease::MAX_GRACE.as_millis()
        {
            return Err(Refusal::Mismatch);
        }
        let unsupported = |error: anyhow::Error| Refusal::Unsupported(format!("{error:#}"));
        // An adopting controller supervises a publisher it did not spawn through a pidfd.
        let control = self.control.as_ref().ok_or(Refusal::Unavailable)?;
        drop(lease::peer_pidfd(control.as_fd()).map_err(unsupported)?);
        let server = self.server.display_server().ok_or_else(|| {
            Refusal::Unsupported("the display server's process cannot be identified".into())
        })?;
        let publisher = ProcessIdentity::current().map_err(unsupported)?;
        let endpoint = Endpoint::create(&request.endpoint_root).map_err(unsupported)?;
        let lease = PublisherLease {
            revision: yinz_types::update_client::NATIVE_CLIPBOARD_PUBLISHER_LEASE_REVISION,
            operation: request.operation,
            endpoint: endpoint.path.clone(),
            endpoint_dir: endpoint.dir_id,
            endpoint_socket: endpoint.socket_id,
            publisher,
            desktop: DesktopIdentity {
                context: self.context.clone(),
                server,
            },
            nonce: request.nonce,
            grace_ms: request.grace_ms,
        };
        self.lease = Some(Served {
            lease: lease.clone(),
            endpoint: Some(endpoint),
            phase: Phase::Prepared,
            deadline: None,
            watch: None,
            pending: Vec::new(),
        });
        Ok(lease)
    }

    fn release_for_exec(&mut self, frame: &Frame) -> std::result::Result<(), Refusal> {
        let served = self.lease.as_mut().ok_or(Refusal::Busy)?;
        if !matches!(served.phase, Phase::Prepared) {
            return Err(Refusal::Busy);
        }
        let request: ReleaseRequest = lease::decode(frame).map_err(|_| Refusal::Mismatch)?;
        let watch = AttemptWatch::open(
            &request.original_record,
            served.lease.operation,
            ClientId::new(request.source_client),
        )
        .map_err(|error| {
            log::warn!("refusing a clipboard lease release: {error:#}");
            Refusal::Mismatch
        })?;
        served.watch = Some(watch);
        #[cfg(test)]
        if let Some((_, gate)) = RELEASE_OBSERVER
            .lock()
            .unwrap()
            .take_if(|(operation, _)| *operation == served.lease.operation)
        {
            gate();
        }
        served.phase = Phase::Released;
        served.deadline = Some(Instant::now() + Duration::from_millis(served.lease.grace_ms));
        Ok(())
    }

    /// Accept connections and read the ready lease streams.
    fn service_lease(&mut self, ready: &[RawFd]) -> Result<()> {
        let uid = nix::unistd::geteuid().as_raw();
        let Some(served) = self.lease.as_mut() else {
            return Ok(());
        };
        if let Some(endpoint) = &served.endpoint
            && ready.contains(&endpoint.listener.as_raw_fd())
        {
            loop {
                match endpoint.listener.accept() {
                    Ok((stream, _)) => {
                        // Another user's connection is closed unread.
                        if lease::peer_credentials(stream.as_fd())
                            .is_ok_and(|(peer, _)| peer == uid)
                            && served.pending.len() < lease::MAX_PENDING
                            && stream.set_nonblocking(true).is_ok()
                        {
                            served.pending.push(Pending {
                                stream,
                                reader: FrameReader::with_limit(lease::LEASE_FRAME_LIMIT),
                                deadline: Instant::now() + FRAME_DEADLINE,
                            });
                        }
                    },
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {},
                    Err(_) => break,
                }
            }
        }
        let mut first_frames = Vec::new();
        let now = Instant::now();
        served.pending.retain_mut(|pending| {
            if !ready.contains(&pending.stream.as_raw_fd()) {
                return true;
            }
            match pending.reader.poll(&mut pending.stream, now) {
                Ok(Next::Partial) => true,
                Ok(Next::Frame(frame)) => {
                    first_frames.push((pending.stream.as_raw_fd(), frame));
                    true
                },
                Ok(Next::Closed) | Err(_) => false,
            }
        });
        for (fd, frame) in first_frames {
            let Some(served) = self.lease.as_mut() else {
                return Ok(());
            };
            let Some(position) = served
                .pending
                .iter()
                .position(|pending| pending.stream.as_raw_fd() == fd)
            else {
                continue;
            };
            let pending = served.pending.remove(position);
            self.first_frame(pending, frame);
        }
        let provisional = self.lease.as_ref().and_then(|served| match &served.phase {
            Phase::Provisional(claimant) => Some(claimant.stream.as_raw_fd()),
            _ => None,
        });
        if provisional.is_some_and(|fd| ready.contains(&fd)) {
            self.read_provisional()?;
        }
        Ok(())
    }

    fn first_frame(&mut self, mut pending: Pending, frame: Frame) {
        let Some(served) = self.lease.as_mut() else {
            return;
        };
        match frame.kind {
            Kind::Status => {
                let reply = match lease::decode::<StatusRequest>(&frame) {
                    Ok(request)
                        if request.operation == served.lease.operation
                            && lease::nonce_matches(&request.nonce, &served.lease.nonce) =>
                    {
                        lease::json_frame(Kind::LeaseStatus, &served.state(Instant::now()))
                            .unwrap_or_else(|_| lease::refused_frame(&Refusal::Busy))
                    },
                    _ => lease::refused_frame(&Refusal::Mismatch),
                };
                answer(&mut pending.stream, &reply);
            },
            Kind::Claim => match self.claim(&frame) {
                Ok(ticket) => {
                    let claimed = ClaimedReply {
                        pid: std::process::id(),
                        owned: self.server.owned(),
                    };
                    let Ok(reply) = lease::json_frame(Kind::Claimed, &claimed) else {
                        return;
                    };
                    answer(&mut pending.stream, &reply);
                    if let Some(served) = self.lease.as_mut() {
                        // Replacing an older provisional claimant closes its stream: fenced.
                        served.phase = Phase::Provisional(Claimant {
                            stream: pending.stream,
                            reader: pending.reader,
                            ticket,
                        });
                    }
                    // Activate may already be buffered behind Claim.
                    let _ = self.read_provisional();
                },
                Err(refusal) => answer(&mut pending.stream, &lease::refused_frame(&refusal)),
            },
            other => log::warn!("closing a clipboard lease connection that sent {other:?}"),
        }
    }

    /// Check a Claim. A refusal changes neither the lease state nor its deadline.
    fn claim(&self, frame: &Frame) -> std::result::Result<AttemptTicket, Refusal> {
        let served = self.lease.as_ref().ok_or(Refusal::Busy)?;
        let request: ClaimRequest = lease::decode(frame).map_err(|_| Refusal::Mismatch)?;
        if request.operation != served.lease.operation
            || !lease::nonce_matches(&request.nonce, &served.lease.nonce)
        {
            return Err(Refusal::Mismatch);
        }
        if request.desktop != served.lease.desktop {
            return Err(Refusal::DesktopMismatch);
        }
        match &served.phase {
            Phase::Prepared | Phase::Active(_) => return Err(Refusal::Busy),
            Phase::Released | Phase::Provisional(_) => {},
        }
        let current = served
            .watch
            .as_ref()
            .and_then(|watch| watch.current().ok().flatten());
        if current.as_ref() != Some(&request.ticket) {
            return Err(Refusal::Stale);
        }
        if let Phase::Provisional(existing) = &served.phase
            && existing.ticket == request.ticket
        {
            return Err(Refusal::Busy);
        }
        Ok(request.ticket)
    }

    fn read_provisional(&mut self) -> Result<()> {
        let Some(served) = self.lease.as_mut() else {
            return Ok(());
        };
        let Phase::Provisional(claimant) = &mut served.phase else {
            return Ok(());
        };
        match claimant.reader.poll(&mut claimant.stream, Instant::now()) {
            Ok(Next::Partial) => Ok(()),
            Ok(Next::Frame(frame)) if frame.kind == Kind::Activate => self.activate(),
            // A provisional stream may send only Activate or close.
            _ => {
                served.phase = Phase::Released;
                Ok(())
            },
        }
    }

    /// Install the provisional claimant as the controller if its attempt is still current,
    /// checked in this same turn.
    fn activate(&mut self) -> Result<()> {
        let Some(served) = self.lease.as_mut() else {
            return Ok(());
        };
        if !matches!(served.phase, Phase::Provisional(_)) {
            return Ok(());
        }
        let Phase::Provisional(mut claimant) =
            std::mem::replace(&mut served.phase, Phase::Released)
        else {
            return Ok(());
        };
        let current = served
            .watch
            .as_ref()
            .and_then(|watch| watch.current().ok().flatten());
        if current.as_ref() != Some(&claimant.ticket) {
            answer(&mut claimant.stream, &lease::refused_frame(&Refusal::Stale));
            return Ok(());
        }
        served.phase = Phase::Active(claimant.ticket);
        claimant.reader.set_limit(OFFER_LIMIT);
        // The adopting controller numbers its writes from 1: a later Idle names only writes
        // it sent.
        self.control = Some(claimant.stream);
        self.reader = claimant.reader;
        self.last_id = 0;
        self.idle_sent = false;
        self.desynced = false;
        let mut payload = protocol::PROTOCOL.to_be_bytes().to_vec();
        payload.push(self.server.owned());
        self.reply(Frame::new(Kind::Ready, 0, std::process::id(), payload))?;
        Ok(())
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
    match &context {
        DesktopContext::X11 { .. } => match x11::X11Server::connect() {
            Ok(server) => serve(server, control, context),
            Err(error) => refuse(&mut control, error),
        },
        DesktopContext::Wayland { seat, primary, .. } => {
            match wayland::WaylandServer::connect(seat, *primary) {
                Ok(server) => serve(server, control, context),
                Err(error) => refuse(&mut control, error),
            }
        },
    }
}

fn serve(server: impl Server, mut control: UnixStream, context: DesktopContext) -> Result<()> {
    protocol::write_frame(
        &mut control,
        &ready_frame(),
        Instant::now() + FRAME_DEADLINE,
    )?;
    Publisher::new(server, control, context)?.serve()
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

#[derive(Default)]
enum Stop {
    #[default]
    Running,
    Shutdown,
}

/// A lease step the worker performs on the publisher's channel.
enum LeaseRequest {
    Prepare(PrepareRequest),
    Cancel,
    Release(ReleaseRequest),
    Close,
}

enum LeaseReply {
    Prepared(PublisherLease),
    Done,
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
    worker_gone: bool,
    pid: Option<u32>,
    /// Held while a lease is prepared: new copies coalesce in `pending` but are not sent.
    gated: bool,
    /// A lease is prepared or adopted and not yet canceled or closed.
    leased: bool,
    // An admitted restart owns the gate until the controller acknowledges cleanup.
    restart: Option<Arc<AtomicBool>>,
    cancelling: bool,
    exchanging: bool,
    lease_request: Option<(LeaseRequest, Instant)>,
    lease_reply: Option<std::result::Result<LeaseReply, Refusal>>,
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
        Self::start(Worker::new(Launcher::Executable(executable), context)?)
    }

    /// A controller whose publishers are scripted threads on the returned channels.
    #[cfg(test)]
    pub(crate) fn scripted(
        context: DesktopContext,
        launch: impl Fn() -> UnixStream + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::start(Worker::new(Launcher::Scripted(Arc::new(launch)), context)?)
    }

    /// The controller of a publisher activated through a lease. Later spawns, after the
    /// adopted publisher's lease closed and it exited, serve from the running image.
    pub(crate) fn adopted(
        context: DesktopContext,
        control: UnixStream,
        reader: FrameReader,
        pid: u32,
        supervisor: Supervisor,
        owned: u8,
    ) -> Result<Self> {
        Self::adopt_with(
            Launcher::Executable(running_image()),
            context,
            control,
            reader,
            pid,
            supervisor,
            owned,
        )
    }

    fn adopt_with(
        launcher: Launcher,
        context: DesktopContext,
        control: UnixStream,
        reader: FrameReader,
        pid: u32,
        supervisor: Supervisor,
        owned: u8,
    ) -> Result<Self> {
        control
            .set_nonblocking(true)
            .context("make clipboard control nonblocking")?;
        let mut worker = Worker::new(launcher, context)?;
        worker.running = Some(Running::new(supervisor, control, reader));
        {
            let mut state = worker.shared.lock();
            state.pid = Some(pid);
            state.owned = owned;
            state.leased = true;
        }
        Self::start(worker)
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

    /// Whether copies are held for a prepared lease.
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "observed by the publisher fixtures")
    )]
    pub(crate) fn held(&self) -> bool {
        let state = self.shared.lock();
        state.gated && state.pending.iter().any(Option::is_some)
    }

    /// A handle for this controller's lease steps that a worker thread can drive without the
    /// window's clipboard lock (#257).
    pub(crate) fn lease_control(&self) -> Result<LeaseControl> {
        Ok(LeaseControl {
            owner: None,
            shared: self.shared.clone(),
            wake: self
                .wake
                .try_clone()
                .context("clone the clipboard publisher wake")?,
        })
    }

    /// See [`LeaseControl::settle`].
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "the window settles through its lease control")
    )]
    pub(crate) fn settle(&self, deadline: Instant) -> SettleOutcome {
        match self.lease_control() {
            Ok(control) => control.settle(deadline),
            Err(_) => SettleOutcome::Unavailable,
        }
    }

    /// See [`LeaseControl::prepare_lease`].
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "the window prepares through its lease control")
    )]
    pub(crate) fn prepare_lease(
        &self,
        operation: uuid::Uuid,
        grace: Duration,
        endpoint_root: &Path,
        deadline: Instant,
    ) -> Result<PublisherLease> {
        self.lease_control()?
            .prepare_lease(operation, grace, endpoint_root, deadline)
    }

    /// See [`LeaseControl::cancel_lease`].
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "the window cancels through its lease control")
    )]
    pub(crate) fn cancel_lease(&self, deadline: Instant) -> Result<()> {
        self.lease_control()?.cancel_lease(deadline)
    }

    /// See [`LeaseControl::release_for_exec`].
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "the window releases through its lease control")
    )]
    pub(crate) fn release_for_exec(
        &self,
        original_record: &Path,
        source_client: ClientId,
        deadline: Instant,
    ) -> Result<()> {
        self.lease_control()?
            .release_for_exec(original_record, source_client, deadline)
    }

    /// See [`LeaseControl::close_recovery`].
    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "the window closes through its lease control")
    )]
    pub(crate) fn close_recovery(&self, deadline: Instant) -> Result<()> {
        self.lease_control()?.close_recovery(deadline)
    }
}

/// The lease steps of one publisher controller (#333), shared with a worker thread so the
/// window's event loop never waits on a settle, a preparation or a release (#257).
pub(crate) struct LeaseControl {
    owner: Option<Arc<AtomicBool>>,
    shared: Arc<Shared>,
    wake: UnixStream,
}

impl Drop for LeaseControl {
    fn drop(&mut self) {
        let Some(owner) = &self.owner else {
            return;
        };
        let mut state = self.shared.lock();
        if !state
            .restart
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, owner))
        {
            return;
        }
        if state.worker_gone || !state.gated {
            state.restart = None;
            self.shared.changed.notify_all();
        } else {
            state.cancelling = true;
            drop(state);
            self.wake();
        }
    }
}

impl LeaseControl {
    pub(crate) fn reserve(&mut self, revoked: Arc<AtomicBool>, deadline: Instant) -> Result<()> {
        let mut state = self.shared.lock();
        loop {
            anyhow::ensure!(
                !revoked.load(Ordering::Acquire),
                "restart preparation was cancelled"
            );
            anyhow::ensure!(!state.worker_gone, "clipboard publisher controller stopped");
            let left = deadline.saturating_duration_since(Instant::now());
            anyhow::ensure!(
                !left.is_zero(),
                "timed out waiting for clipboard publisher cleanup"
            );
            if state.restart.is_none() && !state.exchanging && !state.gated {
                state.restart = Some(revoked.clone());
                self.owner = Some(revoked);
                return Ok(());
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|error| error.into_inner())
                .0;
        }
    }

    fn wake(&self) {
        use std::io::Write as _;
        // A full wake pipe already holds a wake.
        let _ = (&self.wake).write(&[1]);
    }

    /// Wait for every submitted write, then confirm the owned targets with the publisher.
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

    /// Run one lease step on the worker and wait for its result until `deadline`.
    fn lease_call(
        &self,
        request: LeaseRequest,
        deadline: Instant,
    ) -> std::result::Result<LeaseReply, Refusal> {
        {
            let mut state = self.shared.lock();
            if state.worker_gone {
                return Err(Refusal::Unavailable);
            }
            match (&state.restart, &self.owner) {
                (Some(current), Some(owner))
                    if Arc::ptr_eq(current, owner) && !owner.load(Ordering::Acquire) => {},
                (None, None) => {},
                _ => return Err(Refusal::Busy),
            }
            if state.exchanging {
                return Err(Refusal::Busy);
            }
            state.exchanging = true;
            if let LeaseRequest::Prepare(_) = request {
                // The gate closes before the fence, so no copy can slip past it.
                state.gated = true;
            }
            state.lease_reply = None;
            state.lease_request = Some((request, deadline));
        }
        self.wake();
        // The worker bounds its own exchange by `deadline`; the margin covers its reply.
        let answered = self.shared.wait_until(deadline + FRAME_DEADLINE, |state| {
            state.worker_gone || state.lease_reply.is_some()
        });
        let mut state = self.shared.lock();
        if state.lease_reply.is_some() || state.worker_gone {
            state.exchanging = false;
            self.shared.changed.notify_all();
        }
        match state.lease_reply.take() {
            Some(reply) => reply,
            None if answered => Err(Refusal::Unavailable),
            None => Err(Refusal::TimedOut),
        }
    }

    /// Close the write gate, settle strictly and prepare a lease on the live publisher.
    /// Copies made from now on are held until [`Self::cancel_lease`]. On any refusal the gate
    /// stays closed, so a first copy cannot spawn a publisher after a lease-free decision;
    /// cancel to reopen it.
    pub(crate) fn prepare_lease(
        &self,
        operation: uuid::Uuid,
        grace: Duration,
        endpoint_root: &Path,
        deadline: Instant,
    ) -> Result<PublisherLease> {
        let request = PrepareRequest {
            operation,
            nonce: lease::new_nonce()?,
            grace_ms: lease::grace_ms(grace),
            endpoint_root: endpoint_root.to_owned(),
        };
        match self.lease_call(LeaseRequest::Prepare(request), deadline)? {
            LeaseReply::Prepared(lease) => Ok(lease),
            LeaseReply::Done => Err(Refusal::Unavailable.into()),
        }
    }

    /// End a prepared lease (or a refused preparation) and send the held copies in their
    /// order. Refused once the publisher recorded ReleaseForExec.
    pub(crate) fn cancel_lease(&self, deadline: Instant) -> Result<()> {
        self.lease_call(LeaseRequest::Cancel, deadline)?;
        Ok(())
    }

    /// Hand the publisher to the exec: record ReleaseForExec for #361's record at
    /// `original_record`, then stop this controller without Shutdown. The publisher is never
    /// reaped or killed by this process afterwards. Refused with [`Refusal::NewerWrite`] while
    /// a copy made during preparation is held.
    pub(crate) fn release_for_exec(
        &self,
        original_record: &Path,
        source_client: ClientId,
        deadline: Instant,
    ) -> Result<()> {
        self.lease_call(
            LeaseRequest::Release(ReleaseRequest {
                original_record: original_record.to_owned(),
                source_client: source_client.get(),
            }),
            deadline,
        )?;
        anyhow::ensure!(
            self.shared
                .wait_until(deadline + FRAME_DEADLINE, |state| state.worker_gone),
            "the clipboard publisher controller did not stop after release"
        );
        Ok(())
    }

    /// On an adopted controller: end the lease, so ordinary Idle and Shutdown resume.
    /// Idempotent.
    pub(crate) fn close_recovery(&self, deadline: Instant) -> Result<()> {
        self.lease_call(LeaseRequest::Close, deadline)?;
        Ok(())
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

/// How a controller supervises its publisher process.
pub(crate) enum Supervisor {
    /// A scripted test publisher: no process to reap.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "scripted publishers exist only in tests")
    )]
    Scripted,
    /// The controller spawned it and reaps it by pid.
    Child(Pid),
    /// An adopting controller: signals through the pidfd from `SO_PEERPIDFD`, and waits only
    /// if the publisher is its own child (after a same-pid exec). A pid-based kill could
    /// otherwise reach a reused pid.
    Pidfd { pid: Pid, pidfd: OwnedFd },
}

impl Supervisor {
    fn pid(&self) -> Option<u32> {
        match self {
            // A scripted publisher runs in this process.
            Self::Scripted => Some(std::process::id()),
            Self::Child(pid) | Self::Pidfd { pid, .. } => Some(pid.as_raw() as u32),
        }
    }
}

/// A running publisher as its controller sees it.
struct Running {
    supervisor: Supervisor,
    control: UnixStream,
    reader: FrameReader,
    /// Sent writes awaiting Written: frame id, target and generation.
    in_flight: Vec<(u32, ClipboardTarget, u64)>,
    last_sent: u32,
    idle: Option<u32>,
    settle_sent: bool,
}

impl Running {
    fn new(supervisor: Supervisor, control: UnixStream, reader: FrameReader) -> Self {
        Self {
            supervisor,
            control,
            reader,
            in_flight: Vec::new(),
            last_sent: 0,
            idle: None,
            settle_sent: false,
        }
    }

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
    /// The publisher was released for exec: stop without Shutdown.
    released: bool,
}

impl Worker {
    fn new(launcher: Launcher, context: DesktopContext) -> Result<Self> {
        let (wake_sender, wake_receiver) =
            UnixStream::pair().context("create clipboard publisher wake")?;
        wake_sender
            .set_nonblocking(true)
            .context("make publisher wake nonblocking")?;
        wake_receiver
            .set_nonblocking(true)
            .context("make publisher wake nonblocking")?;
        Ok(Self {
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
            released: false,
        })
    }

    fn launch(&self) -> Result<(UnixStream, Supervisor)> {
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
            Launcher::Scripted(launch) => return Ok((launch(), Supervisor::Scripted)),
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
        // The controller reaps by pid.
        drop(child);
        Ok((control, Supervisor::Child(pid)))
    }

    fn spawn(&mut self) -> Result<()> {
        let (mut control, supervisor) = self.launch()?;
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
                self.shared.lock().pid = supervisor.pid();
                self.running = Some(Running::new(supervisor, control, reader));
                Ok(())
            },
            Err(error) => {
                drop(control);
                reap(supervisor, SHUTDOWN_GRACE);
                Err(error)
            },
        }
    }

    /// The publisher is gone: every write it had not answered failed.
    fn lost_publisher(&mut self, why: &str) {
        let Some(running) = self.running.take() else {
            return;
        };
        reap(running.supervisor, SHUTDOWN_GRACE);
        let failed = !running.in_flight.is_empty();
        for (_, target, generation) in running.in_flight {
            self.shared.acknowledge(target, generation);
        }
        let mut state = self.shared.lock();
        let owned = state.owned != 0;
        state.owned = 0;
        state.pid = None;
        state.leased = false;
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
            reap(running.supervisor, SHUTDOWN_GRACE);
            for (_, target, generation) in in_flight {
                self.shared.acknowledge(target, generation);
            }
        }
        let mut state = self.shared.lock();
        state.pid = None;
        state.owned = 0;
        state.leased = false;
    }

    // ----- lease steps, run on this worker thread with a bounded exchange -----

    /// Send one frame on the publisher's channel.
    fn send(&mut self, frame: &Frame, deadline: Instant) -> std::result::Result<(), Refusal> {
        let Some(running) = self.running.as_mut() else {
            return Err(Refusal::Unavailable);
        };
        if let Err(error) = protocol::write_frame(&mut running.control, frame, deadline) {
            self.lost_publisher(&format!("{error:#}"));
            return Err(Refusal::Unavailable);
        }
        Ok(())
    }

    /// The next reply before `deadline`. A timeout leaves the publisher running.
    fn next_reply(&mut self, deadline: Instant) -> std::result::Result<Frame, Refusal> {
        loop {
            let Some(running) = self.running.as_mut() else {
                return Err(Refusal::Unavailable);
            };
            match running.reader.poll(&mut running.control, Instant::now()) {
                Ok(Next::Frame(frame)) => return Ok(frame),
                Ok(Next::Partial) => {
                    if Instant::now() >= deadline {
                        return Err(Refusal::TimedOut);
                    }
                    let _ = protocol::wait(&running.control, PollFlags::POLLIN, deadline);
                },
                Ok(Next::Closed) => {
                    self.lost_publisher("its channel closed");
                    return Err(Refusal::Unavailable);
                },
                Err(error) => {
                    self.lost_publisher(&format!("{error:#}"));
                    return Err(Refusal::Unavailable);
                },
            }
        }
    }

    /// Read replies until one of `kinds`; every other reply is handled as usual.
    fn await_reply(
        &mut self,
        kinds: &[Kind],
        deadline: Instant,
    ) -> std::result::Result<Frame, Refusal> {
        loop {
            let frame = self.next_reply(deadline)?;
            if kinds.contains(&frame.kind) {
                return Ok(frame);
            }
            self.handle_reply(frame);
        }
    }

    /// The strict handoff fence: every sent write answered, then a Settled from the very
    /// publisher this controller started or adopted. A lost publisher, another pid or a
    /// stopped worker is [`Refusal::Unavailable`], unlike the ordinary settle.
    fn fence(&mut self, deadline: Instant) -> std::result::Result<(), Refusal> {
        let expected = self
            .running
            .as_ref()
            .ok_or(Refusal::NothingToTransfer)?
            .supervisor
            .pid();
        while self
            .running
            .as_ref()
            .is_some_and(|running| !running.in_flight.is_empty())
        {
            let frame = self.next_reply(deadline)?;
            self.handle_reply(frame);
        }
        self.send(&Frame::new(Kind::Settle, 0, 0, vec![]), deadline)?;
        let settled = self.await_reply(&[Kind::Settled], deadline)?;
        if let Some(running) = self.running.as_mut() {
            running.settle_sent = false;
        }
        let owned = settled.payload.first().copied().unwrap_or(0);
        let transfers = settled.payload.get(1).copied().unwrap_or(0);
        {
            let mut state = self.shared.lock();
            state.owned = owned;
            // A concurrent ordinary settle sees the same answer.
            if state.settle_requested {
                state.settle_requested = false;
                state.settle_reply = Some(owned);
                self.shared.changed.notify_all();
            }
        }
        if Some(settled.id) != expected {
            return Err(Refusal::Unavailable);
        }
        if owned == 0 && transfers == 0 {
            return Err(Refusal::NothingToTransfer);
        }
        Ok(())
    }

    fn lease_step(
        &mut self,
        request: LeaseRequest,
        deadline: Instant,
    ) -> std::result::Result<LeaseReply, Refusal> {
        match request {
            LeaseRequest::Prepare(prepare) => {
                if self.shared.lock().leased {
                    return Err(Refusal::Busy);
                }
                self.fence(deadline)?;
                let expected = self
                    .running
                    .as_ref()
                    .and_then(|running| running.supervisor.pid());
                let frame =
                    lease::json_frame(Kind::Prepare, &prepare).map_err(|_| Refusal::Mismatch)?;
                self.send(&frame, deadline)?;
                let reply = self.await_reply(&[Kind::Prepared, Kind::LeaseRefused], deadline)?;
                if reply.kind == Kind::LeaseRefused {
                    return Err(lease::decode_refusal(&reply));
                }
                let prepared: PublisherLease =
                    lease::decode(&reply).map_err(|_| Refusal::Unavailable)?;
                if prepared.operation != prepare.operation
                    || prepared.nonce != prepare.nonce
                    || expected.is_some_and(|pid| pid != prepared.publisher.pid)
                {
                    return Err(Refusal::Mismatch);
                }
                self.shared.lock().leased = true;
                Ok(LeaseReply::Prepared(prepared))
            },
            LeaseRequest::Cancel => {
                let leased = self.shared.lock().leased;
                if leased && self.running.is_some() {
                    self.send(&Frame::new(Kind::Cancel, 0, 0, vec![]), deadline)?;
                    let reply =
                        self.await_reply(&[Kind::Cancelled, Kind::LeaseRefused], deadline)?;
                    if reply.kind == Kind::LeaseRefused {
                        return Err(lease::decode_refusal(&reply));
                    }
                }
                let mut state = self.shared.lock();
                state.leased = false;
                // The held copies go out from the next turn, in their existing order.
                state.gated = false;
                Ok(LeaseReply::Done)
            },
            LeaseRequest::Release(release) => {
                {
                    let state = self.shared.lock();
                    if !state.leased {
                        return Err(Refusal::Busy);
                    }
                    if state.pending.iter().any(Option::is_some) {
                        return Err(Refusal::NewerWrite);
                    }
                }
                let frame = lease::json_frame(Kind::ReleaseForExec, &release)
                    .map_err(|_| Refusal::Mismatch)?;
                self.send(&frame, deadline)?;
                let reply = self.await_reply(&[Kind::Released, Kind::LeaseRefused], deadline)?;
                if reply.kind == Kind::LeaseRefused {
                    return Err(lease::decode_refusal(&reply));
                }
                // Closing the channel now means exec to the publisher. It is never reaped or
                // killed from here: a same-pid exec keeps it this process's child.
                if let Some(running) = self.running.take() {
                    drop(running.control);
                }
                self.released = true;
                let mut state = self.shared.lock();
                state.pid = None;
                state.leased = false;
                Ok(LeaseReply::Done)
            },
            LeaseRequest::Close => {
                if self.running.is_some() {
                    self.send(&Frame::new(Kind::CloseRecovery, 0, 0, vec![]), deadline)?;
                    let reply = self.await_reply(&[Kind::Closed, Kind::LeaseRefused], deadline)?;
                    if reply.kind == Kind::LeaseRefused {
                        return Err(lease::decode_refusal(&reply));
                    }
                }
                self.shared.lock().leased = false;
                Ok(LeaseReply::Done)
            },
        }
    }

    fn run(mut self) {
        loop {
            let (writes, settle, stop, lease_request) = {
                let mut state = self.shared.lock();
                let lease_request = state.lease_request.take().or_else(|| {
                    state.cancelling.then(|| {
                        (
                            LeaseRequest::Cancel,
                            Instant::now() + Duration::from_secs(2),
                        )
                    })
                });
                // A turn that runs a lease step leaves the copies queued: the step ends the
                // turn, and the next turn sends them unless the step closed the gate.
                let writes: Vec<_> = if state.gated || lease_request.is_some() {
                    Vec::new()
                } else {
                    TARGETS
                        .into_iter()
                        .filter_map(|target| {
                            state.pending[index(target)]
                                .take()
                                .map(|(generation, data)| (target, generation, data))
                        })
                        .collect()
                };
                let stop = std::mem::take(&mut state.stop);
                (writes, state.settle_requested, stop, lease_request)
            };
            if let Stop::Shutdown = stop {
                self.shutdown();
                break;
            }
            if let Some((request, deadline)) = lease_request {
                let cancelling =
                    matches!(request, LeaseRequest::Cancel) && self.shared.lock().cancelling;
                let reply = self.lease_step(request, deadline);
                if matches!(reply, Err(Refusal::TimedOut | Refusal::Mismatch))
                    || (cancelling && reply.is_err())
                {
                    // No later exchange may consume a late response on this control channel.
                    self.lost_publisher("uncertain clipboard lease exchange");
                }
                let mut state = self.shared.lock();
                if cancelling {
                    if let Err(error) = reply {
                        log::warn!("clipboard lease cancellation failed: {error}");
                    }
                    state.gated = false;
                    state.cancelling = false;
                    state.exchanging = false;
                    state.restart = None;
                    state.lease_reply = None;
                } else {
                    state.lease_reply = Some(reply);
                }
                self.shared.changed.notify_all();
                drop(state);
                if self.released {
                    // Released for exec: stop without Shutdown.
                    break;
                }
                continue;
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
            // queued and no lease is prepared or held: a stale Idle is ignored and the newer
            // write is served.
            let idle = self
                .running
                .as_ref()
                .is_some_and(Running::idle_after_last_write);
            if idle {
                let queued = {
                    let state = self.shared.lock();
                    state.pending.iter().any(Option::is_some)
                        || state.settle_requested
                        || state.gated
                        || state.leased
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
}

/// Wait up to `grace` for the publisher to exit, then kill it; reaps it when it is this
/// process's child.
fn reap(supervisor: Supervisor, grace: Duration) {
    match supervisor {
        Supervisor::Scripted => {},
        Supervisor::Child(pid) => reap_child(pid, grace),
        // A claimant in the publisher's own process (the in-process lease tests) never
        // signals itself.
        Supervisor::Pidfd { pid, .. } if pid == nix::unistd::getpid() => {},
        Supervisor::Pidfd { pidfd, .. } => reap_pidfd(&pidfd, grace),
    }
}

fn reap_child(pid: Pid, grace: Duration) {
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

/// A pidfd becomes readable when its process exits.
fn pidfd_exited(pidfd: &OwnedFd, until: Instant) -> bool {
    loop {
        match protocol::wait(pidfd, PollFlags::POLLIN, until) {
            Ok(true) => return true,
            Ok(false) if Instant::now() < until => {},
            _ => return false,
        }
    }
}

fn reap_pidfd(pidfd: &OwnedFd, grace: Duration) {
    if !pidfd_exited(pidfd, Instant::now() + grace) {
        // SAFETY: pidfd_send_signal reads only its arguments; a null info is allowed.
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            );
        }
        if !pidfd_exited(pidfd, Instant::now() + SHUTDOWN_GRACE) {
            return;
        }
    }
    // Reap it only if it is this process's own child; anyone else's waitid is ECHILD.
    // SAFETY: waitid writes only the siginfo it is given.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(
            libc::P_PIDFD,
            pidfd.as_raw_fd() as libc::id_t,
            &raw mut info,
            libc::WEXITED | libc::WNOHANG,
        );
    }
}

/// The executable that serves a window's publisher: the running image.
pub(crate) fn running_image() -> PathBuf {
    Path::new("/proc/self/exe").to_owned()
}

#[cfg(test)]
#[path = "unit/clipboard_publisher_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) use tests::{context as test_context, real_publisher};

#[cfg(test)]
type ReleaseObserver = (uuid::Uuid, Box<dyn FnOnce() + Send>);
#[cfg(test)]
pub(crate) static RELEASE_OBSERVER: Mutex<Option<ReleaseObserver>> = Mutex::new(None);
