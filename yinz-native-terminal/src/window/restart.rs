//! The source window's side of a native in-place update restart (#257).
//!
//! Restart is two-phase, so the destination's 30 s attempt lifetime starts only after the
//! slow source work. `Restart{native}` captures the window, prepares the Linux publisher lease
//! (#333) and writes #361's bound record pinned to the forward image (the prepared
//! installation) and the rollback image (the running one), probes them, and replies
//! `NativePrepared{record}`. The coordinator then obtains a destination grant and sends
//! `NativeLaunch{grant}`: the window authorizes a forward attempt, waits briefly for a
//! superseded holder, replies `Restarting`, releases the lease, detaches and execs the pinned
//! image's leased `--resume-client` entry.
//!
//! The window never acknowledges a replacement it could not start. On any failure it ends
//! its lease (held copies go out in their order), keeps the record when a newer attempt can
//! still use it, and reconnects to the restart target. A window on a session of this machine only
//! attaches to the target, at the tab and pane that the coordinator asked for, and never starts one
//! that has ended; a window on an SSH host reconnects through recovery, which only attaches too. That
//! opening advertises the native participant revision, so the reconnected window stays an
//! update participant and a valid CURRENT for `yinz update --resume-client`. Esc cannot
//! cancel that reconnect; a failed one opens an error window, and a landed one leaves a
//! notice naming the recovery (see [`FailedRestart`]).
use super::capture::CaptureIdentity;
use super::*;
use crate::resume::NativeResume;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use yinz_client::remote_sessions::TUNNEL_CLOSE_LIMIT;
use yinz_client::update::resume::{
    input_error, AttemptTicket, BoundRecord, Direction, ExecutableIdentity, Executables,
    PinnedExecutable,
};
use yinz_types::data::ClientId;
use yinz_types::update_client::{
    ClientReply, ClientRequest, NativeGrant, NativeRestart, NATIVE_RESUME_REVISION,
};

/// Capture, lease preparation, record write and probes, from receipt of the restart. Inside
/// the server's 30 s pending-request window, before any grant exists.
pub(super) const PREPARE_LIMIT: Duration = Duration::from_secs(20);
/// How long a prepared window waits for its launch: the destination's grant issue timeout
/// plus round trips.
pub(super) const HOLD_LIMIT: Duration = Duration::from_secs(10);
/// From receipt of the launch to exec, so at least 25 s of the destination's 30 s attempt
/// remain for the successor. Only a clipboard lease release that takes most of this can exceed
/// it, by the [`DETACH_FLOOR`] and [`TUNNEL_CLOSE_LIMIT`] that still follow.
pub(super) const LAUNCH_LIMIT: Duration = Duration::from_secs(5);
/// How long a launch waits for a superseded holder to release the record.
const UNCLAIMED_LIMIT: Duration = Duration::from_secs(2);
/// How long a remote window waits for its session to close the detached attachment before it
/// ends its forward and execs (#260), so the `Restarting` reply and the detach reach the
/// session first. Before an exec, [`detach_limit`] may shorten it.
pub(super) const FORWARD_RELEASE_LIMIT: Duration = Duration::from_secs(2);
/// What that wait keeps even when nothing is left of [`LAUNCH_LIMIT`]. A successor that starts
/// late is better than a launch request that is never answered.
const DETACH_FLOOR: Duration = Duration::from_secs(1);

/// How long the detach may take to write. It only blocks on a link that has stalled.
pub(super) const DETACH_WRITE_LIMIT: Duration = Duration::from_millis(100);
/// How often a wait for a departed session looks whether it still has to wait.
const DEPARTURE_POLL: Duration = Duration::from_millis(10);

/// What a remote window's reconnect reports after an exec failed, once its forward was
/// released for that exec: a neutral line that names no SSH failure.
const FORWARD_RELEASED: &str = "the forward was released for the native restart";
/// How long a released lease waits for its claimant: the successor's admission budget plus
/// a recovery attempt.
#[cfg(target_os = "linux")]
const LEASE_GRACE: Duration = Duration::from_secs(60);
/// A single bounded lease exchange off the restart path (cancel, close).
#[cfg(target_os = "linux")]
const LEASE_STEP: Duration = Duration::from_secs(2);
/// How often the event loop looks at a capture or preparation that has no wake of its own.
const POLL: Duration = Duration::from_millis(10);
/// Refusal codes that leave the record usable by a newer attempt.
const RETRYABLE: [&str; 5] = [
    "exec-failed",
    "stale-attempt",
    "older-generation",
    "busy",
    "authorize-busy",
];

/// An attachment that the window has left, with the forward that still carries what was written on
/// it last.
pub(super) struct Departing {
    sender: Option<session::Sender>,
    messages: Option<ReaderMessages>,
    /// Whether the detach was written, so that the session will close the attachment.
    detached: bool,
    forward: yinz_client::remote_sessions::PreparedRemote,
    #[cfg(test)]
    peer_wait: Option<mpsc::Sender<bool>>,
}

impl Departing {
    /// Wait for the session to close the attachment, until `limit` or until `hurry` says so, then
    /// release the forward. What still arrives is discarded.
    pub(super) fn release(self, limit: Instant, hurry: impl Fn() -> bool) {
        if self.detached
            && let Some(messages) = &self.messages
        {
            let closed = loop {
                if messages.wait_closed(limit.min(Instant::now() + DEPARTURE_POLL)) {
                    break true;
                }
                if hurry() || Instant::now() >= limit {
                    break false;
                }
            };
            #[cfg(test)]
            if let Some(wait) = self.peer_wait {
                let _ = wait.send(closed);
            }
            if !closed {
                log::warn!(
                    "the session did not close the detached attachment before its forward was \
                     released"
                );
            }
        }
        if let Some(sender) = &self.sender
            && let Ok(sender) = sender.lock()
        {
            sender
                .shutdown()
                .context("close native connection")
                .non_fatal();
        }
        drop(self.messages);
        let reported = self.forward.release();
        if !reported.trim().is_empty() {
            log::info!("the released forward reported: {}", reported.trim_end());
        }
    }
}

/// Execs the pinned image; returns only on failure. Tests inject a failure here, or hand the
/// attempt's grant to a test-played successor.
pub(crate) type Exec =
    fn(&BoundRecord, &PinnedExecutable, &AttemptTicket, &NativeGrant) -> anyhow::Error;

