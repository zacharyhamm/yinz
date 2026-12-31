//! A remote pane, which outlives the connection that asked for it.
//!
//! Phase 1 tied a pane to its connection: the connection ended, the pane ended.
//! That cannot survive a network, where a connection ending is routine and says
//! nothing about the process. So the pane lives here instead, in a registry
//! keyed by a token, and connections attach to and detach from it.
//!
//! The buffering lives here rather than in the supervisor on purpose. The
//! supervisor's ring is sized for warp handoffs measured in milliseconds
//! (256 KiB), and its `take()` resets the dropped count, so a second gap hides
//! the first. An outage is measured in minutes, and whether bytes were lost is
//! precisely what the reconnect needs to know.

use std::collections::{HashMap, VecDeque};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use yinz_types::internal_ids::ProcessId;

use crate::pty_host::client::PtyHostHandle;
use crate::pty_host::remote::protocol::{
    BrokerToServerMsg, HolderCheck, RemotePaneEntry, ResumeRefusal,
};
use crate::pty_host::remote::questions::{Asked, HookQuestions};
use crate::questions::HookQuestion;

/// How much output to keep for a pane whose server is not currently connected.
///
/// Generous compared to the supervisor's 256 KiB because it is covering a
/// different event: not a handoff, but an outage. A full-screen application
/// redrawing a 200x60 terminal costs on the order of 100 KiB per repaint, so
/// this holds a good many of them.
const REPLAY_CAPACITY: usize = 4 * 1024 * 1024;

/// How long a pane waits, unclaimed, before the broker gives up on it.
///
/// The whole point of the pane outliving its connection is that it can be picked
/// back up, so this is long. But it is not infinite: a server that crashed and
/// never came back would otherwise leave a process and a supervisor running
/// here forever, with nothing on this machine aware they were abandoned.
///
/// The session that lost the pane keeps trying for as long, see `reader::RECONNECT_FOR`.
pub(super) const ORPHAN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Overrides `ORPHAN_TIMEOUT`, so a test can watch a pane be reclaimed without
/// waiting half an hour for it.
///
/// A test seam rather than configuration: it is read here, on the machine
/// running the broker, so it has to be set in that machine's environment —
/// which is exactly the awkwardness that keeps it from being a real knob.
pub const ORPHAN_TIMEOUT_ENV: &str = "YINZ_REMOTE_ORPHAN_TIMEOUT_SECS";

/// The last `capacity` bytes the pane has produced, and how many it produced in
/// total.
///
/// The total is what makes an exact replay possible: a resuming server says how
/// many bytes it actually took delivery of, and the difference is either
/// something this buffer still holds or a hole that has to be admitted to.
pub struct OutputRing {
    buf: VecDeque<u8>,
    capacity: usize,
    produced: u64,
    /// Set for a pane that an earlier broker started. See [`Self::recovered`].
    recovered: Option<Recovered>,
}

struct Recovered {
    /// What the supervisor could not keep while no broker was there.
    dropped: u64,
    /// Where the output that this broker knows begins. `None` until a session has said how much
    /// it had.
    known_from: Option<u64>,
}

impl OutputRing {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            capacity,
            produced: 0,
            recovered: None,
        }
    }

    /// The ring of a pane whose broker died, with what the supervisor kept since.
    ///
    /// How much the pane had printed before is lost with the broker, and so is what that broker had
    /// read and not delivered. The first session to come back is taken at its word about the
    /// former, and told of a loss for the latter: without one it would continue a stream that may
    /// have a hole in it.
    pub(super) fn recovered(capacity: usize, buffered: &[u8], dropped: u64) -> Self {
        let mut ring = Self::new(capacity);
        ring.append(buffered);
        ring.recovered = Some(Recovered {
            dropped,
            known_from: None,
        });
        ring
    }

    /// Give the bytes of a recovered pane their place behind what a peer has taken.
    fn anchor(&mut self, received: u64) {
        let Some(recovered) = &mut self.recovered else {
            return;
        };
        // A session that has more than was ever counted here is another one than was asked before,
        // and the count began in the wrong place.
        if recovered.known_from.is_some() && received <= self.produced {
            return;
        }
        let evicted = match recovered.known_from {
            None => self.produced - self.buf.len() as u64,
            Some(_) => 0,
        };
        let known_from = received
            .saturating_add(1)
            .saturating_add(recovered.dropped)
            .saturating_add(evicted);
        recovered.known_from = Some(known_from);
        self.produced = known_from.saturating_add(self.buf.len() as u64);
    }

    /// Whether what a peer that has taken `received` lost cannot be counted.
    fn loss_is_a_lower_bound(&self, received: u64) -> bool {
        self.recovered
            .as_ref()
            .and_then(|recovered| recovered.known_from)
            .is_some_and(|known_from| received < known_from)
    }

    pub fn append(&mut self, bytes: &[u8]) {
        self.produced = self.produced.saturating_add(bytes.len() as u64);
        self.buf.extend(bytes);
        while self.buf.len() > self.capacity {
            let excess = self.buf.len() - self.capacity;
            self.buf.drain(..excess);
        }
    }

    pub fn produced(&self) -> u64 {
        self.produced
    }

    /// The bytes a peer that has taken `received` still needs, and how many were
    /// lost before this buffer could hold them.
    pub fn replay_from(&self, received: u64) -> (Vec<u8>, u64) {
        let oldest = self.produced.saturating_sub(self.buf.len() as u64);
        if received < oldest {
            // The gap is longer than the buffer. Everything between what they
            // have and what we still hold is gone.
            let dropped = oldest - received;
            return (self.buf.iter().copied().collect(), dropped);
        }
        // A peer claiming more than was ever produced is confused; treat it as
        // caught up rather than panicking on the subtraction.
        let skip = (received - oldest).min(self.buf.len() as u64) as usize;
        (self.buf.iter().skip(skip).copied().collect(), 0)
    }
}

