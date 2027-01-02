//! Recovery of a forwarded attachment lost after its first frame.
//!
//! The window keeps its last frame under a reconnecting overlay, releases the lost forward and
//! retries with the TTY client's backoff, attempt deadline and permanent-failure policy. Each
//! attempt prepares a replacement forward to the same host and session through the launcher's
//! [`Reattach`], opens the attachment at the window's current grid, and is staged as a
//! [`PendingSwitch`]: it is adopted only after a fresh native negotiation and a full first
//! repaint. Input while recovering reaches no session and is never resent.
//!
//! A QUIC tunnel that loses contact is not lost yet, because it resumes. Meanwhile the window
//! stays attached, takes input and shows how long the [`Silence`] has lasted. Recovery starts only
//! once the tunnel's helper exits or a write stalls.
//!
//! A switch to a session on an SSH host opens the same way, as a [`RemoteOpening`], but beside
//! the session on screen, which keeps its input and its frames. A `SwitchSession` stages one on
//! the window's own host, and a session request one on any host, see [`session_requests`]. Its
//! owner is a [`StagedRemote`], which releases it off the window thread wherever the switch ends.
//! Such a switch is not a recovery: it is tried once, and its failure leaves the window where it
//! was. If the session on screen is lost meanwhile, the switch is dropped, and the window says so
//! once it has reconnected or ended. Once it is adopted, recovery belongs to the host of the session
//! on screen, or is gone if that session is local, see [`App::adopt_machine`].
use super::restart::DETACH_WRITE_LIMIT;
use super::*;
use crate::remote::Reattach;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use yinz_client::remote_failure::{
    with_host_key_hint, BootstrapCategory, BootstrapError, ConnectionFailure, FailureKind,
};
use yinz_client::remote_recovery::{Backoff, ATTEMPT_TIMEOUT, WRITE_TIMEOUT};
use yinz_client::remote_sessions::{
    relay_may_expire, PreparedRemote, RemoteTarget, TunnelReport, TunnelStatus, CONNECT_BUDGET,
};

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoveryEvent {
    ReaderWaitingForSpace(u64),
    ReaderFinished(u64),
    WorkerJoined(u64),
    CancelClaimed,
    /// Sent by a [`Teardowns`] thread before it releases anything.
    TearingDown,
}

#[cfg(test)]
pub(super) type RecoveryObserver = Arc<dyn Fn(RecoveryEvent) + Send + Sync>;

/// How long the reconnecting overlay is shown before its cancel chord counts, and how long a
/// recovery's stop screen ignores Esc, so a key typed or held as the link drops ends nothing.
pub(super) const RECOVERY_CANCEL_ARMING: Duration = Duration::from_secs(1);

/// How far the wall clock must run ahead of the monotonic clock between two samples for the
/// machine to count as having slept, as for the TTY client.
const SUSPEND_THRESHOLD: Duration = Duration::from_secs(5);

/// How often a connected recoverable window samples the suspend detector and reads its tunnel's
/// status while otherwise idle. It bounds how soon after a resume a stale SSH forward is noticed,
/// and how old a tunnel's report can be.
pub(super) const SUSPEND_POLL: Duration = Duration::from_millis(500);

/// How long the session that an adopted switch left gets to close its attachment before the forward
/// goes. On a slower link the session sees the connection drop, which it treats as a detach.
pub(super) const SWITCH_RELEASE_LIMIT: Duration = Duration::from_millis(500);

/// Detects a machine sleep between two samples by comparing clocks, not by measuring the gap
/// between event-loop wakes. [`Instant`] excludes sleep on Linux (`CLOCK_MONOTONIC`) and macOS
/// (`CLOCK_UPTIME_RAW`), while the wall clock keeps running, so only a sleep, or a forward wall
/// clock step, opens a difference. A throttled or hidden window (App Nap, occlusion, scheduler
/// stalls) wakes late but advances both clocks alike, so it never counts. Were a platform's
/// `Instant` to count sleep, nothing would be detected here, and the loss would still surface
/// as EOF or a timed-out write.
#[derive(Default)]
pub(super) struct SuspendDetector {
    last: Option<(SystemTime, Instant)>,
}

impl SuspendDetector {
    /// Record a sample; how long the machine slept since the previous one, if it did. A
    /// backwards wall clock step only starts a new interval.
    pub(super) fn sample(&mut self, wall: SystemTime, now: Instant) -> Option<Duration> {
        let last = self.last.replace((wall, now))?;
        Self::sleep_between(last, (wall, now))
    }

    fn sleep_between(
        (last_wall, last_now): (SystemTime, Instant),
        (wall, now): (SystemTime, Instant),
    ) -> Option<Duration> {
        let wall_elapsed = wall.duration_since(last_wall).ok()?;
        let slept = wall_elapsed.saturating_sub(now.saturating_duration_since(last_now));
        (slept >= SUSPEND_THRESHOLD).then_some(slept)
    }
}

/// How long the current attachment's tunnel has heard nothing from its relay, time asleep
/// included. Add the live helper's detection delay to time since the last poll
/// that still read contact. A legacy relay can shorten that delay.
#[derive(Default)]
pub(super) struct Silence {
    last_contact: Option<Instant>,
    /// The helper reports transitions, so healthy polls can repeat this stamp indefinitely.
    last_restoration: Option<(SystemTime, Instant)>,
    /// Awake silence already counted by the helper when it reported the loss.
    lost: Option<Duration>,
    /// The helper is checking for a fresh datagram after a long sleep.
    checking: bool,
    slept: Duration,
    /// When the last sleep in `slept` was sampled.
    slept_at: Option<(SystemTime, Instant)>,
}

impl Silence {
    fn add_sleep(&mut self, slept: Duration, wall: SystemTime, now: Instant) {
        self.slept += slept;
        self.slept_at = Some((wall, now));
    }

    /// Take over what the tunnel reports at `now`.
    fn read(&mut self, report: TunnelReport, delay: Duration, now: Instant) {
        match report.status {
            TunnelStatus::CheckingContact => {
                self.lost = None;
                self.checking = true;
                self.last_contact = Some(now);
                return;
            },
            TunnelStatus::ContactLost => {
                self.checking = false;
                self.lost = Some(delay);
                self.last_contact.get_or_insert(now);
                return;
            },
            TunnelStatus::Ended => return,
            TunnelStatus::InContact => {
                // Even a pre-sleep restoration ends the previous outage.
                self.lost = None;
                self.checking = false;
                self.last_contact = Some(now);
            },
        }
        // Remember restorations even while awake. Comparing an old stamp to a
        // later wake would count intervening clock corrections against that sleep.
        let new_restoration = report.restored_at != self.last_restoration;
        // A report newer than this tick's clock sample can already be from
        // after a sleep the detector will only see on the next tick.
        self.last_restoration = report.restored_at.filter(|&(_, at)| at <= now);
        let Some(wake) = self.slept_at else {
            return;
        };
        // A new loss can still be pending. Keep only sleep since the helper
        // confirmed contact, even if both transitions fell between polls.
        if now.saturating_duration_since(wake.1) > delay + SUSPEND_POLL {
            self.slept = Duration::ZERO;
        } else if new_restoration && let Some(restored) = report.restored_at {
            let since = SuspendDetector::sleep_between(restored, wake).unwrap_or_default();
            self.slept = self.slept.min(since);
        }
        if self.slept.is_zero() {
            self.slept_at = None;
        }
    }

    /// The last tick that read contact, or the first that did not; `None` while in contact.
    pub(super) fn since(&self) -> Option<Instant> {
        self.last_contact.filter(|_| self.lost.is_some())
    }

    /// `None` while in contact.
    fn duration(&self, now: Instant) -> Option<Duration> {
        let awake = now.saturating_duration_since(self.since()?);
        Some(self.lost? + awake + self.slept)
    }
}

/// A recoverable window's policy state, kept across losses so the backoff carries over.
pub(super) struct Recovery {
    pub(super) host: String,
    pub(super) reattach: Reattach,
    pub(super) backoff: Backoff,
    pub(super) attempt_number: usize,
    /// Since when the current attachment has been healthy.
    pub(super) healthy_since: Option<Instant>,
    pub(super) silence: Silence,
    /// Whether a loss since the last presented attachment ended a contact notice, under which
    /// input may have been typed that nobody can deliver any more, or removed typed text that was
    /// drawn before the session showed it.
    typing_lost: bool,
    /// From loss until the replacement has been presented, including after adoption.
    pub(super) reconnecting: Option<Reconnecting>,
}

/// A lost attachment waiting for, or running, its next attempt.
pub(super) struct Reconnecting {
    /// The first successful presentation of this recovery overlay.
    presented_at: Option<Instant>,
    /// When the next attempt starts; `None` while one is staged.
    pub(super) next_retry: Option<Instant>,
}

