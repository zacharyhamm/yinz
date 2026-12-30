use crate::state::ProcessIdentity;
use crate::*;
use agent_proto::{
    agents::AgentPane,
    service_api,
    store::{self, Backend, SessionRows},
    wire,
};
use project_store::SdkBackend;
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Instant};
use yinz_plugin_sdk::{Capabilities, Host as SdkHost, Plugin};
use yinz_tile::prelude::*;
use yinz_types::plugin_data::{FetchRequest, WatchMode};
use yinz_types::project_provider::ProjectProvider;

type Map = BTreeMap<String, String>;
type Db<'a, 'b> = SdkBackend<'a, 'b>;
struct Turn<'a, 'b, 'c>(&'a Db<'b, 'c>);
impl crate::Host for Turn<'_, '_, '_> {
    fn command(&mut self, c: PluginCommand) -> Result<TypedReply> {
        self.0.command(c).map_err(|e| anyhow!("{e}"))
    }
}
fn logged<T, E: std::fmt::Display>(db: &Db, r: std::result::Result<T, E>) -> Option<T> {
    r.map_err(|e| db.log(&format!("agent-service: {e}"))).ok()
}
fn send(db: &Db, commands: impl IntoIterator<Item = PluginCommand>) {
    for c in commands {
        logged(db, db.command(c));
    }
}
fn message(id: u32, name: &str, payload: Value) -> PluginCommand {
    PluginCommand::MessageToPlugin(MessageToPlugin {
        destination_plugin_id: Some(PluginId::new(id)),
        message_name: name.into(),
        message_payload: Some(payload.to_string()),
        ..Default::default()
    })
}
fn arm(db: &Db) {
    send(db, [PluginCommand::SetTimeout(FractionalSeconds::new(5.))]);
}