/// Who, if anyone, this pane is talking to.
///
/// The middle state is the point of having one. A resuming connection owns the
/// pane from the moment it is accepted, but must not be written to by the pumps
/// until the replay it is owed has reached it — otherwise new output overtakes
/// the catch-up and the server sees an `Output` frame where it demanded a
/// `Resumed`.
enum WireState {
    // The timer and connection state must change atomically across detach and resume.
    Detached {
        since: Option<Instant>,
    },
    /// Accepted, being brought up to date. `is_attached`, but not writable.
    Attaching(Holder),
    Attached(super::broker::Wire, Holder),
    /// Claimed by the orphan reaper, but not yet terminated.
    Terminating,
}

impl WireState {
    fn holder(&self) -> Option<&Holder> {
        match self {
            WireState::Detached { .. } | WireState::Terminating => None,
            WireState::Attaching(holder) | WireState::Attached(_, holder) => Some(holder),
        }
    }

    fn generation(&self) -> Option<u64> {
        self.holder().map(|holder| holder.generation)
    }
}

/// The connection that holds a pane.
struct Holder {
    generation: u64,
    /// See `ServerToBrokerMsg::Resume::owner`.
    owner: Option<String>,
    /// Whether the session can be offered questions.
    questions: bool,
    /// Whether these can be requests to use a tool.
    permissions: bool,
    /// The wire's socket, to end the connection without waiting for the wire: a write that a dead
    /// peer has stalled keeps that locked for seconds.
    socket: Option<UnixStream>,
}

impl Holder {
    fn new(generation: u64, owner: Option<String>, wire: &super::broker::Wire) -> Self {
        Self {
            generation,
            owner,
            questions: false,
            permissions: false,
            socket: wire.lock().ok().and_then(|socket| socket.try_clone().ok()),
        }
    }