pub(crate) fn exec(
    record: &BoundRecord,
    executable: &PinnedExecutable,
    ticket: &AttemptTicket,
    _grant: &NativeGrant,
) -> anyhow::Error {
    record.exec(executable, ticket)
}

/// A failed restart's reconnect to the restart target. After a failed exec the window has no
/// attachment left, and before one it is attached to the source that commit retires, so the
/// reconnect cannot be cancelled. Its failure ends in an error window, never in a dismissible
/// switch notice. A remote window (#260) reconnects through recovery instead, retrying with
/// backoff until it lands or a permanent failure stops it in that error window. Once it lands,
/// the window says it was not updated and how to recover.
pub(super) struct FailedRestart {
    original: ClientId,
    session: String,
    reason: String,
    /// The SSH host a remote window's session lives on (#260). Its recovery commands run there,
    /// since run on this host they would address a same-named local session.
    host: Option<String>,
    /// How to reopen the session in an ordinary window.
    reattach: String,
    /// What the pending reconnect shows in place of the cancellable switch overlay.
    pub(super) overlay: String,
}

impl FailedRestart {
    pub(super) fn new(
        original: ClientId,
        target: &SessionConnection,
        reason: String,
        endpoint: &session::Endpoint,
        opts: &CliArgs,
    ) -> Self {
        let session = target
            .name
            .as_ref()
            .map_or_else(|| "SESSION".to_owned(), |name| name.to_string());
        let host = match endpoint {
            session::Endpoint::Forwarded(Some(host)) => Some(host.clone()),
            _ => None,
        };
        let overlay = match &host {
            Some(host) => format!(
                "This window was not updated. Reconnecting to {host} / {session}; input resumes \
                 when it appears.\n{reason}"
            ),
            None => format!(
                "This window was not updated. Reconnecting to {session}; input resumes when it \
                 appears.\n{reason}"
            ),
        };
        let reattach = super::reopen::reattach_guidance(&session, endpoint, opts);
        Self {
            original,
            session,
            reason,
            host,
            reattach,
            overlay,
        }
    }

    /// The `--resume-client` recovery, on the session's host.
    fn recovery(&self, current: &str) -> String {
        on_host(
            self.host.as_deref(),
            &format!(
                "yinz update --resume-client {} --client {current} --session {}",
                self.original,
                yinz_runtime::session_checkpoint::shell_argument(&self.session)
            ),
        )
    }

    /// Where CURRENT, this window's client ID, is listed.
    fn client_list(&self) -> String {
        match &self.host {
            Some(_) => on_host(
                self.host.as_deref(),
                &format!(
                    "yinz --session {} action list-clients",
                    yinz_runtime::session_checkpoint::shell_argument(&self.session)
                ),
            ),
            None => "yinz action list-clients".to_owned(),
        }
    }

    /// The notice the reconnected window shows until Esc.
    pub(super) fn notice(&self) -> String {
        format!(
            "This window was not updated and still runs the previous version. Esc dismisses.\n\
             Recover with `{}`, where CURRENT is this window's ID in `{}`.\n\
             {}",
            self.recovery("CURRENT"),
            self.client_list(),
            self.reason
        )
    }

    /// The error window shown when the reconnect itself fails.
    pub(super) fn reconnect_failed_text(&self, error: &anyhow::Error, log_file: &Path) -> String {
        let session = match &self.host {
            Some(host) => format!("{host} / {}", self.session),
            None => self.session.clone(),
        };
        format!(
            "This window was not updated and could not reconnect to {session}. Press Esc or \
             close this window to exit.\n\
             The session {session} may still be running. {reattach} Then recover with `{}`, \
             where CURRENT is the reopened window's ID in `{}`.\n\
             The update stopped: {}\nThe reconnect failed: {error:#}\nDetails: {}",
            self.recovery("CURRENT"),
            self.client_list(),
            self.reason,
            log_file.display(),
            reattach = self.reattach,
        )
    }
}

/// `command` as run on the session's host: through `ssh HOST` for a remote window's session
/// (#260), since run on this host it would address a same-named local session. ssh hands the
/// remote shell its arguments joined by spaces, so `command`, already quoted for a shell, is
/// quoted once more as a single argument: the remote shell then reads it as written here.
pub(super) fn on_host(host: Option<&str>, command: &str) -> String {
    use yinz_runtime::session_checkpoint::shell_argument;
    match host {
        Some(host) => format!("ssh {} {}", shell_argument(host), shell_argument(command)),
        None => command.to_owned(),
    }
}

/// The restart request a window is working on.
#[derive(Clone)]
pub(super) struct Request {
    connection: u64,
    token: String,
    operation: String,
    id: uuid::Uuid,
    original: ClientId,
    executable: PathBuf,
    target: SessionConnection,
    record: Option<PathBuf>,
}

pub(super) struct Restart {
    request: Request,
    stage: Stage,
}

enum Stage {
    Capturing {
        deadline: Instant,
    },
    Preparing {
        // Revoke admission before dropping any buffered result.
        revoke: Revoke,
        result: mpsc::Receiver<std::result::Result<Prepared<Option<BoundRecord>>, Failure>>,
        deadline: Instant,
    },
    /// `NativePrepared` was sent.
    Held {
        prepared: Prepared,
        deadline: Instant,
    },
}

impl Restart {
    pub(super) fn unanswered(&self, connection: u64) -> bool {
        self.request.connection == connection && !matches!(self.stage, Stage::Held { .. })
    }

    pub(super) fn wake(&self, now: Instant) -> Instant {
        match &self.stage {
            Stage::Held { deadline, .. } => *deadline,
            Stage::Capturing { deadline } | Stage::Preparing { deadline, .. } => {
                (*deadline).min(now + POLL)
            },
        }
    }

    #[cfg(test)]
    pub(super) fn held(&self) -> bool {
        matches!(self.stage, Stage::Held { .. })
    }

    #[cfg(test)]
    pub(super) fn expire(&mut self) {
        match &mut self.stage {
            Stage::Capturing { deadline }
            | Stage::Preparing { deadline, .. }
            | Stage::Held { deadline, .. } => *deadline = Instant::now(),
        }
    }
}

struct Revoke(Option<Arc<AtomicBool>>);

impl Drop for Revoke {
    fn drop(&mut self) {
        if let Some(flag) = &self.0 {
            flag.store(true, Ordering::Release);
        }
    }
}

/// A record ready for launch. While in transit, None means the window still owns the record.
pub(super) struct Prepared<R = BoundRecord> {
    record: R,
    forward: PinnedExecutable,
    lease: Lease,
}

