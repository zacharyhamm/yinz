//! What a session's palette asks of the window: an inventory of sessions, and a switch to one of
//! them, which it prepares first and then commits.
//!
//! Inventory belongs to one reader incarnation. The only value shared with
//! the UI is the bounded reply for that request. A retired coordinator never
//! owns the IPC sender and its completion only releases scan capacity.
//!
//! A prepared switch is a [`PendingSwitch`] with a [`Preparation`]. It attaches to a running
//! session, on this machine or over SSH, or restores a saved one of the window's own machine,
//! beside the one on screen, and holds the first frame until a commit. A cancel, a lost source, an error window, the end of the run and the switch's
//! own deadline release it. The session on screen keeps its input, Esc included, and its frames, and
//! learns of a failure only by asking for the status. Its loss takes the palette with it, so the
//! window itself then reports the switch, as it does for any other.
//!
//! A commit makes the prepared session the one on screen, see [`App::commit_switch`]. Until the
//! prepared session has confirmed that it is still there, a failure leaves the current one as it
//! was. The answer goes out on the connection that is then left.
use super::{
    session, App, AttachedSender, Geometry, PendingSwitch, ReaderMessages, ReaderWake, SwitchFrame,
    INVENTORY_WAKE,
};
use anyhow::{anyhow, ensure, Context, Result};
use std::{
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use yinz_client::session_discovery::{self, Discovery};
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_runtime::{errors::prelude::FatalError as _, RuntimePaths};
use yinz_types::{
    data::SessionConnection, envs::EnvironmentVariables, pane_size::Size, session_destination::*,
};

/// How long the answer to a commit may take to write on the connection it leaves. That only blocks
/// if the link has stalled. Below the bound of any other answer, because it counts towards the
/// grace of a signal, see [`App::release_run`].
pub(super) const COMMIT_REPLY_LIMIT: Duration = Duration::from_millis(150);
/// How long a commit waits for a reader whose queue is full to say whether its stream has ended, as
/// long as the terminal client's commit looks for that.
const COMMIT_CHECK_LIMIT: Duration = Duration::from_millis(100);

const LIMIT: usize = 256 * 1024;
const TOO_LARGE: &str = "Session inventory exceeds the 256 KiB native reply limit";
type Outcome = Result<ClientReply, String>;
type Slot = Arc<Mutex<Arc<Outcome>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

struct Budget(usize);
impl Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other(TOO_LARGE))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn bounded(inventory: Inventory) -> Outcome {
    serde_json::to_writer(Budget(LIMIT), &inventory).map_err(|_| TOO_LARGE.to_owned())?;
    Ok(ClientReply::Inventory(inventory))
}

/// The active connection supplies the machine once. Each new search can then
/// publish its known-source reply before the host cache has been read.
pub(super) struct Source {
    pub(super) machine: Arc<Destination>,
    initial: Arc<Outcome>,
}

impl Source {
    pub(super) fn new(machine: Destination) -> Self {
        let initial = Arc::new(loading(&machine));
        Self {
            machine: Arc::new(machine),
            initial,
        }
    }
}

fn loading(machine: &Destination) -> Outcome {
    let mut inventory = Inventory {
        current_machine: Destination::Local,
        current_server_only: false,
        entries: vec![Entry {
            destination: Destination::Local,
            name: None,
            status: LOADING.into(),
            current: false,
            saved: false,
        }],
    };
    if let Destination::Remote(alias) = machine {
        // Measure the fixed fields with empty aliases. Validated SSH aliases
        // contain no JSON escapes, and the UTF-8 bytes occur exactly twice.
        inventory.current_machine = Destination::Remote(String::new());
        inventory.entries.push(Entry {
            destination: Destination::Remote(String::new()),
            ..inventory.entries[0].clone()
        });
        let mut budget = Budget(LIMIT);
        serde_json::to_writer(&mut budget, &inventory).map_err(|_| TOO_LARGE.to_owned())?;
        if alias.len() > budget.0 / 2 {
            return Err(TOO_LARGE.into());
        }
        inventory.entries[1].destination = machine.clone();
    }
    inventory.current_machine = machine.clone();
    Ok(ClientReply::Inventory(inventory))
}