impl Reconnecting {
    fn cancel_armed(&self, now: Instant) -> bool {
        self.presented_at
            .is_some_and(|presented| now >= presented + RECOVERY_CANCEL_ARMING)
    }
}

impl Recovery {
    pub(super) fn new(host: String, reattach: Reattach) -> Self {
        Self {
            host,
            reattach,
            backoff: Backoff::default(),
            attempt_number: 0,
            healthy_since: None,
            silence: Silence::default(),
            typing_lost: false,
            reconnecting: None,
        }
    }

    fn schedule(&mut self, now: Instant) {
        let delay = self.backoff.next_delay();
        if let Some(reconnecting) = &mut self.reconnecting {
            reconnecting.next_retry = Some(now + delay);
        }
    }
}

/// An attachment being opened over SSH beside whatever the window shows: its worker, and the
/// forward it prepared, which this slot alone owns until adoption moves it into the window.
pub(super) struct RemoteOpening {
    pub(super) host: String,
    cancelled: Arc<AtomicBool>,
    forward: Arc<Mutex<Option<PreparedRemote>>>,
    /// The grid the attachment opens at, kept current until the worker opens it.
    grid: Arc<Mutex<Size>>,
    worker: Option<std::thread::JoinHandle<()>>,
    #[cfg(test)]
    worker_joined: Option<Box<dyn FnOnce() + Send>>,
}

/// What [`RemoteOpening::start`] hands the [`PendingSwitch`] that stages it.
struct StartedOpening {
    opening: RemoteOpening,
    /// The opened connection, or why there is none.
    opened: Receiver<Result<(String, AttachedSender)>>,
    messages: ReaderMessages,
    handshake: session::Handshake,
}

/// A recovery attempt staged in a [`PendingSwitch`].
pub(super) struct Attempt {
    pub(super) number: usize,
    pub(super) opening: RemoteOpening,
}

/// The opening of a switch to a session on an SSH host, staged in a [`PendingSwitch`]. Dropping
/// it cancels the opening at once and releases it on a teardown thread, so whatever ends the
/// switch never waits for its `ssh` or worker on the window thread. The end of the run and an
/// exec wait for them in [`Teardowns::join`].
pub(super) struct StagedRemote {
    /// Taken only when this drops.
    opening: Option<RemoteOpening>,
    /// How to reach the host again, for the window to take over with the attachment. `None` for a
    /// switch that the server requested, which stays on the window's own host.
    connection: Option<HostConnection>,
    /// The live forward's actual transport, including fallback from QUIC to SSH.
    parked_transport: Option<ParkedTransport>,
    teardowns: Teardowns,
    #[cfg(test)]
    observer: Option<RecoveryObserver>,
}

enum ParkedTransport {
    Ssh,
    Quic(Silence),
}

/// What a connection to an SSH host was opened with. A window that moves to that host recovers and
/// restarts with exactly this, also if its configuration was reloaded since.
struct HostConnection {
    reattach: Reattach,
    settings: crate::RemoteSettings,
}

impl StagedRemote {
    pub(super) fn opening(&self) -> Option<&RemoteOpening> {
        self.opening.as_ref()
    }

    fn sample_tunnel(&mut self, now: Instant) {
        let Some(ParkedTransport::Quic(silence)) = &mut self.parked_transport else {
            return;
        };
        let contact = self
            .opening
            .as_ref()
            .and_then(RemoteOpening::tunnel_contact);
        if let Some((report, delay)) = contact {
            silence.read(report, delay, now);
        }
    }
}

impl Drop for StagedRemote {
    fn drop(&mut self) {
        let Some(opening) = self.opening.take() else {
            return;
        };
        opening.cancel();
        self.teardowns.start(
            opening,
            #[cfg(test)]
            self.observer.take(),
        );
    }
}

/// What a test runs when [`Teardowns::join`] starts to wait.
#[cfg(test)]
type JoinHook = Box<dyn Fn() + Send>;

/// Threads that release SSH connections the window gave up while it goes on: what recovery leaves
/// behind while its overlay is up, a switch that ended before its adoption, and the source that an
/// adopted one left. A QUIC tunnel whose path is dead takes over a second to close, which would
/// freeze the window. Nothing waits for them but the end of the run and an exec: a retry has a
/// forward of its own.
///
/// A cheap handle: clones share the threads, so a [`StagedRemote`] can hand its opening over from
/// its own drop.
#[derive(Clone, Default)]
pub(super) struct Teardowns {
    threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
    /// Set once the run is ending, see [`Self::end_run`].
    ending: Arc<AtomicBool>,
    /// Called when [`Self::join`] starts to wait for a thread.
    #[cfg(test)]
    pub(super) joining: Arc<Mutex<Option<JoinHook>>>,
}

impl Teardowns {
    /// Drop `released` on a thread, or here if none starts.
    fn start(
        &self,
        released: impl Send + 'static,
        #[cfg(test)] observer: Option<RecoveryObserver>,
    ) {
        self.run(
            move || drop(released),
            #[cfg(test)]
            observer,
        );
    }

    /// Run `release` on a thread. If none starts, it is dropped here with what it holds.
    fn run(
        &self,
        release: impl FnOnce() + Send + 'static,
        #[cfg(test)] observer: Option<RecoveryObserver>,
    ) {
        let started = std::thread::Builder::new()
            .name("native-forward-teardown".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(observer) = observer {
                    observer(RecoveryEvent::TearingDown);
                }
                release();
            })
            .context("release an SSH connection off the window thread");
        match started {
            Ok(teardown) => {
                let mut threads = self.threads();
                threads.retain(|teardown| !teardown.is_finished());
                threads.push(teardown);
            },
            Err(error) => Err::<(), _>(error).non_fatal(),
        }
    }

    fn threads(&self) -> std::sync::MutexGuard<'_, Vec<std::thread::JoinHandle<()>>> {
        self.threads
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Release a detached source once its session closed the attachment, or after `wait`, or as
    /// soon as the run ends.
    pub(super) fn release_departing(
        &self,
        source: restart::Departing,
        limit: Instant,
        shutdown: Arc<session_requests::Shutdown>,
        attachment: Option<Arc<crate::remote::Attachment>>,
        #[cfg(test)] observer: Option<RecoveryObserver>,
    ) -> mpsc::Receiver<()> {
        let ending = self.ending.clone();
        let (send, done) = mpsc::channel();
        self.run(
            move || {
                source.release(limit, || {
                    ending.load(Ordering::Acquire)
                        || shutdown.sealed()
                        || attachment
                            .as_ref()
                            .is_some_and(|a| a.cancelled_status().is_some())
                });
                let _ = send.send(());
            },
            #[cfg(test)]
            observer,
        );
        done
    }

    /// The run is ending: nothing waits for a session to close its attachment any more. An exec
    /// does not set this, because the window lives on if it fails.
    pub(super) fn end_run(&self) {
        self.ending.store(true, Ordering::Release);
    }

    /// Wait until everything handed over is released: no child, no local socket. The handles are
    /// taken first, so the lock is never held while waiting.
    pub(super) fn join(&mut self) {
        let threads = std::mem::take(&mut *self.threads());
        #[cfg(test)]
        if !threads.is_empty()
            && let Some(joining) = &*self.joining.lock().unwrap()
        {
            joining();
        }
        for teardown in threads {
            if teardown.join().is_err() {
                log::error!("releasing an SSH connection panicked");
            }
        }
    }
}