#[derive(Default)]
pub struct AgentService {
    clock: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    retry: Option<Map>,
    live: Option<Service>,
}
impl AgentService {
    pub fn with_clock(clock: std::sync::Arc<std::sync::atomic::AtomicU64>) -> Self {
        Self {
            clock: Some(clock),
            ..Default::default()
        }
    }
}
/// Something this plugin received while it was starting, to handle when it has started.
enum Received {
    Event(Event),
    Pipe(PipeMessage),
}
/// A hook that nothing can judge before the first view, or what its pane did after it.
struct Waiting {
    pane: TerminalId,
    event: Event,
    at_ms: i64,
    /// The process that the pane had in the last report, if a report had shown the pane.
    process: Option<ProcessIdentity>,
    /// The pane in the settled view that the event belongs to. `None` until there is one.
    view: Option<AgentPane>,
}
impl Waiting {
    /// Whether the pane was rerun after this event. Every rerun gives the pane a new serial.
    fn is_before(&self, (serial, _): &ProcessIdentity) -> bool {
        serial.is_some() && self.process.as_ref().is_some_and(|(old, _)| old != serial)
    }
}
/// What the host answered while the plugin loaded, and what arrived since.
///
/// The host queues events while a plugin loads, so the answers are newer than the events that
/// come first. Showing them at once would take the service back to those events: a pane that was
/// already published would close and open again, and end its run. The queued events set the view
/// first, unpublished, and the answers then add what the events do not contain.
struct Startup {
    session: SessionInfo,
    lookups: BTreeMap<TerminalId, BootstrapLookup>,
    effects: Effects,
    /// These keep their order: a hook applied after its agent has left would bring the agent back.
    observations: Vec<Waiting>,
    held: Vec<Received>,
    /// The service's own hello came back, so every event that was queued before it has too.
    caught_up: bool,
}
struct Service {
    id: PluginId,
    startup: Option<Startup>,
    clock: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    state: State,
    runs: Runs,
    probes: Probes,
    usage: Usage,
    summaries: Summaries,
    completions: Completions,
    config: Map,
    env: Map,
    need_env: bool,
    need_agents: bool,
    need_projects: bool,
    prefixes: BTreeMap<u32, String>,
    watches: BTreeMap<&'static str, DataWatchId>,
    generation: u64,
    requests: BTreeMap<String, (Instant, Identify)>,
    restored: bool,
    defined: bool,
    dirty: bool,
}
impl Plugin for AgentService {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, config: Map, host: &mut SdkHost<'_>) {
        use EventType::*;
        let generation = host.context().plugin.generation;
        let db = SdkBackend::new(host);
        send(
            &db,
            [PluginCommand::Subscribe(
                [
                    ProjectProvidersChanged,
                    AgentProvidersChanged,
                    AgentEvent,
                    PaneUpdate,
                    TabUpdate,
                    CommandChanged,
                    CwdChanged,
                    SessionUpdate,
                    RunCommandResult,
                    WebRequestResult,
                    CustomMessage,
                    Timer,
                ]
                .into(),
            )],
        );
        let Some(TypedReply::PluginIds(ids)) = logged(&db, db.command(PluginCommand::GetPluginIds))
        else {
            self.retry = Some(config);
            arm(&db);
            return;
        };
        let Some(incarnation) = ids.session_incarnation else {
            db.log("agent-service: the host did not say which session this is");
            self.retry = Some(config);
            arm(&db);
            return;
        };
        let rows = SessionRows {
            host_id: ids.host_id,
            incarnation,
        };
        let mut s = Service {
            id: ids.plugin_id,
            startup: None,
            clock: self.clock.clone(),
            need_agents: true,
            need_projects: true,
            need_env: true,
            state: State::new(rows, vec![]),
            runs: Runs::default(),
            probes: Probes::default(),
            config,
            env: Map::new(),
            usage: Usage::default(),
            summaries: Summaries::default(),
            completions: Completions::default(),
            prefixes: Default::default(),
            watches: Default::default(),
            generation,
            requests: Default::default(),
            restored: false,
            defined: false,
            dirty: false,
        };
        s.read_host(&db);
        s.startup = s.bootstrap_answers(&db).map(|(session, lookups)| Startup {
            session,
            lookups,
            effects: Effects::default(),
            observations: Vec::new(),
            held: Vec::new(),
            caught_up: false,
        });
        arm(&db);
        send(&db, [PluginCommand::MessageToPlugin(service_api::hello())]);
        self.live = Some(s);
    }
    fn unload(&mut self, host: &mut SdkHost<'_>) {
        self.retry = None;
        if let Some(mut s) = self.live.take() {
            let db = SdkBackend::new(host);
            logged(&db, s.runs.persist(&db));
            for watch_id in s.watches.into_values() {
                logged(&db, db.command(PluginCommand::DataUnwatch { watch_id }));
            }
        }
    }
    fn update(&mut self, event: Event, host: &mut SdkHost<'_>) -> bool {
        if matches!(event, Event::Timer(_))
            && let Some(config) = self.retry.take()
        {
            self.load(config, host);
            return false;
        }
        if let Some(s) = &mut self.live {
            s.update(event, &SdkBackend::new(host));
        }
        false
    }
    fn pipe(&mut self, m: PipeMessage, host: &mut SdkHost<'_>) -> bool {
        if let Some(s) = &mut self.live {
            s.pipe(m, &SdkBackend::new(host));
        }
        false
    }
}
impl Service {
    fn now(&self) -> i64 {
        self.clock.as_ref().map_or_else(
            || now_ms().get(),
            |clock| clock.load(std::sync::atomic::Ordering::Relaxed) as i64,
        )
    }

    fn project_providers(&mut self, db: &Db, v: Vec<ProjectProvider>) {
        self.need_projects = false;
        self.requests.clear();
        let steps = self
            .probes
            .providers_changed(&self.state, v, Instant::now());
        self.steps(db, steps);
    }

