//! The window owns the confirmation clock. Workers only report observations and
//! have no authority to change the file, including after the window has closed.
use super::{store, App, Bookmark, Destination, INVENTORY_WAKE};
use crate::session;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use yinz_client::remote_sessions::{check_local_names, check_remote_names, Availability};
use yinz_runtime::errors::prelude::FatalError as _;
use yinz_types::session_destination::Entry;

const PERIOD: Duration = Duration::from_secs(15 * 60);
const CONFIRM: Duration = Duration::from_secs(5);
const NOTICE: Duration = Duration::from_secs(5);

#[derive(PartialEq)]
enum Connection {
    Detached,
    Pending,
    Live,
}

struct Results {
    machine: Destination,
    roots: Option<store::LocalRoots>,
    checks: Vec<(String, Availability)>,
}

struct Batch {
    started: Instant,
    targets: Vec<Bookmark>,
    receiver: Receiver<Results>,
    answers: HashMap<u8, Availability>,
    revoked: Arc<AtomicBool>,
}

#[derive(Default)]
pub(in crate::window) struct Checks {
    next: Option<Instant>,
    snapshot: store::Snapshot,
    batch: Option<Batch>,
    refresh_pending: bool,
    // First confirmed absence, by slot within this exact file version.
    missing: HashMap<u8, Instant>,
    known: HashMap<(Destination, String), Availability>,
    pub(in crate::window) notice: Option<(String, Instant)>,
}

impl Checks {
    pub(in crate::window) fn needs_refresh(&self, bookmarks: &[Bookmark]) -> bool {
        bookmarks.iter().ne(self.snapshot.bookmarks())
    }

    /// A queued SSH check may rely on a connection that is no longer live.
    pub(in crate::window) fn revoke_ssh(&mut self) {
        if let Some(batch) = &mut self.batch {
            batch.revoked.store(true, Ordering::Release);
            let before = batch.targets.len();
            batch
                .targets
                .retain(|b| b.destination == Destination::Local);
            self.refresh_pending |= batch.targets.len() != before;
        }
    }

    /// The environment for an alias can change with the active attachment or
    /// a reload. Never combine absence evidence from different environments.
    pub(in crate::window) fn invalidate_remote(&mut self) {
        self.revoke_ssh();
        for b in self.snapshot.bookmarks() {
            if b.destination != Destination::Local {
                self.missing.remove(&b.slot);
            }
        }
        let before = self.known.len();
        self.known
            .retain(|(machine, _), _| machine == &Destination::Local);
        self.refresh_pending |= self.known.len() != before;
    }

    #[cfg(test)]
    pub(in crate::window) fn checking(&self) -> bool {
        self.batch.is_some()
    }

    fn confirmation(&self) -> Option<Instant> {
        self.missing.values().min().map(|first| *first + CONFIRM)
    }

    /// A new attachment or a live result from the switcher disproves an absence,
    /// even if an older check is still in flight. Omission from a list proves nothing.
    pub(in crate::window) fn observe_running(&mut self, live: impl Fn(&Bookmark) -> bool) {
        for bookmark in self.snapshot.bookmarks() {
            if live(bookmark) {
                self.missing.remove(&bookmark.slot);
                self.known.insert(
                    (bookmark.destination.clone(), bookmark.name.clone()),
                    Availability::Running,
                );
                if let Some(batch) = &mut self.batch {
                    batch.targets.retain(|target| target != bookmark);
                }
            }
        }
    }

    fn record(
        &mut self,
        bookmark: &Bookmark,
        observed: Availability,
        connection: Connection,
        started: Instant,
        now: Instant,
    ) -> bool {
        let status = if connection == Connection::Live {
            Availability::Running
        } else {
            observed
        };
        self.known.insert(
            (bookmark.destination.clone(), bookmark.name.clone()),
            status,
        );
        // A pending switch or rename protects the slot without proving that it is live.
        if status != Availability::Absent || connection != Connection::Detached {
            self.missing.remove(&bookmark.slot);
            return false;
        }
        let first = self.missing.entry(bookmark.slot).or_insert(now);
        // A slow reply to a query started too early is not a second confirmation.
        started >= *first + CONFIRM
    }
}