impl RemoteOpening {
    /// Prepare a forward to a session on `host` through `prepare`, open the attachment at the
    /// window's grid and on the tab and pane of `focus` with bounded writes, seed the palette, and
    /// start its reader with `id`. Everything must finish by `deadline`. The opening keeps the
    /// window's update participation (#260).
    fn start(
        app: &App,
        prepare: impl FnOnce(&AtomicBool, Instant) -> Result<PreparedRemote> + Send + 'static,
        host: String,
        focus: SessionConnection,
        id: u64,
        deadline: Instant,
    ) -> Result<StartedOpening> {
        let destination = session::Endpoint::Forwarded(Some(host.clone()));
        let handshake = app.opening_handshake(&destination);
        let participation = session::Participation::of(&handshake);
        let (opened_tx, opened_rx) = mpsc::sync_channel(1);
        let (tx, messages) = reader_queue();
        let cancelled = Arc::new(AtomicBool::new(false));
        let forward = Arc::new(Mutex::new(None));
        let grid = Arc::new(Mutex::new(app.switch_grid(app.live_geometry()?)));
        let seeds = crate::emulation::palette::seed_messages(&app.paints);
        let args = app.args.clone();
        let wake_reader = app.wake_reader.clone();
        #[cfg(test)]
        let observer = app.recovery_observer.clone();
        #[cfg(test)]
        let worker_joined = observer.clone().map(|observer| {
            Box::new(move || observer(RecoveryEvent::WorkerJoined(id))) as Box<dyn FnOnce() + Send>
        });
        let worker = {
            let cancelled = cancelled.clone();
            let forward = forward.clone();
            let grid = grid.clone();
            std::thread::Builder::new()
                .name("native-remote-open".into())
                .spawn(move || {
                    let opened = (|| -> Result<(
                        String,
                        AttachedSender,
                        yinz_ipc::ipc::IpcReceiverWithContext<ServerToClientMsg>,
                    )> {
                        let prepared = prepare(&cancelled, deadline)?;
                        let host = prepared.host().to_owned();
                        let session = prepared.session().as_str().to_owned();
                        let socket = prepared.socket().to_owned();
                        let over_quic = prepared.over_quic();
                        *forward.lock().unwrap_or_else(|error| error.into_inner()) = Some(prepared);
                        anyhow::ensure!(
                            !cancelled.load(Ordering::Acquire),
                            "opening the SSH connection was cancelled"
                        );
                        let stream = yinz_ipc::consts::ipc_connect(&socket).with_context(|| {
                            format!(
                                "connect to remote session {session:?} on {host} through its \
                                 forward"
                            )
                        })?;
                        let size = *grid.lock().unwrap_or_else(|error| error.into_inner());
                        let connection = session::forwarded(
                            stream,
                            Some(host),
                            Some(over_quic),
                            session,
                            &args,
                            &focus,
                            size,
                            session::Limits {
                                write_timeout: Some(WRITE_TIMEOUT),
                                staged_until: Some(deadline),
                            },
                            participation,
                        )?;
                        for message in seeds {
                            let by = session::write_deadline(deadline, connection.write_timeout);
                            session::send(&connection.sender, message, Some(by))?;
                        }
                        Ok((
                            connection.name,
                            AttachedSender::new(connection.sender),
                            connection.receiver,
                        ))
                    })();
                    // Post the opened result, and its wake, before the reader can post any, as
                    // a local switch does. A window that dropped the opening drops the result,
                    // and its sender, here.
                    let receiver = match opened {
                        Ok((name, sender, receiver)) => {
                            if opened_tx.send(Ok((name, sender))).is_err() || !wake_reader(id) {
                                return;
                            }
                            receiver
                        },
                        Err(error) => {
                            if opened_tx.send(Err(error)).is_ok() {
                                wake_reader(id);
                            }
                            return;
                        },
                    };
                    let reader_wake = wake_reader.clone();
                    // A reader that cannot start drops `tx`, so the window reads a loss.
                    let reader = std::thread::Builder::new()
                        .name("native-session-reader".into())
                        .spawn(move || {
                            #[cfg(test)]
                            if let Some(observer) = observer {
                                read_session_observed(
                                    receiver,
                                    tx,
                                    || reader_wake(id),
                                    true,
                                    || {
                                        observer(RecoveryEvent::ReaderWaitingForSpace(id));
                                    },
                                );
                                observer(RecoveryEvent::ReaderFinished(id));
                                return;
                            }
                            read_session(receiver, tx, || reader_wake(id), true);
                        })
                        .context("spawn native session reader");
                    if reader.is_err() {
                        reader.non_fatal();
                        wake_reader(id);
                    }
                })
                .context("start opening the SSH connection")?
        };
        Ok(StartedOpening {
            opening: Self {
                host,
                cancelled,
                forward,
                grid,
                worker: Some(worker),
                #[cfg(test)]
                worker_joined,
            },
            opened: opened_rx,
            messages,
            handshake,
        })
    }

    /// Tell the worker to stop. It prepares and opens nothing further.
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub(super) fn tunnel_contact(&self) -> Option<(TunnelReport, Duration)> {
        self.forward
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .and_then(PreparedRemote::tunnel_contact)
    }

    /// Move the forward out, for the window to own once it adopts the attachment.
    pub(super) fn take_forward(&self) -> Option<PreparedRemote> {
        self.forward
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }
}

impl Drop for RemoteOpening {
    /// Cancel the worker, kill the forward (which also unblocks an opening stalled on it), then
    /// join the worker, so a superseded opening can install nothing and keep no forward. The
    /// worker never holds the slot's lock while connecting or opening.
    fn drop(&mut self) {
        self.cancel();
        drop(self.take_forward());
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            log::error!("native SSH connection worker panicked");
        }
        #[cfg(test)]
        if let Some(joined) = self.worker_joined.take() {
            joined();
        }
    }
}

impl PendingSwitch {
    /// Start recovery attempt `number`: open an attachment to the session `name` over a
    /// replacement forward through `reattach`, by `deadline`, see [`RemoteOpening::start`]. A
    /// recovered remote window is still an update participant (#260).
    pub(super) fn stage_recovery(
        app: &App,
        reattach: Reattach,
        host: String,
        id: u64,
        number: usize,
        deadline: Instant,
        name: String,
    ) -> Result<Self> {
        let session = name.clone();
        let prepare =
            move |cancelled: &AtomicBool, deadline| reattach(&session, cancelled, deadline);
        let started = RemoteOpening::start(app, prepare, host, Default::default(), id, deadline)?;
        Ok(Self {
            handshake: started.handshake,
            server_identity: String::new(),
            id,
            deadline,
            destination: name,
            opening: Some(started.opened),
            sender: None,
            messages: started.messages,
            mouse_mode: true,
            pixel_motion: Default::default(),
            reload: false,
            attention: false,
            restart: None,
            attempt: Some(Attempt {
                number,
                opening: started.opening,
            }),
            remote: None,
            prepare: None,
            bookmark: false,
        })
    }

    /// Open the running session `name` on the SSH host `host`, the window's own or another one,
    /// beside the session on screen, with the settings of [`App::settings_for`]. It only attaches:
    /// a session that has ended is an error, and nothing is created on the host. The whole
    /// switch, up to its first frame, gets as long as the terminal client gives a connection.
    pub(super) fn stage_remote(app: &App, id: u64, host: String, name: String) -> Result<Self> {
        let hooks = app
            .hooks
            .context("this window was opened without a way to reach SSH hosts")?;
        let deadline = Instant::now() + CONNECT_BUDGET;
        let settings = app.settings_for(&host);
        let reattach = (hooks.reattach)(&app.paths, host.clone(), settings.clone());
        let connection = HostConnection {
            reattach: reattach.clone(),
            settings,
        };
        let session = name.clone();
        let prepare =
            move |cancelled: &AtomicBool, deadline| reattach(&session, cancelled, deadline);
        let started = RemoteOpening::start(app, prepare, host, Default::default(), id, deadline)?;
        Ok(Self::over_ssh(
            app,
            id,
            deadline,
            name,
            started,
            Some(connection),
        ))
    }

    /// Open the session `target` names on `host`, the window's own SSH host, beside the session on
    /// screen, at the tab and pane it asks for. As in the terminal client, the host creates or
    /// restores a session that is not running, and a switch without a name or with a layout or a
    /// directory is refused. The settings are those of [`App::settings_for`]. The whole switch gets
    /// as long as [`Self::stage_remote`] gives one.
    pub(super) fn stage_on_host(
        app: &App,
        id: u64,
        host: String,
        mut target: SessionConnection,
    ) -> Result<Self> {
        anyhow::ensure!(
            target.layout.is_none() && target.cwd.is_none(),
            "A switch on an SSH host cannot change the layout or directory. Switch to the session \
             by its name alone."
        );
        let name = target
            .name
            .take()
            .with_context(|| {
                format!(
                    "A switch on an SSH host needs a session name. Enter a name and try again, or \
                     start a session there with `yinz terminal --remote {} NAME --create`.",
                    yinz_runtime::session_checkpoint::shell_argument(&host)
                )
            })?
            .into_string();
        Self::stage_bootstrap(
            app,
            id,
            host,
            target,
            RemoteTarget::Create(name.clone()),
            name,
        )
    }

    pub(super) fn stage_new_remote(
        app: &App,
        id: u64,
        host: String,
        name: Option<String>,
    ) -> Result<Self> {
        // The opening replaces this label with the name returned by the host.
        let label = name.clone().unwrap_or_else(|| "New session".into());
        Self::stage_bootstrap(
            app,
            id,
            host,
            Default::default(),
            RemoteTarget::New(name),
            label,
        )
    }