    /// End the connection, which also returns the read its control pump is blocked in.
    fn hang_up(&self) {
        if let Some(socket) = &self.socket {
            // Fails only if the peer has already closed it.
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

/// The owners that have asked for a pane and been given it. See `ServerToBrokerMsg::Resume::owner`.
///
/// Being given the pane is not yet having it: the link can fail before the session hears of it, and
/// a session that has no place for the pane gives it back. The owner before must then still get it
/// by itself, so it is replaced only once the new one has been heard from.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Owners {
    known: Vec<Owner>,
    /// The one that was given the pane last. An older session names none.
    latest: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Owner {
    id: String,
    /// Another owner has been heard from since.
    replaced: bool,
}

impl Owners {
    fn is_replaced(&self, id: &Option<String>) -> bool {
        self.known
            .iter()
            .any(|owner| owner.replaced && Some(&owner.id) == id.as_ref())
    }

    fn claim(&mut self, id: &Option<String>) {
        if let Some(id) = id
            && !self.known.iter().any(|owner| owner.id == *id)
        {
            self.known.push(Owner {
                id: id.clone(),
                replaced: false,
            });
        }
        self.latest.clone_from(id);
    }

    /// Whether an owner before the latest could still come back for the pane.
    fn is_contested(&self) -> bool {
        self.known
            .iter()
            .any(|owner| !owner.replaced && Some(&owner.id) != self.latest.as_ref())
    }

    /// The pane is the latest owner's. An older session, which names none, replaces the others too.
    fn settle(&mut self) {
        for owner in &mut self.known {
            owner.replaced |= Some(&owner.id) != self.latest.as_ref();
        }
    }
}

/// What a resuming connection should do next.
pub enum ResumeStep {
    /// Bytes it has still to be sent before it can be attached.
    Replay { bytes: Vec<u8>, dropped: u64 },
    /// Caught up, and now attached. The pumps carry it from here.
    Attached,
    /// A newer connection claimed the pane while this one was catching up.
    Superseded,
}

/// One pane on this machine.
pub struct PaneSession {
    pub token: String,
    /// How the pane's command reads, after the default shell has been resolved.
    ///
    /// Kept so `ListPanes` can describe a pane to someone hunting for one they
    /// lost. Recorded rather than derived on demand because the only other
    /// place it exists is the supervisor's copy, on the far side of a handle
    /// this would have to lock to ask.
    pub command: String,
    pub argv: Vec<String>,
    handle: Mutex<PtyHostHandle>,
    pub(super) detected_theme: Mutex<Option<yinz_types::agent::theme::DetectedAgentTheme>>,
    /// Kept alive for as long as the pane exists. Both pumps borrow the raw
    /// descriptor; if either owned it, its exit would close a number the other
    /// might still be using — and by then it could belong to another pane.
    _master: OwnedFd,
    master_fd: RawFd,
    pub child_pid: ProcessId,
    ring: Mutex<OutputRing>,
    output_changed: Condvar,
    /// Who the pane is talking to, and which connection that is.
    wire: Mutex<WireState>,
    /// Locked while `wire` is, or alone.
    owners: Mutex<Owners>,
    /// Bumped for every connection that claims the pane, so a connection that
    /// ended can be told from the one that replaced it.
    generation: AtomicU64,
    /// The last connection a frame arrived on, and how many did.
    heard: Mutex<(u64, u64)>,
    heard_cv: Condvar,
    child_exit: Mutex<Option<Option<i32>>>,
    /// Set once the pty has been read to its end, so nothing the child wrote is
    /// still on its way here.
    output_drained: AtomicBool,
    output_drained_wait: Mutex<()>,
    output_drained_cv: Condvar,
    /// Set once the exit has actually been put on a wire, so the two things that
    /// might do it — the quit callback and the output pump — cannot both.
    exit_reported: AtomicBool,
    /// The last git probe, kept so a reconnecting server gets the pane's project
    /// straight away rather than waiting for its cwd to happen to change.
    git_probe: Mutex<Option<(super::status::GitProbe, Option<String>)>>,
    git_probe_target: Mutex<Option<(String, Option<String>)>>,
    terminated: AtomicBool,
    /// Held for every write to the pty, and while the pane changes hands.
    input: Mutex<()>,
    /// Locked before `wire`, and while a change is sent, so that a session hears of every change
    /// in order.
    questions: Mutex<HookQuestions>,
}

impl PaneSession {
    /// Born detached. The connection that asked for the pane attaches only once
    /// it has been told the pane exists, so nothing can reach the wire ahead of
    /// the `Spawned` that names it.
    ///
    /// The orphan timer starts `None` rather than being set by `detach_if()`:
    /// that is what keeps the reaper away from a pane in the moment between
    /// being built and being attached.
    pub fn new(
        token: String,
        argv: Vec<String>,
        handle: PtyHostHandle,
        master: OwnedFd,
        child_pid: ProcessId,
    ) -> Self {
        let ring = OutputRing::new(REPLAY_CAPACITY);
        Self::with_output(token, argv, handle, master, child_pid, ring, None)
    }

    /// A pane that an earlier broker started, taken over from its supervisor. Nobody is attached,
    /// so only legacy supervisors without an orphan clock start the timer here.
    pub(super) fn recovered(
        token: String,
        argv: Vec<String>,
        attached: crate::pty_host::client::AttachedHost,
    ) -> Self {
        let ring =
            OutputRing::recovered(REPLAY_CAPACITY, &attached.buffered, attached.dropped_bytes);
        let since = attached.orphaned_since.unwrap_or_else(Instant::now);
        let mut session = Self::with_output(
            token,
            argv,
            attached.handle,
            attached.master,
            attached.child_pid,
            ring,
            Some(since),
        );
        session.owners = Mutex::new(attached.owners.unwrap_or_default());
        session
    }

    fn with_output(
        token: String,
        argv: Vec<String>,
        handle: PtyHostHandle,
        master: OwnedFd,
        child_pid: ProcessId,
        ring: OutputRing,
        since: Option<Instant>,
    ) -> Self {
        let master_fd = master.as_raw_fd();
        Self {
            token,
            command: argv.join(" "),
            argv,
            handle: Mutex::new(handle),
            detected_theme: Mutex::new(None),
            _master: master,
            master_fd,
            child_pid,
            ring: Mutex::new(ring),
            output_changed: Condvar::new(),
            wire: Mutex::new(WireState::Detached { since }),
            owners: Mutex::new(Owners::default()),
            generation: AtomicU64::new(0),
            heard: Mutex::new((0, 0)),
            heard_cv: Condvar::new(),
            child_exit: Mutex::new(None),
            output_drained: AtomicBool::new(false),
            output_drained_wait: Mutex::new(()),
            output_drained_cv: Condvar::new(),
            exit_reported: AtomicBool::new(false),
            git_probe: Mutex::new(None),
            git_probe_target: Mutex::new(None),
            terminated: AtomicBool::new(false),
            input: Mutex::new(()),
            questions: Mutex::default(),
        }
    }

    pub(super) fn lock_input(&self) -> std::sync::MutexGuard<'_, ()> {
        self.input
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Have writes to the pty return instead of waiting for room.
    ///
    /// The flag belongs to the open file, which the supervisor shares. It sets the flag itself when
    /// it reads the pty, which it does only while no broker is attached. The program in the pane
    /// has the other end, which is a file of its own.
    pub(super) fn make_master_nonblocking(&self) -> nix::Result<()> {
        use nix::fcntl::{fcntl, FcntlArg, OFlag};
        let flags = OFlag::from_bits_retain(fcntl(&self._master, FcntlArg::F_GETFL)?);
        if !flags.contains(OFlag::O_NONBLOCK) {
            fcntl(&self._master, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        }
        Ok(())
    }

    pub fn master_fd(&self) -> RawFd {
        self.master_fd
    }

    pub(super) fn resize(&self, size: &nix::pty::Winsize, temporary: bool) -> nix::Result<()> {
        // Wait here: SSH can deliver both sizes together and SIGWINCH can coalesce.
        // Bound the wait for a program that draws nothing on a resize.
        let ring = temporary.then(|| self.ring.lock().ok()).flatten();
        crate::pty_host::terminal::resize(self.master_fd, size)?;
        if let Some(ring) = ring {
            let before = ring.produced();
            let _ =
                self.output_changed
                    .wait_timeout_while(ring, Duration::from_millis(100), |ring| {
                        ring.produced() == before
                    });
        }
        Ok(())
    }

    /// Buffer output and choose its live recipient under the same lock used by
    /// `resume_step`. Otherwise a reconnect can replay this chunk and attach
    /// before the pump selects its wire, delivering the chunk twice.
    pub fn append_output(&self, bytes: &[u8]) -> Option<(super::broker::Wire, u64)> {
        let mut ring = self.ring.lock().ok()?;
        ring.append(bytes);
        self.output_changed.notify_all();
        self.wire_and_generation()
    }

    /// The wire to send on right now, if one is ready to be written to.
    ///
    /// Cloned out rather than held, so a send never keeps the slot locked while
    /// it blocks on a socket. `None` while a connection is still catching up:
    /// its replay has to land before anything newer does.
    pub fn wire(&self) -> Option<super::broker::Wire> {
        self.wire_and_generation().map(|(wire, _)| wire)
    }

    pub fn wire_and_generation(&self) -> Option<(super::broker::Wire, u64)> {
        match self.wire.lock() {
            Ok(slot) => match &*slot {
                WireState::Attached(wire, holder) => Some((wire.clone(), holder.generation)),
                WireState::Attaching(_) | WireState::Detached { .. } | WireState::Terminating => {
                    None
                },
            },
            Err(_) => None,
        }
    }

    /// Attach a connection that has nothing to catch up on.
    pub fn attach(&self, wire: super::broker::Wire, owner: Option<String>) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.owners().claim(&owner);
        let holder = Holder::new(generation, owner, &wire);
        if let Ok(mut slot) = self.wire.lock() {
            *slot = WireState::Attached(wire, holder);
        }
        self.report_session();
        generation
    }

    fn owners(&self) -> std::sync::MutexGuard<'_, Owners> {
        // Every change to the list is complete in itself, so a panic elsewhere cannot spoil it.
        self.owners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Claim the pane for a connection that still owes it a replay.
    ///
    /// It counts as attached from here — a second resume must be refused — but
    /// the pumps stay quiet until `resume_step` says it is caught up.
    ///
    /// The exception is a second resume by the same `owner`. It has lost the connection that holds
    /// the pane, whether or not this machine has heard of it, so that one is ended and replaced.
    /// Its pumps may notice at any later time, but whatever they still do to the pane names their
    /// own generation, and is ignored.
    ///
    /// An owner that another one has replaced is refused whether or not the pane is attached. See
    /// [`Self::settle_owner`].
    pub fn try_begin_attach(
        &self,
        wire: &super::broker::Wire,
        owner: Option<String>,
    ) -> Result<u64, ResumeRefusal> {
        let mut slot = self.wire.lock().map_err(|_| ResumeRefusal::Unknown)?;
        if matches!(&*slot, WireState::Terminating) {
            return Err(ResumeRefusal::Unknown);
        }
        if self.owners().is_replaced(&owner) {
            return Err(ResumeRefusal::AdoptedElsewhere);
        }
        match &*slot {
            WireState::Detached { .. } | WireState::Terminating => {},
            WireState::Attaching(holder) | WireState::Attached(_, holder) => {
                if owner.is_none() || holder.owner != owner {
                    return Err(ResumeRefusal::AlreadyAttached);
                }
                log::info!(
                    "remote pane {} was picked up again by the session that already held it",
                    self.token
                );
                holder.hang_up();
            },
        }
        let generation = {
            // The last write for the connection before is over, and it finds itself superseded
            // before the next.
            let _input = self.lock_input();
            self.generation.fetch_add(1, Ordering::SeqCst) + 1
        };
        self.owners().claim(&owner);
        *slot = WireState::Attaching(Holder::new(generation, owner, wire));
        // Asking for the pane is a sign of life, also to a check of the connection it replaces.
        self.note_heard(generation);
        drop(slot);
        self.report_session();
        Ok(generation)
    }

    /// The owner behind a connection has been heard from, so nobody before it gets the pane back.
    ///
    /// That holds even if the connection has been detached since. A write that fails detaches it,
    /// possibly before what the session had already sent is read.
    pub fn settle_owner(&self, generation: u64) {
        // Locked, so that nobody claims the pane in between.
        if let Ok(slot) = self.wire.lock()
            && !self.is_superseded(generation)
            && self.owners().is_contested()
        {
            self.owners().settle();
            drop(slot);
            self.report_session();
        }
    }

    /// Whether the owner behind a connection has to be heard from before the pane is its own, and
    /// can be asked.
    pub fn owner_is_unsettled(&self, generation: u64) -> bool {
        self.wire.lock().is_ok_and(|slot| {
            slot.holder().is_some_and(|holder| {
                holder.generation == generation
                    && holder.owner.is_some()
                    && self.owners().is_contested()
            })
        })
    }

    /// Whether a connection has the pane, or is being brought up to date to have it.
    pub fn is_held_by(&self, generation: u64) -> bool {
        self.wire
            .lock()
            .is_ok_and(|slot| slot.generation() == Some(generation))
    }

    /// Whether a later connection has claimed the pane since `generation` did.
    pub fn is_superseded(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) > generation
    }

    /// Record that a frame arrived on a connection, so its peer is alive.
    pub fn note_heard(&self, generation: u64) {
        if let Ok(mut heard) = self.heard.lock() {
            if heard.0 < generation {
                *heard = (generation, 0);
            }
            if heard.0 == generation {
                heard.1 += 1;
                self.heard_cv.notify_all();
            }
        }
    }

    fn heard_from(&self, generation: u64) -> u64 {
        match self.heard.lock() {
            Ok(heard) if heard.0 == generation => heard.1,
            _ => 0,
        }
    }

    /// Ask whoever holds the pane for a sign of life, and detach it if none comes in `timeout`.
    /// See `ServerToBrokerMsg::CheckHolder`.
    pub fn check_holder(&self, timeout: Duration) -> HolderCheck {
        let (wire, generation) = match self.wire.lock().as_deref() {
            Ok(WireState::Detached { .. }) => return HolderCheck::Free,
            Ok(WireState::Attached(_, holder) | WireState::Attaching(holder))
                if holder.owner.is_none() =>
            {
                return HolderCheck::CannotAsk;
            },
            Ok(WireState::Attached(wire, holder)) => (wire.clone(), holder.generation),
            // Being resumed this moment, or reclaimed.
            Ok(WireState::Attaching(_) | WireState::Terminating) | Err(_) => {
                return HolderCheck::Attached;
            },
        };
        // The session keeps the pane of an exited command on screen without reading from it.
        if self.child_exit().is_some() {
            return HolderCheck::Attached;
        }
        let before = self.heard_from(generation);
        if super::broker::send(&wire, &BrokerToServerMsg::Ping).is_ok()
            && let Ok(heard) = self.heard.lock()
        {
            // A connection that replaces this one is heard as well: the session came back.
            let answered = self
                .heard_cv
                .wait_timeout_while(heard, timeout, |heard| *heard <= (generation, before))
                .is_ok_and(|(_, wait)| !wait.timed_out());
            if answered {
                return HolderCheck::Attached;
            }
        }
        let Ok(mut slot) = self.wire.lock() else {
            return HolderCheck::Attached;
        };
        match slot.holder() {
            Some(holder) if holder.generation != generation => HolderCheck::Attached,
            holder => {
                if let Some(holder) = holder {
                    log::info!(
                        "the session attached to remote pane {} did not answer; detaching it",
                        self.token
                    );
                    holder.hang_up();
                    *slot = WireState::Detached {
                        since: Some(Instant::now()),
                    };
                    drop(slot);
                    self.report_session();
                }
                HolderCheck::Free
            },
        }
    }

    /// The next thing a resuming connection owes, or the news that it is done.
    ///
    /// The emptiness check and the attach happen under the ring lock together,
    /// and that is the whole point: a chunk the pump appends either lands before
    /// the check, and so is in this replay, or after the attach, and so the pump
    /// sends it. It cannot fall between the two and be sent by neither.
    ///
    /// No socket write happens under that lock. The connection this replaces may
    /// be blocked writing to a peer that has gone away without saying so, and
    /// that write must never be able to hold up the reconnect replacing it.
    pub fn resume_step(
        &self,
        sent_upto: u64,
        wire: &super::broker::Wire,
        generation: u64,
    ) -> ResumeStep {
        let Ok(ring) = self.ring.lock() else {
            return ResumeStep::Superseded;
        };
        let (bytes, dropped) = ring.replay_from(sent_upto);
        if !bytes.is_empty() {
            return ResumeStep::Replay { bytes, dropped };
        }
        match self.wire.lock() {
            Ok(mut slot) => match slot.generation() {
                Some(current) if current == generation => {
                    let claimed =
                        std::mem::replace(&mut *slot, WireState::Detached { since: None });
                    if let WireState::Attaching(holder) | WireState::Attached(_, holder) = claimed {
                        *slot = WireState::Attached(wire.clone(), holder);
                    }
                    ResumeStep::Attached
                },
                _ => ResumeStep::Superseded,
            },
            Err(_) => ResumeStep::Superseded,
        }
    }

    /// Detach without ending anything. The pane keeps running and keeps
    /// buffering; only the orphan timer starts.
    ///
    /// Ignored unless the caller is the connection currently holding the pane.
    /// A connection that has already been replaced must not clear its
    /// successor's wire — that would silence a healthy pane and, worse, start
    /// an orphan clock that reaps it out from under a server that is right
    /// there watching it.
    pub fn detach_if(&self, generation: u64) {
        if let Ok(mut slot) = self.wire.lock() {
            if slot.generation() != Some(generation) {
                return;
            }
            *slot = WireState::Detached {
                since: Some(Instant::now()),
            };
            drop(slot);
            self.report_session();
        }
    }

    /// Serialize reports before sampling the wire, so a late disconnect cannot undo a resume.
    fn report_session(&self) {
        let Ok(mut handle) = self.handle.lock() else {
            return;
        };
        let Ok(slot) = self.wire.lock() else {
            return;
        };
        let attached = slot.generation().is_some();
        let owners = self.owners().clone();
        drop(slot);
        if let Err(e) = handle.broker_session(attached, owners) {
            log::warn!(
                "could not update the supervisor for pane {}: {e:#}",
                self.token
            );
        }
    }

    pub fn is_attached(&self) -> bool {
        self.wire
            .lock()
            .map(|slot| slot.generation().is_some())
            .unwrap_or(false)
    }

    /// What a resuming peer that has taken `received` still needs, how many bytes are lost, and
    /// whether that is only the least it can be.
    pub fn begin_replay(&self, received: u64) -> (Vec<u8>, u64, bool) {
        self.ring
            .lock()
            .map(|mut ring| {
                ring.anchor(received);
                let (replay, dropped) = ring.replay_from(received);
                (replay, dropped, ring.loss_is_a_lower_bound(received))
            })
            .unwrap_or_else(|_| (Vec::new(), 0, false))
    }

    pub fn set_child_exit(&self, status: Option<i32>) {
        if let Ok(mut slot) = self.child_exit.lock()
            && slot.is_none()
        {
            *slot = Some(status);
        }
        self.questions().clear();
    }

    fn questions(&self) -> std::sync::MutexGuard<'_, HookQuestions> {
        // Every change to the list is complete in itself, so a panic elsewhere cannot spoil it.
        self.questions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Record that the session behind a connection can be offered questions, and whether it can be
    /// offered permission requests too.
    pub(super) fn accept_questions(&self, generation: u64, permissions: bool) {
        if let Ok(mut slot) = self.wire.lock()
            && let WireState::Attaching(holder) | WireState::Attached(_, holder) = &mut *slot
            && holder.generation == generation
        {
            holder.questions = true;
            holder.permissions = permissions;
        }
    }

    /// Send a change to the attached session, if that has been told of what was open before.
    fn announce(&self, questions: &HookQuestions, msg: &BrokerToServerMsg) {
        if let Some((wire, generation)) = self.wire_and_generation()
            && questions.offered_to == Some(generation)
        {
            // A failure ends the connection, whose control pump then detaches the pane.
            let _ = super::broker::send(&wire, msg);
        }
    }

    /// Open a hook's question. The error is meant for the hook.
    pub(super) fn open_question(&self, question: HookQuestion) -> Result<Asked, String> {
        let mut questions = self.questions();
        // Both are set before the list is cleared.
        if self.child_exit().is_some() || self.is_terminated() {
            return Err("the pane's process has exited".to_owned());
        }
        let permission = question.permission.is_some();
        if self.wire.lock().is_ok_and(|slot| {
            matches!(&*slot, WireState::Attached(_, holder)
                if !holder.questions || (permission && !holder.permissions))
        }) {
            return Err(format!(
                "the session attached to this pane cannot show {}",
                question.plural()
            ));
        }
        let asked = questions.add(question.clone())?;
        self.announce(&questions, &BrokerToServerMsg::QuestionOffered { question });
        Ok(asked)
    }

    /// Tell a connection that has just been attached of every open question. If its session cannot
    /// show them, they are withdrawn, so that no hook waits for it.
    pub(super) fn offer_questions(
        &self,
        generation: u64,
    ) -> yinz_runtime::errors::prelude::Result<()> {
        let mut questions = self.questions();
        let (wire, permissions) = match self.wire.lock().as_deref() {
            Ok(WireState::Attached(wire, holder))
                if holder.generation == generation && holder.questions =>
            {
                (wire.clone(), holder.permissions)
            },
            Ok(WireState::Attached(_, holder)) if holder.generation == generation => {
                questions.clear();
                return Ok(());
            },
            _ => return Ok(()),
        };
        if !permissions {
            questions.withdraw_permissions();
        }
        questions.offered_to = Some(generation);
        for question in questions.all() {
            let question = question.clone();
            super::broker::send(&wire, &BrokerToServerMsg::QuestionOffered { question })?;
        }
        super::broker::send(&wire, &BrokerToServerMsg::QuestionsCurrent)
    }

    /// Withdraw a question. Returns whether it was still open.
    pub(super) fn close_question(&self, token: &str) -> bool {
        let mut questions = self.questions();
        let open = questions.remove(token);
        if open {
            let token = token.to_owned();
            self.announce(&questions, &BrokerToServerMsg::QuestionClosed { token });
        }
        open
    }

    /// Pass the attached session's answer on to the hook's thread, which reports the result.
    pub(super) fn answer_question(&self, token: String, answer: serde_json::Value) {
        let known = self.questions().answer(&token, answer);
        if !known {
            self.report_answer(token, false);
        }
    }

    pub(super) fn report_answer(&self, token: String, delivered: bool) {
        let questions = self.questions();
        self.announce(
            &questions,
            &BrokerToServerMsg::QuestionAnswered { token, delivered },
        );
    }

    pub fn child_exit(&self) -> Option<Option<i32>> {
        self.child_exit.lock().ok().and_then(|s| *s)
    }

    /// The pty gave up its end. Nothing the child wrote is still in flight.
    pub fn mark_output_drained(&self) {
        self.output_drained.store(true, Ordering::SeqCst);
        if let Ok(_guard) = self.output_drained_wait.lock() {
            self.output_drained_cv.notify_all();
        }
    }

    pub fn wait_for_output_drained(&self, timeout: Duration) -> bool {
        if self.output_drained.load(Ordering::SeqCst) {
            return true;
        }
        let Ok(guard) = self.output_drained_wait.lock() else {
            return false;
        };
        let _ = self
            .output_drained_cv
            .wait_timeout_while(guard, timeout, |_| {
                !self.output_drained.load(Ordering::SeqCst)
            });
        self.output_drained.load(Ordering::SeqCst)
    }

    /// The exit status, but only once it is safe to send.
    ///
    /// Both facts have to be in: that the child went, and that everything it
    /// wrote has been read. Reporting on the first alone races the output pump,
    /// and the server stops reading at `ChildExited` — so a pane that printed
    /// and exited in the same breath would show nothing at all.
    pub fn exit_is_reportable(&self) -> Option<Option<i32>> {
        if !self.output_drained.load(Ordering::SeqCst) {
            return None;
        }
        self.child_exit()
    }

    /// Take the right to send the exit. True for the first caller only.
    pub fn claim_exit_report(&self) -> bool {
        !self.exit_reported.swap(true, Ordering::SeqCst)
    }

    pub fn request_git_probe(&self, cwd: String, refresh_token: Option<String>) {
        if let Ok(mut target) = self.git_probe_target.lock() {
            *target = Some((cwd, refresh_token));
        }
    }

    pub fn git_probe_target(&self) -> Option<(String, Option<String>)> {
        self.git_probe_target
            .lock()
            .ok()
            .and_then(|target| target.clone())
    }

    pub fn set_git_probe(&self, probe: super::status::GitProbe, refresh_token: Option<String>) {
        if let Ok(mut slot) = self.git_probe.lock() {
            *slot = Some((probe, refresh_token));
        }
    }

    pub fn git_probe(&self) -> Option<(super::status::GitProbe, Option<String>)> {
        self.git_probe.lock().ok().and_then(|p| p.clone())
    }

    pub(super) fn theme_replies(&self) -> Arc<Mutex<crate::pty_host::ThemeReplies>> {
        self.handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .resolved_theme
            .clone()
    }

    pub fn retain_agent_theme(
        &self,
        event: yinz_types::agent::theme::AgentThemeEvent,
    ) -> yinz_runtime::errors::prelude::Result<()> {
        use yinz_runtime::errors::prelude::*;
        if let Some(state) = self.detected_theme.lock().to_anyhow()?.as_mut()
            && state.launch_id == event.launch_id
        {
            state.snapshot = event.snapshot.clone();
        }
        self.handle.lock().to_anyhow()?.retain_agent_theme(event)
    }
    pub fn terminate(&self) {
        if self.terminated.swap(true, Ordering::SeqCst) {
            return;
        }
        self.questions().clear();
        if let Ok(mut handle) = self.handle.lock() {
            handle.terminate();
        }
    }

    /// Give the pane back to its supervisor, for a broker that cannot serve it after all.
    pub(super) fn abandon(&self) {
        if self.terminated.swap(true, Ordering::SeqCst) {
            return;
        }
        self.questions().clear();
        if let Ok(mut handle) = self.handle.lock() {
            handle.let_go();
        }
    }

    pub fn is_terminated(&self) -> bool {
        self.terminated.load(Ordering::SeqCst)
    }

    fn orphaned_for(&self) -> Option<Duration> {
        self.wire.lock().ok().and_then(|slot| match &*slot {
            WireState::Detached { since } => since.map(|t| t.elapsed()),
            _ => None,
        })
    }

    fn try_claim_expired_orphan(&self, timeout: Duration) -> bool {
        let Ok(mut slot) = self.wire.lock() else {
            return false;
        };
        let WireState::Detached { since: Some(since) } = &*slot else {
            return false;
        };
        if since.elapsed() < timeout {
            return false;
        }
        *slot = WireState::Terminating;
        true
    }
}

/// Every pane this broker holds.
#[derive(Default)]
pub struct PaneRegistry {
    pub(super) recovery: Option<super::recovery::Recovery>,
    panes: Mutex<HashMap<String, Arc<PaneSession>>>,
}

impl PaneRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn with_recovery(recovery: Option<super::recovery::Recovery>) -> Self {
        Self {
            recovery,
            ..Self::default()
        }
    }

    /// Add a pane unless one with its token is there.
    pub(super) fn insert_new(&self, session: &Arc<PaneSession>) -> bool {
        let Ok(mut panes) = self.panes.lock() else {
            return false;
        };
        match panes.entry(session.token.clone()) {
            std::collections::hash_map::Entry::Occupied(_) => false,
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(session.clone());
                true
            },
        }
    }