#[derive(Default)]
struct Admissions {
    sealed: bool,
    current: Option<Arc<AtomicBool>>,
    queries: usize,
    #[cfg(test)]
    waiting_for_queries: Option<std::sync::mpsc::Sender<()>>,
    interrupt: Option<Box<dyn FnOnce() -> io::Result<()> + Send>>,
}

#[derive(Default)]
pub(crate) struct Shutdown {
    state: Mutex<Admissions>,
    drained: Condvar,
}

impl Shutdown {
    pub(super) fn install(&self, sender: &super::Sender) -> Result<()> {
        let interrupt = lock(sender)
            .shutdown_handle()
            .context("clone active socket for shutdown")?;
        let mut state = lock(&self.state);
        anyhow::ensure!(!state.sealed, "Window is shutting down");
        state.interrupt = Some(Box::new(interrupt));
        Ok(())
    }

    fn generation(&self) -> Result<Arc<AtomicBool>> {
        let mut state = lock(&self.state);
        anyhow::ensure!(!state.sealed, "Window is shutting down");
        let flag = Arc::new(AtomicBool::new(false));
        state.current = Some(flag.clone());
        Ok(flag)
    }

    fn cancel(&self) {
        if let Some(flag) = lock(&self.state).current.take() {
            flag.store(true, Ordering::Release);
        }
    }

    fn admit(&self, cancelled: &AtomicBool) -> Result<Query<'_>> {
        let mut state = lock(&self.state);
        anyhow::ensure!(
            !state.sealed && !cancelled.load(Ordering::Acquire),
            "Inventory cancelled"
        );
        state.queries += 1;
        Ok(Query(self))
    }

    fn run_ssh<T>(&self, cancelled: &AtomicBool, query: impl FnOnce() -> Result<T>) -> Result<T> {
        let _guard = self.admit(cancelled)?;
        query()
    }

    pub(crate) fn drain(&self, interrupt_source: bool) {
        let mut state = lock(&self.state);
        state.sealed = true;
        if let Some(flag) = state.current.take() {
            flag.store(true, Ordering::Release);
        }
        if interrupt_source && let Some(interrupt) = state.interrupt.take() {
            drop(state);
            if let Err(error) = interrupt() {
                log::debug!("interrupting closing native socket: {error}");
            }
            state = lock(&self.state);
        }
        drop(
            self.drained
                .wait_while(state, |state| {
                    #[cfg(test)]
                    if state.queries != 0
                        && let Some(waiting) = state.waiting_for_queries.take()
                    {
                        waiting.send(()).unwrap();
                    }
                    state.queries != 0
                })
                .unwrap_or_else(|error| error.into_inner()),
        );
    }
}

struct Query<'a>(&'a Shutdown);
impl Drop for Query<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.queries -= 1;
        if state.queries == 0 {
            self.0.drained.notify_all();
        }
    }
}

#[cfg(test)]
type LocalQuery =
    Arc<dyn Fn(&RuntimePaths) -> Result<Vec<yinz_cli::session_picker::PickerRow>> + Send + Sync>;
#[cfg(test)]
type EncoderObserver = Arc<dyn Fn(&Outcome) + Send + Sync>;
#[cfg(test)]
#[derive(Clone, Default)]
pub(in crate::window) struct Hooks {
    pub(in crate::window) encoder: Option<EncoderObserver>,
    pub(in crate::window) local: Option<LocalQuery>,
    pub(in crate::window) before_host: Option<Arc<dyn Fn(usize) -> io::Result<()> + Send + Sync>>,
    /// Replaces [`COMMIT_CHECK_LIMIT`], so a loaded machine cannot outlast it.
    pub(in crate::window) commit_check: Option<Duration>,
}