    fn stage_bootstrap(
        app: &App,
        id: u64,
        host: String,
        target: SessionConnection,
        session: RemoteTarget,
        name: String,
    ) -> Result<Self> {
        let hooks = app
            .hooks
            .context("this window was opened without a way to reach SSH hosts")?;
        let deadline = Instant::now() + CONNECT_BUDGET;
        let settings = app.settings_for(&host);
        let paths = app.paths.clone();
        let alias = host.clone();
        // A newly created session can change hosts. Recovery must only reattach to it.
        let connection = matches!(session, RemoteTarget::New(_)).then(|| HostConnection {
            reattach: (hooks.reattach)(&paths, host.clone(), settings.clone()),
            settings: settings.clone(),
        });
        let prepare = move |cancelled: &AtomicBool, deadline| {
            (hooks.prepare)(&paths, &alias, session, &settings, deadline, cancelled)
                .map_err(|error| with_host_key_hint(error, &alias))
        };
        let started = RemoteOpening::start(app, prepare, host, target, id, deadline)?;
        Ok(Self::over_ssh(app, id, deadline, name, started, connection))
    }

    /// The switch to the session `name` whose SSH opening has `started`, over `connection` if the
    /// window may have to take that over.
    fn over_ssh(
        app: &App,
        id: u64,
        deadline: Instant,
        name: String,
        started: StartedOpening,
        connection: Option<HostConnection>,
    ) -> Self {
        Self {
            handshake: started.handshake,
            server_identity: String::new(),
            id,
            deadline,
            destination: name,
            opening: Some(started.opened),
            sender: None,
            messages: started.messages,
            mouse_mode: true,
            pixel_motion: Default::default(),
            reload: false,
            attention: false,
            restart: None,
            attempt: None,
            remote: Some(StagedRemote {
                opening: Some(started.opening),
                connection,
                parked_transport: None,
                teardowns: app.teardowns.clone(),
                #[cfg(test)]
                observer: app.recovery_observer.clone(),
            }),
            prepare: None,
            bookmark: false,
        }
    }

    /// How a notice names what this switch opens: with the host, if it is an SSH switch.
    pub(super) fn named(&self) -> NamedSession<'_> {
        let opening = self.remote.as_ref().and_then(StagedRemote::opening);
        NamedSession {
            host: opening.map(|opening| opening.host.as_str()),
            session: &self.destination,
        }
    }

    /// The same as one string, for the messages that wrap.
    pub(super) fn label(&self) -> String {
        match self.named() {
            NamedSession {
                host: Some(host),
                session,
            } => format!("{host} / {session}"),
            NamedSession {
                host: None,
                session,
            } => session.to_owned(),
        }
    }

    /// The SSH opening this stages, as a recovery attempt or as a switch; `None` for a local
    /// session.
    pub(super) fn remote_opening(&self) -> Option<&RemoteOpening> {
        match &self.attempt {
            Some(attempt) => Some(&attempt.opening),
            None => self.remote.as_ref()?.opening(),
        }
    }

    /// What the attachment was waiting for, for the message that its deadline passed.
    fn phase(&self) -> &'static str {
        if self.opening.is_some() {
            return "preparing its forward";
        }
        match self.handshake {
            session::Handshake::Opening
            | session::Handshake::GridlessOpening
            | session::Handshake::GraphicalOpening { .. }
            | session::Handshake::CaptureOpening { .. } => "waiting for the session to answer",
            session::Handshake::Offered(..) => "negotiating native rendering",
            session::Handshake::Selected(..) => "waiting for the first repaint",
        }
    }

    /// The error of a switch, not a recovery attempt, whose deadline passed. An SSH opening that
    /// already published why it failed keeps that reason.
    fn expired(&self) -> anyhow::Error {
        if let Some(error) = self.published_error() {
            return error;
        }
        if self
            .prepare
            .as_ref()
            .is_some_and(session_requests::Preparation::ready)
        {
            return anyhow!(
                "the switch to {} was ready, but was not committed in time",
                self.label()
            );
        }
        match &self.remote {
            Some(_) => anyhow!(
                "opening {} timed out after {}s while {}",
                self.label(),
                CONNECT_BUDGET.as_secs(),
                self.phase()
            ),
            None => anyhow!(
                "timed out waiting for destination: {}",
                self.handshake
                    .timeout(&session::Endpoint::Local, &self.destination)
            ),
        }
    }

    /// Why an SSH opening failed, if its worker published that and no wake delivered it yet.
    fn published_error(&self) -> Option<anyhow::Error> {
        self.remote_opening()?;
        self.opening.as_ref()?.try_recv().ok()?.err()
    }
}

/// Whether `name` is a source an in-place update retired: `.retired-<operation>`.
pub(super) fn retired_name(name: &str) -> bool {
    name.strip_prefix(".retired-")
        .is_some_and(|operation| uuid::Uuid::parse_str(operation).is_ok())
}

/// The overlay a recovering window shows over its last frame.
pub(super) fn recovery_notice(
    host: &str,
    session: &str,
    attempt: Option<(usize, Instant)>,
    next_retry: Option<(usize, Instant)>,
    now: Instant,
    cancel_armed: bool,
    retry_available: bool,
) -> RecoveryNotice {
    let seconds_left = |deadline: Instant| {
        let remaining = deadline.saturating_duration_since(now);
        remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
    };
    let (progress, compact_progress) = match (attempt, next_retry) {
        (Some((number, deadline)), _) => {
            let left = seconds_left(deadline);
            (
                format!("Attempt {number} · connecting ({left}s left)"),
                format!("#{number}: {left}s left"),
            )
        },
        (None, Some((number, at))) => {
            let left = seconds_left(at);
            (
                format!("Attempt {number} · next retry {left}s"),
                format!("#{number} in {left}s"),
            )
        },
        (None, None) => ("Connecting".into(), "Connecting".into()),
    };
    RecoveryNotice {
        destination: format!("{host} / {session}"),
        progress,
        compact_progress,
        cancel_armed,
        retry_available,
        typing_lost: false,
    }
}

/// Recovery chords require Ctrl and Shift with no other modifier.
fn is_recovery_chord(press: &keyboard::Press, letter: &str) -> bool {
    press.modifiers == (ModifiersState::CONTROL | ModifiersState::SHIFT)
        && matches!(&press.logical, Key::Character(key) if key.eq_ignore_ascii_case(letter))
}

fn is_cancel_chord(press: &keyboard::Press) -> bool {
    is_recovery_chord(press, "q")
}

fn is_retry_chord(press: &keyboard::Press) -> bool {
    is_recovery_chord(press, "r")
}

pub(super) fn definitive_native_fault(error: &anyhow::Error) -> bool {
    error.is::<MalformedAttachment>()
        || error.is::<FrameError>()
        || error
            .downcast_ref::<BootstrapError>()
            .is_some_and(|error| error.category == BootstrapCategory::Compatibility)
}

/// What a window that reconnected says about a switch the loss dropped, also about a prepared one
/// that was ready but not committed.
const SWITCH_LOST: &str =
    "The connection to the current session was lost while the switch was opening.";

impl App {
    /// Keep the forward with its existing reader and release it through normal switch teardown.
    pub(super) fn park_forward(&mut self) -> Option<StagedRemote> {
        let host = self.recovery.as_ref()?.host.clone();
        let connection = HostConnection {
            reattach: self.recovery.as_ref()?.reattach.clone(),
            settings: self.settings_for(&host),
        };
        let transport = if self.tunnel_contact().is_some() {
            ParkedTransport::Quic(std::mem::take(&mut self.recovery.as_mut()?.silence))
        } else {
            ParkedTransport::Ssh
        };
        Some(StagedRemote {
            parked_transport: Some(transport),
            opening: Some(RemoteOpening {
                host,
                cancelled: Arc::default(),
                forward: Arc::new(Mutex::new(Some(self.prepared.take()?))),
                grid: Arc::new(Mutex::new(self.switch_grid(None))),
                worker: None,
                #[cfg(test)]
                worker_joined: None,
            }),
            connection: Some(connection),
            teardowns: self.teardowns.clone(),
            #[cfg(test)]
            observer: self.recovery_observer.clone(),
        })
    }

    /// The SSH environment and transport for a new connection to `host`. For the window's own host
    /// they are those the window connected with, which its later reconnects and its restart record
    /// use too. For any other they are those its configuration has now.
    pub(super) fn settings_for(&self, host: &str) -> crate::RemoteSettings {
        let own = matches!(&self.endpoint,
            session::Endpoint::Forwarded(Some(current)) if current == host);
        self.remote_updates
            .as_ref()
            .filter(|_| own)
            .and_then(|settings| settings.get().cloned())
            .unwrap_or_else(|| self.remote_settings())
    }

    /// The staged switch the user is waiting for, requested by the server or prepared for a
    /// palette. A recovery attempt and a failed restart's reconnect are the window's own.
    fn requested_switch(&self) -> Option<&PendingSwitch> {
        self.pending_switch
            .as_ref()
            .filter(|pending| pending.attempt.is_none() && pending.restart.is_none())
    }

