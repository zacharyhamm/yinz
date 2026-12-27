//! Panes whose broker has died.
//!
//! The registry of a broker is gone with it, but the panes are not: each has a supervisor of its
//! own, which goes on without anybody attached. A supervisor that a broker started knows the token
//! of its pane, so the next broker can find it among the sockets, take it over, and go on under the
//! same token.
//!
//! A supervisor belongs to a broker only if it says so, has no session name, and has nobody
//! attached. The panes of the sessions on this machine have a name, and a supervisor gives itself
//! to one at a time, so two brokers never hold the same pane.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TerminalId;

use super::broker::{argv_of, start_output_pump, start_status_pump, ExitSlot};
use super::session::{PaneRegistry, PaneSession};
use crate::pty_host::client::{self, AttachParams};
use crate::pty_host::protocol::{self, HostStatus};

/// How long to wait for all supervisors together.
///
/// A session that resumes a pane waits 5 seconds for the answer, and may have to wait here for a
/// search that is under way and then for its own.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);

/// How many supervisors to talk to at once.
const SEARCHERS: usize = 16;

/// What became of a pane that this broker does not have, after a search for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Missing {
    /// Every supervisor on this machine is accounted for, and none has the pane.
    Gone,
    /// A supervisor that may have it did not answer, or somebody else still holds it.
    Unclear,
}

pub(super) struct Recovery {
    /// Where the supervisors listen.
    dir: PathBuf,
    timeout: Duration,
    /// The last search. Locked while one runs, so that panes that ask at the same time share it.
    last: Mutex<Option<Search>>,
}

struct Search {
    started: Instant,
    unclear: Vec<Unclear>,
}

/// A supervisor that a search could not account for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unclear {
    /// It has this pane, but could not be taken over.
    Pane(String),
    /// It could have any.
    Unknown,
}

impl Recovery {
    pub(super) fn new(sockets: PathBuf) -> Self {
        Self {
            dir: protocol::socket_dir(&sockets),
            timeout: SEARCH_TIMEOUT,
            last: Mutex::new(None),
        }
    }

    /// Take over what an earlier broker left, for a broker that starts.
    pub(super) fn pick_up_panes(&self, registry: &Arc<PaneRegistry>) {
        self.discover(registry, false);
        let found = registry.len();
        if found > 0 {
            log::info!("picked up {found} panes that an earlier broker left");
        }
    }

    /// Look for one pane that `registry` does not have. If it is found, `registry` has it.
    pub(super) fn look_for(&self, registry: &Arc<PaneRegistry>, token: &str) -> Missing {
        let unclear = self.discover(registry, false);
        let concerns_it = unclear.iter().any(|unclear| match unclear {
            Unclear::Pane(other) => other == token,
            Unclear::Unknown => true,
        });
        if concerns_it {
            Missing::Unclear
        } else {
            Missing::Gone
        }
    }

    /// Listings can reuse a complete search. A token miss still forces a fresh search.
    pub(super) fn list_incomplete(&self, registry: &Arc<PaneRegistry>) -> bool {
        !self.discover(registry, true).is_empty()
    }

    /// Concurrent requests share a search begun after they arrived.
    fn discover(&self, registry: &Arc<PaneRegistry>, reuse_complete: bool) -> Vec<Unclear> {
        let asked = Instant::now();
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(search) = last.as_ref()
            && (search.started >= asked || (reuse_complete && search.unclear.is_empty()))
        {
            return search.unclear.clone();
        }
        let started = Instant::now();
        let unclear = self.search(registry).unwrap_or_else(|e| {
            log::warn!("could not look for panes of an earlier broker: {e:#}");
            vec![Unclear::Unknown]
        });
        *last = Some(Search {
            started,
            unclear: unclear.clone(),
        });
        unclear
    }

    fn search(&self, registry: &Arc<PaneRegistry>) -> Result<Vec<Unclear>> {
        let deadline = Instant::now() + self.timeout;
        let sockets = supervisor_sockets(&self.dir)?;
        let count = sockets.len();
        let sockets = Arc::new(Mutex::new(sockets));
        let (answers, answered) = mpsc::channel();
        let mut searchers = 0;
        for _ in 0..count.min(SEARCHERS) {
            let (sockets, answers) = (sockets.clone(), answers.clone());
            let (registry, timeout) = (registry.clone(), self.timeout);
            let started = std::thread::Builder::new()
                .name("remote-pane-search".to_owned())
                .spawn(move || {
                    // One that is late goes on by itself, and what it finds is still registered.
                    while Instant::now() < deadline
                        && let Some(socket) = sockets.lock().ok().and_then(|mut left| left.pop())
                    {
                        let _ = answers.send(examine(&socket, &registry, timeout));
                    }
                });
            match started {
                Ok(_) => searchers += 1,
                Err(e) => {
                    log::warn!("could not start a search for remote panes: {e}");
                    break;
                },
            }
        }
        drop(answers);
        let mut unclear = Vec::new();
        let mut left = count;
        while left > 0 && searchers > 0 {
            let wait = deadline.saturating_duration_since(Instant::now());
            match answered.recv_timeout(wait) {
                Ok(answer) => {
                    left -= 1;
                    unclear.extend(answer);
                },
                Err(_) => break,
            }
        }
        if left > 0 {
            log::warn!("{left} pane supervisors have not answered yet");
            unclear.push(Unclear::Unknown);
        }
        Ok(unclear)
    }
}

fn supervisor_sockets(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", dir.display())),
    };
    let mut sockets = Vec::new();
    for entry in entries {
        let path = entry
            .with_context(|| format!("failed to read {}", dir.display()))?
            .path();
        if path
            .extension()
            .is_some_and(|extension| extension == "sock")
        {
            sockets.push(path);
        }
    }
    Ok(sockets)
}

