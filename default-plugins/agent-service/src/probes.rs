use crate::{Host, State};
use agent_proto::{
    git_probe::{self, ProbeOutcome},
    location::Location,
    projects::{Probed, Repository},
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};
use yinz_plugin_protocol::TypedReply;
use yinz_tile::prelude::*;
use yinz_types::project_provider::ProjectProvider;

const MAX_STARTED: usize = 8;
const MAX_REMOTE: usize = 4;
const CHAIN_TIMEOUT: Duration = Duration::from_millis(5000);
const BACKOFF: Duration = Duration::from_secs(30);
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const METADATA: &str = "metadata";
const CONFIG: &str = "config";
const METADATA_ARGV: &[&str] = &[
    "git",
    "rev-parse",
    "--path-format=absolute",
    "--show-toplevel",
    "--git-dir",
    "--git-common-dir",
    "--abbrev-ref",
    "HEAD",
];
const CONFIG_ARGV: &[&str] = &[
    "git",
    "config",
    "--null",
    "--get-regexp",
    r"^(remote\..*\.url|remote\.pushdefault|branch\..*\.remote)$",
];

/// One question for one project provider. The caller keeps `probe` and `attempt` with its call
/// and hands both back to [`Probes::finish_identify`]. Together they name a single request.
#[derive(Clone, Debug, PartialEq)]
pub struct Identify {
    pub probe: u64,
    pub attempt: usize,
    pub provider: ProjectProvider,
    pub cwd: String,
    /// What is left of the time all providers share.
    pub timeout: Duration,
}

/// Work the caller starts now and answers later. A `RunCommand` that cannot be dispatched is
/// reported to [`Probes::finish_git`] as a result with no exit code.
#[derive(Debug, PartialEq)]
pub enum ProbeStep {
    Identify(Identify),
    Command(PluginCommand),
}

enum Stage {
    Identify {
        attempt: usize,
    },
    Git {
        metadata: Option<(Option<i32>, Vec<u8>)>,
        config: Option<Vec<u8>>,
    },
}

struct Pending {
    /// Never reused, so a result for a dropped probe matches nothing.
    id: u64,
    deadline: Instant,
    stage: Stage,
}

impl Pending {
    /// Whether this probe still counts against [`MAX_STARTED`]. Providers have until the
    /// deadline and Git gets as long again. Nothing ends a Git command that hangs, so after
    /// that it must not hold up the other checkouts.
    fn is_running(&self, now: Instant) -> bool {
        now < self.deadline + CHAIN_TIMEOUT
    }
}

/// Which repository each pane's checkout is in.
///
/// While the state is settling its pane view can be missing although the panes are alive. Nothing
/// is pruned or started then, and results already on their way are still accepted.
#[derive(Default)]
pub struct Probes {
    repositories: Probed,
    pending: BTreeMap<Location, Pending>,
    backoff: BTreeMap<Location, Duration>,
    /// Known checkouts to read again, longest waiting first. None is pending or backing off.
    refresh_queue: VecDeque<Location>,
    providers: Vec<ProjectProvider>,
    last_id: u64,
    remote_cursor: usize,
    since_refresh: Duration,
    refresh_due: bool,
    published: Option<Probed>,
}