struct Scan {
    #[cfg(test)]
    hooks: Hooks,
    paths: Arc<RuntimePaths>,
    machine: Arc<Destination>,
    env: Arc<EnvironmentVariables>,
    cancelled: Arc<AtomicBool>,
    snapshot: Slot,
}

impl Scan {
    fn run(&self, shutdown: Arc<Shutdown>) -> Result<()> {
        let paths = self.paths.clone();
        let env = self.env.clone();
        #[cfg(test)]
        let local = self.hooks.local.clone();
        let query = move |host: &str, cancelled: &AtomicBool| {
            if host.is_empty() {
                #[cfg(test)]
                if let Some(local) = &local {
                    return local(&paths);
                }
                return session_discovery::local_rows(&paths);
            }
            shutdown.run_ssh(cancelled, || {
                yinz_client::remote_sessions::discover(host, cancelled, &env)
            })
        };
        #[cfg(test)]
        let discovery = Discovery::inventory_with_start_hook(
            &self.paths,
            &self.machine,
            self.cancelled.clone(),
            query,
            |index| {
                self.hooks
                    .before_host
                    .as_ref()
                    .map_or(Ok(()), |hook| hook(index))
            },
        );
        #[cfg(not(test))]
        let discovery =
            Discovery::inventory_with(&self.paths, &self.machine, self.cancelled.clone(), query);
        let mut discovery = discovery?;
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                break;
            }
            let outcome = bounded(discovery.inventory((*self.machine).clone()));
            *lock(&self.snapshot) = Arc::new(outcome);
            if !discovery.wait_update() {
                break;
            }
        }
        Ok(())
    }
}

/// The request that a [`PendingSwitch`] is staged for, and the first frame it holds once ready.
pub(super) struct Preparation {
    id: String,
    first: Option<Box<SwitchFrame>>,
}

impl Preparation {
    pub(super) fn ready(&self) -> bool {
        self.first.is_some()
    }

    pub(super) fn hold(&mut self, first: Box<SwitchFrame>) {
        self.first = Some(first);
    }
}

#[derive(Default)]
pub(super) struct Requests {
    #[cfg(test)]
    pub(super) hooks: Hooks,
    pub(super) shutdown: Arc<Shutdown>,
    current: Option<(String, Slot)>,
    pending: Option<Scan>,
    // Set only after the coordinator has dropped Discovery and joined its workers.
    retired: Option<Arc<AtomicBool>>,
    /// The request whose preparation failed, and why, until it is cancelled or replaced.
    failed: Option<(String, String)>,
}

impl Requests {
    #[cfg(test)]
    pub(super) fn is_idle(&self) -> bool {
        self.current.is_none() && self.pending.is_none() && self.retired.is_none()
    }

    pub(super) fn detach(&mut self) {
        self.cancel();
        lock(&self.shutdown.state).interrupt.take();
    }

    pub(super) fn cancel(&mut self) {
        self.cancel_search();
        self.failed = None;
    }

    fn cancel_search(&mut self) {
        self.shutdown.cancel();
        self.pending = None;
        self.current = None;
    }

    /// Retire the search or the failure that belongs to the request `id`.
    fn cancel_request(&mut self, id: &str) {
        if self
            .current
            .as_ref()
            .is_some_and(|(current, _)| current == id)
        {
            self.cancel_search();
        }
        self.failed.take_if(|(failed, _)| failed == id);
    }

    pub(super) fn preparation_failed(&mut self, preparation: &Preparation, error: &anyhow::Error) {
        self.failed = Some((preparation.id.clone(), format!("{error:#}")));
    }