    /// Read what the service needs from the host and could not read yet.
    fn read_host(&mut self, db: &Db) {
        if self.need_env
            && let Some(TypedReply::StringMap(env)) = logged(
                db,
                db.command(PluginCommand::GetSessionEnvironmentVariables),
            )
        {
            self.env = env;
            self.need_env = false;
        }
        if self.need_agents
            && let Some(TypedReply::AgentProviders(v)) =
                logged(db, db.command(PluginCommand::GetAgentProviders))
        {
            self.need_agents = false;
            self.state.replace_providers(v);
        }
        if self.need_projects
            && let Some(TypedReply::ProjectProviders(v)) =
                logged(db, db.command(PluginCommand::GetProjectProviders))
        {
            self.project_providers(db, v);
        }
        if !self.defined {
            self.defined = logged(db, db.define_all(&store::shared_defs())).is_some();
        }
        let rows = self.state.rows();
        for (name, request) in [
            ("projects", FetchRequest::entity("project")),
            ("tab projects", rows.tab_projects_request()),
            ("kinds", rows.kinds_request()),
        ] {
            if !self.watches.contains_key(name)
                && let Some(handle) = logged(db, db.watch(&request, WatchMode::Rows))
            {
                self.watches.insert(name, handle.watch_id);
            }
        }
    }
    /// The current session and what runs in its panes, once the host knows the session's tabs.
    fn bootstrap_answers(
        &self,
        db: &Db,
    ) -> Option<(SessionInfo, BTreeMap<TerminalId, BootstrapLookup>)> {
        let Ok(TypedReply::SessionList(list)) = db.command(PluginCommand::GetSessionList) else {
            return None;
        };
        let session = list
            .live_sessions
            .into_iter()
            .find(|s| s.is_current_session && !s.tabs.is_empty())?;
        let mut lookups = BTreeMap::new();
        for p in session.panes.panes.values().flatten() {
            if let PaneId::Terminal(id) = p.id {
                let command =
                    match db.command(PluginCommand::GetPaneRunningCommand { pane_id: p.id }) {
                        Ok(TypedReply::Strings(argv)) => Some(argv),
                        _ => None,
                    };
                let cwd = lookup_cwd(db, p.id);
                lookups.insert(id, BootstrapLookup { command, cwd });
            }
        }
        Some((session, lookups))
    }
    fn bootstrap(
        &mut self,
        db: &Db,
        session: SessionInfo,
        lookups: BTreeMap<TerminalId, BootstrapLookup>,
    ) -> Effects {
        if self.state.bootstrapped() || self.state.is_settling() {
            return Effects::default();
        }
        let (effects, r) = self.state.bootstrap(Some(session), lookups, db);
        self.dirty = logged(db, r).is_none();
        effects
    }
    /// Complete the view with the observations that waited for it and show it for the first time.
    /// Then handle everything else that waited.
    fn finish_startup(&mut self, db: &Db) {
        self.part_from_replaced(&Effects::default());
        let Some(startup) = self.startup.take() else {
            return;
        };
        let mut effects = startup.effects;
        effects.append(self.bootstrap(db, startup.session, startup.lookups));
        self.apply(db, effects);
        let mut late_settings = runs::LateSettings::new();
        for waiting in startup.observations {
            if let Some(effects) = self.observe(waiting.event, db, &mut late_settings) {
                self.apply(db, effects);
            }
        }
        // Without this, an agent that has left would be shown until the first timer.
        if !self.state.is_settling() {
            for id in self.state.pending_release.clone() {
                self.look_up_command(db, TerminalId::new(id));
            }
        }
        self.publish(db, false, None);
        for received in startup.held {
            match received {
                Received::Event(event) => self.update(event, db),
                Received::Pipe(message) => self.pipe(message, db),
            }
        }
    }
    /// Take the observations of replaced processes out of those that wait. What such a process did
    /// is not the new one's, but its hooks still belong in the history.
    fn part_from_replaced(&mut self, effects: &Effects) {
        let Some(startup) = &mut self.startup else {
            return;
        };
        let mut replaced = BTreeMap::<_, Vec<_>>::new();
        for mut waiting in std::mem::take(&mut startup.observations) {
            let pane = waiting.pane;
            let is_replaced = waiting.view.is_some()
                && effects.panes.contains(&(pane, PaneChange::Replaced))
                || waiting.is_before(&self.state.process_identity(pane.get()));
            if !is_replaced {
                if waiting.view.is_none()
                    && let Some(view) = self.state.settled_pane(pane)
                {
                    waiting.view = Some(view.clone());
                    waiting.process = Some(self.state.process_identity(pane.get()));
                }
                startup.observations.push(waiting);
            } else if let Event::AgentEvent(event) = waiting.event {
                let hook = (event, waiting.at_ms, waiting.view);
                replaced.entry(pane).or_default().push(hook);
            }
        }
        for hooks in replaced.into_values() {
            self.runs.keep_replaced(&self.state, hooks);
        }
    }
    /// Take in what arrives before the queued events have ended. Returns it once they have.
    fn receive(&mut self, received: Received, db: &Db) -> Option<Received> {
        let at_ms = self.now();
        let Some(startup) = &mut self.startup else {
            return Some(received);
        };
        match received {
            Received::Pipe(message)
                if service_api::is_hello(&message)
                    && matches!(message.source, PipeSource::Plugin(id) if id == self.id) =>
            {
                startup.caught_up = true;
            },
            // The first timer was set before the hello was sent and fires much later. It ends the
            // startup if the hello was lost.
            Received::Event(Event::Timer(_)) => {
                self.finish_startup(db);
                return Some(received);
            },
            Received::Event(event) if is_observation(&event) => {
                // After a rerun, only a hook of the new process holds the later events of the pane.
                if let Some(pane) = observed_pane(&event)
                    && let process = self.state.process_identity(pane.get())
                    && (matches!(event, Event::AgentEvent(_))
                        || startup
                            .observations
                            .iter()
                            .any(|held| held.pane == pane && !held.is_before(&process)))
                {
                    let is_reported = self.state.live_terminals().contains(&pane.get());
                    startup.observations.push(Waiting {
                        pane,
                        event,
                        at_ms,
                        process: is_reported.then_some(process),
                        view: self.state.settled_pane(pane).cloned(),
                    });
                } else if let Some(effects) = self.observe(event, db, &mut Default::default()) {
                    logged(db, self.state.apply_cleanup(db));
                    self.part_from_replaced(&effects);
                    if let Some(startup) = &mut self.startup {
                        startup.effects.append(effects);
                    }
                }
            },
            received => {
                // The host ends a CLI pipe when this callback returns, unless it is blocked. The
                // handler unblocks it with its answer.
                if let Received::Pipe(message) = &received
                    && let Some(pipe) = answered_cli_pipe(message)
                {
                    send(db, [PluginCommand::BlockCliPipeInput(pipe.to_owned())]);
                }
                startup.held.push(received);
            },
        }
        if self.startup.as_ref().is_some_and(|s| s.caught_up) && !self.state.is_settling() {
            self.finish_startup(db);
        }
        None
    }
    fn apply(&mut self, db: &Db, e: Effects) {
        for (id, change) in &e.panes {
            if matches!(change, PaneChange::Replaced) {
                self.probes.replaced(&self.state, *id);
            }
        }
        self.summaries.apply(&self.state, &e);
        for (id, change) in &e.panes {
            if let PaneChange::Prompt {
                submitted: Some(prompt),
                ..
            } = change
                && let Some((pane, _)) = self.state.visible_agent(id.get())
                && (self.state.snapshot().manual_kinds.contains_key(&id.get())
                    || pane.agent.is_some()
                    || pane.detected.is_some())
                && let Some(title) = agent_proto::agents::prompt_title(prompt)
            {
                send(db, [PluginCommand::RenameTerminalPane(*id, title)]);
            }
        }
        for w in &e.waiting {
            send(
                db,
                [PluginCommand::Notify(
                    w.text.clone(),
                    Some(PaneId::Terminal(w.pane)),
                    None,
                )],
            );
        }
        logged(db, self.state.apply_cleanup(db));
        if !self.state.owner().is_known() || self.state.is_settling() {
            return;
        }
        if !self.restored {
            self.restored = logged(db, self.runs.restore(&self.state, db)).is_some();
        }
        // A failed row must not stop the other restored runs from settling.
        {
            let (commands, r) = self.runs.settle(&self.state, &e, self.now(), db);
            send(db, commands);
            logged(db, r);
            for id in self.runs.take_finished() {
                self.summary(db, SummaryTarget::Run(id), None);
            }
        }
        let steps = self.probes.resolve(&self.state, Instant::now());
        self.steps(db, steps);
    }
    fn steps(&mut self, db: &Db, steps: Vec<ProbeStep>) {
        for step in steps {
            match step {
                ProbeStep::Command(c) => {
                    if logged(db, db.command(c.clone())).is_none()
                        && let PluginCommand::RunCommand(_, _, _, ctx, _, _) = c
                    {
                        self.probes.finish_git(&self.state, None, vec![], &ctx);
                    }
                },
                ProbeStep::Identify(q) => {
                    let id = format!("identify-{}-{}-{}", self.generation, q.probe, q.attempt);
                    send(
                        db,
                        [message(
                            q.provider.plugin_id,
                            "yinz_rpc_call",
                            json!({"version":1,"call_id":id,"name":format!("project-identify:{}",q.provider.id),"payload":q.cwd}),
                        )],
                    );
                    self.requests.insert(id, (Instant::now() + q.timeout, q));
                },
            }
        }
    }
    fn identify(&mut self, db: &Db, id: &str, result: std::result::Result<Value, String>) {
        if let Some((_, q)) = self.requests.remove(id) {
            let steps = self.probes.finish_identify(
                &self.state,
                &mut Turn(db),
                Instant::now,
                q.probe,
                q.attempt,
                result,
            );
            self.steps(db, steps);
        }
    }
    fn publish(
        &mut self,
        db: &Db,
        force: bool,
        subscription: Option<service_api::Subscription<'_>>,
    ) {
        logged(db, self.runs.persist(db));
        if logged(
            db,
            self.probes.publish_locations(&self.state, &mut Turn(db)),
        )
        .is_none()
        {
            if let Some(request) = subscription
                && let Some(messages) = logged(db, self.state.reply_to_subscription(request))
            {
                send(db, messages.into_iter().map(PluginCommand::MessageToPlugin));
            }
            return;
        }
        if !self.state.is_settling() {
            let live = self.state.live_terminals();
            self.prefixes.retain(|id, _| live.contains(id));
            for pane in self.state.all_panes() {
                let id = pane.pane_id;
                let prefix = pane
                    .checkout_location()
                    .and_then(|at| self.probes.repositories().get(&at)?.checkout_label());
                if self.prefixes.get(&id) != prefix.as_ref()
                    && logged(
                        db,
                        db.command(PluginCommand::SetPaneTitlePrefix {
                            pane_id: PaneId::Terminal(TerminalId::new(id)),
                            prefix: prefix.clone(),
                        }),
                    )
                    .is_some()
                {
                    if let Some(label) = prefix {
                        self.prefixes.insert(id, label);
                    } else {
                        self.prefixes.remove(&id);
                    }
                }
            }
        }
        let (weekly_remaining_by_pane, weekly_stale_by_pane) = self.usage.by_pane(&self.state);
        let data = Enrichment {
            repositories: self.probes.repositories().clone(),
            summaries: self.summaries.by_pane(),
            runs: self.runs.headers(),
            weekly_remaining_by_pane,
            weekly_stale_by_pane,
        };
        if let Some(messages) = logged(db, self.state.publish(data, force, subscription)) {
            send(db, messages.into_iter().map(PluginCommand::MessageToPlugin));
        }
    }
    /// Apply an event about this session's panes to the state. `None` if there is nothing to
    /// publish yet.
    fn observe(
        &mut self,
        event: Event,
        db: &Db,
        late_settings: &mut runs::LateSettings,
    ) -> Option<Effects> {
        Some(match event {
            Event::PaneUpdate(p) => {
                self.state.stage_panes(p);
                return None;
            },
            Event::TabUpdate(t) => self.state.settle_tabs(&t),
            Event::SessionUpdate(list, _) => {
                let s = list
                    .into_iter()
                    .find(|s| s.is_current_session && !s.tabs.is_empty())?;
                if self.state.owner().is_known() && s.name != self.state.owner().yinz_session_name {
                    self.probes.invalidate();
                    self.requests.clear();
                    self.summaries.cancel_requests();
                }
                let (e, r) = self.state.session_update(Some(s), None, db);
                self.dirty |= logged(db, r).is_none();
                e
            },
            Event::CommandChanged(PaneId::Terminal(pane), argv, is_foreground, _) => {
                self.state.observe_event(Observation::Command {
                    pane,
                    argv,
                    is_foreground,
                })
            },
            Event::CwdChanged(PaneId::Terminal(pane), path, _) => {
                self.state.observe_event(Observation::Cwd {
                    pane,
                    cwd: path.to_string_lossy().into_owned(),
                })
            },
            Event::AgentEvent(event) => {
                let at = self.now();
                if wire::AgentHook::from_json(&event.raw).is_err() {
                    return None;
                }
                let e = self.state.observe_event(Observation::Hook(event.clone()));
                let (cmd, r) =
                    self.runs
                        .record_in_batch(&self.state, &event, at, db, late_settings);
                send(db, cmd);
                logged(db, r);
                e
            },
            _ => return None,
        })
    }
    fn update(&mut self, event: Event, db: &Db) {
        let Some(Received::Event(event)) = self.receive(Received::Event(event), db) else {
            return;
        };
        let refresh_remote = matches!(event, Event::CwdChanged(..));
        let mut force = false;
        let e = match event {
            event if is_observation(&event) => {
                match self.observe(event, db, &mut Default::default()) {
                    Some(e) => e,
                    None => return,
                }
            },
            Event::AgentProvidersChanged(v) => {
                self.need_agents = false;
                self.state.replace_providers(v);
                Effects::default()
            },
            Event::ProjectProvidersChanged(v) => {
                self.project_providers(db, v);
                Effects::default()
            },
            Event::PluginDataChanged { watch_id, .. }
                if self.watches.values().any(|id| *id == watch_id) =>
            {
                self.dirty = logged(db, self.state.refresh_metadata(db)).is_none();
                force = true;
                Effects::default()
            },
            Event::RunCommandResult(code, out, _, ctx) => {
                self.probes.finish_git(&self.state, code, out, &ctx);
                Effects::default()
            },
            Event::WebRequestResult(status, _, body, ctx) => {
                if let Some(cmd) = self.completions.finish(status, &body, &ctx) {
                    send(db, cmd);
                } else if let Some(target) = self.summaries.target(&ctx) {
                    self.summary(db, target, Some((status, &body, &ctx)));
                }
                Effects::default()
            },
            Event::CustomMessage(name, payload) if name == "agent-response" => {
                if let Ok(v) = serde_json::from_str::<Value>(&payload)
                    && let Some(id) = v["id"].as_str()
                {
                    self.usage
                        .finish(id, Ok(v["response"].clone()), Instant::now());
                }
                Effects::default()
            },
            Event::Timer(t) => {
                arm(db);
                self.tick(db, ElapsedMillis::new((t.get() * 1000.) as u64));
                Effects::default()
            },
            _ => return,
        };
        self.apply(db, e);
        if refresh_remote {
            self.probes.refresh_remote(&self.state, &mut Turn(db));
        }
        self.publish(db, force, None);
    }
    /// Read what runs in a pane now. This releases an agent that has left the pane.
    fn look_up_command(&mut self, db: &Db, pane: TerminalId) {
        if let Ok(TypedReply::Strings(argv)) = db.command(PluginCommand::GetPaneRunningCommand {
            pane_id: PaneId::Terminal(pane),
        }) {
            let e = self.state.observe_event(Observation::CommandLookup {
                pane,
                argv: Some(argv),
            });
            self.apply(db, e);
        }
    }
    fn tick(&mut self, db: &Db, elapsed: ElapsedMillis) {
        self.read_host(db);
        if !self.state.bootstrapped()
            && !self.state.is_settling()
            && let Some((session, lookups)) = self.bootstrap_answers(db)
        {
            let effects = self.bootstrap(db, session, lookups);
            self.apply(db, effects);
        }
        if self.dirty || self.state.can_import() {
            self.dirty = logged(db, self.state.refresh_metadata(db)).is_none();
        }
        let now = Instant::now();
        for id in self
            .requests
            .iter()
            .filter(|(_, (end, _))| *end <= now)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
        {
            self.identify(db, &id, Err("provider timed out".into()));
        }
        send(db, self.completions.tick());
        self.summaries.tick(&self.state, elapsed);
        logged(
            db,
            self.usage.dispatch(&self.state, now, |cmd| {
                db.command(cmd).map_err(|error| {
                    db.log(&format!("agent-service: {error}"));
                    error.to_string()
                })
            }),
        );
        let steps = self.probes.tick(&self.state, &mut Turn(db), now, elapsed);
        self.steps(db, steps);
        if self.state.is_settling() {
            return;
        }
        let mut readings = BTreeMap::new();
        for id in self.state.live_terminals() {
            let pane = TerminalId::new(id);
            let pane_id = PaneId::Terminal(pane);
            if self.state.pending_release.contains(&id)
                || self
                    .state
                    .all_panes()
                    .any(|p| p.pane_id == id && p.command.is_none())
            {
                self.look_up_command(db, pane);
            }
            if self
                .state
                .all_panes()
                .any(|p| p.pane_id == id && p.cwd.is_none())
                && let Some(cwd) = lookup_cwd(db, pane_id)
            {
                let e = self
                    .state
                    .observe_event(Observation::ReplacementCwd { pane, cwd });
                self.apply(db, e);
            }
            if self.state.visible_agent(id).is_some()
                && let Ok(TypedReply::Scrollback(Some(r))) =
                    db.command(PluginCommand::GetPaneScrollback {
                        pane_id,
                        get_full_scrollback: false,
                    })
            {
                readings.insert(pane, r);
            }
        }
        send(db, self.state.sample_activity(&readings, elapsed));
    }
    fn summary(&mut self, db: &Db, target: SummaryTarget, reply: Option<(u16, &[u8], &Map)>) {
        let id = match &target {
            SummaryTarget::Run(id) => Some(id.clone()),
            SummaryTarget::Pane(id) => self.runs.run_on(*id).map(str::to_owned),
        };
        let now = self.now();
        let mut work = |run: Option<&mut agent_proto::agents::AgentRun>| {
            let input = SummaryInput {
                state: &self.state,
                repositories: self.probes.repositories(),
                config: &self.config,
                env: &self.env,
                now_ms: now,
            };
            if let Some((status, body, ctx)) = reply {
                return self
                    .summaries
                    .finish(&self.state, status, body, ctx, run, now);
            }
            match target {
                SummaryTarget::Pane(p) => {
                    self.summaries.summarize_pane(input, &mut Turn(db), p, run)
                },
                SummaryTarget::Run(_) => {
                    run.map_or_else(Vec::new, |r| self.summaries.summarize_run(input, r))
                },
            }
        };
        if let Some(id) = id {
            if let Some(Some(commands)) = logged(db, self.runs.edit(&id, db, |run| work(Some(run))))
            {
                send(db, commands);
            }
        } else {
            send(db, work(None));
        }
    }
    fn cli_action(&mut self, r: wire::Mutation, caller: Option<PaneId>, db: &Db) -> Result<Value> {
        match r.op.as_str() {
            "agent_history_repair_snapshot" => {
                let id = r.args["run_id"].as_str().context("missing run_id")?;
                serde_json::to_value(self.runs.repair_snapshot(id, db)?)
                    .context("encoding repair snapshot")
            },
            "agent_history_repair" => {
                let request = serde_json::from_value(r.args).context("decoding repair request")?;
                serde_json::to_value(self.runs.repair(request, self.now(), db)?)
                    .context("encoding repair report")
            },
            _ => operation(
                &mut self.state,
                self.probes.repositories(),
                &mut Turn(db),
                db,
                &r.op,
                &r.args,
                caller,
            ),
        }
    }
    fn pipe(&mut self, m: PipeMessage, db: &Db) {
        let Some(Received::Pipe(m)) = self.receive(Received::Pipe(m), db) else {
            return;
        };
        let payload = m.payload.as_deref().unwrap_or_default();
        match m.name.as_str() {
            "agent_action" => {
                let request = serde_json::from_str::<wire::Mutation>(payload);
                match m.source {
                    PipeSource::Cli(pipe) => {
                        let result = request.map_err(|e| e.to_string()).and_then(|r| {
                            self.cli_action(r, m.pane_id, db).map_err(|e| e.to_string())
                        });
                        let reply = match result {
                            Ok(data) => json!({"ok":true,"data":data}),
                            Err(error) => json!({"ok":false,"error":error}),
                        };
                        send(
                            db,
                            [
                                PluginCommand::CliPipeOutput(pipe.clone(), format!("{reply}\n")),
                                PluginCommand::UnblockCliPipeInput(pipe),
                            ],
                        );
                    },
                    PipeSource::Plugin(id) => {
                        if let Ok(r) = request
                            && !r.request_id.is_empty()
                        {
                            send(
                                db,
                                [message(
                                    id.get(),
                                    "yinz_rpc_reply",
                                    json!({"version":1,"call_id":r.request_id,"result":{"ok":false,"error":"agent operations require a CLI caller"}}),
                                )],
                            );
                        }
                    },
                    _ => return,
                }
            },
            wire::COMPLETE => send(db, self.completions.start(&m, &self.config, &self.env)),
            wire::AGENT_REFRESH => {
                let steps = self
                    .probes
                    .refresh(&self.state, &mut Turn(db), Instant::now());
                self.steps(db, steps);
            },
            wire::AGENT_SUMMARIZE => {
                if let Ok(r) = serde_json::from_str::<wire::SummarizeRequest>(payload) {
                    if let Some(p) = r.pane_id {
                        self.summary(db, SummaryTarget::Pane(TerminalId::new(p)), None);
                    } else if let Some(id) = r.run_id {
                        self.summary(db, SummaryTarget::Run(id), None);
                    }
                }
            },
            "yinz_rpc_reply" => {
                if let PipeSource::Plugin(source) = m.source
                    && let Ok(v) = serde_json::from_str::<Value>(payload)
                    && v["version"] == 1
                    && let Some(id) = v["call_id"].as_str()
                    && self
                        .requests
                        .get(id)
                        .is_some_and(|(_, q)| q.provider.plugin_id == source.get())
                {
                    self.identify(
                        db,
                        id,
                        v.get("result")
                            .cloned()
                            .ok_or_else(|| v["error"].to_string()),
                    );
                }
            },
            _ => {
                if let Some(sub) = service_api::decode_subscription(&m) {
                    self.publish(db, false, Some(sub));
                }
                return;
            },
        }
        self.publish(db, false, None);
    }
}
/// Whether [`Service::observe`] handles this event.
fn is_observation(event: &Event) -> bool {
    matches!(
        event,
        Event::PaneUpdate(_)
            | Event::TabUpdate(_)
            | Event::SessionUpdate(..)
            | Event::CommandChanged(..)
            | Event::CwdChanged(..)
            | Event::AgentEvent(_)
    )
}
/// The pane of an event about one terminal pane.
fn observed_pane(event: &Event) -> Option<TerminalId> {
    match event {
        Event::CommandChanged(PaneId::Terminal(pane), ..)
        | Event::CwdChanged(PaneId::Terminal(pane), ..) => Some(*pane),
        Event::AgentEvent(event) => Some(event.pane_id),
        _ => None,
    }
}
/// The CLI pipe of a message that [`Service::pipe`] always answers and then unblocks.
fn answered_cli_pipe(message: &PipeMessage) -> Option<&str> {
    let PipeSource::Cli(pipe) = &message.source else {
        return None;
    };
    match message.name.as_str() {
        "agent_action" => Some(pipe),
        // The end of the caller's input is not a request.
        wire::COMPLETE if message.payload.is_some() => Some(pipe),
        _ => None,
    }
}
fn lookup_cwd(db: &Db, pane_id: PaneId) -> Option<String> {
    match db.command(PluginCommand::GetPaneCwd { pane_id }) {
        Ok(TypedReply::String(cwd)) if !cwd.is_empty() => Some(cwd),
        _ => None,
    }
}