impl Probes {
    pub fn new(providers: Vec<ProjectProvider>) -> Self {
        Self {
            providers,
            ..Self::default()
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.pending.clear();
        self.backoff.clear();
        self.refresh_queue.clear();
        self.repositories.clear();
    }

    pub(crate) fn replaced(&mut self, state: &State, id: TerminalId) {
        if let Some(at) = state
            .all_panes()
            .find(|p| p.pane_id == id.get())
            .and_then(|p| p.checkout_location())
        {
            self.pending.remove(&at);
            self.backoff.remove(&at);
            self.refresh_queue.retain(|queued| *queued != at);
            self.repositories.remove(&at);
        }
    }

    pub fn repositories(&self) -> &Probed {
        &self.repositories
    }

    /// Forget checkouts no pane is in, then probe the local ones nothing is known about and go
    /// on with an unfinished refresh.
    pub fn resolve(&mut self, state: &State, now: Instant) -> Vec<ProbeStep> {
        if state.is_settling() {
            return Vec::new();
        }
        let live = live_locations(state);
        self.repositories.retain(|at, _| live.contains(at));
        self.pending.retain(|at, _| live.contains(at));
        self.backoff.retain(|at, _| live.contains(at));
        self.refresh_queue.retain(|at| live.contains(at));
        self.start_due(state, now)
    }

    /// Local answers belong to the providers that gave them. Remote ones came from Git alone.
    pub fn providers_changed(
        &mut self,
        state: &State,
        providers: Vec<ProjectProvider>,
        now: Instant,
    ) -> Vec<ProbeStep> {
        self.providers = providers;
        self.published = None;
        self.repositories.retain(|at, _| at.host.is_some());
        self.pending.clear();
        self.backoff.clear();
        self.refresh_queue.clear();
        self.resolve(state, now)
    }

    /// Read known checkouts again: nothing reports a `git checkout` in a folder already probed.
    /// The known repository stays until its new result arrives. Checkouts over the limit wait for
    /// a later [`Self::resolve`].
    pub fn refresh(&mut self, state: &State, host: &mut impl Host, now: Instant) -> Vec<ProbeStep> {
        if state.is_settling() {
            self.refresh_due = true;
            return Vec::new();
        }
        for at in local_locations(state) {
            if self.repositories.contains_key(&at)
                && !self.pending.contains_key(&at)
                && !self.backoff.contains_key(&at)
                && !self.refresh_queue.contains(&at)
            {
                self.refresh_queue.push_back(at);
            }
        }
        let steps = self.start_due(state, now);
        self.refresh_remote(state, host);
        steps
    }

    /// Advance the retry and refresh schedules by one timer interval.
    pub fn tick(
        &mut self,
        state: &State,
        host: &mut impl Host,
        now: Instant,
        elapsed: ElapsedMillis,
    ) -> Vec<ProbeStep> {
        let elapsed = Duration::from_millis(elapsed.get());
        self.backoff.retain(|_, left| {
            *left = left.saturating_sub(elapsed);
            !left.is_zero()
        });
        self.since_refresh = self.since_refresh.saturating_add(elapsed);
        while self.since_refresh >= REFRESH_INTERVAL {
            self.since_refresh -= REFRESH_INTERVAL;
            self.refresh_due = true;
        }
        let mut steps = self.resolve(state, now);
        self.refresh_remote(state, host);
        if self.refresh_due && !state.is_settling() {
            self.refresh_due = false;
            steps.extend(self.refresh(state, host, now));
        }
        steps
    }

    /// Start up to [`MAX_STARTED`] unknown checkouts, then queued ones while fewer than that run.
    fn start_due(&mut self, state: &State, now: Instant) -> Vec<ProbeStep> {
        let mut due: Vec<_> = local_locations(state)
            .into_iter()
            .filter(|at| {
                !self.repositories.contains_key(at)
                    && !self.pending.contains_key(at)
                    && !self.backoff.contains_key(at)
            })
            .take(MAX_STARTED)
            .collect();
        let running = self.pending.values().filter(|p| p.is_running(now)).count();
        let free = MAX_STARTED.saturating_sub(running + due.len());
        due.extend(
            self.refresh_queue
                .drain(..free.min(self.refresh_queue.len())),
        );
        due.into_iter()
            .flat_map(|at| {
                self.last_id += 1;
                let id = self.last_id;
                self.ask(at, id, now + CHAIN_TIMEOUT, 0, now)
            })
            .collect()
    }

    /// Put one probe's next question: the provider at `attempt`, or Git once when the chain or
    /// its time is used up.
    fn ask(
        &mut self,
        at: Location,
        id: u64,
        deadline: Instant,
        attempt: usize,
        now: Instant,
    ) -> Vec<ProbeStep> {
        let timeout = deadline.saturating_duration_since(now);
        let provider = self.providers.get(attempt);
        if provider.is_some() && timeout.is_zero() {
            Err::<(), _>(anyhow!(
                "project provider chain timed out; falling back to Git"
            ))
            .non_fatal();
        }
        let (stage, steps) = match provider.filter(|_| !timeout.is_zero()) {
            Some(provider) => (
                Stage::Identify { attempt },
                vec![ProbeStep::Identify(Identify {
                    probe: id,
                    attempt,
                    provider: provider.clone(),
                    cwd: at.path.clone(),
                    timeout,
                })],
            ),
            None => (
                Stage::Git {
                    metadata: None,
                    config: None,
                },
                [(METADATA, METADATA_ARGV), (CONFIG, CONFIG_ARGV)]
                    .map(|(kind, argv)| ProbeStep::Command(git_command(&at, id, kind, argv)))
                    .into(),
            ),
        };
        self.pending.insert(
            at,
            Pending {
                id,
                deadline,
                stage,
            },
        );
        steps
    }

    /// Accept the answer to one [`Identify`]. Anything but the outstanding request is ignored.
    ///
    /// `clock` is read again after the match is validated, because validation takes time too.
    pub fn finish_identify(
        &mut self,
        state: &State,
        host: &mut impl Host,
        clock: impl Fn() -> Instant,
        probe: u64,
        attempt: usize,
        result: std::result::Result<Value, String>,
    ) -> Vec<ProbeStep> {
        let Some(at) = self
            .pending
            .iter()
            .find(|(_, pending)| {
                pending.id == probe
                    && matches!(pending.stage, Stage::Identify { attempt: current } if current == attempt)
            })
            .map(|(at, _)| at.clone())
        else {
            return Vec::new();
        };
        let Some(pending) = self.take_live(state, &at) else {
            return Vec::new();
        };
        // The entry is out of the table and this call holds the only reference to it, so the
        // probe cannot be replaced while the host validates. Only the time can run out.
        if let Some(provider) = self.providers.get(attempt) {
            let answer = match result {
                // A provider that hangs uses up the chain's time, so its error arrives at the
                // deadline. It is the only report of which provider that was.
                Err(error) => Err(anyhow!(error)),
                Ok(value) if clock() < pending.deadline => identified(host, provider, &at, value),
                Ok(_) => Ok(None),
            };
            match answer.with_context(|| format!("project provider {}", provider.id)) {
                Ok(Some(repository)) if clock() < pending.deadline => {
                    self.repositories.insert(at, repository);
                    return Vec::new();
                },
                Ok(_) => {},
                Err(error) => {
                    Err::<(), _>(error).non_fatal();
                },
            }
        }
        self.ask(at, probe, pending.deadline, attempt + 1, clock())
    }

    /// Accept one half of a Git probe, in either order.
    pub fn finish_git(
        &mut self,
        state: &State,
        exit_code: Option<i32>,
        stdout: Vec<u8>,
        context: &BTreeMap<String, String>,
    ) {
        let (Some(kind), Some(cwd), Some(id)) = (
            context.get("git_probe"),
            context.get("cwd"),
            context
                .get("git_probe_id")
                .and_then(|id| id.parse::<u64>().ok()),
        ) else {
            return;
        };
        let at = Location::local(cwd);
        let Some(pending) = self.pending.get_mut(&at).filter(|pending| pending.id == id) else {
            return;
        };
        let Stage::Git { metadata, config } = &mut pending.stage else {
            return;
        };
        match kind.as_str() {
            METADATA => *metadata = Some((exit_code, stdout)),
            // A repository without matching keys exits with an error and has nothing to say.
            CONFIG if exit_code == Some(0) => *config = Some(stdout),
            CONFIG => *config = Some(Vec::new()),
            _ => return,
        }
        let complete = metadata.is_some() && config.is_some();
        if !complete && (state.is_settling() || is_live(state, &at)) {
            return;
        }
        if let Some(Pending {
            stage:
                Stage::Git {
                    metadata: Some((exit_code, metadata)),
                    config: Some(config),
                },
            ..
        }) = self.take_live(state, &at)
        {
            self.record(at, git_probe::repository(exit_code, &metadata, &config));
        }
    }

    /// Remove a probe, and return it if its result still describes a pane's checkout.
    fn take_live(&mut self, state: &State, at: &Location) -> Option<Pending> {
        let pending = self.pending.remove(at)?;
        (state.is_settling() || is_live(state, at)).then_some(pending)
    }

    fn record(&mut self, at: Location, outcome: ProbeOutcome) {
        let repository = match outcome {
            ProbeOutcome::Checkout(repository) => repository,
            ProbeOutcome::NotARepository => Repository::folder(&at.path),
            // This says nothing about the checkout, so what is known about it stands.
            ProbeOutcome::Failed => {
                if at.host.is_none() {
                    self.backoff.insert(at, BACKOFF);
                }
                return;
            },
        };
        let repository = repository.on_host(at.host.clone());
        self.repositories.insert(at, repository);
    }

    /// Read what remote hosts last probed for a few of their panes, unknown checkouts first.
    pub fn refresh_remote(&mut self, state: &State, host: &mut impl Host) {
        if state.is_settling() {
            return;
        }
        let remote: Vec<_> = state
            .all_panes()
            .filter(|pane| pane.host.is_some())
            .map(|pane| (pane.pane_id, pane.checkout_location()))
            .collect();
        if remote.is_empty() {
            return;
        }
        let cursor = self.remote_cursor % remote.len();
        let (known, unknown): (Vec<_>, Vec<_>) = remote[cursor..]
            .iter()
            .chain(&remote[..cursor])
            .partition(|(_, at)| {
                at.as_ref()
                    .is_some_and(|at| self.repositories.contains_key(at))
            });
        let due: Vec<_> = unknown.into_iter().chain(known).take(MAX_REMOTE).collect();
        self.remote_cursor = (cursor + due.len()) % remote.len();
        for (id, at) in due {
            let Some(at) = at.as_ref().filter(|at| !at.path.is_empty()) else {
                continue;
            };
            // A pending or failed read is asked for again on a later batch.
            if let Ok(TypedReply::GitProbe(Some(probe))) =
                host.command(PluginCommand::GetPaneGitProbe {
                    pane_id: PaneId::Terminal(TerminalId::new(*id)),
                    cwd: at.path.clone(),
                    refresh_token: None,
                })
            {
                // The far host probes on its own clock, so file the answer under what it read.
                self.record(
                    Location::new(Some(probe.host), probe.cwd),
                    git_probe::repository(probe.exit_code, &probe.metadata, &probe.config),
                );
            }
        }
    }

    /// Tell the host about the repositories if it has not accepted this set yet. On an error the
    /// caller holds its snapshot back and calls again.
    pub fn publish_locations(&mut self, state: &State, host: &mut impl Host) -> Result<()> {
        if state.is_settling() || self.published.as_ref() == Some(&self.repositories) {
            return Ok(());
        }
        host.command(PluginCommand::PublishProjectLocations(json!({
            "providers": self.providers,
            "locations": self.repositories,
        })))
        .context("publishing project locations")?;
        self.published = Some(self.repositories.clone());
        Ok(())
    }
}

fn live_locations(state: &State) -> BTreeSet<Location> {
    state
        .all_panes()
        .filter_map(|pane| pane.checkout_location())
        .collect()
}

/// Every local checkout once, those with an agent first.
fn local_locations(state: &State) -> Vec<Location> {
    let agents: BTreeSet<_> = state
        .snapshot()
        .panes
        .iter()
        .flatten()
        .filter(|pane| state.kind(pane).is_some())
        .filter_map(|pane| pane.checkout_location())
        .collect();
    let mut seen = BTreeSet::new();
    agents
        .into_iter()
        .chain(
            state
                .all_panes()
                .filter_map(|pane| pane.checkout_location()),
        )
        .filter(|at| at.host.is_none() && seen.insert(at.clone()))
        .collect()
}

fn is_live(state: &State, at: &Location) -> bool {
    state
        .all_panes()
        .any(|pane| pane.checkout_location().as_ref() == Some(at))
}

/// The repository a provider claimed, or `None` when it declined.
fn identified(
    host: &mut impl Host,
    provider: &ProjectProvider,
    at: &Location,
    value: Value,
) -> Result<Option<Repository>> {
    if matches!(value, Value::Null | Value::Bool(false)) {
        return Ok(None);
    }
    let reply = host.command(PluginCommand::ValidateProjectMatch(json!({
        "provider": provider.id,
        "generation": provider.generation,
        "cwd": at.path,
        "result": value,
    })))?;
    let TypedReply::ValidatedProjectMatch(matched) = reply else {
        return Err(anyhow!("unexpected reply to a project match"));
    };
    Ok(Some(Repository {
        root: matched.root,
        provider_identity: Some(matched.provider_identity),
        display_name: Some(matched.display_name),
        branch: matched.branch,
        ..Repository::default()
    }))
}

fn git_command(at: &Location, id: u64, kind: &str, argv: &[&str]) -> PluginCommand {
    PluginCommand::RunCommand(
        argv.iter().map(|arg| (*arg).to_owned()).collect(),
        BTreeMap::new(),
        at.path.clone().into(),
        BTreeMap::from([
            ("git_probe".to_owned(), kind.to_owned()),
            ("git_probe_id".to_owned(), id.to_string()),
            ("cwd".to_owned(), at.path.clone()),
        ]),
        None,
        None,
    )
}

#[cfg(test)]
#[path = "unit/probes.rs"]
mod tests;