    /// Add to `error`, which ends the window, that it also ended the switch the user was waiting
    /// for: one that is still staged, or that an earlier loss dropped. Without one, `error` stays
    /// as it is. A context keeps the types that classify `error`.
    pub(super) fn with_dropped_switch(&mut self, error: anyhow::Error) -> anyhow::Error {
        let dropped = self.dropped_switch.take();
        match self
            .requested_switch()
            .map(PendingSwitch::label)
            .or(dropped)
        {
            Some(label) => error.context(format!(
                "the switch to {label} was dropped because the connection to its source was lost"
            )),
            None => error,
        }
    }

    /// The notice after a reconnect about the switch that the loss before it dropped.
    pub(super) fn take_dropped_switch_notice(&mut self) -> Option<String> {
        let label = self.dropped_switch.take()?;
        Some(switch_notice(&label, &anyhow!(SWITCH_LOST)))
    }

    /// Whether the window is between losing its attachment and adopting a replacement.
    pub(super) fn recovering(&self) -> bool {
        self.sender.is_none() && self.recovery_blocks_input()
    }

    /// The adopted sender can exchange protocol messages while the window still displays
    /// the previous frame. Pane input waits for the first swap of the replacement.
    pub(super) fn recovery_blocks_input(&self) -> bool {
        self.recovery
            .as_ref()
            .is_some_and(|recovery| recovery.reconnecting.is_some())
    }

    /// Whether losing the active attachment now starts recovery rather than ending the window:
    /// a forwarded attachment with a way to replace it, after its first frame, while no error
    /// is shown and the run is not ending.
    pub(super) fn recoverable(&self) -> bool {
        self.recovery.is_some()
            && matches!(self.endpoint, session::Endpoint::Forwarded(_))
            && self.connection_geometry.received_frame
            && self.startup_error.is_none()
            && self.recovery_cancelled_status().is_none()
            && !self.exit_requested
            && !self.recovering()
    }

    /// The session a recovery reattaches to: the attached session's current name. While an
    /// in-place update has retired the source as `.retired-<operation>`, its replacement holds
    /// the name the session had before, so a participant recovers to that name and never to the
    /// retired source, which the update's commit ends (#260).
    pub(super) fn recovery_destination(&self) -> String {
        let current = self.args.session_name.clone().unwrap_or_default();
        match &self.renamed_from {
            Some(previous) if self.updates.is_some() && retired_name(&current) => previous.clone(),
            _ => current,
        }
    }

    /// Capture the source diagnostic before adoption replaces the host and prediction state.
    pub(super) fn disconnect_notice(&self, ended: Option<&Result<ExitReason>>) -> Option<String> {
        let error = match ended {
            Some(Ok(ExitReason::Error(message))) => {
                Some(session::exit_error(message.clone()).to_string())
            },
            Some(Err(error)) => Some(format!("{error:#}")),
            _ => None,
        };
        let lost = self.recovery.as_ref().is_some_and(|r| r.typing_lost)
            || self.contact_overlay(Instant::now()).is_some()
            || self.has_prediction();
        if error.is_none() && !lost {
            return None;
        }
        let name = self.session_label();
        let source = match &self.endpoint {
            session::Endpoint::Forwarded(Some(host)) => format!("{host} / {name}"),
            _ => name.to_owned(),
        };
        let mut notice = format!("Disconnected from {source}.");
        if lost {
            notice.push_str(" Any unsent typing was lost.");
        }
        if let Some(error) = error {
            log::error!("{notice} {error}");
            notice.push_str(&format!("\n{error}"));
            if let Some(command) = self.endpoint.native_attach(name, &self.opts) {
                notice.push_str(&format!("\nReopen with {command}"));
            }
        }
        notice.push_str(bookmarks::DISMISS_HINT);
        Some(notice)
    }

    /// Resume a live bookmark if possible. Otherwise keep the last frame on screen and
    /// schedule recovery, using the restart target during a native restart (#260).
    pub(super) fn lose_connection(&mut self, mut diagnostic: String, now: Instant) {
        if self.stop_if_recovery_cancelled() || !self.recoverable() {
            return;
        }
        // Never cleared here: a replacement lost before it was presented keeps it.
        let lost = self.contact_overlay(now).is_some() || self.has_prediction();
        if let Some(recovery) = &mut self.recovery {
            recovery.typing_lost |= lost;
        }
        self.bookmark_checks.invalidate_remote();
        self.lost.borrow_mut().take();
        // Retire the reader before releasing the forward. A rename or detach may already
        // be queued when a write fails or the machine wakes from sleep. A queued rename keeps
        // the name it replaced, as a delivered one does, so recovery can tell a retired source.
        if let Some(messages) = self.messages.take() {
            let mut renamed = None;
            let ended = queued_attachment_end(&messages, &mut renamed);
            if let Some(name) = renamed
                && self.args.session_name.as_ref() != Some(&name)
            {
                self.session_renamed(name);
            }
            if let Some(outcome) = ended {
                drop(messages);
                self.finish_server_end(outcome).non_fatal();
                return;
            }
        }
        if self.resume_after_disconnect(None) {
            return;
        }
        // Before anything below can drop it. A switch that an earlier loss dropped stays recorded
        // until the window has reconnected or ended.
        if let Some(label) = self.requested_switch().map(PendingSwitch::label) {
            log::warn!("The switch to {label} is dropped with the connection to its source");
            self.dropped_switch = Some(label);
        }
        self.requests.detach();
        self.reset_pointer_state();
        // Bounded at 100ms by AttachedSender::drop, so a dead forward cannot block here.
        self.sender = None;
        if let Some(prepared) = self.prepared.take() {
            // Before handing it over: this decides whether the loss is permanent.
            let reported = prepared.diagnostics();
            if !reported.trim().is_empty() {
                diagnostic.push('\n');
                diagnostic.push_str(reported.trim_end());
            }
            self.tear_down(prepared);
        }
        if let Some(silent) = self
            .recovery
            .as_mut()
            .and_then(|recovery| std::mem::take(&mut recovery.silence).duration(now))
        {
            diagnostic.push_str(&format!(
                "\nThe tunnel had reported no contact for {}s",
                silent.as_secs()
            ));
        }
        self.retire_updates(self.connection_id);
        // Late wakes from the lost reader now name a retired id, which matches nothing.
        self.connection_id = self.next_connection_id;
        self.next_connection_id += 1;
        if self.restart_lost(&diagnostic) {
            return;
        }
        if let Some(pending) = self.pending_switch.take() {
            self.tear_down_switch(pending);
        }
        if self.restart_recovery.is_some() {
            // A failed restart's reconnect lost the source it was staged beside (#260).
            self.resume_restart_recovery(&diagnostic, now);
            return;
        }
        self.begin_reconnecting(&diagnostic, now);
    }

    /// Release `released` off the window thread, see [`Teardowns`].
    pub(super) fn tear_down(&self, released: impl Send + 'static) {
        self.teardowns.start(
            released,
            #[cfg(test)]
            self.recovery_observer.clone(),
        );
    }

    /// Drop a staged switch. Its detach is sent here, before a recovery attempt's forward and
    /// worker go to a teardown thread. A [`StagedRemote`] goes there by itself.
    pub(super) fn tear_down_switch(&mut self, mut pending: PendingSwitch) {
        self.retire_updates(pending.id);
        let attempt = pending.attempt.take();
        if let Some(attempt) = &attempt {
            attempt.opening.cancel();
        }
        drop(pending);
        if let Some(attempt) = attempt {
            self.tear_down(attempt);
        }
    }

    /// The replacement never saw presses on the lost attachment. Ignore their releases, just
    /// as we ignore releases for buttons pressed before the first repaint.
    pub(super) fn reset_pointer_state(&mut self) {
        self.tabs = Default::default();
        for (button, held) in [
            (MouseButton::Left, self.buttons.0),
            (MouseButton::Right, self.buttons.1),
            (MouseButton::Middle, self.buttons.2),
        ] {
            if held {
                self.buttons_pressed_before_repaint.insert(button);
            }
        }
        self.buttons = (false, false, false);
        self.scroll = ScrollAccumulator::default();
        self.momentum.stop();
    }