/// Ask one supervisor what it has, and take its pane over if that was a broker's. `None` if it is
/// accounted for.
fn examine(socket: &Path, registry: &Arc<PaneRegistry>, timeout: Duration) -> Option<Unclear> {
    if client::socket_is_dead(socket) {
        return None;
    }
    let status = match client::query_within(socket, timeout) {
        Ok(status) => status,
        // It can have ended in between.
        Err(_) if client::socket_is_dead(socket) => return None,
        Err(e) => {
            log::warn!("could not ask {} for its pane: {e:#}", socket.display());
            return Some(Unclear::Unknown);
        },
    };
    let token = match broker_pane(&status) {
        BrokerPane::Token(token) => token,
        BrokerPane::NotOne => return None,
        BrokerPane::Unknown => return Some(Unclear::Unknown),
    };
    if registry.get(&token).is_some() {
        return None;
    }
    // Also one that is attached: the broker that died a moment ago can still look alive to it. If
    // somebody does hold it, it refuses.
    match take_over(socket, &status, &token, registry) {
        Ok(()) => {
            log::info!("picked up remote pane {token} from an earlier broker");
            None
        },
        // Another search can have been faster, and the command can have been ended.
        Err(_) if registry.get(&token).is_some() || client::socket_is_dead(socket) => None,
        Err(e) => {
            log::warn!("could not pick up remote pane {token}: {e:#}");
            Some(Unclear::Pane(token))
        },
    }
}

enum BrokerPane {
    Token(String),
    NotOne,
    Unknown,
}

fn broker_pane(status: &HostStatus) -> BrokerPane {
    if status.session_name.is_some() {
        return BrokerPane::NotOne;
    }
    if let Some(token) = &status.broker_pane {
        return BrokerPane::Token(token.clone());
    }
    // The supervisors of v0.1.3 and older do not know their token, but the process in the pane
    // does. Once that has ended there is nothing to come back for.
    if status.child_exit_status.is_some() {
        return BrokerPane::NotOne;
    }
    // Released supervisors clear the name on a broker Attach, but retain displaced local
    // owners. Never rediscover such a pane through the token still in the child's environment.
    match status.previous_sessions.as_deref() {
        Some([]) => {},
        Some(_) => return BrokerPane::NotOne,
        None => return BrokerPane::Unknown,
    }
    status.child_pid.map_or(BrokerPane::NotOne, |pid| {
        match token_of_process(pid.get()) {
            Ok(Some(token)) => BrokerPane::Token(token),
            Ok(None) => BrokerPane::NotOne,
            Err(e) => {
                log::warn!(
                    "cannot tell whether pane supervisor {} belonged to a broker: {e:#}",
                    status.host_id
                );
                BrokerPane::Unknown
            },
        }
    })
}

/// Repeat discovery at the point of transfer, including the legacy environment check.
pub(in crate::pty_host) fn owns_pane(status: &HostStatus, expected: &str) -> bool {
    matches!(broker_pane(status), BrokerPane::Token(token) if token == expected)
}

#[cfg(target_os = "linux")]
fn token_of_process(pid: u32) -> Result<Option<String>> {
    let path = format!("/proc/{pid}/environ");
    let environ = std::fs::read(&path).with_context(|| format!("failed to read {path}"))?;
    Ok(token_in_environ(&environ))
}

#[cfg(not(target_os = "linux"))]
fn token_of_process(_pid: u32) -> Result<Option<String>> {
    Err(anyhow!(
        "this system does not show the environment of a process; recover the pane here with \
         `yinz pty-host list` and `yinz pty-host adopt`"
    ))
}

#[cfg(any(target_os = "linux", test))]
fn token_in_environ(environ: &[u8]) -> Option<String> {
    let prefix = format!("{}=", super::broker::PANE_TOKEN_ENV);
    let token = environ
        .split(|byte| *byte == 0)
        .find_map(|variable| variable.strip_prefix(prefix.as_bytes()))?;
    // As `start_pane` makes them. The process may have been given anything.
    (token.len() == 12 && token.iter().all(u8::is_ascii_hexdigit))
        .then(|| String::from_utf8_lossy(token).into_owned())
}

fn take_over(
    socket: &Path,
    status: &HostStatus,
    token: &str,
    registry: &Arc<PaneRegistry>,
) -> Result<()> {
    let params = AttachParams {
        control_socket: socket,
        terminal_id: TerminalId::new(status.terminal_id),
        session_name: None,
        broker_pane: Some(token.to_owned()),
    };
    let pending = if status.broker_pane.is_none() {
        anyhow::ensure!(!status.attached, "the legacy pane is still attached");
        client::attach_legacy(&params, status)?
    } else {
        client::attach(params)?
    };
    let argv = argv_of(pending.cmd());
    let exit = ExitSlot::default();
    let mut attached = pending.finish(exit.quit_cb(), None);
    if !attached.handle.is_watched() {
        attached.handle.let_go();
        return Err(anyhow!("no thread left to watch its process"));
    }
    let session = Arc::new(PaneSession::recovered(token.to_owned(), argv, attached));
    if !registry.insert_new(&session) {
        session.abandon();
        return Err(anyhow!("this broker already has a pane with that token"));
    }
    exit.go_live(&session, || {});
    // The status first: it ends with the session, while a thread that reads the output could take
    // some of it away from the supervisor that gets the pane back.
    start_status_pump(session.clone())
        .and_then(|()| start_output_pump(session.clone()))
        .inspect_err(|_| {
            registry.remove(token);
            session.abandon();
        })
}

#[cfg(test)]
#[path = "../../unit/pty_host_remote_recovery_tests.rs"]
pub(in crate::pty_host) mod pty_host_remote_recovery_tests;
