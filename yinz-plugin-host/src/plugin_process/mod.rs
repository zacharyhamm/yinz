//! Each supervised client lives on its pinned thread. Only host-owned state travels.
pub(crate) mod client;
mod spec;
pub use spec::probe_manifest;
pub(crate) mod workers;
pub(crate) use spec::{Recipe, RunnerSpec};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};
use yinz_plugin_protocol::v1::{self as v, Operation as Op};

use client::runner::{
    Actor, Client, Entry, EvalError, Group, Initialization, LifecycleResult, LogBuffer, Outcome,
};
use client::{InterruptHandle, NotSent};
use serde_json::Value;
use yinz_bus::global_async_runtime::get_tokio_runtime;
use yinz_bus::thread_bus::PluginReplies;
use yinz_runtime::errors::prelude::*;
use yinz_types::data::{
    CommandType, Event, EventType, PermissionStatus, PipeMessage, PluginCommand,
};
use yinz_types::input::actions::ActionKind;

use crate::plugin_map::{PluginEnv, CANCELLED_BY_HOST};
#[cfg(test)]
use crate::response::DecodedResponse;
#[cfg(test)]
use crate::yinz_exports::run_plugin_command;
use crate::PluginInstruction;
use yinz_plugin_protocol::{
    postcard::{ActionCompletion, Granted, PendingCommand},
    TypedReply,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventAdmission {
    Standard,
    DetachedKeybinds,
    LayoutImport,
    StatusActivation(u64),
    MenuActivation(yinz_types::internal_ids::ContextMenuRequestId),
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_generation() -> Result<u64> {
    NEXT_GENERATION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| anyhow!("plugin generation exhausted"))
}

thread_local! {
    static RUNTIMES: RefCell<HashMap<u64, Client>> = RefCell::new(HashMap::new());
}

#[cfg(test)]
pub(crate) fn runtime_count() -> usize {
    RUNTIMES.with(|runtimes| runtimes.borrow().len())
}

// The SDK restores this private pair on each deferred callback. Guest APIs still see the number.
fn actor_context(client: crate::ClientId) -> Actor {
    Actor {
        id: client.get(),
        generation: client
            .generation()
            .map(|generation| uuid::Uuid::from_bytes(generation.0).to_string()),
    }
}

type HostEnv = Arc<Mutex<Option<PluginEnv>>>;

struct EnvScope<'a> {
    env: &'a mut Option<PluginEnv>,
    host: HostEnv,
    previous: crate::ClientId,
}

impl Drop for EnvScope<'_> {
    fn drop(&mut self) {
        *self.env = self
            .host
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(env) = self.env {
            env.client_id = self.previous;
        }
    }
}

fn check_host_cancellation(env: &PluginEnv, generation: u64) -> Result<()> {
    if env.cancel.load(Ordering::Acquire) {
        // Before callback entry the watcher is inactive. Remember why this
        // manifest worker stopped even if parent cleanup clears shared cancel.
        // Parents still need their untripped latch to run cleanup.
        if env.plugin_config.manifest.is_some()
            && env
                .workers
                .as_ref()
                .is_some_and(|workers| workers.parent_generation != generation)
        {
            env.cancel_tripped.store(true, Ordering::Release);
        }
        bail!(CANCELLED_BY_HOST);
    }
    Ok(())
}

/// What the watcher of a process needs to know of its instance. `cancel` is shared by every client
/// of the plugin and `client_cancel` by every plugin of the client, so neither can carry this.
pub(crate) struct Activity {
    /// When the call that is running now started.
    call: Option<Instant>,
    /// When the watcher saw that the client had left.
    departed: Option<Instant>,
    /// Whether this is a parent whose `load` has returned. Only then can it have state to save,
    /// which is what the grace is for. A worker's client token is its parent's order to stop.
    loaded: bool,
    /// How long a call may go on after the client has left, before it is interrupted.
    grace: Duration,
}

impl Activity {
    fn new() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            call: None,
            departed: None,
            loaded: false,
            grace: crate::plugin_bridge::UNLOAD_GRACE,
        }))
    }

    /// Whether the running call must end because the client has left.
    fn overstayed(&self, call: Instant, now: Instant) -> bool {
        self.departed.is_some_and(|departed| {
            !self.loaded || now.saturating_duration_since(call.max(departed)) >= self.grace
        })
    }
}

pub(crate) fn lock_activity(activity: &Mutex<Activity>) -> std::sync::MutexGuard<'_, Activity> {
    activity.lock().unwrap_or_else(|error| error.into_inner())
}

struct ActiveScope(Arc<Mutex<Activity>>);
impl Drop for ActiveScope {
    fn drop(&mut self) {
        lock_activity(&self.0).call = None;
    }
}

#[cfg(test)]
use describe_observation::{Event as Report, Probe};
#[cfg(test)]
pub(crate) use tests::{describe_observation, preparation_observation, source_observation};

pub struct PluginProcess {
    #[cfg(test)]
    pub(crate) probe: Probe,
    env: Option<PluginEnv>,
    host: HostEnv,
    generation: u64,
    thread: ThreadId,
    replies: Option<PluginReplies>,
    interrupt: InterruptHandle,
    watcher: tokio::task::JoinHandle<()>,
    activity: Arc<Mutex<Activity>>,
    client_cancel: Arc<AtomicBool>,
    /// Set when cleanup starts, on the executor thread. Its hooks run although the client has
    /// left, while everything else still takes the instance for gone.
    closing: bool,
    #[cfg(test)]
    cleanup_probe: Option<peer::CleanupProbe>,
    label: String,
    disposed: bool,
    /// Every client the plugin keeps render state for, with its last frame.
    render_owners: HashMap<crate::ClientId, Option<KeptFrame>>,
    first_render_started: Option<Instant>,
    // The tab bar measures ribbon edges using its last delivered mode, even for shared renders.
    pub(crate) ribbon_arrows: Option<bool>,
    skipped_events: SkippedEvents,
    withheld_actions: Vec<ActionKind>,
    typed_events: bool,
}

pub(crate) fn withheld_actions(env: &PluginEnv) -> Vec<ActionKind> {
    let hidden = env.workers.as_ref().map_or(&[][..], |w| w.hidden_actions);
    let Some(ready) = &env.runner else {
        return hidden.to_vec();
    };
    if env.builtin_sdk || ready.runner.name != yinz_plugin_protocol::SDK_RUNNER {
        return hidden.to_vec();
    }
    // An unreadable SDK version counts as the oldest.
    let sdk = semver::Version::parse(&ready.runner.version).ok();
    let mut withheld = yinz_plugin_protocol::withheld_action_kinds(|added| {
        sdk.as_ref()
            .is_some_and(|sdk| semver::Version::parse(added).is_ok_and(|added| *sdk >= added))
    });
    for kind in hidden {
        if !withheld.contains(kind) {
            withheld.push(*kind);
        }
    }
    withheld
}