    /// Enter reconnecting: show the overlay and schedule the first attempt, or stop on a
    /// permanent diagnostic. A remote successor's fallback (#260) enters here directly.
    pub(super) fn begin_reconnecting(&mut self, diagnostic: &str, now: Instant) {
        let session = self.session_label().to_owned();
        let Some(recovery) = &mut self.recovery else {
            return;
        };
        log::warn!(
            "Remote attachment to {} / {session} interrupted: {diagnostic}",
            recovery.host
        );
        if let Some(since) = recovery.healthy_since.take() {
            let healthy = now.saturating_duration_since(since);
            recovery.backoff.healthy(healthy);
            if healthy >= Duration::from_secs(60) {
                recovery.attempt_number = 0;
            }
        }
        recovery.reconnecting = Some(Reconnecting {
            presented_at: None,
            next_retry: None,
        });
        let title = format!("Yinz: reconnecting to {}", recovery.host);
        if let Some(surfaces) = &self.surfaces {
            surfaces.window.set_title(&title);
            surfaces.window.request_redraw();
        }
        self.pacer.schedule();
        if yinz_client::remote_failure::permanent_diagnostic(diagnostic) {
            self.stop_recovery(anyhow!("{diagnostic}"));
            return;
        }
        if let Some(recovery) = &mut self.recovery {
            recovery.schedule(now);
        }
    }

    /// A write on a recoverable attachment failed or timed out: record the loss, which the
    /// loop acts on in the same turn, instead of ending the window.
    pub(super) fn write_failed(&self, error: anyhow::Error) -> Result<()> {
        if !error.is::<session::SendFailed>() || !self.recoverable() {
            return Err(error);
        }
        let mut lost = self.lost.borrow_mut();
        if lost.is_none() {
            *lost = Some(error);
        }
        Ok(())
    }

    /// Act on a loss a failed write recorded: end as the server said, or recover.
    pub(super) fn take_write_loss(&mut self, now: Instant) {
        let Some(error) = self.lost.borrow_mut().take() else {
            return;
        };
        if self.recoverable()
            && let Some(ended) = self.server_end_after(&error)
        {
            self.finish_server_end(ended).non_fatal();
            return;
        }
        self.lose_connection(format!("{error:#}"), now);
    }

    /// What the helper of the owned forward last reported; `None` over SSH. This and not the
    /// configured transport tells them apart, because a QUIC window can fall back to SSH.
    fn tunnel_contact(&self) -> Option<(TunnelReport, Duration)> {
        self.prepared.as_ref()?.tunnel_contact()
    }

    /// Sample the suspend detector; a sleep loses a recoverable attachment over SSH. A QUIC
    /// tunnel resumes, and its helper exits if it cannot.
    pub(super) fn sample_suspend(&mut self, now: Instant, wall: SystemTime) {
        let Some(slept) = self.suspend.sample(wall, now) else {
            return;
        };
        let survives = |pending: &mut PendingSwitch| match pending
            .remote
            .as_mut()
            .and_then(|remote| remote.parked_transport.as_mut())
        {
            Some(ParkedTransport::Ssh) => false,
            Some(ParkedTransport::Quic(silence)) => {
                silence.add_sleep(slept, wall, now);
                true
            },
            None => true,
        };
        self.evict_bookmarks(
            |p| !survives(&mut p.pending),
            Instant::now() + DETACH_WRITE_LIMIT,
            0,
        );
        if self.pending_switch.as_mut().is_some_and(|p| !survives(p)) {
            self.pending_failed(
                anyhow!("the machine was suspended; the bookmarked SSH forward may be stale"),
                now,
            );
        }
        let Some(recovery) = &mut self.recovery else {
            return;
        };
        recovery.silence.add_sleep(slept, wall, now);
        if self.tunnel_contact().is_none() && self.recoverable() {
            self.lose_connection(
                "the machine was suspended; its SSH forward may be stale".into(),
                now,
            );
        }
    }

    /// Act on what the tunnel's helper reported. Lost contact is not a loss, because the tunnel
    /// resumes; [`Self::contact_overlay`] shows it. A helper that exited is one, unless the session
    /// had ended the attachment first.
    fn read_tunnel_status(&mut self, now: Instant) {
        for remote in self
            .parked
            .iter_mut()
            .map(|p| &mut p.pending)
            .chain(&mut self.pending_switch)
            .filter_map(|p| p.remote.as_mut())
        {
            remote.sample_tunnel(now);
        }
        let requested = self.state.navigation().is_some_and(|nav| nav.quic_tooltip);
        if !requested {
            self.connection_geometry.reported_quic_stats = None;
        }
        let recoverable = self.recoverable();
        if !recoverable && !requested {
            return;
        }
        let Some((report, delay)) = self.tunnel_contact() else {
            return;
        };
        // A navigation frame from a server that understands the reply explicitly asks for
        // samples. The helper already limits their frequency. Never queue them across a loss.
        if requested && self.connection_geometry.reported_quic_stats != report.stats {
            self.connection_geometry.reported_quic_stats = report.stats;
            if let Some(stats) = report.stats {
                self.send(ClientToServerMsg::QuicStats(stats))
                    .context("report measurements for the QUIC tooltip")
                    .non_fatal();
            }
        }
        if !recoverable {
            return;
        }
        match report.status {
            TunnelStatus::InContact | TunnelStatus::CheckingContact | TunnelStatus::ContactLost => {
                if let Some(recovery) = &mut self.recovery {
                    recovery.silence.read(report, delay, now);
                }
            },
            TunnelStatus::Ended => match self.server_end_in_stream() {
                Some(ended) => self.finish_server_end(ended).non_fatal(),
                None => self.lose_connection("the QUIC tunnel's helper exited".into(), now),
            },
        }
    }

    /// The loop's recovery work, which the display-free harness drives with explicit clocks:
    /// pending write losses, suspends and tunnel reports, the deadline of any staged switch, the
    /// grid of any staged SSH opening, and the next attempt once its backoff delay has passed.
    pub(crate) fn recovery_tick(&mut self, now: Instant, wall: SystemTime) {
        if self.stop_if_recovery_cancelled() {
            return;
        }
        self.take_write_loss(now);
        self.sample_suspend(now, wall);
        self.read_tunnel_status(now);
        self.expire_pending(now);
        if self.exit_requested || self.stop_if_recovery_cancelled() {
            return;
        }
        // Before the returns below: a window without a recovery, or one still attached, can have
        // an SSH switch staged, which opens at the grid of that moment.
        if let Some(opening) = self
            .pending_switch
            .as_ref()
            .and_then(PendingSwitch::remote_opening)
        {
            *opening
                .grid
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = self.switch_grid(None);
        }
        let Some(recovery) = &mut self.recovery else {
            return;
        };
        let Some(reconnecting) = recovery
            .reconnecting
            .as_ref()
            .filter(|_| self.sender.is_none())
        else {
            if self.connection_geometry.received_frame && recovery.healthy_since.is_none() {
                recovery.healthy_since = Some(now);
            }
            return;
        };
        if self.pending_switch.is_some() || reconnecting.next_retry.is_none_or(|at| now < at) {
            return;
        }
        recovery.attempt_number = recovery.attempt_number.saturating_add(1);
        let number = recovery.attempt_number;
        let reattach = recovery.reattach.clone();
        let host = recovery.host.clone();
        if let Some(reconnecting) = &mut recovery.reconnecting {
            reconnecting.next_retry = None;
        }
        let id = self.next_connection_id;
        self.next_connection_id += 1;
        let name = self.recovery_destination();
        let staged = PendingSwitch::stage_recovery(
            self,
            reattach,
            host,
            id,
            number,
            now + ATTEMPT_TIMEOUT,
            name,
        );
        match staged {
            Ok(pending) => self.pending_switch = Some(pending),
            Err(error) => self.attempt_failed(number, error, now),
        }
        self.pacer.schedule();
    }

    /// Expiry can observe a published opening failure, but cannot adopt an opened connection.
    pub(super) fn expire_pending(&mut self, now: Instant) -> bool {
        if self
            .pending_switch
            .as_ref()
            .is_none_or(|p| now < p.deadline)
        {
            return false;
        }
        if self.stop_if_recovery_cancelled() {
            return true;
        }
        let Some(mut pending) = self.take_failed_switch(None) else {
            return true;
        };
        if let Some(failed) = pending.restart.take() {
            let error = pending.expired();
            drop(pending);
            self.restart_reconnect_failed(failed, error);
            return true;
        }
        if let Some(attempt) = &pending.attempt {
            let number = attempt.number;
            let diagnostic = Self::attempt_timeout(&pending, attempt);
            let opening_error = pending.published_error();
            self.tear_down_switch(pending);
            if let Some(error) = opening_error {
                self.attempt_failed(number, error, now);
            } else {
                self.retry_attempt(number, &diagnostic, now);
            }
        } else {
            let error = pending.expired();
            self.switch_failed(pending, &error);
        }
        true
    }