    pub(super) fn advance(&mut self, wake: &ReaderWake) {
        if self
            .retired
            .as_ref()
            .is_some_and(|done| !done.load(Ordering::Acquire))
        {
            return;
        }
        self.retired = None;
        let Some(scan) = self.pending.take() else {
            return;
        };
        let done = Arc::new(AtomicBool::new(false));
        let finished = done.clone();
        let shutdown = self.shutdown.clone();
        let wake = wake.clone();
        let snapshot = scan.snapshot.clone();
        let started = std::thread::Builder::new()
            .name("native-session-inventory".into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan.run(shutdown)));
                let error = match result {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(format!("Session discovery failed: {error:#}")),
                    Err(_) => Some("Session discovery worker panicked".into()),
                };
                if let Some(error) = error {
                    *lock(&scan.snapshot) = Arc::new(Err(error));
                }
                drop(scan);
                finished.store(true, Ordering::Release);
                wake(INVENTORY_WAKE);
            });
        match started {
            Ok(_) => self.retired = Some(done),
            Err(error) => {
                *lock(&snapshot) = Arc::new(Err(format!("Start session discovery: {error}")))
            },
        }
    }

    fn inventory(
        &mut self,
        id: String,
        source: &Source,
        paths: &Arc<RuntimePaths>,
        env: &Arc<EnvironmentVariables>,
        wake: &ReaderWake,
    ) -> Outcome {
        if let Some((current, slot)) = &self.current
            && *current == id
        {
            let snapshot = lock(slot).clone();
            return snapshot.as_ref().clone();
        }
        self.cancel_search();
        let cancelled = self
            .shutdown
            .generation()
            .map_err(|error| error.to_string())?;
        let initial = source.initial.clone();
        let snapshot = Arc::new(Mutex::new(initial.clone()));
        self.current = Some((id, snapshot.clone()));
        self.pending = Some(Scan {
            #[cfg(test)]
            hooks: self.hooks.clone(),
            paths: paths.clone(),
            machine: source.machine.clone(),
            env: env.clone(),
            cancelled,
            snapshot: snapshot.clone(),
        });
        self.advance(wake);
        initial.as_ref().clone()
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        self.shutdown.drain(false);
    }
}

impl App {
    /// Carry out a session request and answer it on the connection it came over.
    pub(super) fn handle_session_request(&mut self, request: Request) -> Result<()> {
        let Request { token, request } = request;
        let Some(outcome) = self.answer_session_request(request, &token)? else {
            return Ok(());
        };
        if token.is_empty() || self.lost.borrow().is_some() {
            return Ok(());
        }
        #[cfg(test)]
        if let Some(observe) = &self.requests.hooks.encoder {
            observe(&outcome);
        }
        let sender = &self
            .sender
            .as_ref()
            .context("missing session reply sender")?
            .0;
        let reply = ClientToServerMsg::SessionReply(Reply {
            token,
            result: outcome,
        });
        match session::send_reply(sender, reply, self.write_timeout) {
            Ok(()) => Ok(()),
            Err(error) => self.write_failed(error),
        }
    }

    /// The answer to `request`, or `None` for a commit that has moved the window to another
    /// session: it answers `token` itself, on the connection that it leaves.
    fn answer_session_request(
        &mut self,
        request: ClientRequest,
        token: &str,
    ) -> Result<Option<Outcome>> {
        Ok(Some(match request {
            ClientRequest::Inventory(id) => self.requests.inventory(
                id,
                &self.inventory_source,
                &self.paths,
                &self.inventory_env,
                &self.wake_reader,
            ),
            ClientRequest::CancelAll => {
                self.release_preparation(None);
                self.requests.cancel();
                Ok(ClientReply::Complete)
            },
            ClientRequest::Switch(SwitchRequest::Cancel(id)) => {
                self.release_preparation(Some(&id));
                self.requests.cancel_request(&id);
                Ok(ClientReply::Complete)
            },
            ClientRequest::Switch(SwitchRequest::Prepare { id, target }) => self
                .prepare_switch(id, target)
                .map(|()| ClientReply::Pending)
                .map_err(|error| format!("{error:#}")),
            ClientRequest::Switch(SwitchRequest::Status(id)) => self.preparation_status(&id),
            ClientRequest::Switch(SwitchRequest::Commit(id)) => {
                match self.commit_switch(&id, token)? {
                    Some(refusal) => Err(refusal),
                    None => return Ok(None),
                }
            },
        }))
    }