fn encode_for(withheld: &[ActionKind], event: &Event, typed: bool, worker: bool) -> Result<Op> {
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    let _codec = crate::delivery::probe::time(crate::delivery::Phase::Codec);
    let event = yinz_plugin_protocol::withhold_actions(event, withheld);
    if typed {
        let event = Box::new(event.into_owned());
        Ok(if worker {
            Op::WorkerEvent { event }
        } else {
            Op::ParentUpdate { event }
        })
    } else {
        let delivery = v::Event {
            event: crate::event::event_to_json(&event)?,
        };
        Ok(if worker {
            Op::Event(delivery)
        } else {
            Op::Update(delivery)
        })
    }
}

/// The types of the events that could not be sent. Each is logged once: a lasting cause would
/// otherwise repeat the line with every event.
#[derive(Default)]
struct SkippedEvents(HashSet<EventType>);

impl SkippedEvents {
    fn note(&mut self, tag: &str, event: EventType, error: &anyhow::Error) {
        if self.0.insert(event) {
            publish_error(
                tag,
                &format!(
                    "skipped the event {event}, which cannot be sent: {error:#} \
                     (further skips of this event are not logged)"
                ),
            );
        }
    }
}

/// A client's last frame. The pane can drop or crop a frame when the client's size changes, and a
/// plugin that has nothing new to draw answers the resize with `Unchanged`; the host sends this
/// one again then.
pub(crate) struct KeptFrame {
    /// (rows, columns)
    size: (usize, usize),
    pub(crate) bytes: Vec<u8>,
    pub(crate) ribbon_arrows: Option<bool>,
}

fn log_tag(identity: &str, label: &str, path: &Path) -> String {
    let mut tag = format!("{identity} [{}:", label.escape_debug());
    for c in path.to_string_lossy().chars() {
        if c.is_control() {
            tag.extend(c.escape_default());
        } else {
            tag.push(c);
        }
    }
    tag.push(']');
    tag
}

fn stderr_tag(base: &str, generation: u64, worker: Option<&str>) -> String {
    let mut tag = format!("{base} [generation={generation}]");
    if let Some(name) = worker {
        tag.push_str(" [worker=\"");
        for c in name.chars() {
            match c {
                ']' => tag.push_str("\\u{5d}"),
                '"' | '\\' => tag.extend(c.escape_default()),
                c if c.is_control() => tag.extend(c.escape_default()),
                c => tag.push(c),
            }
        }
        tag.push_str("\"]");
    }
    tag.push_str(" [stderr]");
    tag
}

pub(crate) fn publish_error(tag: &str, error: &str) {
    for line in error.lines() {
        if line.starts_with(tag) {
            log::error!("{line}");
        } else {
            log::error!("{tag} {line}");
        }
    }
}

fn publish(tag: &str, text: &str) {
    for line in text.lines() {
        log::info!("{tag} {line}");
    }
}

/// A callback can enter an actor, perform several operations and leave via
/// any of their errors. Keep their captures until the original drain point.
pub(crate) struct Callback<'a> {
    #[cfg(test)]
    pub(crate) probe: Probe,
    pub(crate) worker: Group<'a>,
    #[cfg(test)]
    capture_path: Option<std::path::PathBuf>,
    env: Option<&'a mut Option<PluginEnv>>,
    host: HostEnv,
    pub(crate) client: crate::ClientId,
    pub(crate) entered: bool,
    pub(crate) output: String,
    pub(crate) logs: LogBuffer,
}

impl<'a> Callback<'a> {
    fn new(
        runtime: &'a mut Client,
        env: Option<&'a mut Option<PluginEnv>>,
        host: HostEnv,
        client: crate::ClientId,
    ) -> Self {
        Self {
            #[cfg(test)]
            probe: Probe::default(),
            worker: runtime.group(),
            #[cfg(test)]
            capture_path: None,
            env,
            host,
            client,
            entered: false,
            output: String::new(),
            logs: LogBuffer::default(),
        }
    }