    /// Retire a failed or expired switch. A recovery is still attached to the same session,
    /// so its queued renames and terminal results take effect before deciding whether to retry,
    /// as does a result still on its way after a write on it failed with `error`.
    fn take_failed_switch(&mut self, error: Option<&anyhow::Error>) -> Option<PendingSwitch> {
        let pending = self.pending_switch.as_ref()?;
        if pending.attempt.is_some() {
            let mut renamed = None;
            let ended = error
                .and_then(|error| {
                    closing::end_after_failed_write(&pending.messages, error, |name| {
                        renamed = Some(name);
                    })
                })
                .or_else(|| queued_attachment_end(&pending.messages, &mut renamed));
            if let Some(name) = renamed {
                self.bookmark_renames.follow(
                    &self.paths,
                    &pending.endpoint().machine(),
                    &pending.destination,
                    &name,
                );
                self.args.session_name = Some(name);
            }
            if let Some(outcome) = ended {
                self.finish_recovery_end(outcome);
                return None;
            }
        }
        self.retire_updates(pending.id);
        self.pending_switch.take()
    }

    /// Handle an error opening, negotiating or confirming the staged attachment.
    pub(super) fn pending_failed(&mut self, error: anyhow::Error, now: Instant) {
        if self.stop_if_cancelled() {
            return;
        }
        if self
            .pending_switch
            .as_ref()
            .is_some_and(|p| p.attempt.is_some())
            && definitive_native_fault(&error)
        {
            self.stop_recovery(error);
            return;
        }
        let Some(mut pending) = self.take_failed_switch(Some(&error)) else {
            return;
        };
        if let Some(failed) = pending.restart.take() {
            drop(pending);
            self.restart_reconnect_failed(failed, error);
            return;
        }
        match &pending.attempt {
            None => self.switch_failed(pending, &error),
            Some(attempt) => {
                let number = attempt.number;
                self.tear_down_switch(pending);
                self.attempt_failed(number, error, now);
            },
        }
    }

    /// Release a switch that failed or expired, and say why: a prepared one in the answer to its
    /// next status request, any other in a notice.
    fn switch_failed(&mut self, pending: PendingSwitch, error: &anyhow::Error) {
        let label = pending.label();
        if pending.bookmark {
            self.request_bookmark_check();
        }
        match &pending.prepare {
            Some(preparation) => {
                log::error!("could not prepare a switch to {label}: {error:#}");
                self.requests.preparation_failed(preparation, error);
            },
            None if pending.bookmark => self.show_bookmark_failure(&label, error),
            None => self.show_switch_notice(&label, error),
        }
    }

    pub(super) fn attempt_failed(&mut self, number: usize, error: anyhow::Error, now: Instant) {
        if self.stop_if_recovery_cancelled() {
            return;
        }
        let failure = ConnectionFailure::classify_ref(&error, &AtomicBool::new(false));
        if failure.kind == FailureKind::Permanent {
            self.stop_recovery(error);
            return;
        }
        self.retry_attempt(number, &failure.diagnostic, now);
    }

    fn retry_attempt(&mut self, number: usize, diagnostic: &str, now: Instant) {
        if self.stop_if_recovery_cancelled() {
            return;
        }
        log::warn!("Remote attachment attempt {number} failed: {diagnostic}");
        if self.restart_recovery.is_some() && self.sender.is_some() {
            // A failed restart's reconnect beside its source (#260) now leaves the source.
            self.leave_source_for_recovery(diagnostic, now);
            return;
        }
        if let Some(recovery) = &mut self.recovery {
            // A staged write can block after the event-loop sample.
            // Start the full delay once the attempt has finished.
            recovery.schedule(Instant::now().max(now));
        }
        self.pacer.schedule();
    }

    /// The deadline message of a recovery attempt, naming the attempt deadline and its phase.
    pub(super) fn attempt_timeout(pending: &PendingSwitch, attempt: &Attempt) -> String {
        format!(
            "reconnect attempt {} to {} / {} timed out after {}s while {}",
            attempt.number,
            attempt.opening.host,
            pending.destination,
            ATTEMPT_TIMEOUT.as_secs(),
            pending.phase()
        )
    }

    /// A permanent failure ends the attachment or its recovery. Release every forward and
    /// keep the diagnostic on screen until dismissal when stderr may go unread.
    pub(super) fn stop_recovery(&mut self, error: anyhow::Error) {
        if self.stop_if_recovery_cancelled() {
            return;
        }
        let error = self.with_dropped_switch(error);
        let diagnostic = format!("{error:#}");
        let host = self
            .recovery
            .as_ref()
            .map_or_else(String::new, |recovery| recovery.host.clone());
        let session = self.session_label().to_owned();
        let (title, status) = if self.recovery_blocks_input() {
            (
                "Yinz: stopped reconnecting",
                format!("Yinz stopped reconnecting to {host} / {session}"),
            )
        } else {
            (
                "Yinz: remote attachment ended",
                format!("The remote attachment to {host} / {session} ended"),
            )
        };
        log::error!("{status}: {diagnostic}");
        if let Some(failed) = self.restart_recovery.take() {
            // A remote window recovering from a failed restart (#260) shows how to reopen the
            // session and recover the update on its host.
            self.recovery = None;
            self.restart_reconnect_failed(failed, error);
            return;
        }
        self.release_error_window_state();
        self.recovery = None;
        self.error = Some(error);
        if self.show_errors {
            let relaunch = session::native_remote_attach(&host, &session, &self.opts);
            self.startup_error = Some(format!(
                "Up/Down to scroll. Esc or close to exit.\n{status}.\n{diagnostic}\n\
                 After resolving the problem, reopen the session with:\n{relaunch}\nDetails: {}",
                self.paths.log_file().display()
            ));
            self.error_screen = ErrorScreen::RecoveryStopped {
                presented_at: None,
                scroll: NoticeScroll::default(),
            };
            self.error_title = title.to_owned();
            self.show_error_window();
        } else {
            self.exit_requested = true;
        }
    }

    /// Ctrl+Shift+Q or a close while recovering ends the run with 130, releasing the attempt.
    pub(super) fn cancel_recovery(&mut self) {
        let status = yinz_client::INTERRUPTED_EXIT_STATUS;
        self.cancelled = match &self.attachment {
            Some(attachment) => {
                attachment.cancel(status);
                attachment.cancelled_status().or(Some(status))
            },
            None => Some(status),
        };
        #[cfg(test)]
        if let Some(observer) = &self.recovery_observer {
            observer(RecoveryEvent::CancelClaimed);
        }
        self.release_error_window_state();
        self.exit_requested = true;
    }

    pub(super) fn recovery_cancelled_status(&self) -> Option<i32> {
        self.cancelled
            .or_else(|| self.attachment.as_ref()?.cancelled_status())
    }

    pub(super) fn stop_if_recovery_cancelled(&mut self) -> bool {
        let Some(status) = self
            .recovery_cancelled_status()
            .filter(|_| self.recovery.is_some())
        else {
            return false;
        };
        self.cancelled = Some(status);
        self.release_error_window_state();
        self.exit_requested = true;
        true
    }

    pub(super) fn recovery_frame_presented(&mut self, now: Instant) {
        if self.startup_error.is_some() {
            if let ErrorScreen::RecoveryStopped { presented_at, .. } = &mut self.error_screen {
                presented_at.get_or_insert(now);
            }
            return;
        }
        let Some(recovery) = &mut self.recovery else {
            return;
        };
        if self.sender.is_some() {
            recovery.reconnecting = None;
            recovery.typing_lost = false;
        } else if let Some(reconnecting) = &mut recovery.reconnecting {
            reconnecting.presented_at.get_or_insert(now);
        }
    }

    fn retry_available(&self, now: Instant) -> bool {
        self.sender.is_none()
            && self.pending_switch.is_none()
            && self.recovery_cancelled_status().is_none()
            && self
                .recovery
                .as_ref()
                .and_then(|r| r.reconnecting.as_ref())
                .is_some_and(|r| r.cancel_armed(now) && r.next_retry.is_some_and(|at| now < at))
    }

    /// Recovery controls accept fresh presses after the overlay has been presented and armed.
    pub(super) fn recovery_key(&mut self, press: &keyboard::Press, repeat: bool, now: Instant) {
        if repeat || self.stop_if_recovery_cancelled() {
            return;
        }
        if is_retry_chord(press)
            && self.retry_available(now)
            && let Some(reconnecting) = self.recovery.as_mut().and_then(|r| r.reconnecting.as_mut())
        {
            reconnecting.next_retry = Some(now);
            self.pacer.schedule();
            return;
        }
        let armed = self
            .recovery
            .as_ref()
            .and_then(|recovery| recovery.reconnecting.as_ref())
            .is_some_and(|reconnecting| reconnecting.cancel_armed(now));
        if armed && is_cancel_chord(press) {
            self.cancel_recovery();
        }
    }