impl App {
    /// The reader may have been bookmarked or renamed since the last scan.
    pub(in crate::window) fn bookmark_reader_ended(&mut self, machine: Destination, name: &str) {
        if self.bookmarked(&machine, name) {
            self.bookmark_checks
                .known
                .remove(&(machine, name.to_owned()));
            self.bookmark_checks.refresh_pending = true;
        }
    }

    fn bookmark_connection(&self, bookmark: &Bookmark) -> Connection {
        let name = self.bookmark_renames.name(bookmark);
        if (bookmark.destination == self.endpoint.machine() && name == self.session_label())
            || self
                .parked
                .iter()
                .any(|p| p.matches(&bookmark.destination, name))
        {
            return Connection::Live;
        }
        if let Some(pending) = &self.pending_switch
            && pending.destination == name
            && pending.endpoint().machine() == bookmark.destination
        {
            // A prepared return can already hold a live reader and its frame.
            return if pending.prepare.as_ref().is_some_and(|p| p.ready()) {
                Connection::Live
            } else {
                Connection::Pending
            };
        }
        if name != bookmark.name {
            return Connection::Pending;
        }
        Connection::Detached
    }

    pub(in crate::window) fn bookmark_entries(&self, bookmarks: &[Bookmark]) -> Vec<Entry> {
        bookmarks
            .iter()
            .map(|bookmark| {
                let name = self.bookmark_renames.name(bookmark);
                let current =
                    bookmark.destination == self.endpoint.machine() && name == self.session_label();
                let key = (bookmark.destination.clone(), bookmark.name.clone());
                let status = if current {
                    "Current"
                } else if self.bookmark_connection(bookmark) == Connection::Live {
                    "Running"
                } else if name != bookmark.name {
                    "Checking…"
                } else {
                    match self.bookmark_checks.known.get(&key) {
                        Some(Availability::Running) => "Running",
                        Some(Availability::Saved) => "Saved",
                        Some(Availability::Absent) => "Offline",
                        None if self.bookmark_checks.batch.is_some()
                            || self.bookmark_checks.refresh_pending =>
                        {
                            "Checking…"
                        },
                        Some(Availability::Unknown) | None => "Could not verify",
                    }
                };
                Entry {
                    destination: key.0,
                    name: Some(key.1),
                    status: status.into(),
                    current,
                    saved: status == "Saved",
                }
            })
            .collect()
    }

    pub(in crate::window) fn request_bookmark_check(&mut self) {
        self.start_bookmark_check(Instant::now(), false);
    }