    // Publish the environment only for the dynamic extent of this one
    // operation. Pure calls (even within a delivery) cannot dispatch.
    pub(crate) fn selected<T>(
        &mut self,
        client: crate::ClientId,
        fresh: bool,
        call: impl FnOnce(&mut Group<'_>, Entry) -> Result<T>,
    ) -> Result<T> {
        let env = self
            .env
            .as_deref_mut()
            .context("missing plugin delivery environment")?;
        let selected = env.as_mut().context("missing plugin environment")?;
        let newly_issued = selected.issued_actors.insert(client);
        let previous = std::mem::replace(&mut selected.client_id, client);
        *self.host.lock().unwrap_or_else(|e| e.into_inner()) = env.take();
        let scope = EnvScope {
            env,
            host: self.host.clone(),
            previous,
        };
        let entry = if fresh {
            Entry::Enter(actor_context(client))
        } else {
            Entry::Restore(actor_context(client))
        };
        self.entered = true;
        let result = call(&mut self.worker, entry);
        drop(scope);
        // A skipped frame never authorized this attachment in the runner.
        if newly_issued && result.as_ref().is_err_and(|e| e.is::<NotSent>()) {
            env.as_mut()
                .context("missing restored plugin environment")?
                .issued_actors
                .remove(&client);
        }
        result
    }

    fn acting(&mut self, operation: v::Operation) -> Result<Outcome<LifecycleResult>> {
        self.selected(self.client, !self.entered, |worker, entry| {
            worker.call(Some(entry), operation)
        })
    }

    /// Deliver one event. An event that does not fit in a frame is handed back: the runner has
    /// seen neither the event nor its actor, and can take the next call.
    fn event(
        &mut self,
        client: crate::ClientId,
        fresh: bool,
        operation: v::Operation,
    ) -> Result<Result<LifecycleResult, NotSent>> {
        let entered = self.entered;
        match self.selected(client, fresh, |worker, entry| {
            worker.call(Some(entry), operation)
        }) {
            Ok(outcome) => self.collect(outcome).map(Ok),
            Err(error) => {
                let unsent = error.downcast::<NotSent>()?;
                self.entered = entered;
                Ok(Err(unsent))
            },
        }
    }

    pub(crate) fn collect<T>(&mut self, mut outcome: Outcome<T>) -> Result<T> {
        self.output.push_str(&outcome.output);
        outcome.collect_logs(&mut self.logs);
        outcome.result
    }

    fn finish<T>(self, tag: &str, result: Result<T>) -> Result<T> {
        #[cfg(test)]
        self.probe.record(Report::Finish(result.is_ok()));
        let eligible = self.worker.check_output(&self.output);
        if eligible.is_ok() {
            publish(tag, &self.output);
        }
        publish(tag, &self.logs.finish());
        #[cfg(test)]
        self.probe.record(Report::Published);
        let value = result?;
        eligible.context("reading plugin output")?;
        Ok(value)
    }

    #[cfg(test)]
    fn capture<T, E>(&self, outcome: &Outcome<T, E>) {
        if let Some(path) = &self.capture_path {
            use crate::background_worker::tests::{observe, Step};
            observe(
                path,
                Step::Capture(
                    self.worker.binding_pending(),
                    outcome.output.clone(),
                    outcome.logs.clone(),
                ),
            );
        }
    }

    fn module(
        &mut self,
        payload: client::runner::Payload,
        identity: Initialization,
        path: &Path,
        tag: &str,
    ) -> Result<()> {
        let context = || format!("initializing plugin {}", path.display());
        let mut outcome = self
            .worker
            .initialize(identity, payload)
            .with_context(context)?;
        #[cfg(test)]
        self.capture(&outcome);
        self.output.push_str(&outcome.output);
        outcome.collect_logs(&mut self.logs);
        if outcome.result.is_ok() {
            publish(tag, &self.output);
        }
        if outcome.eval_limit || outcome.result.is_ok() {
            self.output.clear();
        }
        outcome.result.map_err(|error| match error {
            EvalError::Setup(error) => error,
            EvalError::Evaluation(error) => error.context(context()),
        })
    }

    fn load(
        &mut self,
        config: &BTreeMap<String, String>,
        initial: bool,
    ) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::ConfiguredLoad {
            configuration: config.clone(),
            initial_render: initial,
        })?;
        self.collect(outcome)
    }

    fn bind_worker(&mut self) -> Result<LifecycleResult> {
        let outcome = self.worker.bind_worker()?;
        #[cfg(test)]
        self.capture(&outcome);
        self.collect(outcome)
    }

    fn worker_message(&mut self, name: String, payload: String) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::Message(v::Message { name, payload }))?;
        self.collect(outcome)
    }

    fn tick(&mut self) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::Tick)?;
        self.collect(outcome)
    }
    fn permission_result(
        &mut self,
        client: crate::ClientId,
        id: String,
        result: Result<PermissionStatus, String>,
    ) -> Result<LifecycleResult> {
        let outcome = self.selected(client, !self.entered, |worker, entry| {
            worker.call(
                Some(entry),
                Op::PermissionResult(v::Permission {
                    id,
                    outcome: result,
                }),
            )
        })?;
        self.collect(outcome)
    }
    fn retire_client(&mut self, client: crate::ClientId) -> Result<LifecycleResult> {
        let outcome = self.worker.call(
            None,
            Op::RetireClient(v::Retire {
                client: actor_context(client),
            }),
        )?;
        self.collect(outcome)
    }
    fn unload_status(&mut self) -> Result<LifecycleResult> {
        let outcome = self.worker.call(None, Op::UnloadStatus)?;
        self.collect(outcome)
    }
    fn cancel(&mut self) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::Cancel)?;
        self.collect(outcome)
    }
    fn unload(&mut self) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::Unload)?;
        self.collect(outcome)
    }

    fn deliver(&mut self, event: Op) -> Result<Result<LifecycleResult, NotSent>> {
        self.event(self.client, !self.entered, event)
    }

    /// Deliver an event and the permission results that came with it. The results arrive even if
    /// the event cannot be sent.
    fn update_with_permissions(
        &mut self,
        event: Op,
        completions: Vec<crate::permissions::Completion>,
    ) -> Result<(LifecycleResult, Option<NotSent>)> {
        let (mut result, unsent) = match self.deliver(event)? {
            Ok(result) => (result, None),
            Err(unsent) => (LifecycleResult::default(), Some(unsent)),
        };
        let mut changed = result.render_requested;
        for completion in completions {
            if let Some(delivered) = deliver_permission(self, completion)? {
                changed |= delivered.render_requested;
                result = delivered;
            }
        }
        result.render_requested = changed;
        Ok((result, unsent))
    }

    fn pipe(&mut self, message: &PipeMessage) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::PipeMessage {
            message: message.clone(),
        })?;
        self.collect(outcome)
    }

    fn palette(&mut self, message: Value) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::Palette(v::Delivery { message }))?;
        self.collect(outcome)
    }

    fn web(&mut self, request: Value) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::Web(v::Web { request }))?;
        self.collect(outcome)
    }

    fn render(&mut self, rows: usize, columns: usize) -> Result<LifecycleResult> {
        let outcome = self.acting(Op::Render(v::Render { rows, columns }))?;
        if !outcome.entry_failed {
            self.output.clear();
        }
        self.collect(outcome)
    }
}

impl PluginProcess {
    pub(crate) fn start(
        spec: RunnerSpec,
        env: PluginEnv,
        client_cancel: Arc<AtomicBool>,
    ) -> Result<Self> {
        Self::with_generation(spec, env, client_cancel, next_generation()?, None)
    }

    fn with_generation(
        spec: RunnerSpec,
        env: PluginEnv,
        client_cancel: Arc<AtomicBool>,
        generation: u64,
        worker: Option<&str>,
    ) -> Result<Self> {
        Self::start_generation(spec, env, client_cancel, generation, worker, &mut None)
    }