/// A failed preparation, with the pre-existing record it leaves usable.
struct Failure {
    error: anyhow::Error,
    kept: Option<BoundRecord>,
}

/// The window's publisher lease steps for one restart.
#[derive(Default)]
struct Lease {
    #[cfg(target_os = "linux")]
    control: Option<crate::input::clipboard_publisher::LeaseControl>,
    #[cfg(target_os = "linux")]
    prepared: Option<crate::input::clipboard_publisher::lease::PublisherLease>,
}

fn discard_record(record: BoundRecord) {
    let path = record.hand_off();
    match yinz_client::update::resume::discard_unclaimed(&path) {
        Ok(outcome) => log_cleanup("unclaimed native resume record", outcome),
        Err(error) => log::warn!("keeping native resume record {}: {error:#}", path.display()),
    }
}

#[cfg(test)]
pub(super) type PreparationObserver = Box<dyn Fn(&'static str, Option<PathBuf>, bool) + Send>;
#[cfg(test)]
thread_local! {
    pub(super) static OBSERVE_CLOSE: std::cell::Cell<Option<mpsc::Sender<bool>>> = const {std::cell::Cell::new(None)};
    pub(super) static OBSERVE_PREPARATION: std::cell::Cell<Option<PreparationObserver>> = const {std::cell::Cell::new(None)};
}

/// What the preparation worker needs, captured on the window thread.
struct Job {
    state: NativeResume,
    retained: Option<ExecutableIdentity>,
    revoked: Arc<AtomicBool>,
    request: Request,
    root: PathBuf,
    lease: Lease,
    deadline: Instant,
}

impl Job {
    /// Reuse the window's own record, or adopt the named one, when it is pinned to this
    /// executable. Otherwise prepare the lease and write a fresh record; a fresh record
    /// replaces whatever the window kept from an earlier restart.
    fn run(self) -> std::result::Result<Prepared<Option<BoundRecord>>, Failure> {
        #[cfg_attr(
            not(target_os = "linux"),
            expect(unused_mut, reason = "Linux publisher lease")
        )]
        let Self {
            mut state,
            retained,
            revoked,
            request,
            root,
            mut lease,
            deadline,
        } = self;
        let fail = |error| Failure { error, kept: None };
        let forward = PinnedExecutable::open(&request.executable).map_err(fail)?;
        let remote = state.remote.is_some();
        if revoked.load(Ordering::Acquire) {
            return Err(fail(anyhow!("restart preparation was cancelled")));
        }
        #[cfg(target_os = "linux")]
        if let Some(control) = &mut lease.control {
            control.reserve(revoked.clone(), deadline).map_err(fail)?;
        }
        let own = retained == Some(forward.identity());
        let mut record = None;
        if !own && let Some(hint) = request.record.as_deref() {
            record = BoundRecord::adopt(hint, request.id, request.original)
                .context("adopt the recorded native resume record")
                .to_log()
                .ok()
                .filter(|r| r.executables().forward == forward.identity());
        }
        let fresh = !own && record.is_none();
        if fresh {
            #[cfg(target_os = "linux")]
            if let Some(control) = &lease.control {
                use crate::input::clipboard_publisher::lease::Refusal;
                match control.prepare_lease(request.id, LEASE_GRACE, &root, deadline) {
                    Ok(prepared) => lease.prepared = Some(prepared),
                    Err(error)
                        if matches!(
                            error.downcast_ref::<Refusal>(),
                            Some(
                                Refusal::Busy
                                    | Refusal::TimedOut
                                    | Refusal::Unavailable
                                    | Refusal::Mismatch
                            )
                        ) =>
                    {
                        return Err(fail(error))
                    },
                    Err(error) => log::info!(
                        "continuing the native restart without a clipboard lease: {error:#}"
                    ),
                }
                state.clipboard_lease = lease.prepared.clone();
            }
            let rollback = ExecutableIdentity::current().map_err(fail)?;
            record = Some(
                state
                    .write_bound_in(
                        &root,
                        Executables {
                            forward: forward.identity(),
                            rollback,
                        },
                    )
                    .map_err(fail)?,
            );
        }
        if let Err(error) = probe(&forward, &lease, remote, deadline) {
            return Err(Failure {
                error,
                kept: if fresh { None } else { record },
            });
        }
        Ok(Prepared {
            record,
            forward,
            lease,
        })
    }
}