    /// The overlay text while recovering.
    pub(super) fn recovery_overlay(&self, now: Instant) -> Option<RecoveryNotice> {
        if self.sender.is_some() {
            return None;
        }
        let recovery = self.recovery.as_ref()?;
        let reconnecting = recovery.reconnecting.as_ref()?;
        let attempt = self.pending_switch.as_ref().and_then(|pending| {
            pending
                .attempt
                .as_ref()
                .map(|attempt| (attempt.number, pending.deadline))
        });
        let next_retry = reconnecting
            .next_retry
            .map(|at| (recovery.attempt_number + 1, at));
        Some(RecoveryNotice {
            typing_lost: recovery.typing_lost,
            ..recovery_notice(
                &recovery.host,
                self.session_label(),
                attempt,
                next_retry,
                now,
                reconnecting.cancel_armed(now),
                self.retry_available(now),
            )
        })
    }

    /// When the loop must wake for recovery: the next retry, the arming instant and the next
    /// second of the countdown, the instant its whole-second text changes. The loop redraws
    /// the overlay when its text differs from the last draw.
    pub(super) fn recovery_wake(&self, now: Instant) -> Option<Instant> {
        if self.sender.is_some() {
            return None;
        }
        let reconnecting = self.recovery.as_ref()?.reconnecting.as_ref()?;
        let attempt = self
            .pending_switch
            .as_ref()
            .filter(|pending| pending.attempt.is_some())
            .map(|pending| pending.deadline);
        let countdown = attempt
            .or(reconnecting.next_retry)
            .map(|deadline| deadline.saturating_duration_since(now))
            .filter(|remaining| remaining.subsec_nanos() != 0)
            .map_or(Duration::from_secs(1), |remaining| {
                Duration::from_nanos(u64::from(remaining.subsec_nanos()))
            });
        let mut wake = now + countdown;
        if let Some(at) = reconnecting.next_retry {
            wake = wake.min(at.max(now));
        }
        if let Some(presented) = reconnecting.presented_at {
            let armed = presented + RECOVERY_CANCEL_ARMING;
            if armed > now {
                wake = wake.min(armed);
            }
        }
        Some(wake)
    }

    /// The notice over a tunnel checking or missing contact. A failed restart's
    /// reconnect, staged beside its source, has a notice of its own that Esc cannot dismiss. A
    /// plain switch gives way to this one until contact returns, because the window still types
    /// into the silent session, but this notice says that one is opening. It says so for a prepared
    /// switch too, which shows no notice of its own. Before the first live presentation this would
    /// hold back pane input, which waits for a draw without any notice.
    pub(super) fn contact_overlay(&self, now: Instant) -> Option<ContactNotice> {
        let switching = self.requested_switch().is_some();
        let reconnecting = self.pending_switch.is_some() && !switching;
        if self.sender.is_none() || !self.pane_ready() || reconnecting {
            return None;
        }
        let recovery = self.recovery.as_ref()?;
        let silence = &recovery.silence;
        let seconds = silence.duration(now).map(|elapsed| elapsed.as_secs());
        // The window can wake before the helper, or see its exit before the
        // first status poll. Warn immediately on this tunnel's sleep sample.
        let waking = || {
            !silence.slept.is_zero()
                && self
                    .tunnel_contact()
                    .is_some_and(|(_, delay)| relay_may_expire(silence.slept, delay))
        };
        if seconds.is_none() && !silence.checking && !waking() {
            return None;
        }
        Some(ContactNotice {
            host: recovery.host.clone(),
            seconds,
            switching,
        })
    }

    /// The next suspend-detector sample and tunnel report of a connected recoverable attachment,
    /// or the next second of its contact notice if that is sooner. Without it, an idle window
    /// would not wake to notice any of them until some event arrived. A local attachment also
    /// polls while a tunnel is parked or awaiting commit.
    pub(super) fn suspend_wake(&self, now: Instant) -> Option<Instant> {
        let Some(recovery) = self.recovery.as_ref().filter(|_| self.sender.is_some()) else {
            if self.sender.is_some() && self.state.navigation().is_some_and(|nav| nav.quic_tooltip)
            {
                return Some(now + SUSPEND_POLL);
            }
            return self
                .parked
                .iter()
                .map(|p| &p.pending)
                .chain(&self.pending_switch)
                .filter_map(|p| p.remote.as_ref())
                .any(|remote| matches!(remote.parked_transport, Some(ParkedTransport::Quic(_))))
                .then_some(now + SUSPEND_POLL);
        };
        // Always later than `now`: the silence is less than a second past its last whole one.
        let next_second = recovery.silence.duration(now).map(|silent| {
            Duration::from_secs(1) - Duration::from_nanos(u64::from(silent.subsec_nanos()))
        });
        Some(now + next_second.map_or(SUSPEND_POLL, |next| next.min(SUSPEND_POLL)))
    }

    /// Adoption of a recovery attempt: the forward moves into the window, writes stay bounded,
    /// and the backoff counts the attachment healthy from now.
    pub(super) fn adopted_recovery(&mut self, attempt: &Attempt, now: Instant) {
        self.prepared = attempt.opening.take_forward();
        self.write_timeout = Some(WRITE_TIMEOUT);
        self.endpoint = session::Endpoint::Forwarded(Some(attempt.opening.host.clone()));
        if let Some(recovery) = &mut self.recovery {
            recovery.healthy_since = Some(now);
            recovery.silence = Silence::default();
        }
        log::info!(
            "Remote attachment to {} / {} recovered on attempt {}",
            attempt.opening.host,
            self.session_label(),
            attempt.number
        );
    }

    /// Point everything tied to the machine at the one that `pending` opened its session on, for
    /// every adoption but a recovery attempt's. The source is left first. The endpoint, the bound on
    /// writes and the inventory's machine follow from `pending` right after this.
    ///
    /// A new SSH host brings its forward, and the recovery and the settings that belong to its
    /// connection, so a loss, a restart record and the commands shown for either name that host.
    /// A live bookmark brings its own settings even when the host alias matches. For fresh switches
    /// on the same host the window keeps its recovery, which takes the session's name for each attempt,
    /// and its settings. The link to the host has been healthy, so the backoff stays, and only the
    /// old tunnel's silence goes. A session on this machine has none of these, so nothing can
    /// reconnect to the host that the window left.
    pub(super) fn adopt_machine(&mut self, pending: &mut PendingSwitch, now: Instant) {
        self.leave_source(SWITCH_RELEASE_LIMIT);
        // A write that failed on the source says nothing about the new attachment, which has not
        // seen the presses on the source either.
        self.lost.borrow_mut().take();
        self.reset_pointer_state();
        let session::Endpoint::Forwarded(Some(host)) = pending.endpoint() else {
            self.opts.remote = None;
            self.recovery = None;
            self.remote_updates = None;
            return;
        };
        let Some(staged) = &mut pending.remote else {
            return;
        };
        staged.sample_tunnel(now);
        self.prepared = staged.opening().and_then(RemoteOpening::take_forward);
        let same_host = matches!(&self.endpoint,
            session::Endpoint::Forwarded(Some(current)) if *current == host);
        if same_host && staged.parked_transport.is_none() {
            if let Some(recovery) = &mut self.recovery {
                recovery.silence = Silence::default();
            }
            return;
        }
        let (reattach, settings) = staged
            .connection
            .take()
            .map(|connection| (connection.reattach, connection.settings))
            .unzip();
        self.recovery = reattach
            .filter(|_| self.args.duration_secs.is_none())
            .map(|reattach| Recovery {
                healthy_since: Some(now),
                silence: match staged.parked_transport.take() {
                    Some(ParkedTransport::Quic(silence)) => silence,
                    _ => Silence::default(),
                },
                ..Recovery::new(host.clone(), reattach)
            });
        self.remote_updates =
            settings.map(|settings| Arc::new(std::sync::OnceLock::from(settings)));
        self.opts.remote = Some(host);
    }

    /// Detach from the source of an adopted switch, and release its forward off the window thread
    /// once the session closed the attachment, but at most `wait` after the detach. `ssh` or a
    /// tunnel's helper can still hold what the window wrote last, a commit's answer among it, and
    /// would lose that if it ended at once.
    pub(super) fn leave_source(&mut self, wait: Duration) {
        if let Some(source) = self.detach_source(Instant::now() + DETACH_WRITE_LIMIT) {
            self.teardowns.release_departing(
                source,
                Instant::now() + wait,
                self.requests.shutdown.clone(),
                self.attachment.clone(),
                #[cfg(test)]
                self.recovery_observer.clone(),
            );
        }
    }
}

#[cfg(test)]
#[path = "../unit/window_recovery_tests.rs"]
mod tests;