    /// Stage a switch to the session `target` for the request `id`. It only attaches to a running
    /// session. A saved one is restored on the window's own machine, as by a `SwitchSession`. The
    /// window does not leave that to the server with a refusal: the palette of a server up to
    /// v0.1.2 asks for the server's switch only from its list of saved sessions, and shows the
    /// refusal in the list of all sessions.
    fn prepare_switch(&mut self, id: String, target: SwitchTarget) -> Result<()> {
        ensure!(
            self.pending_switch.is_none(),
            "A session switch is already pending"
        );
        yinz_client::remote_sessions::validate_name(&target.name)?;
        let saved = target.saved;
        ensure!(
            !saved || target.destination == Destination::CurrentServer,
            "Only a saved session of the current server can be restored"
        );
        let current = self.endpoint.machine();
        let machine = match target.destination {
            Destination::CurrentServer => current.clone(),
            Destination::Local => Destination::Local,
            Destination::Remote(host) => {
                ensure!(
                    session_discovery::remembered_hosts(&self.paths, &current).contains(&host),
                    "SSH host {host:?} is not remembered by this window"
                );
                Destination::Remote(host)
            },
        };
        ensure!(
            machine != Destination::CurrentServer,
            "This window does not know the SSH host of its session, so it cannot connect to that \
             host again"
        );
        ensure!(
            machine != current || self.args.session_name.as_ref() != Some(&target.name),
            "Already attached to this session"
        );
        let connection = self.next_connection_id;
        self.next_connection_id += 1;
        let name = target.name;
        let session = SessionConnection {
            name: Some(name.as_str().into()),
            ..Default::default()
        };
        let mut pending = match machine {
            Destination::Remote(host) if saved => {
                PendingSwitch::stage_on_host(self, connection, host, session)
            },
            Destination::Remote(host) => PendingSwitch::stage_remote(self, connection, host, name),
            _ if saved => PendingSwitch::stage(self, connection, session, name),
            _ => PendingSwitch::stage_running(self, connection, session),
        }?;
        pending.prepare = Some(Preparation { id, first: None });
        self.requests.failed = None;
        // As for a switch the server requests. An earlier notice would take the next Esc from
        // the session.
        self.capture_pending = None;
        self.dismiss_switch_notice();
        self.pending_switch = Some(pending);
        Ok(())
    }

    /// Make the session prepared for the request `id` the one on screen. `None` once it is, and
    /// otherwise why it is not. A refusal leaves the current session as it was, and releases the
    /// preparation unless that is only not ready yet.
    ///
    /// The destination is confirmed first, because nothing after that can keep the window where it
    /// is. Then the answer goes out on the current connection, before the adoption detaches it, so
    /// the session that asked reads the two in that order.
    fn commit_switch(&mut self, id: &str, token: &str) -> Result<Option<String>> {
        let now = Instant::now();
        let requested = self
            .pending_switch
            .as_ref()
            .and_then(|pending| pending.prepare.as_ref())
            .is_some_and(|preparation| preparation.id == id);
        if requested {
            self.expire_pending(now);
        }
        match self.preparation_status(id) {
            Ok(ClientReply::Ready) => {},
            Ok(_) => return Ok(Some("The session is not ready yet".into())),
            Err(reason) => return Ok(Some(reason)),
        }
        let geometry = match self.confirm_prepared() {
            Ok(geometry) => geometry,
            Err(error) => {
                let reason = format!("{error:#}");
                self.pending_failed(error, now);
                return Ok(Some(reason));
            },
        };
        let mut pending = self
            .pending_switch
            .take()
            .context("finish the prepared switch")?;
        let mut first = pending
            .prepare
            .take()
            .and_then(|preparation| preparation.first)
            .context("the prepared switch has no first frame")?;
        // The window may have been resized or zoomed while it held the frame. The frame keeps its
        // own grid until the session, which knows the current one now, draws again.
        let cell = self.cache.metrics();
        first.state.set_cell_size(cell.width, cell.height);
        let held = first.state.size();
        let grid = Size {
            rows: held.rows,
            cols: held.cols,
        };
        self.answer_commit(token);
        self.adopt_pending(pending, *first, geometry, grid, now)?;
        // The wakes of what the session sent since its first frame ended while it was held.
        let queued = self.messages.as_ref().map_or(0, ReaderMessages::queued);
        for _ in 0..queued {
            (self.wake_reader)(self.connection_id);
        }
        Ok(None)
    }