/// The forward image must admit this record revision, and both images must serve a lease
/// before one is released. A remote window's forward image must also admit its remote target
/// (#260), or it would refuse the record only after the window detached.
fn probe(forward: &PinnedExecutable, lease: &Lease, remote: bool, deadline: Instant) -> Result<()> {
    forward.check_support()?;
    if remote {
        forward.check_remote_target_support()?;
    }
    #[cfg(target_os = "linux")]
    if lease.prepared.is_some() {
        forward.check_publisher_lease_support()?;
        #[cfg(not(test))]
        let running = Path::new("/proc/self/exe");
        #[cfg(test)]
        let running = &PathBuf::from(
            std::env::var_os("YINZ_TEST_WORKER_BINARY").context("missing test worker")?,
        )
        .canonicalize()
        .context("resolve test worker")?;
        PinnedExecutable::open(running)
            .context("pin the running image")?
            .check_publisher_lease_support()?;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = lease;
    anyhow::ensure!(
        Instant::now() < deadline,
        "the native restart preparation timed out"
    );
    Ok(())
}

/// How long the detach before an exec may take, for a launch that has until `launch`. It leaves a
/// tunnel's helper, which ends after it, its whole [`TUNNEL_CLOSE_LIMIT`].
pub(super) fn detach_limit(now: Instant, launch: Instant) -> Instant {
    let floor = now + DETACH_FLOOR;
    launch
        .checked_sub(TUNNEL_CLOSE_LIMIT)
        .map_or(floor, |limit| limit.max(floor))
}

fn log_cleanup(what: &str, outcome: yinz_client::update::resume::CleanupOutcome) {
    if outcome.complete() {
        log::info!("removed {what}");
    } else {
        log::warn!("kept part of {what}: {outcome:?}");
    }
}

/// The refusal text a coordinator records: the typed code first, when there is one.
fn refusal_text(error: &anyhow::Error) -> String {
    if let Some(input) = input_error(error) {
        return format!("{}: {error:#}", input.code());
    }
    #[cfg(target_os = "linux")]
    if let Some(refusal) = crate::input::clipboard_publisher::lease::refusal(error) {
        return format!("clipboard lease {refusal:?}: {error:#}");
    }
    format!("{error:#}")
}

fn retryable(error: &anyhow::Error) -> bool {
    input_error(error).is_some_and(|input| RETRYABLE.contains(&input.code()))
}

/// Mark every inherited descriptor from 3 up close-on-exec, so winit, GPU and display
/// descriptors never reach the successor. Descriptors opened by this crate already are.
fn mark_close_on_exec() -> Result<()> {
    #[cfg(target_os = "linux")]
    const DESCRIPTORS: &str = "/proc/self/fd";
    #[cfg(not(target_os = "linux"))]
    const DESCRIPTORS: &str = "/dev/fd";
    let descriptors: Vec<std::os::fd::RawFd> = std::fs::read_dir(DESCRIPTORS)
        .context("list open descriptors")?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    for fd in descriptors {
        // SAFETY: the descriptor is borrowed for a single fcntl call. One closed since it was
        // listed, including the listing's own, fails with EBADF and is skipped.
        let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
        match nix::fcntl::fcntl(
            borrowed,
            nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
        ) {
            Ok(_) | Err(nix::errno::Errno::EBADF) => {},
            Err(error) => {
                return Err(error).with_context(|| format!("mark descriptor {fd} close-on-exec"))
            },
        }
    }
    Ok(())
}

impl App {
    /// Take the restart requests of a local update participant: a native restart, a launch,
    /// and a promoted successor's readiness. Everything else, including an ANSI restart,
    /// goes back to the caller for [`Updates`], which refuses restart readiness.
    pub(super) fn route_native_update(
        &mut self,
        request: update_client::Request,
    ) -> Result<Option<update_client::Request>> {
        if self.updates.is_none() {
            return Ok(Some(request));
        }
        let update_client::Request { token, request } = request;
        match request {
            ClientRequest::Restart {
                native: Some(native),
                operation,
                source_client,
                executable,
                target,
            } => {
                let request = Request {
                    connection: self.connection_id,
                    token,
                    id: uuid::Uuid::nil(),
                    operation,
                    original: source_client,
                    executable,
                    target,
                    record: None,
                };
                if let Err(error) = self.begin_restart(request.clone(), native) {
                    log::error!("refusing a native restart: {error:#}");
                    #[cfg(feature = "attachment-test-support")]
                    self.restart_failures.push(format!("{error:#}"));
                    self.send_update_reply(request.token, Err(refusal_text(&error)))?;
                }
                Ok(None)
            },
            ClientRequest::NativeLaunch {
                operation,
                source_client,
                grant,
            } => {
                self.launch(token, &operation, source_client, grant)?;
                Ok(None)
            },
            ClientRequest::Ready {
                operation,
                source_client,
            } if self.answers_readiness() => {
                let result = self.successor_readiness(&operation, source_client);
                self.send_update_reply(token, result)?;
                Ok(None)
            },
            request => Ok(Some(update_client::Request { token, request })),
        }
    }

    /// Write one correlated reply on the active attachment.
    pub(super) fn send_update_reply(
        &self,
        token: String,
        result: std::result::Result<ClientReply, String>,
    ) -> Result<()> {
        let sender = &self.sender.as_ref().context("missing active sender")?.0;
        let mut sender = sender
            .lock()
            .map_err(|_| anyhow!("native IPC sender lock poisoned"))?;
        sender
            .send_client_msg_until(
                ClientToServerMsg::UpdateReply(update_client::Reply { token, result }),
                Instant::now() + Duration::from_millis(250),
            )
            .map_err(session::mark_send_failure)
            .context("send native update reply")?;
        sender
            .set_send_timeout(self.write_timeout)
            .context("restore native IPC timeout")
    }

    fn begin_restart(&mut self, mut request: Request, native: NativeRestart) -> Result<()> {
        anyhow::ensure!(
            self.restart.is_none(),
            "a native restart is already in progress"
        );
        self.updates
            .as_ref()
            .context("update participation is disabled for this attachment")?
            .validate_restart(&request.operation, &request.executable, &request.target)?;
        request.id = uuid::Uuid::parse_str(&request.operation)
            .context("the native restart operation is not a UUID")?;
        let target = self.restart_target(&request)?;
        anyhow::ensure!(
            self.capture_pending.is_none(),
            "window capture already in progress"
        );
        request.record = native.record;
        self.capture_for_restart(CaptureIdentity {
            connection: request.connection,
            operation: request.id,
            original: request.original,
            grant: None,
            target: Some(target),
        })?;
        self.restart = Some(Restart {
            request,
            stage: Stage::Capturing {
                deadline: Instant::now() + PREPARE_LIMIT,
            },
        });
        self.pacer.schedule();
        Ok(())
    }

    /// The session a restart reopens: this window's, or, once the coordinator retired the
    /// source as `.retired-<operation>`, the name the session had before, which the
    /// replacement now holds. The record never names the retired source, which commit kills.
    fn restart_target(&self, request: &Request) -> Result<String> {
        let current = self.capture_target(self.connection_id)?;
        let target = request
            .target
            .name
            .as_ref()
            .map(|name| name.as_str())
            .context("the restart target has no session name")?;
        let retired = format!(".retired-{}", request.operation);
        let renamed = current == retired && self.renamed_from.as_deref() == Some(target);
        anyhow::ensure!(
            target != retired && (target == current || renamed),
            "the restart target is not this window's session"
        );
        Ok(target.to_owned())
    }

    /// Capture the live window, or, in a surface-free fixture, the last measured content area.
    fn capture_for_restart(&mut self, identity: CaptureIdentity) -> Result<()> {
        if self.surfaces.is_some() {
            return self.begin_capture(identity);
        }
        let geometry = self
            .last_measured_geometry
            .context("the window has no measured content area")?;
        let inner = [
            u32::try_from(geometry.grid.cols * geometry.cell.width).unwrap_or(u32::MAX),
            u32::try_from(geometry.grid.rows * geometry.cell.height).unwrap_or(u32::MAX),
        ];
        let current = crate::resume::Bounds {
            inner,
            outer: None,
            monitor: None,
            scale: self.scale,
        };
        self.begin_capture_observed(identity, current, false, false)
    }

    /// End a restart that was for an attachment which the window has left, or is leaving for an
    /// adopted one. The adoption does not leave this to the next tick: until then, a loss of the
    /// new attachment would count as one during the restart, and send the window to its target.
    pub(super) fn abandon_restart(&mut self) {
        let Some(restart) = self.restart.take() else {
            return;
        };
        log::info!("abandoning a native restart for a departed attachment");
        #[cfg(feature = "attachment-test-support")]
        self.restart_failures
            .push("abandoned a native restart for a departed attachment".into());
        self.capture_pending = None;
        self.abandon_stage(restart.stage, true);
    }

    /// Advance a restart's capture, preparation or hold.
    pub(super) fn restart_tick(&mut self, now: Instant) {
        let departed = |restart: &Restart| restart.request.connection != self.connection_id;
        if self.restart.as_ref().is_some_and(departed) {
            self.abandon_restart();
            return;
        }
        let Some(mut restart) = self.restart.take() else {
            return;
        };
        match restart.stage {
            Stage::Capturing { deadline } => match self.poll_capture_state(now) {
                Ok(Some(state)) => {
                    match self.start_preparation(&restart.request, state, deadline) {
                        Ok(stage) => {
                            restart.stage = stage;
                            self.restart = Some(restart);
                        },
                        Err(error) => self.fail_restart(restart.request, error, None, false),
                    }
                },
                Ok(None) if now < deadline => self.restart = Some(restart),
                Ok(None) => {
                    self.capture_pending = None;
                    let error = anyhow!("the native restart capture timed out");
                    self.fail_restart(restart.request, error, None, false);
                },
                Err(error) => self.fail_restart(restart.request, error, None, false),
            },
            Stage::Preparing {
                result,
                deadline,
                mut revoke,
            } => match result.try_recv() {
                Ok(Ok(Prepared {
                    record,
                    forward,
                    lease,
                })) => {
                    let record = match record {
                        Some(record) => {
                            if let Some(previous) = self.native_record.take() {
                                if previous.path() == record.path() {
                                    previous.hand_off();
                                } else {
                                    discard_record(previous);
                                }
                            }
                            record
                        },
                        None => {
                            let Some(own) = self.native_record.take_if(|r| {
                                restart.request.record.as_ref() == Some(&r.path())
                                    && r.executables().forward == forward.identity()
                            }) else {
                                drop(lease);
                                self.fail_restart(
                                    restart.request,
                                    anyhow!("the retained restart record changed"),
                                    None,
                                    false,
                                );
                                return;
                            };
                            own
                        },
                    };
                    revoke.0 = None;
                    let prepared = Prepared {
                        record,
                        forward,
                        lease,
                    };
                    let record = prepared.record.path();
                    let token = restart.request.token.clone();
                    match self.send_update_reply(token, Ok(ClientReply::NativePrepared { record }))
                    {
                        Ok(()) => {
                            restart.stage = Stage::Held {
                                prepared,
                                deadline: Instant::now() + HOLD_LIMIT,
                            };
                            self.restart = Some(restart);
                            // A fixture may interrupt the window's forward here (#260).
                            #[cfg(feature = "attachment-test-support")]
                            super::successor::hooks::hold(
                                super::successor::hooks::HoldPoint::SourceHeld,
                            );
                        },
                        Err(error) => {
                            self.fail_restart(restart.request, error, Some(prepared), true)
                        },
                    }
                },
                Ok(Err(failure)) => {
                    self.keep_record(failure.kept);
                    self.fail_restart(restart.request, failure.error, None, false);
                },
                Err(mpsc::TryRecvError::Empty) if now < deadline => {
                    restart.stage = Stage::Preparing {
                        result,
                        deadline,
                        revoke,
                    };
                    self.restart = Some(restart);
                },
                Err(_) => {
                    // A worker that finishes later cleans up what it prepared.
                    let error = anyhow!("the native restart preparation timed out");
                    self.fail_restart(restart.request, error, None, false);
                },
            },
            Stage::Held { prepared, deadline } if now >= deadline => {
                let error = anyhow!("no native launch arrived within the hold limit");
                self.fail_restart(restart.request, error, Some(prepared), true);
            },
            stage @ Stage::Held { .. } => {
                restart.stage = stage;
                self.restart = Some(restart);
            },
        }
    }

    fn start_preparation(
        &mut self,
        request: &Request,
        state: NativeResume,
        deadline: Instant,
    ) -> Result<Stage> {
        #[cfg_attr(not(target_os = "linux"), expect(unused_mut, reason = "Linux leases"))]
        let mut lease = Lease::default();
        #[cfg(target_os = "linux")]
        {
            lease.control = self
                .clipboard
                .lock()
                .map_err(|_| anyhow!("clipboard lock poisoned"))?
                .lease_control()
                .transpose()?;
        }
        let root = self.paths.tmp_dir().to_owned();
        yinz_runtime::shared::ensure_secure_dir(&root)
            .context("prepare native resume temporary root")?;
        let revoked = Arc::new(AtomicBool::new(false));
        let job = Job {
            state,
            retained: self
                .native_record
                .as_ref()
                .filter(|r| request.record.as_ref() == Some(&r.path()))
                .map(|r| r.executables().forward),
            revoked: revoked.clone(),
            request: request.clone(),
            root,
            lease,
            deadline,
        };
        let (send, result) = mpsc::channel();
        let wake = self.wake_reader.clone();
        let connection = self.connection_id;
        #[cfg(test)]
        let observe = OBSERVE_PREPARATION.take();
        std::thread::Builder::new()
            .name("native-restart-prepare".into())
            .spawn(move || {
                // Dropping an uncollected result cancels only its own gate and fresh record.
                #[cfg(test)]
                if let Some(observer) = &observe {
                    observer("start", job.request.record.clone(), true);
                }
                let result = job.run();
                #[cfg(test)]
                if let Some(observer) = &observe {
                    let record = match &result {
                        Ok(prepared) => prepared.record.as_ref(),
                        Err(failure) => failure.kept.as_ref(),
                    };
                    observer("result", record.map(BoundRecord::path), result.is_ok());
                }
                let _sent = send.send(result).is_ok();
                wake(connection);
                #[cfg(test)]
                if let Some(observer) = &observe {
                    observer("sent", None, _sent);
                }
            })
            .context("start native restart preparation")?;
        Ok(Stage::Preparing {
            result,
            deadline,
            revoke: Revoke(Some(revoked)),
        })
    }

    fn keep_record(&mut self, record: Option<BoundRecord>) {
        if let Some(record) = record {
            log::info!(
                "keeping native resume record {} for another attempt",
                record.path().display()
            );
            let path = record.path();
            match self.native_record.replace(record) {
                Some(replaced) if replaced.path() == path => {
                    replaced.hand_off();
                },
                Some(replaced) => discard_record(replaced),
                None => {},
            }
        }
    }

    /// End an unfinished stage without a reply: cancel its lease and keep its record.
    fn abandon_stage(&mut self, stage: Stage, keep: bool) {
        if let Stage::Held { prepared, .. } = stage {
            drop(prepared.lease);
            if keep {
                self.keep_record(Some(prepared.record));
            } else {
                discard_record(prepared.record);
            }
        }
    }

    /// Refuse the restart (unless already replied), end its lease, keep or discard its record
    /// and reconnect to the restart target as a participant.
    fn fail_restart(
        &mut self,
        request: Request,
        error: anyhow::Error,
        prepared: Option<Prepared>,
        replied: bool,
    ) {
        self.fail_restart_after(request, error, prepared, replied, None);
    }

    /// [`Self::fail_restart`], with the diagnostic of the forward loss that ended the restart,
    /// if one did.
    fn fail_restart_after(
        &mut self,
        request: Request,
        error: anyhow::Error,
        prepared: Option<Prepared>,
        replied: bool,
        lost: Option<&str>,
    ) {
        log::error!("native restart failed: {error:#}");
        #[cfg(feature = "attachment-test-support")]
        self.restart_failures.push(format!("{error:#}"));
        let reason = refusal_text(&error);
        if !replied {
            self.send_update_reply(request.token.clone(), Err(reason.clone()))
                .context("refuse native restart")
                .non_fatal();
        }
        if let Some(prepared) = prepared {
            drop(prepared.lease);
            if replied || retryable(&error) {
                self.keep_record(Some(prepared.record));
            } else {
                discard_record(prepared.record);
            }
        }
        self.reconnect_after_restart(request.target, request.original, reason, lost);
    }

    /// The attachment was lost during a native restart (#260), so nothing more can be
    /// answered on it. End the stage, keep a prepared record for a newer attempt and reconnect
    /// to the restart target, never to the retired source. False when no restart was running.
    pub(super) fn restart_lost(&mut self, diagnostic: &str) -> bool {
        let Some(restart) = self.restart.take() else {
            return false;
        };
        self.capture_pending = None;
        // A preparation still running cleans up what it prepares once its result is dropped.
        let prepared = match restart.stage {
            Stage::Held { prepared, .. } => Some(prepared),
            Stage::Capturing { .. } | Stage::Preparing { .. } => None,
        };
        let error = anyhow!("the attachment was lost during the native restart: {diagnostic}");
        self.fail_restart_after(restart.request, error, prepared, true, Some(diagnostic));
        true
    }

    /// Never stay on the retired source: attach to the restart target, the replacement
    /// server, as an ordinary participant. The reconnect replaces any other staged switch,
    /// since cancelling that one would leave the window on the retired source. A remote window
    /// reconnects through recovery to its own host (#260), never to a local session: beside its
    /// source while that forward is healthy, or with recovery's backoff once it is gone. `lost`
    /// is the diagnostic of a forward loss that ended the restart.
    fn reconnect_after_restart(
        &mut self,
        target: SessionConnection,
        original: ClientId,
        reason: String,
        lost: Option<&str>,
    ) {
        log::info!("reconnecting the native window to {:?}", target.name);
        if let Some(pending) = self.pending_switch.take() {
            self.retire_updates(pending.id);
        }
        let failed = FailedRestart::new(original, &target, reason, &self.endpoint, &self.opts);
        if failed.host.is_some() && self.recovery.is_some() {
            if self.sender.is_some() {
                self.reconnect_beside_source(failed);
            } else {
                // The restart's reason is not a forward diagnostic: an OS error in it, such as
                // EACCES from a failed exec, must not read as a permanent SSH failure.
                self.restart_recovery = Some(failed);
                self.resume_restart_recovery(lost.unwrap_or(FORWARD_RELEASED), Instant::now());
            }
            return;
        }
        let id = self.next_connection_id;
        self.next_connection_id += 1;
        let staged = match &failed.host {
            Some(host) => Err(anyhow!(
                "the window cannot replace its forward to {host} to reconnect"
            )),
            None => PendingSwitch::stage_running(self, id, target),
        };
        match staged {
            Ok(mut pending) => {
                pending.restart = Some(failed);
                self.switch_notice = None;
                self.capture_pending = None;
                self.pending_switch = Some(pending);
                self.pacer.schedule();
            },
            Err(error) => self.restart_reconnect_failed(failed, error),
        }
    }

    /// A remote window's reconnect after a restart that failed before exec, while its forward
    /// is healthy (#260): stage one recovery attempt to the restart target on the window's host
    /// and stay attached to the source until it lands. The refusal or `Restarting` reply already
    /// written then reaches the session, and the coordinator, which counts a client as refusing
    /// only while it is still attached, records the refusal. Esc cannot cancel the attempt. An
    /// attempt that fails transiently releases the source as an exec does and continues with
    /// recovery's backoff; a permanent failure stops with the restart's way back. A source lost
    /// meanwhile hands the reconnect to recovery too.
    fn reconnect_beside_source(&mut self, failed: FailedRestart) {
        let Some(recovery) = &mut self.recovery else {
            return;
        };
        recovery.attempt_number = recovery.attempt_number.saturating_add(1);
        let number = recovery.attempt_number;
        let reattach = recovery.reattach.clone();
        let host = recovery.host.clone();
        let id = self.next_connection_id;
        self.next_connection_id += 1;
        let destination = failed.session.clone();
        self.switch_notice = None;
        self.capture_pending = None;
        self.restart_recovery = Some(failed);
        let now = Instant::now();
        match PendingSwitch::stage_recovery(
            self,
            reattach,
            host,
            id,
            number,
            now + yinz_client::remote_recovery::ATTEMPT_TIMEOUT,
            destination,
        ) {
            Ok(pending) => self.pending_switch = Some(pending),
            Err(error) => self.attempt_failed(number, error, now),
        }
        self.pacer.schedule();
    }

    /// The failed restart's reconnect staged beside the source it has not left yet: its
    /// overlay shows, and Esc cannot cancel it.
    pub(super) fn reconnecting_beside_source(&self) -> Option<&FailedRestart> {
        self.restart_recovery.as_ref().filter(|_| {
            self.sender.is_some()
                && self
                    .pending_switch
                    .as_ref()
                    .is_some_and(|pending| pending.attempt.is_some())
        })
    }

    /// A reconnect attempt beside the source failed transiently: release the source's forward
    /// gracefully, as before an exec, so it carries what was written to it, then continue
    /// with recovery's backoff.
    pub(super) fn leave_source_for_recovery(&mut self, diagnostic: &str, now: Instant) {
        self.detach_for_exec(Instant::now() + FORWARD_RELEASE_LIMIT);
        if self.exit_requested {
            return;
        }
        self.resume_restart_recovery(diagnostic, now);
    }

    /// Recover a remote window to its failed restart's target (#260) once no forward is left,
    /// with the backoff, attempt deadline and permanent-failure policy of any lost forward, so
    /// an outage that outlasts one attempt does not end the window. Each attempt reattaches
    /// only to an existing session and opens as a participant. The target's name replaces the
    /// attached one, which may be the source's `.retired-<operation>` name. `diagnostic` is a
    /// forward's, classified as for any loss. Adoption shows the failed restart's notice; a
    /// recovery that stops shows its way back.
    pub(super) fn resume_restart_recovery(&mut self, diagnostic: &str, now: Instant) {
        self.lost.borrow_mut().take();
        self.release_attachment();
        self.reset_pointer_state();
        // Late wakes from a released reader now name a retired id, which matches nothing.
        self.connection_id = self.next_connection_id;
        self.next_connection_id += 1;
        if let Some(failed) = &self.restart_recovery {
            self.args.session_name = Some(failed.session.clone());
        }
        self.renamed_from = None;
        self.switch_notice = None;
        self.capture_pending = None;
        self.begin_reconnecting(diagnostic, now);
    }

    /// The reconnect after a failed restart failed or timed out: show the way back instead
    /// of leaving a window that silently drops input.
    pub(super) fn restart_reconnect_failed(&mut self, failed: FailedRestart, error: anyhow::Error) {
        log::error!(
            "the native window could not reconnect to {} after a failed restart: {error:#}",
            failed.session
        );
        if self.sender.is_some() && self.prepared.is_some() {
            // A remote reconnect staged beside its source (#260) releases that forward
            // gracefully, as before an exec.
            self.detach_for_exec(Instant::now() + FORWARD_RELEASE_LIMIT);
            if self.exit_requested {
                return;
            }
        }
        self.startup_error = Some(failed.reconnect_failed_text(&error, self.paths.log_file()));
        self.error_title = "Yinz: update failed".to_owned();
        self.error_screen = ErrorScreen::ConnectionLost;
        self.error = Some(error.context("reconnect after a failed native restart"));
        self.release_error_window_state();
        self.show_error_window();
    }

    // The scoped worker borrows only launch state. A signal must close all forwards before
    // joining it, even when the record or the publisher is still waiting for its peer.
    fn launch_step<T: Send>(&mut self, task: impl FnOnce() -> Result<T> + Send) -> Result<T> {
        std::thread::scope(|scope| {
            let (send, done) = mpsc::channel();
            let worker = std::thread::Builder::new()
                .name("native-restart-launch".into())
                .spawn_scoped(scope, move || {
                    let _ = send.send(task());
                })
                .context("start native restart launch step")?;
            let result = loop {
                self.stop_if_cancelled();
                match done.recv_timeout(DEPARTURE_POLL) {
                    Ok(result) => break result,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break Err(anyhow!("native launch worker stopped"))
                    },
                }
            };
            worker
                .join()
                .map_err(|_| anyhow!("native launch worker panicked"))?;
            result
        })
    }

    fn launch(
        &mut self,
        token: String,
        operation: &str,
        original: ClientId,
        grant: NativeGrant,
    ) -> Result<()> {
        let deadline = Instant::now() + LAUNCH_LIMIT;
        let held = self.restart.as_ref().filter(|restart| {
            restart.request.connection == self.connection_id
                && matches!(restart.stage, Stage::Held { .. })
        });
        let Some(held) = held else {
            return self.send_update_reply(
                token,
                Err("no prepared native restart is waiting for a launch".into()),
            );
        };
        let request = &held.request;
        let matches = request.operation == operation
            && request.original == original
            && grant.revision == NATIVE_RESUME_REVISION
            && uuid::Uuid::parse_str(&grant.operation).ok() == Some(request.id)
            && grant.source_client == original
            && grant.claim.generation > 0
            && !grant.claim.attempt.is_nil();
        if !matches {
            return self.send_update_reply(
                token,
                Err("the native launch does not match the prepared restart".into()),
            );
        }
        let Some(Restart {
            request,
            stage: Stage::Held { mut prepared, .. },
        }) = self.restart.take()
        else {
            bail!("the prepared native restart disappeared");
        };
        if self.stop_if_cancelled() {
            self.keep_record(Some(prepared.record));
            return Ok(());
        }
        let authorized = self.launch_step(|| {
            prepared
                .record
                .authorize(Direction::Forward, &grant.claim)
                .and_then(|ticket| {
                    prepared
                        .record
                        .wait_unclaimed(deadline.min(Instant::now() + UNCLAIMED_LIMIT))?;
                    anyhow::ensure!(
                        Instant::now() < deadline,
                        "the native launch exceeded its time limit"
                    );
                    Ok(ticket)
                })
        });
        if self.stop_if_cancelled() {
            self.keep_record(Some(prepared.record));
            return Ok(());
        }
        let ticket = match authorized {
            Ok(ticket) => ticket,
            Err(error) => {
                self.fail_restart(Request { token, ..request }, error, Some(prepared), false);
                return Ok(());
            },
        };
        let restarting = self.send_update_reply(token, Ok(ClientReply::Restarting));
        if self.stop_if_cancelled() {
            self.keep_record(Some(prepared.record));
            return Ok(());
        }
        if let Err(error) = restarting {
            self.fail_restart(request, error, Some(prepared), true);
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        let released = match (&prepared.lease.control, &prepared.lease.prepared) {
            (Some(control), Some(_)) => {
                let path = prepared.record.path();
                match self.launch_step(|| control.release_for_exec(&path, original, deadline)) {
                    Err(_) if self.stop_if_cancelled() => {
                        self.keep_record(Some(prepared.record));
                        return Ok(());
                    },
                    Ok(()) => true,
                    Err(error) => {
                        self.fail_restart(request, error, Some(prepared), true);
                        return Ok(());
                    },
                }
            },
            _ => false,
        };
        if !self.stop_if_cancelled() {
            self.evict_bookmarks(|_| true, Instant::now() + DETACH_WRITE_LIMIT, 0);
        }
        if !self.stop_if_cancelled() {
            self.requests.detach();
            self.retire_updates(self.connection_id);
            let done = self.start_departure(detach_limit(Instant::now(), deadline));
            if let Some(pending) = self.pending_switch.take() {
                self.tear_down_switch(pending);
            }
            self.wait_departure(done);
            self.teardowns.join();
        }
        if self.stop_if_cancelled() {
            #[cfg(target_os = "linux")]
            if released {
                self.reclaim_lease(&prepared, &ticket);
            }
            self.keep_record(Some(prepared.record));
            return Ok(());
        }
        mark_close_on_exec()
            .context("close inherited descriptors on exec")
            .non_fatal();
        if self.stop_if_cancelled() {
            #[cfg(target_os = "linux")]
            if released {
                self.reclaim_lease(&prepared, &ticket);
            }
            self.keep_record(Some(prepared.record));
            return Ok(());
        }
        let error = (self.exec)(&prepared.record, &prepared.forward, &ticket, &grant);
        self.stop_if_cancelled();
        log::error!("native restart exec failed: {error:#}");
        #[cfg(feature = "attachment-test-support")]
        self.restart_failures.push(format!("{error:#}"));
        #[cfg(target_os = "linux")]
        if released {
            self.reclaim_lease(&prepared, &ticket);
        }
        let Prepared { record, lease, .. } = prepared;
        drop(lease);
        if retryable(&error) {
            self.keep_record(Some(record));
        } else {
            discard_record(record);
        }
        if !self.stop_if_cancelled() {
            self.reconnect_after_restart(
                request.target,
                request.original,
                refusal_text(&error),
                None,
            );
        }
        Ok(())
    }

    /// Detach before exec: the source session hears ClientExited before the image is replaced.
    /// A remote window then ends its forward (#260), whose ssh or tunnel helper is this process's
    /// child and would otherwise outlive the exec. A failed restart's reconnect releases a source
    /// it staged beside the same way. It first waits, within [`FORWARD_RELEASE_LIMIT`], for
    /// the session to close the detached attachment, so the forward has carried the `Restarting`
    /// reply and the detach: ending it with them unsent would leave the coordinator's launch
    /// request unanswered until the server's request window ends. The successor prepares its own.
    fn detach_for_exec(&mut self, deadline: Instant) {
        self.requests.detach();
        self.release_source(deadline);
    }

    /// Detach the current attachment and release its forward gracefully, as
    /// [`Self::detach_for_exec`] describes, without touching the session requests: an
    /// adoption calls this after installing its destination's interrupt. Without a forward,
    /// the attachment is dropped, which detaches it.
    pub(super) fn release_source(&mut self, deadline: Instant) {
        let done = self.start_departure(deadline);
        self.wait_departure(done);
    }

    fn start_departure(&mut self, deadline: Instant) -> Option<mpsc::Receiver<()>> {
        let limit = deadline.min(Instant::now() + FORWARD_RELEASE_LIMIT);
        let source = self.detach_source(limit)?;
        Some(self.teardowns.release_departing(
            source,
            limit,
            self.requests.shutdown.clone(),
            self.attachment.clone(),
            #[cfg(test)]
            self.recovery_observer.clone(),
        ))
    }

    fn wait_departure(&mut self, done: Option<mpsc::Receiver<()>>) {
        if let Some(done) = done {
            while !self.switch_cancelled() {
                match done.recv_timeout(DEPARTURE_POLL) {
                    Ok(()) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        log::warn!("native departure worker stopped without reporting completion");
                        break;
                    },
                    Err(mpsc::RecvTimeoutError::Timeout) => {},
                }
            }
        }
        self.stop_if_cancelled();
    }

    /// Write the detach on the current attachment, by `limit` and within [`DETACH_WRITE_LIMIT`], and
    /// take the attachment out of the window. Its forward still has to carry what was written, so
    /// the caller releases both. Without a forward the attachment is dropped, which detaches it.
    pub(super) fn detach_source(&mut self, limit: Instant) -> Option<Departing> {
        if matches!(self.endpoint, session::Endpoint::Forwarded(_)) {
            self.bookmark_checks.invalidate_remote();
        }
        let messages = self.messages.take();
        let sender = self.sender.take();
        let forward = self.prepared.take()?;
        let sender = sender.map(AttachedSender::into_inner);
        let detached = sender.as_ref().is_some_and(|sender| {
            let by = limit.min(Instant::now() + DETACH_WRITE_LIMIT);
            session::send(sender, ClientToServerMsg::ClientExited, Some(by))
                .context("detach the native client from its source")
                .to_log()
                .is_ok()
        });
        Some(Departing {
            sender,
            messages,
            detached,
            forward,
            #[cfg(test)]
            peer_wait: OBSERVE_CLOSE.take(),
        })
    }

    /// After a failed exec: claim the released publisher back for the attempt this window
    /// authorized, activate it and end the lease, so later copies reach it. No copy is held
    /// here: a copy held since preparation refuses the release (`NewerWrite`), and the release,
    /// exec and this reclaim run in one turn of the window thread.
    #[cfg(target_os = "linux")]
    fn reclaim_lease(&mut self, prepared: &Prepared, ticket: &AttemptTicket) {
        use crate::input::clipboard_publisher::lease;
        let Some(leased) = &prepared.lease.prepared else {
            return;
        };
        let reclaimed = (|| -> Result<()> {
            let mut clipboard = self
                .clipboard
                .lock()
                .map_err(|_| anyhow!("clipboard lock poisoned"))?;
            let desktop = clipboard
                .desktop_identity()
                .context("the window has no desktop identity")?;
            let handle =
                lease::claim(leased, ticket, &desktop)?.activate(desktop.context.clone())?;
            clipboard.adopt(handle, desktop.context);
            clipboard
                .lease_control()
                .context("the reclaimed publisher has no controller")??
                .close_recovery(Instant::now() + LEASE_STEP)
        })();
        reclaimed
            .context("reclaim the released clipboard publisher")
            .non_fatal();
    }

    /// Closing the window discards a record no launch claimed.
    pub(super) fn discard_native_record(&mut self) {
        if let Some(restart) = self.restart.take() {
            self.abandon_stage(restart.stage, false);
        }
        if let Some(record) = self.native_record.take() {
            discard_record(record);
        }
    }
}

#[cfg(test)]
#[path = "../unit/window_tests/restart.rs"]
mod tests;
