//! What a session's palette asks of the window: an inventory of sessions, and a switch to one of
//! them, which it prepares first and then commits.
//!
//! Inventory belongs to one reader incarnation. The only value shared with
//! the UI is the bounded reply for that request. A retired coordinator never
//! owns the IPC sender and its completion only releases scan capacity.
//!
//! A prepared switch is a [`PendingSwitch`] with a [`Preparation`]. It attaches to a running
//! session, on this machine or over SSH, or restores a saved one of the window's own machine,
//! beside the one on screen. A fresh attachment holds its first frame until commit, while a live
//! bookmark keeps processing background messages and can take over if the source is lost.
//! A cancel, a lost source, an error window, the end of the run and the switch's own deadline
//! release the preparation. The session on screen
//! keeps its input, Esc included, and its frames, and learns of a failure only by asking for status.
//! If it reconnects, the window reports the dropped switch.
//!
//! A commit makes the prepared session the one on screen, see [`App::commit_switch`]. Until the
//! prepared session has confirmed that it is still there, a failure leaves the current one as it
//! was. The answer goes out on the connection that is then left.
mod listing;

use super::swipe::EnterFrom;
use super::{
    bookmarks::{self, Parked},
    session, App, AttachedSender, Geometry, PendingSwitch, ReaderMessages, ReaderWake, SwitchFrame,
    INVENTORY_WAKE,
};
use anyhow::{anyhow, ensure, Context, Result};
use std::{
    collections::HashSet,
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
pub(super) const COMMIT_CHECK_LIMIT: Duration = Duration::from_millis(100);

const LIMIT: usize = 256 * 1024;
const TOO_LARGE: &str = "Session inventory exceeds the 256 KiB native reply limit";
pub(super) type Outcome = Result<ClientReply, String>;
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

fn bounded(mut inventory: Inventory) -> Outcome {
    if !inventory.bookmarks.is_empty() {
        if serde_json::to_writer(Budget(LIMIT), &inventory).is_ok() {
            return Ok(ClientReply::Inventory(inventory));
        }
        inventory.bookmarks.clear();
    }
    checked_inventory(inventory)
}

fn checked_inventory(inventory: Inventory) -> Outcome {
    serde_json::to_writer(Budget(LIMIT), &inventory).map_err(|_| TOO_LARGE.to_owned())?;
    Ok(ClientReply::Inventory(inventory))
}

/// Keep the last visible availability for each session. The shared slots may
/// still change while the manager is open in a background attachment.
pub(super) struct ParkedManager(Vec<Entry>);

impl ParkedManager {
    pub(super) fn new(mut entries: Vec<Entry>) -> Self {
        if serde_json::to_writer(Budget(LIMIT), &entries).is_err() {
            entries.clear();
        }
        Self(entries)
    }

    pub(super) fn poll(
        &self,
        machine: Destination,
        name: &str,
        bookmarks: Vec<Bookmark>,
    ) -> Outcome {
        let entries = bookmarks
            .iter()
            .map(|b| {
                let current = b.destination == machine && b.name == name;
                let status = if current {
                    "Current"
                } else {
                    self.0
                        .iter()
                        .find(|e| {
                            !e.current
                                && e.destination == b.destination
                                && e.name.as_ref() == Some(&b.name)
                        })
                        .map_or("Offline", |e| e.status.as_str())
                };
                Entry {
                    destination: b.destination.clone(),
                    name: Some(b.name.clone()),
                    status: status.into(),
                    current,
                    saved: status == "Saved",
                }
            })
            .collect();
        checked_inventory(Inventory {
            current_machine: machine,
            entries,
            bookmarks,
            current_server_only: false,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
        })
    }
}

pub(super) fn with_bookmarks(outcome: Outcome, bookmarks: Result<Vec<Bookmark>>) -> Outcome {
    let Ok(bookmarks) =
        bookmarks.inspect_err(|error| log::warn!("loading session bookmarks: {error:#}"))
    else {
        return outcome;
    };
    let Ok(ClientReply::Inventory(mut inventory)) = outcome else {
        return outcome;
    };
    // The host supplies its own saved and running rows. Other hosts only expose discovered names.
    inventory.bookmarks = bookmarks
        .into_iter()
        .filter(|b| {
            b.destination == inventory.current_machine
                || inventory.entries.iter().any(|entry| {
                    entry.destination == b.destination && entry.name.as_ref() == Some(&b.name)
                })
        })
        .collect();
    if inventory.bookmarks.is_empty() {
        return Ok(ClientReply::Inventory(inventory));
    }
    bounded(inventory)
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

pub(super) fn loading(machine: &Destination) -> Outcome {
    let mut inventory = Inventory {
        current_machine: Destination::Local,
        bookmarks: Vec::new(),
        current_server_only: false,
        supports_remote_session_listing: false,
        supports_reserved_local_bookmark: false,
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
    listing: Option<Arc<AtomicBool>>,
    queries: usize,
    #[cfg(test)]
    waiting_for_queries: Option<std::sync::mpsc::Sender<()>>,
    interrupt: Option<Box<dyn FnOnce() -> io::Result<()> + Send>>,
    temporary: Option<Box<dyn FnOnce() -> io::Result<()> + Send>>,
}

#[derive(Default)]
pub(crate) struct Shutdown {
    state: Mutex<Admissions>,
    drained: Condvar,
    /// Bookmark checks belong to the window, across picker and attachment changes.
    pub(super) checks_cancelled: AtomicBool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Confirmation {
    Opening,
    Requested,
    Fallback,
}

pub(super) struct SwitchInterrupt(Arc<Shutdown>);

impl SwitchInterrupt {
    fn promote(&self, live_deadline: Option<Instant>) -> Result<()> {
        let mut state = lock(&self.0.state);
        ensure!(
            !state.sealed && state.temporary.is_some(),
            "Window is shutting down"
        );
        ensure!(
            live_deadline.is_none_or(|end| Instant::now() < end),
            "bookmarked session is too busy to resume"
        );
        let Admissions {
            interrupt,
            temporary,
            ..
        } = &mut *state;
        std::mem::swap(interrupt, temporary);
        Ok(())
    }
}

impl Drop for SwitchInterrupt {
    fn drop(&mut self) {
        lock(&self.0.state).temporary.take();
    }
}

impl Shutdown {
    pub(super) fn sealed(&self) -> bool {
        lock(&self.state).sealed
    }

    pub(super) fn stage(self: &Arc<Self>, sender: &super::Sender) -> Result<SwitchInterrupt> {
        let interrupt = lock(sender)
            .shutdown_handle()
            .context("clone active socket for shutdown")?;
        let mut state = lock(&self.state);
        ensure!(!state.sealed, "Window is shutting down");
        ensure!(
            state.temporary.is_none(),
            "A destination write is already in progress"
        );
        state.temporary = Some(Box::new(interrupt));
        Ok(SwitchInterrupt(self.clone()))
    }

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
            self.drained.notify_all();
        }
    }

    fn admit(&self, cancelled: &AtomicBool, limit: usize) -> Result<Query<'_>> {
        let mut state = self
            .drained
            .wait_while(lock(&self.state), |state| {
                !state.sealed && !cancelled.load(Ordering::Acquire) && state.queries >= limit
            })
            .unwrap_or_else(|error| error.into_inner());
        anyhow::ensure!(
            !state.sealed && !cancelled.load(Ordering::Acquire),
            "Inventory cancelled"
        );
        state.queries += 1;
        Ok(Query(self))
    }

    pub(super) fn run_ssh<T>(
        &self,
        cancelled: &AtomicBool,
        query: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let _guard = self.admit(cancelled, session_discovery::MAX_CONCURRENT_HOSTS)?;
        query()
    }

    pub(super) fn run_bookmark_ssh<T>(&self, query: impl FnOnce() -> Result<T>) -> Result<T> {
        // Leave the last slot for interactive discovery, even during a full scan.
        let _guard = self.admit(
            &self.checks_cancelled,
            session_discovery::MAX_CONCURRENT_HOSTS - 1,
        )?;
        query()
    }

    pub(crate) fn drain(&self, interrupt_source: bool) {
        let mut state = lock(&self.state);
        state.sealed = true;
        self.checks_cancelled.store(true, Ordering::Release);
        self.drained.notify_all();
        if let Some(flag) = state.listing.take() {
            flag.store(true, Ordering::Release);
        }
        if let Some(flag) = state.current.take() {
            flag.store(true, Ordering::Release);
        }
        if interrupt_source {
            let interrupts = [state.interrupt.take(), state.temporary.take()];
            drop(state);
            for interrupt in interrupts.into_iter().flatten() {
                if let Err(error) = interrupt() {
                    log::debug!("interrupting closing native socket: {error}");
                }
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
        self.0.drained.notify_all();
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
    /// How often the window asked for attention, which a window without a surface cannot do.
    pub(in crate::window) attention: usize,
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
    pub(super) first: Option<Box<SwitchFrame>>,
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
    listing: Option<listing::Listing>,
    current: Option<(String, Slot)>,
    // Discovery publishes one complete reply per machine, then keeps those rows
    // in every subsequent snapshot of the same request.
    observed: HashSet<Destination>,
    pending: Option<Scan>,
    // Set only after the coordinator has dropped Discovery and joined its workers.
    retired: Option<Arc<AtomicBool>>,
    /// The request whose preparation failed, and why, until it is cancelled or replaced.
    failed: Option<(String, String)>,
}

impl Requests {
    #[cfg(all(test, unix, feature = "attachment-test-support"))]
    pub(super) fn is_idle(&self) -> bool {
        self.listing.is_none()
            && self.current.is_none()
            && self.pending.is_none()
            && self.retired.is_none()
    }

    pub(super) fn detach(&mut self) {
        self.cancel();
        lock(&self.shutdown.state).interrupt.take();
    }

    pub(super) fn cancel(&mut self) {
        self.cancel_listing();
        self.cancel_search();
        self.failed = None;
    }

    fn cancel_search(&mut self) {
        self.shutdown.cancel();
        self.pending = None;
        self.current = None;
        self.observed.clear();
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
        if self
            .listing
            .as_ref()
            .is_some_and(|listing| listing.id == id)
        {
            self.cancel_listing();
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

    pub(super) fn parked_inventory(&self) -> Option<(String, Arc<Outcome>)> {
        let (id, slot) = self.current.as_ref()?;
        Some((id.clone(), lock(slot).clone()))
    }

    fn observe_inventory(&mut self, inventory: &Inventory, checks: &mut bookmarks::Checks) {
        checks.observe_running(|bookmark| {
            !self.observed.contains(&bookmark.destination)
                && inventory.entries.iter().any(|entry| {
                    entry.destination == bookmark.destination
                        && entry.name.as_ref() == Some(&bookmark.name)
                })
        });
        for entry in &inventory.entries {
            if entry.name.is_some() && !self.observed.contains(&entry.destination) {
                self.observed.insert(entry.destination.clone());
            }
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
            snapshot,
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
        let listing = matches!(
            request,
            ClientRequest::Switch(SwitchRequest::ListRemote { .. })
        );
        let prompting = self.requests.prompting();
        let Some(outcome) = self.answer_session_request(request, &token)? else {
            return Ok(());
        };
        if listing || prompting != self.requests.prompting() {
            self.pacer.schedule();
        }
        if self.stop_if_cancelled() || token.is_empty() || self.lost.borrow().is_some() {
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
            ClientRequest::Inventory(id) => {
                if self
                    .requests
                    .current
                    .as_ref()
                    .is_none_or(|(current, _)| *current != id)
                {
                    self.request_bookmark_check();
                }
                let snapshot = self.requests.inventory(
                    id,
                    &self.inventory_source,
                    &self.paths,
                    &self.inventory_env,
                    &self.wake_reader,
                );
                if let Ok(ClientReply::Inventory(inventory)) = &snapshot {
                    self.requests
                        .observe_inventory(inventory, &mut self.bookmark_checks);
                }
                with_bookmarks(snapshot, self.load_bookmarks())
            },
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
                .map_err(|error| format!("{error:#}")),
            ClientRequest::Switch(SwitchRequest::ListRemote { id, host }) => {
                if token.is_empty()
                    || !session::interactive(&self.args)
                    || !self.pane_ready()
                    || self.awaiting_transition()
                {
                    Err("This window cannot list remote sessions right now".into())
                } else {
                    self.requests.list_remote(id, host)
                }
            },
            ClientRequest::Switch(SwitchRequest::NewRemote { id, host, name }) => self
                .prepare_new_remote(id, host, name)
                .map_err(|error| format!("{error:#}")),
            ClientRequest::Switch(
                operation @ (SwitchRequest::ListBookmarks | SwitchRequest::ManageBookmarks { .. }),
            ) => self
                .load_bookmarks()
                .map_err(|error| format!("{error:#}"))
                .and_then(|bookmarks| {
                    let inventory = Inventory {
                        current_machine: self.endpoint.machine(),
                        entries: if let SwitchRequest::ManageBookmarks { refresh } = operation {
                            if refresh || self.bookmark_checks.needs_refresh(&bookmarks) {
                                self.request_bookmark_check();
                            }
                            self.bookmark_entries(&bookmarks)
                        } else {
                            Vec::new()
                        },
                        bookmarks,
                        current_server_only: false,
                        supports_remote_session_listing: false,
                        supports_reserved_local_bookmark: false,
                    };
                    checked_inventory(inventory)
                }),
            ClientRequest::Switch(
                operation @ (SwitchRequest::RemoveBookmark(_)
                | SwitchRequest::AssignBookmark { .. }
                | SwitchRequest::MoveBookmark { .. }),
            ) => self
                .edit_bookmark(operation)
                .map(|()| ClientReply::Complete)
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

    fn check_preparation(&self) -> Result<()> {
        ensure!(
            self.pending_switch.is_none(),
            "A session switch is already pending"
        );
        ensure!(
            !self.awaiting_transition(),
            "{}",
            bookmarks::RESTART_PENDING
        );
        Ok(())
    }

    fn prepare_new_remote(
        &mut self,
        id: String,
        host: String,
        name: Option<String>,
    ) -> Result<ClientReply> {
        self.check_preparation()?;
        session_discovery::check_remote(&self.paths, &self.endpoint.machine(), &host)?;
        if let Some(name) = &name {
            yinz_client::remote_sessions::validate_name(name)?;
        }
        let connection = self.next_connection_id;
        self.next_connection_id += 1;
        let pending = PendingSwitch::stage_new_remote(self, connection, host, name)?;
        Ok(self.hold_preparation(id, pending, None))
    }

    /// Stage a switch to the session `target` for the request `id`. It only attaches to a running
    /// session. A saved one is restored on the window's own machine, as by a `SwitchSession`. The
    /// window does not leave that to the server with a refusal: the palette of a server up to
    /// v0.1.2 asks for the server's switch only from its list of saved sessions, and shows the
    /// refusal in the list of all sessions.
    fn prepare_switch(&mut self, id: String, target: SwitchTarget) -> Result<ClientReply> {
        self.check_preparation()?;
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
                if !self.requests.listed(&host, &target.name) {
                    session_discovery::check_remote(&self.paths, &current, &host)?;
                }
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
        let (pending, first) =
            if !saved && let Some(parked) = self.take_parked(&machine, &target.name) {
                (parked.pending, Some(parked.frame))
            } else {
                {
                    let marked = !saved && self.bookmarked(&machine, &target.name);
                    let mut pending = self.open_destination(machine, target.name, saved)?;
                    pending.bookmark = marked;
                    (pending, None)
                }
            };
        Ok(self.hold_preparation(id, pending, first))
    }

    fn hold_preparation(
        &mut self,
        id: String,
        mut pending: PendingSwitch,
        first: Option<Box<SwitchFrame>>,
    ) -> ClientReply {
        let status = if first.is_some() {
            ClientReply::Ready
        } else {
            ClientReply::Pending
        };
        pending.prepare = Some(Preparation { id, first });
        self.requests.failed = None;
        // As for a switch the server requests. An earlier notice would take the next Esc from
        // the session.
        self.capture_pending = None;
        self.dismiss_switch_notice();
        self.pending_switch = Some(pending);
        status
    }

    fn open_destination(
        &mut self,
        machine: Destination,
        name: String,
        allow_start: bool,
    ) -> Result<PendingSwitch> {
        let connection = self.next_connection_id;
        self.next_connection_id += 1;
        let session = SessionConnection {
            name: Some(name.as_str().into()),
            ..Default::default()
        };
        match machine {
            Destination::Remote(host) if allow_start => {
                PendingSwitch::stage_on_host(self, connection, host, session)
            },
            Destination::Remote(host) => PendingSwitch::stage_remote(self, connection, host, name),
            _ if allow_start => PendingSwitch::stage(self, connection, session, name),
            _ => PendingSwitch::stage_running(self, connection, session),
        }
    }

    /// Go to `bookmark` from the session on screen, whose own number is `from`.
    pub(super) fn switch_bookmark(&mut self, bookmark: Bookmark, from: Option<u8>) -> Result<()> {
        let Bookmark {
            destination,
            name,
            slot,
        } = bookmark;
        if self.refuse_bookmark(&name) {
            return Ok(());
        }
        self.capture_pending = None;
        let entry = EnterFrom::between(from, slot);
        if self.resume_parked(&destination, &name, Some(entry))? || self.stop_if_cancelled() {
            return Ok(());
        }
        // The keypress selects a validated local slot. Only server-supplied
        // destinations and automatic probes need a remembered or connected host.
        match self.open_destination(destination, name.clone(), slot == 1) {
            Ok(mut pending) => {
                pending.bookmark = true;
                self.pending_switch = Some(pending);
            },
            Err(error) => {
                self.request_bookmark_check();
                self.show_bookmark_failure(&name, &error);
            },
        }
        Ok(())
    }

    /// A prepared return still owns a live reader. A fresh, uncommitted switch does not.
    fn take_live_preparation(&mut self) -> Option<Parked> {
        let preparation = self.pending_switch.as_mut()?.prepare.as_mut()?;
        let frame = preparation
            .first
            .take_if(|first| first.needs_ack().is_none())?;
        let mut pending = self.pending_switch.take()?;
        pending.prepare = None;
        Some(Parked { pending, frame })
    }

    /// Try the requested return first, then other readers already attached to this window.
    pub(super) fn resume_after_disconnect(
        &mut self,
        ended: Option<&Result<super::ExitReason>>,
    ) -> bool {
        if self.exit_requested || self.switch_cancelled() {
            return false;
        }
        if let Some(parked) = self.take_live_preparation() {
            self.dropped_switch = Some(parked.pending.label());
            self.parked.push(parked);
        }
        if self.parked.is_empty() {
            return false;
        }
        // A queued check must not use the lost connection while we try other readers.
        if matches!(self.endpoint, session::Endpoint::Forwarded(_)) {
            self.bookmark_checks.revoke_ssh();
        }
        let notice = self.disconnect_notice(ended);
        if let Some(name) = self.args.session_name.clone() {
            self.bookmark_reader_ended(self.endpoint.machine(), &name);
        }
        while let Some(parked) = self.parked.pop() {
            // Like take_parked, withdraw the host from queued checks before confirmation.
            if parked.pending.remote.is_some() {
                self.bookmark_checks.revoke_ssh();
            }
            match self.show_parked(parked, None, Confirmation::Fallback) {
                Ok(false) => continue,
                Ok(true) => {
                    if notice.is_some() {
                        self.bookmark_checks.notice = None;
                    }
                    self.switch_notice = notice;
                    return true;
                },
                Err(error) => {
                    // Confirmation succeeded. The failure belongs to the new attachment.
                    let mut exit = false;
                    self.fail_with(error, || exit = true);
                    self.exit_requested |= exit;
                    return true;
                },
            }
        }
        false
    }

    /// Show a parked session again, sliding it in from the side `entry` if there is one.
    pub(super) fn resume_parked(
        &mut self,
        destination: &Destination,
        name: &str,
        entry: Option<EnterFrom>,
    ) -> Result<bool> {
        let Some(parked) = self.take_parked(destination, name) else {
            return Ok(false);
        };
        self.show_parked(parked, entry, Confirmation::Requested)
    }

    fn show_parked(
        &mut self,
        Parked {
            mut pending,
            mut frame,
        }: Parked,
        entry: Option<EnterFrom>,
        confirmation: Confirmation,
    ) -> Result<bool> {
        let (geometry, _interrupt) =
            match self.confirm_destination(&mut pending, &mut frame, confirmation) {
                Ok(confirmed) => confirmed,
                Err(error) => {
                    self.retire_updates(pending.id);
                    if self.switch_cancelled() {
                        self.pending_switch = Some(pending);
                        self.stop_if_cancelled();
                        return Ok(true);
                    }
                    self.bookmark_reader_ended(pending.endpoint().machine(), &pending.destination);
                    log::debug!("releasing stale bookmark: {error:#}");
                    return Ok(false);
                },
            };
        if confirmation == Confirmation::Fallback {
            self.dropped_switch = None;
            self.awaiting_live_presentation = true;
            self.discard_ime |= self.empty_preedit
                || self.composition.gate() == crate::input::composition::Gate::Composing;
            if let Some(surfaces) = &self.surfaces {
                surfaces.window.set_ime_allowed(false);
            }
            // Retire the dead reader so adoption cannot park it again.
            self.messages.take();
            if let Some(other) = self.pending_switch.take() {
                self.tear_down_switch(other);
            }
            self.restart_recovery = None;
        }
        let size = self.held_grid(&mut frame);
        self.capture_pending = None;
        let id = pending.id;
        let swipe = entry.and_then(|entry| self.picture_source(entry));
        self.adopt_pending(pending, *frame, geometry, size, Instant::now(), true)?;
        // A reload during the adoption can have turned the slide off.
        if self.connection_id == id && self.settings.bookmark_swipe_enabled() {
            self.swipe = swipe;
        } else {
            self.end_swipe();
        }
        Ok(true)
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
        let pending = self
            .pending_switch
            .as_ref()
            .context("check the prepared switch")?;
        let suppress_keys = match self.check_switch_input(pending) {
            Ok(suppress) => suppress,
            Err(reason) => {
                self.release_preparation(Some(id));
                return Ok(Some(reason.into()));
            },
        };
        let mut pending = self
            .pending_switch
            .take()
            .context("finish the prepared switch")?;
        let mut first = pending
            .prepare
            .as_mut()
            .and_then(|preparation| preparation.first.take())
            .context("the prepared switch has no first frame")?;
        let (geometry, _interrupt) =
            match self.confirm_destination(&mut pending, &mut first, Confirmation::Requested) {
                Ok(geometry) => geometry,
                Err(error) => {
                    let reason = format!("{error:#}");
                    self.pending_switch = Some(pending);
                    self.pending_failed(error, now);
                    return Ok(Some(reason));
                },
            };
        let held = first.needs_ack().is_some();
        let grid = self.held_grid(&mut first);
        if !self.switch_cancelled() {
            self.answer_commit(token);
        }
        self.adopt_pending(pending, *first, geometry, grid, now, suppress_keys)?;
        // Only a fresh attachment stopped consuming wakes while it held its first frame.
        if held {
            for _ in 0..self.messages.as_ref().map_or(0, ReaderMessages::queued) {
                (self.wake_reader)(self.connection_id);
            }
        }
        Ok(None)
    }

    fn held_grid(&self, first: &mut SwitchFrame) -> Size {
        // The window may have been resized or zoomed while it held the frame. The frame keeps its
        // own grid until the session, which knows the current one now, draws again.
        let cell = self.cache.metrics();
        first.state.set_cell_size(cell.width, cell.height);
        let held = first.state.size();
        Size {
            rows: held.rows,
            cols: held.cols,
        }
    }

    fn confirm_destination(
        &mut self,
        pending: &mut PendingSwitch,
        first: &mut SwitchFrame,
        confirmation: Confirmation,
    ) -> Result<(Option<Geometry>, SwitchInterrupt)> {
        let geometry = self.live_geometry()?.or(self.last_measured_geometry);
        self.confirm_switch(pending, first, geometry, confirmation)
            .map(|guard| (geometry, guard))
            .with_context(|| {
                if first.needs_ack().is_none() {
                    format!("Could not resume {}. Try again", pending.label())
                } else {
                    format!("the window cannot switch to {}", pending.label())
                }
            })
    }

    pub(super) fn confirm_switch(
        &mut self,
        pending: &mut PendingSwitch,
        first: &mut SwitchFrame,
        geometry: Option<Geometry>,
        confirmation: Confirmation,
    ) -> Result<SwitchInterrupt> {
        let fallback = confirmation == Confirmation::Fallback;
        let wait = COMMIT_CHECK_LIMIT;
        #[cfg(test)]
        let wait = self.requests.hooks.commit_check.unwrap_or(wait);
        ensure!(!self.switch_cancelled(), "Window is shutting down");
        let live = first.needs_ack().is_none();
        if live {
            ensure!(
                pending
                    .remote_opening()
                    .and_then(|opening| opening.tunnel_contact())
                    .map(|(report, _)| report.status)
                    != Some(yinz_client::remote_sessions::TunnelStatus::Ended),
                "the QUIC tunnel's helper exited"
            );
            if !fallback {
                pending.deadline = pending.deadline.min(Instant::now() + COMMIT_REPLY_LIMIT);
            }
        }
        let guard = self.requests.shutdown.stage(
            &pending
                .sender
                .as_ref()
                .context("missing destination sender")?
                .0,
        )?;
        if confirmation != Confirmation::Opening || pending.bookmark {
            let probe = if fallback {
                wait
            } else {
                wait.min(pending.deadline.saturating_duration_since(Instant::now()))
            };
            pending.messages.check(probe, false, fallback, || Ok(()))?;
        }
        let deadline = (live && !fallback).then_some(pending.deadline);
        if live {
            self.drain_live(pending, first, deadline)?;
        }
        if fallback {
            pending.deadline = Instant::now() + COMMIT_REPLY_LIMIT;
        }
        ensure!(!self.switch_cancelled(), "Window is shutting down");
        pending.report_ready(geometry, self.focused, first.needs_ack())?;
        if let super::FrameOrigin::Live {
            geometry: previous, ..
        } = &mut first.origin
            && geometry.is_some()
        {
            previous.reported = geometry;
        }
        loop {
            ensure!(!self.switch_cancelled(), "Window is shutting down");
            if !pending.bookmark {
                guard.promote(None)?;
                break;
            }
            let wait = if live {
                Duration::ZERO
            } else {
                wait.min(pending.deadline.saturating_duration_since(Instant::now()))
            };
            if pending
                .messages
                .check(wait, live, fallback, || guard.promote(deadline))?
            {
                break;
            }
            self.drain_live(pending, first, deadline)?;
            lock(
                &pending
                    .sender
                    .as_ref()
                    .context("missing destination sender")?
                    .0,
            )
            .set_send_timeout(pending.write_timeout())
            .context("restore native sender timeout")?;
        }
        Ok(guard)
    }

    fn drain_live(
        &mut self,
        pending: &mut PendingSwitch,
        first: &mut SwitchFrame,
        deadline: Option<Instant>,
    ) -> Result<()> {
        // After focus the paused reader can contribute at most one more decoded message.
        let mut remaining = deadline.map_or_else(|| pending.messages.queued(), |_| usize::MAX);
        while remaining > 0 && pending.messages.queued() > 0 {
            remaining -= 1;
            ensure!(!self.switch_cancelled(), "Window is shutting down");
            ensure!(
                deadline.is_none_or(|end| Instant::now() < end),
                "bookmarked session is too busy to resume"
            );
            if let Some(list) = first.receive_background(
                pending,
                &self.paints,
                &self.paths,
                &mut self.bookmark_renames,
                deadline,
            )? {
                self.retain_bookmarks(&list);
            }
        }
        Ok(())
    }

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
        let Some(preparation) = self
            .pending_switch
            .as_ref()
            .and_then(|p| p.prepare.as_ref())
        else {
            return;
        };
        if id.is_some_and(|id| preparation.id != id) {
            return;
        }
        if let Some(parked) = self.take_live_preparation() {
            self.parked.push(parked);
            // Another window may have cleared it during preparation.
            self.load_bookmarks().non_fatal();
        } else if let Some(pending) = self.pending_switch.take() {
            self.retire_updates(pending.id);
        }
    }
}

#[cfg(test)]
#[path = "../unit/inventory_admission.rs"]
mod admission_tests;