    pub fn insert(&self, session: Arc<PaneSession>) {
        if let Ok(mut panes) = self.panes.lock() {
            panes.insert(session.token.clone(), session);
        }
    }

    pub fn get(&self, token: &str) -> Option<Arc<PaneSession>> {
        self.panes.lock().ok()?.get(token).cloned()
    }

    pub fn remove(&self, token: &str) -> Option<Arc<PaneSession>> {
        self.panes.lock().ok()?.remove(token)
    }

    pub fn len(&self) -> usize {
        self.panes.lock().map(|p| p.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Describe every pane this broker holds, for `ListPanes`.
    ///
    /// Sorted by token so two calls read the same way and a person scanning the
    /// output of one host after another is not re-reading a shuffled list.
    pub fn entries(&self) -> Vec<RemotePaneEntry> {
        let Ok(panes) = self.panes.lock() else {
            return Vec::new();
        };
        let mut entries: Vec<RemotePaneEntry> = panes
            .values()
            .map(|session| RemotePaneEntry {
                pane_token: session.token.clone(),
                command: session.command.clone(),
                argv: Some(session.argv.clone()),
                attached: session.is_attached(),
                unattached_secs: session.orphaned_for().map(|elapsed| elapsed.as_secs()),
            })
            .collect();
        entries.sort_by(|a, b| a.pane_token.cmp(&b.pane_token));
        entries
    }

    /// Terminate panes nobody has come back for. Returns how many were reclaimed.
    pub fn reap_orphans(&self, timeout: Duration) -> usize {
        let expired: Vec<Arc<PaneSession>> = match self.panes.lock() {
            Ok(panes) => panes
                .values()
                .filter(|session| session.try_claim_expired_orphan(timeout))
                .cloned()
                .collect(),
            Err(_) => return 0,
        };
        for session in &expired {
            log::info!(
                "reclaiming remote pane {} — nothing has picked it up in {:?}",
                session.token,
                timeout
            );
            session.terminate();
            self.remove(&session.token);
        }
        expired.len()
    }
}

pub fn orphan_timeout() -> Duration {
    match std::env::var(ORPHAN_TIMEOUT_ENV) {
        Ok(secs) => {
            match secs.trim().parse::<u64>() {
                // Zero would reclaim a pane the instant its connection dropped,
                // which is the one thing this timeout exists to prevent, so it is
                // treated as "unset" rather than obeyed.
                Ok(secs) if secs > 0 => Duration::from_secs(secs),
                _ => {
                    log::warn!("ignoring {ORPHAN_TIMEOUT_ENV}={secs:?}: expected a positive number of seconds");
                    ORPHAN_TIMEOUT
                },
            }
        },
        Err(_) => ORPHAN_TIMEOUT,
    }
}

#[cfg(test)]
#[path = "../../unit/pty_host_remote_session_tests.rs"]
mod pty_host_remote_session_tests;