    /// Check that the prepared session is still connected, and tell it that the window shows its
    /// first frame, at the grid it has now. From then on a signal interrupts this connection.
    /// Returns the geometry it was told.
    fn confirm_prepared(&self) -> Result<Option<Geometry>> {
        let geometry = self.live_geometry()?.or(self.last_measured_geometry);
        let pending = self
            .pending_switch
            .as_ref()
            .context("confirm the prepared switch")?;
        let first = pending
            .prepare
            .as_ref()
            .and_then(|preparation| preparation.first.as_ref())
            .context("the prepared switch has no first frame")?;
        let wait = COMMIT_CHECK_LIMIT;
        #[cfg(test)]
        let wait = self.requests.hooks.commit_check.unwrap_or(wait);
        match pending.messages.ended(wait) {
            Some(error) => Err(error),
            None => pending
                .report_ready(geometry, self.focused, first.applied.seq)
                .and_then(|sender| self.requests.shutdown.install(sender)),
        }
        .with_context(|| format!("the window cannot switch to {}", pending.label()))?;
        Ok(geometry)
    }

    /// Answer the commit on the connection it leaves. If that fails, or a write there failed
    /// before, the switch still stands: its destination has been told, and the server ends the
    /// request with the connection. A message may be half written then, so the connection is closed
    /// without a detach.
    fn answer_commit(&mut self, token: &str) {
        let written = match &*self.lost.borrow() {
            Some(error) => Err(anyhow!("an earlier write failed: {error:#}")),
            None => self.write_complete(token),
        };
        let Err(error) = written else {
            return;
        };
        log::warn!("could not answer a session switch on the connection it leaves: {error:#}");
        if let Some(sender) = self.sender.take().map(AttachedSender::into_inner)
            && let Ok(sender) = sender.lock()
        {
            sender
                .shutdown()
                .context("close the connection that a switch leaves")
                .non_fatal();
        }
    }

    fn write_complete(&self, token: &str) -> Result<()> {
        let Some(sender) = self.sender.as_ref().filter(|_| !token.is_empty()) else {
            return Ok(());
        };
        let outcome = Ok(ClientReply::Complete);
        #[cfg(test)]
        if let Some(observe) = &self.requests.hooks.encoder {
            observe(&outcome);
        }
        let reply = ClientToServerMsg::SessionReply(Reply {
            token: token.to_owned(),
            result: outcome,
        });
        session::send(&sender.0, reply, Some(Instant::now() + COMMIT_REPLY_LIMIT))
    }

    fn preparation_status(&self, id: &str) -> Outcome {
        if let Some(preparation) = self
            .pending_switch
            .as_ref()
            .and_then(|pending| pending.prepare.as_ref())
            .filter(|preparation| preparation.id == id)
        {
            return Ok(if preparation.ready() {
                ClientReply::Ready
            } else {
                ClientReply::Pending
            });
        }
        Err(match &self.requests.failed {
            Some((failed, reason)) if failed == id => reason.clone(),
            _ => "Session switch is no longer pending".into(),
        })
    }

    /// Release the switch prepared for the request `id`, or for any request. A switch that the
    /// server requested and a recovery attempt stay: a palette cancels everything as it closes,
    /// right after it had the server switch.
    fn release_preparation(&mut self, id: Option<&str>) {
        let prepared = self.pending_switch.take_if(|pending| {
            pending
                .prepare
                .as_ref()
                .is_some_and(|preparation| id.is_none_or(|id| preparation.id == id))
        });
        if let Some(pending) = prepared {
            self.retire_updates(pending.id);
        }
    }
}

#[cfg(test)]
#[path = "../unit/inventory_admission.rs"]
mod admission_tests;