    fn start_generation(
        spec: RunnerSpec,
        mut env: PluginEnv,
        client_cancel: Arc<AtomicBool>,
        generation: u64,
        worker: Option<&str>,
        startup: &mut crate::background_worker::Startup,
    ) -> Result<Self> {
        let started = Instant::now();
        if env.cancel.load(Ordering::Acquire) || client_cancel.load(Ordering::Acquire) {
            bail!(CANCELLED_BY_HOST);
        }
        let RunnerSpec {
            path,
            label,
            required,
            recipe,
        } = spec;
        #[cfg(test)]
        let source_path = env
            .resolved_source_path
            .clone()
            .unwrap_or_else(|| path.clone());

        env.builtin_sdk = matches!((&recipe, &env.plugin_config.location),
            (Recipe::BuiltinSdk { tag, .. }, yinz_types::input::layout::RunPluginLocation::Yinz(location))
                if location.as_str() == *tag && yinz_builtins::lookup(tag).is_some());
        // Both fixed Postcard pane revisions predate session usage.
        if env.builtin_sdk
            && matches!(
                &recipe,
                Recipe::BuiltinSdk {
                    tag: "status-bar",
                    ..
                }
            )
        {
            env.postcard = client::runner::PostcardPolicy::Json;
        }
        let ribbon_arrows = (env.builtin_sdk
            && worker.is_none()
            && matches!(&recipe, Recipe::BuiltinSdk { tag: "tab-bar", .. }))
        .then(|| {
            !yinz_types::data::ModeInfo::default()
                .capabilities
                .arrow_fonts
        });
        let (payload, launch, role) = recipe.prepare(&env, worker)?;
        env.generation = Some(generation);
        let host: HostEnv = Arc::default();
        let commands = host.clone();
        let activity = Activity::new();
        #[cfg(test)]
        let probe = Probe::new(&source_path, env.client_id, generation, activity.clone());
        #[cfg(test)]
        let marker = probe.clone();
        let tag = if worker.is_none() {
            env.manifest_attempt
                .tag
                .get_or_init(|| {
                    log_tag(
                        &env.log_identity(),
                        &label,
                        payload.entry.as_deref().unwrap_or(&path),
                    )
                    .into()
                })
                .clone()
        } else {
            env.manifest_attempt.tag.get().cloned().unwrap_or_else(|| {
                log_tag(&env.log_identity(), &label, &env.plugin_config.path).into()
            })
        };
        let stderr = stderr_tag(&tag, generation, worker);
        let worker_started = Instant::now();
        let host_callback = move |actor, permission_id, command: PendingCommand<'_>| {
            #[cfg(test)]
            if command.text().starts_with("\"describe-")
                && let Ok(name) = serde_json::from_str(command.text())
            {
                marker.record(Report::Command(name));
            }
            let mut host = commands
                .lock()
                .map_err(|_| anyhow!("plugin host lock poisoned"))?;
            let env = host
                .as_mut()
                .context("host commands are unavailable during module initialization")?;
            dispatch_scoped(
                env,
                actor,
                permission_id,
                Some(command.action_completion()),
                || command.decode(),
            )
        };
        let report = move |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes);
            if text.contains('\r') {
                publish(&stderr, &text.replace("\r\n", "\n").replace('\r', "\\r"));
            } else {
                publish(&stderr, &text);
            }
            Ok(())
        };
        let runtime = launch.start(
            &label,
            env.plugin_id.get().to_string(),
            env.postcard,
            [env.cancel.clone(), client_cancel.clone()],
            host_callback,
            report,
        );
        log::info!(
            "startup: {} plugin={} client={} generation={generation} phase=worker_ready role={} codec={} elapsed={:?} ok={}",
            env.log_identity(), env.plugin_id, env.client_id,
            if worker.is_some() { "worker" } else { "parent" },
            runtime.as_ref().map_or("unavailable", Client::codec),
            worker_started.elapsed(), runtime.is_ok()
        );
        let runtime = runtime?;
        // A child inherits this coordinator and must never substitute its own selection.
        env.workers.get_or_insert_with(|| {
            Arc::new(crate::background_worker::Workers::for_parent(
                generation,
                runtime.wire_codec(),
            ))
        });
        #[cfg(test)]
        crate::reply_verifier::register(&env);
        env.runner = runtime.ready().cloned();
        let withheld_actions = withheld_actions(&env);
        let typed_events = runtime.typed_events();
        for capability in required {
            env.require_startup_capability(capability)?;
        }
        if worker.is_some() {
            env.require_startup_capability("workers")?;
            // Admission ends at Ready. Initialization and binding can proceed independently.
            if let Some(sender) = startup.as_ref() {
                sender
                    .send(Ok(()))
                    .map_err(|_| anyhow!(CANCELLED_BY_HOST))?;
                // Keep a failed send on the startup path during partial rollback.
                *startup = None;
            }
        }
        #[cfg(test)]
        let mut runtime = runtime;
        #[cfg(test)]
        source_observation::report(
            &source_path,
            generation,
            source_observation::Phase::Ready(runtime.test_runtime()),
        );
        let identity = crate::host_bridge::server_identity(&env.server_session)?;
        let initialization = Initialization {
            plugin: yinz_plugin_protocol::v1::Plugin {
                id: env.plugin_id.get(),
                generation,
                location: env.plugin_config.location.clone(),
            },
            role,
            server: v::ServerMetadata {
                binary: identity.server_binary,
                session: Some(identity.server_session),
                incarnation: Some(identity.server_incarnation.to_owned()),
            },
        };
        check_host_cancellation(&env, generation)?;
        if client_cancel.load(Ordering::Acquire) {
            bail!(CANCELLED_BY_HOST)
        }
        #[cfg(test)]
        preparation_observation::record(&source_path, || {
            preparation_observation::Event::Consume(
                preparation_observation::ProcessId::new(&env, initialization.plugin.generation),
                initialization.role.clone(),
                path.clone(),
            )
        });
        let interrupt = runtime.interruption_handle();
        let watcher = {
            #[cfg(test)]
            let interrupted = probe.clone();
            let interrupt = interrupt.clone();
            let activity = activity.clone();
            let (identity, plugin_id) = (env.log_identity(), env.plugin_id);
            let cancel = env.cancel.clone();
            let tripped = env.cancel_tripped.clone();
            let client_cancel = client_cancel.clone();
            get_tokio_runtime().spawn(async move {
                let mut warned = false;
                loop {
                    {
                        let mut activity = lock_activity(&activity);
                        let now = Instant::now();
                        if client_cancel.load(Ordering::Acquire) {
                            activity.departed.get_or_insert(now);
                        }
                        let overstayed = activity
                            .call
                            .is_some_and(|call| activity.overstayed(call, now));
                        if activity.call.is_some() && (cancel.load(Ordering::Acquire) || overstayed)
                        {
                            if overstayed
                                && activity.loaded
                                && !std::mem::replace(&mut warned, true)
                            {
                                log::warn!(
                                    "{identity} (plugin {plugin_id}) has not returned from its \
                                     entrypoint {:?} after its client detached; cancelling it. \
                                     Plugins on the same thread waited for it",
                                    activity.grace
                                );
                            }
                            tripped.store(true, Ordering::Release);
                            interrupt.interrupt();
                            #[cfg(test)]
                            {
                                drop(activity);
                                interrupted.record(Report::Interrupted);
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
        };
        RUNTIMES.with(|runtimes| runtimes.borrow_mut().insert(generation, runtime));
        let mut plugin = Self {
            #[cfg(test)]
            probe,
            env: Some(env),
            host,
            generation,
            thread: thread::current().id(),
            replies: Some(PluginReplies::new(generation)),
            interrupt,
            watcher,
            activity,
            client_cancel,
            closing: false,
            #[cfg(test)]
            cleanup_probe: None,
            label: label.clone(),
            disposed: false,
            render_owners: Default::default(),
            first_render_started: Some(started),
            ribbon_arrows,
            skipped_events: SkippedEvents::default(),
            withheld_actions,
            typed_events,
        };
        if plugin.env().require_capability("web").is_ok()
            && plugin
                .env()
                .workers
                .as_ref()
                .is_some_and(|workers| workers.parent_generation == generation)
        {
            plugin.env().web.register(
                plugin.env().plugin_id,
                generation,
                plugin.env().web_pending.clone(),
                plugin.env().unavailable.clone(),
            );
        }
        let log_identity = plugin.env().log_identity();
        let module_tag = plugin
            .env()
            .manifest_attempt
            .tag
            .get()
            .cloned()
            .unwrap_or_else(|| log_tag(&log_identity, &label, &path).into());
        let evaluation_started = Instant::now();
        let initialized = plugin.with_runtime(false, |runtime| {
            runtime.module(payload, initialization, &path, &module_tag)?;
            #[cfg(test)]
            source_observation::report(
                &source_path,
                generation,
                source_observation::Phase::Initialized,
            );
            Ok(())
        });
        log::info!(
            "startup: {log_identity} plugin={} client={} generation={generation} phase=module_eval elapsed={:?} ok={}",
            plugin.env().plugin_id, plugin.env().client_id, evaluation_started.elapsed(), initialized.is_ok()
        );
        if let Err(error) = initialized {
            plugin.dispose_with_cleanup(false);
            return Err(error);
        }
        Ok(plugin)
    }

    pub fn env(&self) -> &PluginEnv {
        self.env
            .as_ref()
            .expect("plugin environment is absent only during a scoped call")
    }

    pub fn env_mut(&mut self) -> &mut PluginEnv {
        self.env
            .as_mut()
            .expect("plugin environment is absent only during a scoped call")
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn client_cancel(&self) -> Arc<AtomicBool> {
        self.client_cancel.clone()
    }

    /// Whether the instance is gone for everyone who would deliver to it or draw it. That is so
    /// from the moment its client leaves, although its cleanup hooks have yet to run.
    pub fn is_disposed(&self) -> bool {
        self.disposed || self.client_cancel.load(Ordering::Acquire)
    }

    /// Whether the process takes no more calls. Unlike [`Self::is_disposed`] this lets cleanup
    /// call a process whose client has left.
    fn refuses_calls(&self) -> bool {
        if self.closing {
            self.disposed
        } else {
            self.is_disposed()
        }
    }

    /// Let the cleanup hooks run from here on, if the instance may still run them.
    pub(crate) fn begin_cleanup(&mut self) -> bool {
        let eligible = self.cleanup_eligible();
        self.closing |= eligible;
        eligible
    }

    /// Sets how long a call may go on after the client has left, also while one is running.
    #[cfg(test)]
    pub(crate) fn departure_grace(&self) -> impl Fn(Duration) + Send + 'static {
        let activity = self.activity.clone();
        move |grace| lock_activity(&activity).grace = grace
    }

    /// Observe the process between callbacks without entering guest code. Runtimes are
    /// thread-local, so only the pinned thread can call this.
    pub(crate) fn check_running(&self) -> Result<()> {
        RUNTIMES.with_borrow(|runtimes| {
            runtimes
                .get(&self.generation)
                .context("missing plugin runtime")?
                .check_running()
        })
    }

    fn log_tag(&self) -> Arc<str> {
        let env = self.env();
        env.manifest_attempt.tag.get().cloned().unwrap_or_else(|| {
            log_tag(&env.log_identity(), &self.label, &env.plugin_config.path).into()
        })
    }

    pub(crate) fn with_runtime<T: Default>(
        &mut self,
        allow_host: bool,
        call: impl FnOnce(&mut Callback<'_>) -> Result<T>,
    ) -> Result<T> {
        if self.refuses_calls() {
            return Ok(T::default());
        }
        if self.thread != thread::current().id() {
            bail!("plugin must run on its pinned executor thread");
        }
        let log_tag = self.log_tag();
        let client = self.env().client_id;
        let detached_owner = (client == self.env().owner_client_id
            && !self.env().senders.session.owns_attachment(client))
        .then_some(client);
        {
            let mut activity = lock_activity(&self.activity);
            check_host_cancellation(self.env(), self.generation)?;
            activity.call = Some(Instant::now());
        }
        self.env_mut().detached_callback_owner = detached_owner;
        let session = self.env().senders.session.clone();
        let retired: Vec<_> = self
            .render_owners
            .extract_if(|owner, _| !session.has_render_recipient(*owner))
            .map(|(owner, _)| owner)
            .collect();
        let _scope = ActiveScope(self.activity.clone());
        #[cfg(test)]
        let capture_path = self.env().resolved_source_path.clone();
        let result = RUNTIMES.with(|runtimes| {
            let mut runtimes = runtimes
                .try_borrow_mut()
                .context("reentrant plugin execution")?;
            let runtime = runtimes
                .get_mut(&self.generation)
                .context("plugin runtime is no longer available")?;
            let mut callback = Callback::new(
                runtime,
                allow_host.then_some(&mut self.env),
                self.host.clone(),
                client,
            );
            #[cfg(test)]
            {
                callback.probe = self.probe.clone();
                callback.capture_path = capture_path;
            }
            let result = (|| {
                for owner in retired {
                    callback.retire_client(owner)?;
                }
                call(&mut callback)
            })();
            callback.finish(&log_tag, result)
        });
        self.env_mut().detached_callback_owner = None;
        drop(_scope);
        #[cfg(test)]
        self.probe.record(Report::Inactive);
        result
    }

    pub(crate) fn with_lifecycle(
        &mut self,
        call: impl FnOnce(&mut Callback<'_>) -> Result<LifecycleResult>,
    ) -> Result<LifecycleResult> {
        Ok(self.try_lifecycle(call)?.unwrap_or_default())
    }

    // A disposed runtime skips the call. Only an executed callback can settle a job.
    fn try_lifecycle(
        &mut self,
        call: impl FnOnce(&mut Callback<'_>) -> Result<LifecycleResult>,
    ) -> Result<Option<LifecycleResult>> {
        let env = self.env();
        let publication = (env
            .workers
            .as_ref()
            .is_some_and(|workers| workers.parent_generation == self.generation)
            && env.web.is_target(env.plugin_id))
        .then(|| (env.web.clone(), env.plugin_id, self.generation));
        // Only publish the final callback's state after both port drains succeeded.
        let result = self.with_runtime(true, |runtime| call(runtime).map(Some))?;
        if result.as_ref().is_some_and(|state| state.loaded)
            && let Some((web, id, generation)) = publication
        {
            web.loaded(id, generation);
        }
        Ok(result)
    }

    fn call_for_redraw(
        &mut self,
        call: impl FnOnce(&mut Callback<'_>) -> Result<LifecycleResult>,
    ) -> Result<bool> {
        Ok(self.with_lifecycle(call)?.render_requested)
    }

    /// Call the plugin's `load`. `initial_render` arms its first render, for a plugin that has a
    /// pane; a headless plugin never renders.
    pub fn load(
        &mut self,
        configuration: &BTreeMap<String, String>,
        initial_render: bool,
    ) -> Result<()> {
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Load");
        let started = Instant::now();
        let mut called = false;
        let loaded = self.with_lifecycle(|runtime| {
            called = true;
            runtime.load(configuration, initial_render)
        });
        log::info!(
            "startup: {} plugin={} client={} generation={} phase=load elapsed={:?} ok={}",
            self.env().log_identity(),
            self.env().plugin_id,
            self.env().client_id,
            self.generation,
            started.elapsed(),
            loaded.is_ok()
        );
        loaded?;
        lock_activity(&self.activity).loaded = called;
        // Load's first render does not depend on a resize.
        // A headless plugin gets it too: the tick also polls the deferred work `load` started,
        // and it never renders an instance without a pane.
        self.env()
            .senders
            .send_to_plugin(PluginInstruction::PluginTick(
                self.env().plugin_id,
                self.env().client_id,
                self.generation,
            ))
            .context("scheduling initial plugin render")
    }

    pub fn update(&mut self, event: &Event) -> Result<bool> {
        self.update_with_admission(event, EventAdmission::Standard)
    }

    pub(crate) fn update_with_admission(
        &mut self,
        event: &Event,
        admission: EventAdmission,
    ) -> Result<bool> {
        #[cfg(test)]
        if matches!(event, Event::BeforeClose) {
            self.probe.record(Report::CleanupAttempt("BeforeClose"));
        }
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback(format!(
            "Update({:?})",
            yinz_types::data::EventType::from(event)
        ));
        // Encode before the permission results are taken, so that a skip cannot lose them.
        let encoded = match encode_for(&self.withheld_actions, event, self.typed_events, false) {
            Ok(encoded) => encoded,
            Err(error) => {
                self.skip_event(event, &error);
                return Ok(false);
            },
        };
        let completions = if matches!(event, Event::PermissionRequestResult(_)) {
            if let Some(workers) = &self.env().workers
                && workers.parent_generation == self.generation
            {
                workers.permissions(self.env().client_id, event);
            }
            self.permission_completions()?
        } else {
            vec![]
        };
        let initial_keybinds = matches!(event, Event::InitialKeybinds(_));
        let detached_keybinds = admission == EventAdmission::DetachedKeybinds;
        let requires_attachment = (initial_keybinds && !detached_keybinds)
            || (matches!(event, Event::InputReceived) && admission != EventAdmission::LayoutImport)
            || matches!(
                event,
                Event::ModeUpdate(_)
                    | Event::StatusSegments(_)
                    | Event::StatusSegmentActivated(_)
                    | Event::ContextMenuEntryActivated(_)
                    | Event::ContextMenuRequested(_)
            )
            || (self.env().builtin_sdk && matches!(event, Event::Key(_) | Event::Mouse(_)));
        let mut delivered = false;
        let mut unsent = None;
        let redraw = self.call_for_redraw(|runtime| {
            if initial_keybinds || requires_attachment {
                let env = runtime
                    .env
                    .as_deref()
                    .and_then(Option::as_ref)
                    .context("missing attachment event delivery environment")?;
                if initial_keybinds
                    && ((detached_keybinds && env.owner_client_id != env.client_id)
                        || !env
                            .subscriptions
                            .lock()
                            .unwrap()
                            .contains(&yinz_types::data::EventType::InitialKeybinds))
                {
                    return Ok(LifecycleResult::default());
                }
                // Events from a live attachment cannot enter as detached-owner work.
                if requires_attachment
                    && (env.detached_callback_owner.is_some()
                        || !env.senders.session.owns_attachment(env.client_id))
                {
                    return Ok(LifecycleResult::default());
                }
                if let Event::ContextMenuEntryActivated(id) = event
                    && !matches!(admission, EventAdmission::MenuActivation(request)
                        if env.admit_menu_choice(id, request))
                {
                    return Ok(LifecycleResult::default());
                }
                if let Event::StatusSegmentActivated(id) = event
                    && !matches!(admission, EventAdmission::StatusActivation(revision)
                        if env.admits_status_activation(id, revision))
                {
                    return Ok(LifecycleResult::default());
                }
            }
            let result;
            (result, unsent) = runtime.update_with_permissions(encoded, completions)?;
            delivered = unsent.is_none();
            Ok(result)
        })?;
        if let Some(unsent) = unsent {
            self.skip_event(event, &unsent.into());
        }
        if delivered
            && let (Some(arrows), Event::ModeUpdate(mode)) = (&mut self.ribbon_arrows, event)
        {
            *arrows = !mode.capabilities.arrow_fonts;
        }
        Ok(redraw)
    }

    /// Log an event that could not be sent. The plugin has not seen it and did not fail.
    fn skip_event(&mut self, event: &Event, error: &anyhow::Error) {
        let tag = self.log_tag();
        self.skipped_events
            .note(&tag, EventType::from(event), error);
    }

    /// Send an event to a named worker, and return whether the worker is busy after it. `None`
    /// means that the worker is disposed.
    fn worker_event(&mut self, event: &Event, busy: bool) -> Result<Option<bool>> {
        let encoded = match encode_for(&self.withheld_actions, event, self.typed_events, true) {
            Ok(encoded) => encoded,
            Err(error) => {
                self.skip_event(event, &error);
                return Ok(Some(busy));
            },
        };
        let mut unsent = None;
        let state = self.try_lifecycle(|runtime| {
            Ok(match runtime.deliver(encoded)? {
                Ok(state) => state,
                Err(error) => {
                    unsent = Some(error);
                    LifecycleResult {
                        busy,
                        ..Default::default()
                    }
                },
            })
        })?;
        if let Some(unsent) = unsent {
            self.skip_event(event, &unsent.into());
        }
        Ok(state.map(|state| state.busy))
    }

    fn permission_completions(&self) -> Result<Vec<crate::permissions::Completion>> {
        if self.refuses_calls() {
            return Ok(vec![]);
        }
        check_host_cancellation(self.env(), self.generation)?;
        if let Some(workers) = &self.env().workers
            && workers.parent_generation == self.generation
        {
            return workers.take_permission_completions();
        }
        Ok(vec![])
    }

    pub fn tick(&mut self) -> Result<bool> {
        Ok(self
            .tick_result()?
            .is_some_and(|state| state.render_requested))
    }

    fn tick_result(&mut self) -> Result<Option<LifecycleResult>> {
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Tick");
        let completions = self.permission_completions()?;
        self.try_lifecycle(|runtime| {
            let mut changed = false;
            for completion in completions {
                if let Some(delivered) = deliver_permission(runtime, completion)? {
                    changed |= delivered.render_requested;
                }
            }
            let mut result = runtime.tick()?;
            result.render_requested |= changed;
            Ok(result)
        })
    }

    fn permission_completion(
        &mut self,
        completion: crate::permissions::Completion,
    ) -> Result<Option<LifecycleResult>> {
        if completion.request.generation != self.generation {
            return Ok(None);
        }
        self.try_lifecycle(|runtime| {
            Ok(deliver_permission(runtime, completion)?.unwrap_or_default())
        })
    }

    pub fn pipe(&mut self, message: &PipeMessage) -> Result<bool> {
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Pipe");
        self.env().require_capability("pipe")?;
        self.call_for_redraw(|runtime| runtime.pipe(message))
    }

    pub fn palette(&mut self, message: &yinz_types::command_palette::Message) -> Result<bool> {
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Palette");
        self.env().require_capability("palette")?;
        let message = serde_json::to_value(message).context("encoding plugin palette message")?;
        self.call_for_redraw(|runtime| runtime.palette(message))
    }

    pub fn web(&mut self, request: serde_json::Value) -> Result<bool> {
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Web");
        self.env().require_capability("web")?;
        self.call_for_redraw(|runtime| runtime.web(request))
    }

    pub(crate) fn retire_render(&mut self, client: crate::ClientId) -> Result<()> {
        if self.env().senders.session.watched_source() != Some(client)
            && self.render_owners.remove(&client).is_some()
        {
            self.with_runtime(false, |runtime| {
                runtime.retire_client(client)?;
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn render_optional(&mut self, rows: usize, columns: usize) -> Result<Option<Vec<u8>>> {
        self.env().require_capability("render")?;
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Render");
        let client = self.env().client_id;
        self.render_owners.entry(client).or_default();
        let started = Instant::now();
        let frame = self
            .with_lifecycle(|runtime| runtime.render(rows, columns))?
            .frame
            .map(|text| text.replace('\n', "\n\r").into_bytes());
        if !self.is_disposed()
            && let Some(startup) = self.first_render_started.take()
        {
            log::info!(
                    "startup: {} plugin={} client={} generation={} phase=first_render elapsed={:?} total={:?}",
                    self.env().log_identity(), self.env().plugin_id, self.env().client_id,
                    self.generation, started.elapsed(), startup.elapsed()
                );
        }
        if let (Some(bytes), Some(kept)) = (&frame, self.render_owners.get_mut(&client)) {
            *kept = Some(KeptFrame {
                size: (rows, columns),
                bytes: bytes.clone(),
                ribbon_arrows: self.ribbon_arrows,
            });
        }
        Ok(frame)
    }

    /// The last frame rendered for `client`, if it had this size.
    pub(crate) fn kept_frame(
        &self,
        client: crate::ClientId,
        rows: usize,
        columns: usize,
    ) -> Option<&KeptFrame> {
        self.render_owners
            .get(&client)?
            .as_ref()
            .filter(|frame| frame.size == (rows, columns))
    }

    /// Whether the cleanup hooks may run. The client may have left, unless it did before `load`
    /// returned: that plugin has nothing to save.
    pub(crate) fn cleanup_eligible(&self) -> bool {
        !self.interrupt.process_stopped()
            && self.env().generation == Some(self.generation)
            && self.thread == thread::current().id()
            && !self.disposed
            && (!self.client_cancel.load(Ordering::Acquire) || lock_activity(&self.activity).loaded)
            && !self.env().cancel_tripped.load(Ordering::Acquire)
            && self
                .env()
                .workers
                .as_ref()
                .is_none_or(|workers| workers.parent_generation == self.generation)
    }

    pub fn dispose_with_cleanup(&mut self, run_unload: bool) {
        if self.disposed {
            return;
        }
        self.env().retire_services();
        if run_unload && self.begin_cleanup() {
            self.env().cancel.store(false, Ordering::Release);
            let replies = self
                .replies
                .as_ref()
                .expect("live plugin reply mailbox")
                .begin_cleanup();
            let grace = Duration::from_secs(2);
            let deadline = Instant::now() + grace;
            #[cfg(test)]
            let probe = self.cleanup_probe.clone();
            #[cfg(test)]
            let timer = probe.clone();
            let interrupt = self.interrupt.clone();
            let (finished, completion) = std::sync::mpsc::channel();
            let watchdog = thread::spawn(move || {
                #[cfg(test)]
                let grace = timer.as_ref().map_or(grace, |p| p.arm(grace));
                if matches!(
                    completion.recv_timeout(grace),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    interrupt.interrupt();
                    #[cfg(test)]
                    if let Some(probe) = timer {
                        probe.interrupted();
                    }
                }
            });
            #[cfg(test)]
            let _callback = crate::reply_verifier::callback("Unload");
            let owner = self.env().owner_client_id;
            let previous = std::mem::replace(&mut self.env_mut().client_id, owner);
            #[cfg(test)]
            self.probe.record(Report::CleanupAttempt("Unload"));
            let tag = self.env().manifest_attempt.tag.get().cloned();
            let label = if tag.is_some() {
                self.label.escape_debug().to_string()
            } else {
                "plugin".into()
            };
            let log_tag = self.log_tag();
            let mut skipped = std::mem::take(&mut self.skipped_events);
            let withheld = self.withheld_actions.clone();
            let typed = self.typed_events;
            let cleanup = self.with_runtime(true, |runtime| {
                runtime.unload()?;
                loop {
                    if runtime.unload_status()?.unloaded == Some(true) {
                        runtime.cancel()?;
                        return Ok(());
                    }
                    let now = Instant::now();
                    #[cfg(test)]
                    let now = probe
                        .as_ref()
                        .map_or(now, |p| p.after_pending(deadline, grace));
                    let remaining = deadline.saturating_duration_since(now);
                    if remaining.is_zero() {
                        bail!("{label} unload exceeded its two-second deadline");
                    }
                    if let Ok((client, event)) =
                        replies.recv_timeout(remaining.min(Duration::from_millis(10)))
                    {
                        let sent = match encode_for(&withheld, &event, typed, false) {
                            Ok(event) => runtime
                                .event(client, true, event)?
                                .map_err(anyhow::Error::from),
                            Err(error) => Err(error),
                        };
                        if let Err(error) = sent {
                            skipped.note(&log_tag, EventType::from(&event), &error);
                        }
                    }
                }
            });
            self.env_mut().client_id = previous;
            let cleanup = cleanup.with_context(|| format!("unloading {label} plugin"));
            #[cfg(test)]
            if let Some(p) = &probe {
                p.outcome(&cleanup);
            }
            if let (Some(tag), Err(error)) = (&tag, &cleanup) {
                publish_error(tag, &format!("{error:#}"));
            } else {
                cleanup.non_fatal();
            }
            let _ = finished.send(());
            let _joined = watchdog.join();
            #[cfg(test)]
            if let Some(p) = probe {
                _joined.unwrap();
                p.joined();
            }
        }
        self.disposed = true;
        self.replies.take();
        if let Some(workers) = &self.env().workers {
            if workers.parent_generation == self.generation {
                workers.stop();
            } else {
                workers.forget_permission_requests(self.generation);
                #[cfg(test)]
                crate::reply_verifier::worker_dispose(self.client_cancel.load(Ordering::Acquire));
            }
        }
        self.watcher.abort();
        self.interrupt.interrupt();
        #[cfg(test)]
        if let Some(p) = &self.cleanup_probe {
            p.retired();
        }
        self.env_mut().filesystem_watcher.take();
        crate::session_destinations::cancel_preparations(self.env_mut());
        self.env().clear_agent_providers();
        self.env().clear_data_watches(self.generation);
        self.env()
            .senders
            .send_to_screen(yinz_bus::screen::ScreenInstruction::UnsubscribePaneOutput(
                self.env().plugin_id,
                Some(self.generation),
            ))
            .context("removing disposed plugin pane-output subscriptions")
            .non_fatal();
        // Workers guard under their parent's generation, so a worker's own disposal drops nothing.
        self.env()
            .senders
            .send_to_screen(yinz_bus::screen::ScreenInstruction::DropPaneCloseGuards {
                plugin_id: self.env().plugin_id,
                generation: self.generation,
            })
            .context("removing disposed plugin pane close guards")
            .non_fatal();
        // The same holds for key layers. Every set was queued before this removal.
        self.env()
            .senders
            .send_to_server(
                yinz_bus::server_instruction::ServerInstruction::SetInputLayer {
                    generation: self.generation,
                    client_id: None,
                    layer: None,
                    reply: None,
                },
            )
            .context("removing disposed plugin key layers")
            .non_fatal();
        self.env()
            .senders
            .send_to_screen(yinz_bus::screen::ScreenInstruction::CommandPalette(
                yinz_bus::command_palette::Instruction::Dispose {
                    plugin_id: self.env().plugin_id,
                    generation: self.generation,
                },
            ))
            .context("removing disposed plugin palette providers")
            .non_fatal();
        if self.thread == thread::current().id() {
            dispose_generation(self.generation);
            #[cfg(test)]
            self.probe.record(Report::Disposed);
            #[cfg(test)]
            if self
                .env()
                .workers
                .as_ref()
                .is_some_and(|workers| workers.parent_generation != self.generation)
                && runtime_count() == 0
            {
                crate::reply_verifier::mark("runtime removed");
            }
        } else {
            self.env()
                .senders
                .send_to_plugin(PluginInstruction::PluginDispose(
                    self.env().plugin_id,
                    self.generation,
                ))
                .context("queuing plugin disposal on its pinned executor")
                .non_fatal();
        }
    }
}

impl Drop for PluginProcess {
    fn drop(&mut self) {
        self.dispose_with_cleanup(true);
    }
}

pub(crate) fn dispose_generation(generation: u64) {
    RUNTIMES.with(|runtimes| runtimes.borrow_mut().remove(&generation));
}

#[cfg(test)]
pub(crate) fn dispatch(
    env: &mut PluginEnv,
    actor: Option<Actor>,
    permission_id: Option<String>,
    command: Value,
) -> Result<Value> {
    dispatch_scoped(env, actor, permission_id, None, || {
        yinz_plugin_protocol::decode_command(command)
    })?
    .raw()
}

fn dispatch_scoped(
    env: &mut PluginEnv,
    actor: Option<Actor>,
    permission_id: Option<String>,
    completion: Option<ActionCompletion<'_>>,
    command: impl FnOnce() -> Result<PluginCommand>,
) -> Result<Granted> {
    let Some(actor) = actor else {
        return dispatch_command(env, command, permission_id, completion);
    };
    let client = match actor.generation {
        Some(generation) => {
            let id =
                uuid::Uuid::parse_str(&generation).context("invalid plugin callback context")?;
            let client = crate::ClientId::for_attachment(
                actor.id,
                yinz_types::render_negotiation::AttachmentGeneration(*id.as_bytes()),
            );
            anyhow::ensure!(
                env.issued_actors.contains(&client),
                "unknown plugin acting attachment"
            );
            client
        },
        None => {
            let client = crate::ClientId::new(actor.id);
            anyhow::ensure!(
                env.issued_actors.contains(&client)
                    || (env.client_id.generation().is_none() && env.issued_actors.is_empty()),
                "missing plugin acting attachment"
            );
            client
        },
    };
    let previous = std::mem::replace(&mut env.client_id, client);
    let result = dispatch_command(env, command, permission_id, completion);
    env.client_id = previous;
    result
}

fn warn_slow_host_command(env: &PluginEnv, command_type: CommandType, elapsed: Duration) {
    if elapsed >= Duration::from_secs(1) {
        let tag = env
            .manifest_attempt
            .tag
            .get()
            .cloned()
            .unwrap_or_else(|| format!("{} plugin", env.log_identity()).into());
        log::warn!("{tag} host command {command_type} took {elapsed:?}");
    }
}

fn dispatch_command(
    env: &mut PluginEnv,
    decode: impl FnOnce() -> Result<PluginCommand>,
    permission_id: Option<String>,
    completion: Option<ActionCompletion<'_>>,
) -> Result<Granted> {
    if env.cancel.load(Ordering::Acquire) {
        env.cancel_tripped.store(true, Ordering::Release);
        bail!(CANCELLED_BY_HOST);
    }
    let command = decode().context("invalid yinz command or arguments")?;
    let command_type = CommandType::from(&command);
    if let Some(parent) = &env.workers {
        match command_type {
            CommandType::PostMessageToPlugin => anyhow::ensure!(
                parent.parent_custom_message,
                "parent did not negotiate CustomMessage"
            ),
            CommandType::InterceptKeyPresses => anyhow::ensure!(
                parent.parent_intercepted_key,
                "parent did not negotiate InterceptedKeyPress"
            ),
            _ => {},
        }
    }
    // Trace request kinds only so in-process tests can count work across a queued rerun.
    if matches!(
        command_type,
        CommandType::RunCommandInPane
            | CommandType::MessageToPlugin
            | CommandType::RunCommand
            | CommandType::WebRequest
            | CommandType::Notify
    ) && env
        .worker_image
        .as_ref()
        .is_some_and(|pin| pin.is_test_companion())
    {
        log::info!(
            "test plugin request {} {command_type:?}",
            env.server_session.current()
        );
    }
    if let PluginCommand::RequestPluginPermissions(permissions) = command {
        let workers = env.workers.clone().context("missing plugin coordinator")?;
        let mut request = crate::permissions::Request::new(
            env.generation.context("missing plugin generation")?,
            env.client_id,
            permissions,
            permission_id.unwrap_or_default(),
        );
        request.detached_owner = env.detached_callback_owner == Some(env.client_id);
        #[cfg(test)]
        let key = (&request).into();
        workers.request_permissions(env, request)?;
        #[cfg(test)]
        let _accepted = crate::reply_verifier::request("Accepted", key);
        #[cfg(test)]
        let _command = crate::reply_verifier::command(env, command_type);
        return crate::response::guest_success(&command_type, TypedReply::Unit(()));
    }
    let started = Instant::now();
    #[cfg(test)]
    let _command = crate::reply_verifier::command(env, command_type);
    let result = crate::yinz_exports::run_guest_command(env, command, completion);
    warn_slow_host_command(env, command_type, started.elapsed());
    result.map_err(|error| {
        if error.is::<crate::response::GuestError>() {
            error
        } else {
            error.context("yinz command failed")
        }
    })
}

fn deliver_permission(
    runtime: &mut Callback<'_>,
    completion: crate::permissions::Completion,
) -> Result<Option<LifecycleResult>> {
    let request = completion.request;
    if let Some(env) = runtime.env.as_deref().and_then(Option::as_ref)
        && env.builtin_sdk
    {
        if env.generation != Some(request.generation) {
            return Ok(None);
        }
        let eligible = if request.detached_owner {
            env.owner_client_id == request.client
        } else {
            env.senders.session.owns_attachment(request.client)
        };
        if !eligible {
            runtime.permission_result(
                request.client,
                request.id,
                Err(v::BUILTIN_PERMISSION_CANCELLATION.into()),
            )?;
            return Ok(None);
        }
    }
    #[cfg(test)]
    let _permission = crate::reply_verifier::request("Permission", (&request).into());
    runtime
        .permission_result(request.client, request.id, completion.result)
        .map(Some)
}

#[cfg(test)]
#[path = "unit/host.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/peer.rs"]
pub(crate) mod peer;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "unit/postcard.rs"]
mod postcard;