    fn start_bookmark_check(&mut self, now: Instant, confirmation: bool) {
        if self.requests.shutdown.sealed() {
            return;
        }
        if self.bookmark_checks.batch.is_some() {
            self.bookmark_checks.refresh_pending |= !confirmation;
            return;
        }
        let snapshot = match store::snapshot(self.paths.data_dir()) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                log::warn!("check session bookmarks: {error:#}");
                self.bookmark_checks.missing.clear();
                self.bookmark_checks.refresh_pending = false;
                self.bookmark_checks.next = Some(now + PERIOD);
                return;
            },
        };
        let list: Vec<_> = snapshot.bookmarks().cloned().collect();
        self.retain_bookmarks(&list);
        let checks = &mut self.bookmark_checks;
        let changed = snapshot != checks.snapshot;
        if changed {
            checks.missing.clear();
            checks.known.retain(|(machine, name), _| {
                list.iter()
                    .any(|b| b.destination == *machine && b.name == *name)
            });
        }
        // A confirmation only covers the exact file that supplied the first absence.
        let confirmation = confirmation && !changed && !checks.refresh_pending;
        if !confirmation {
            checks.refresh_pending = false;
            checks.next = Some(now + PERIOD);
        }
        let mut targets = Vec::new();
        let mut groups = HashMap::<Destination, Vec<String>>::new();
        for bookmark in list {
            // The local shortcut can start its session, so it never needs a
            // deletion check.
            if bookmark.slot == 1 {
                continue;
            }
            if self.bookmark_connection(&bookmark) != Connection::Detached {
                self.bookmark_checks.missing.remove(&bookmark.slot);
                continue;
            }
            if confirmation && !self.bookmark_checks.missing.contains_key(&bookmark.slot) {
                continue;
            }
            groups
                .entry(bookmark.destination.clone())
                .or_default()
                .push(bookmark.name.clone());
            targets.push(bookmark);
        }
        self.bookmark_checks.snapshot = snapshot;
        if targets.is_empty() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let revoked = Arc::new(AtomicBool::new(false));
        for (machine, names) in groups {
            let remote = match &machine {
                Destination::Local => None,
                Destination::Remote(host) => {
                    let connected = self.parked_host(&machine)
                        || (self.sender.is_some() && self.endpoint.machine() == machine);
                    Some((host.clone(), self.settings_for(host).env, connected))
                },
                Destination::CurrentServer => unreachable!("validated bookmark machine"),
            };
            let paths = self.paths.clone();
            let revoked = revoked.clone();
            let shutdown = self.requests.shutdown.clone();
            let sender = sender.clone();
            let wake = self.wake_reader.clone();
            let spawn = std::thread::Builder::new()
                .name("native-bookmark-check".into())
                .spawn(move || {
                    // Tie an absence to the roots being probed. Cleanup verifies
                    // the same roots again while holding the bookmark lock.
                    let mut roots = None;
                    let result = match remote {
                        None => {
                            roots = store::LocalRoots::resolve(&paths);
                            check_local_names(&paths, &names)
                        },
                        Some((host, env, connected)) => {
                            shutdown.run_bookmark_ssh(|| {
                                // Check the host list after waiting for an SSH slot.
                                // A bookmark alone never authorizes contacting a host.
                                if !connected {
                                    yinz_client::session_discovery::check_remote(
                                        &paths,
                                        &Destination::Local,
                                        &host,
                                    )?;
                                }
                                anyhow::ensure!(
                                    !revoked.load(Ordering::Acquire),
                                    "SSH attachment changed"
                                );
                                check_remote_names(&host, &names, &shutdown.checks_cancelled, &env)
                            })
                        },
                    };
                    match result {
                        Ok(response) => {
                            let _ = sender.send(Results {
                                machine,
                                roots,
                                checks: response.checks,
                            });
                        },
                        Err(error) => log::debug!("checking session bookmarks: {error:#}"),
                    }
                    // The last wake must see Disconnected, even when no host answered.
                    drop(sender);
                    wake(INVENTORY_WAKE);
                });
            if let Err(error) = spawn {
                log::warn!("start bookmark check: {error}");
            }
        }
        drop(sender);
        self.bookmark_checks.batch = Some(Batch {
            started: now,
            targets,
            receiver,
            answers: HashMap::new(),
            revoked,
        });
        self.receive_bookmark_checks(now.max(Instant::now()));
    }

    pub(in crate::window) fn receive_bookmark_checks(&mut self, now: Instant) {
        let Some(mut batch) = self.bookmark_checks.batch.take() else {
            return;
        };
        loop {
            match batch.receiver.try_recv() {
                Ok(Results {
                    machine,
                    roots,
                    checks,
                }) => {
                    for (name, mut status) in checks {
                        if let Some(b) = batch
                            .targets
                            .iter()
                            .find(|b| b.destination == machine && b.name == name)
                        {
                            if status == Availability::Absent
                                && !self.bookmark_checks.snapshot.can_confirm(roots.as_ref(), b)
                            {
                                status = Availability::Unknown;
                            }
                            batch.answers.insert(b.slot, status);
                            self.bookmark_checks
                                .known
                                .insert((machine.clone(), name), status);
                        }
                    }
                },
                Err(TryRecvError::Empty) => {
                    self.bookmark_checks.batch = Some(batch);
                    return;
                },
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if self.requests.shutdown.sealed() {
            return;
        }
        let now = now.max(batch.started);
        self.finish_bookmark_checks(batch, now);
        if self.bookmark_checks.refresh_pending && self.can_check_bookmarks() {
            self.start_bookmark_check(now, false);
        }
    }

    fn finish_bookmark_checks(&mut self, mut batch: Batch, now: Instant) {
        let current = store::snapshot(self.paths.data_dir());
        if !current
            .as_ref()
            .is_ok_and(|snapshot| snapshot == &self.bookmark_checks.snapshot)
        {
            if let Ok(snapshot) = current {
                self.retain_bookmarks(&snapshot.into_list());
            }
            self.bookmark_checks.missing.clear();
            self.bookmark_checks.known.clear();
            self.bookmark_checks.snapshot = store::Snapshot::default();
            return;
        }
        let mut remove = Vec::new();
        for bookmark in batch.targets {
            let connection = self.bookmark_connection(&bookmark);
            let status = batch
                .answers
                .remove(&bookmark.slot)
                .unwrap_or(Availability::Unknown);
            if self
                .bookmark_checks
                .record(&bookmark, status, connection, batch.started, now)
            {
                remove.push(bookmark);
            }
        }
        if !remove.is_empty() {
            self.bookmark_checks.missing.clear();
            match store::cleanup(&self.paths, &self.bookmark_checks.snapshot, &remove) {
                Ok(list) => {
                    self.retain_bookmarks(&list);
                    let removed = remove
                        .iter()
                        .map(|b| format!("{} · {} / {}", b.slot, b.destination.label(), b.name))
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.bookmark_checks.notice = Some((
                        format!("Removed deleted session bookmarks: {removed}"),
                        now + NOTICE,
                    ));
                    self.pacer.schedule();
                },
                Err(error) => log::warn!("remove deleted session bookmarks: {error:#}"),
            }
        }
    }

    fn can_check_bookmarks(&self) -> bool {
        self.connection_geometry.received_frame
            && session::interactive(&self.args)
            && self.sender.is_some()
            && self.bookmark_checks.batch.is_none()
            && !self.requests.shutdown.sealed()
    }

    pub(in crate::window) fn bookmark_wake(&self) -> Option<Instant> {
        let checks = &self.bookmark_checks;
        let notice = checks.notice.as_ref().map(|(_, until)| *until);
        let retry = self
            .bookmark_renames
            .retry_at
            .filter(|_| !self.requests.shutdown.sealed());
        if !self.can_check_bookmarks() {
            return notice.into_iter().chain(retry).min();
        }
        [
            notice,
            retry,
            checks.refresh_pending.then(Instant::now),
            checks.confirmation(),
            checks.next.filter(|_| self.focused),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(in crate::window) fn bookmark_tick(&mut self, now: Instant) {
        if !self.requests.shutdown.sealed() && self.bookmark_renames.retry(&self.paths, now) {
            // A reader can exit while its old name is still protected from verification.
            self.load_bookmarks()
                .inspect(|list| {
                    self.bookmark_checks.refresh_pending |= list.iter().any(|b| {
                        self.bookmark_connection(b) == Connection::Detached
                            && !self
                                .bookmark_checks
                                .snapshot
                                .bookmarks()
                                .any(|old| old == b)
                    });
                })
                .non_fatal();
        }
        if self
            .bookmark_checks
            .notice
            .take_if(|(_, until)| *until <= now)
            .is_some()
        {
            self.pacer.schedule();
        }
        if !self.can_check_bookmarks() {
            return;
        }
        if self.bookmark_checks.refresh_pending
            || self
                .bookmark_checks
                .next
                .is_none_or(|at| self.focused && now >= at)
        {
            self.start_bookmark_check(now, false);
        } else if self
            .bookmark_checks
            .confirmation()
            .is_some_and(|at| now >= at)
        {
            self.start_bookmark_check(now, true);
        }
    }
}
