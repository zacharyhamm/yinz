//! Steel engines stay on their pinned executor; handles retain only host-owned state.

pub(crate) mod agent_provider;
pub(crate) mod authoring;
mod repl;
pub(crate) mod workers;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use serde_json::Value;
use yinz_bus::global_async_runtime::get_tokio_runtime;
use yinz_bus::thread_bus::PluginReplies;
use yinz_runtime::errors::prelude::*;
use yinz_steel::worker::{
    check_output, Acting, Actor, Entry, EvalError, Group, LifecycleResult, LogBuffer, Outcome,
    SourceParams, WorkerRuntime as Runtime,
};
use yinz_steel::InterruptHandle;
use yinz_types::data::{CommandType, Event, PermissionStatus, PipeMessage, PluginCommand};

use crate::plugin_map::{PluginEnv, CANCELLED_BY_HOST};
use crate::response::DecodedResponse;
use crate::yinz_exports::{
    check_command_permission, permission_answer_pending, run_plugin_command,
};
use crate::PluginInstruction;

pub(crate) fn source_root(
    path: &Path,
    repository_root: Option<&Path>,
) -> Result<yinz_steel::modules::SourceRoot> {
    yinz_steel::modules::SourceRoot::file(path, repository_root)
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_generation() -> Result<u64> {
    NEXT_GENERATION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| anyhow!("plugin generation exhausted"))
}

thread_local! {
    static RUNTIMES: RefCell<HashMap<u64, Runtime>> = RefCell::new(HashMap::new());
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

struct ActiveScope(Arc<Mutex<bool>>);
impl Drop for ActiveScope {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|error| error.into_inner()) = false;
    }
}

#[cfg(test)]
use describe_observation::{Event as Report, Probe};
#[cfg(test)]
pub(crate) use tests::{describe_observation, source_observation};

#[cfg(test)]
type ReplPoll = fn(&mut Group<'_>, Entry) -> Result<Outcome<LifecycleResult>>;

pub struct SteelPlugin {
    #[cfg(test)]
    pub(crate) probe: Probe,
    env: Option<PluginEnv>,
    host: HostEnv,
    generation: u64,
    thread: ThreadId,
    replies: Option<PluginReplies>,
    interrupt: InterruptHandle,
    watcher: tokio::task::JoinHandle<()>,
    active: Arc<Mutex<bool>>,
    client_cancel: Arc<AtomicBool>,
    repl_pipe: Option<String>,
    #[cfg(test)]
    pub(crate) next_repl_poll: Option<ReplPoll>,
    disposed: bool,
    render_owners: std::collections::HashSet<crate::ClientId>,
    first_render_started: Option<Instant>,
}

fn log_tag(identity: &str, path: &Path) -> String {
    let mut tag = format!("{identity} [steel:");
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

fn publish(tag: &str, text: &str) {
    for line in text.lines() {
        log::info!("{tag} {line}");
    }
}

/// A callback can enter an actor, perform several operations and leave via
/// any of their errors. Keep their captures until the original drain point.
struct Callback<'a> {
    #[cfg(test)]
    probe: Probe,
    worker: Group<'a>,
    env: Option<&'a mut Option<PluginEnv>>,
    host: HostEnv,
    client: crate::ClientId,
    entered: bool,
    output: String,
    logs: LogBuffer,
}

impl<'a> Callback<'a> {
    fn new(
        runtime: &'a mut Runtime,
        env: Option<&'a mut Option<PluginEnv>>,
        host: HostEnv,
        client: crate::ClientId,
    ) -> Self {
        Self {
            #[cfg(test)]
            probe: Probe::default(),
            worker: runtime.group(),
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
    fn selected<T>(
        &mut self,
        client: crate::ClientId,
        fresh: bool,
        call: impl FnOnce(&mut Group<'_>, Entry) -> Result<T>,
    ) -> Result<T> {
        let env = self
            .env
            .as_deref_mut()
            .context("missing Steel delivery environment")?;
        let selected = env.as_mut().context("missing Steel environment")?;
        selected.issued_actors.insert(client);
        let previous = std::mem::replace(&mut selected.client_id, client);
        *self.host.lock().unwrap_or_else(|e| e.into_inner()) = env.take();
        let _scope = EnvScope {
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
        call(&mut self.worker, entry)
    }

    fn acting<T>(&mut self, call: impl FnOnce(Acting<'_>) -> Result<T>) -> Result<T> {
        self.selected(self.client, !self.entered, |worker, entry| {
            call(worker.acting(entry))
        })
    }

    fn collect<T>(&mut self, mut outcome: Outcome<T>) -> Result<T> {
        self.output.push_str(&outcome.output);
        outcome.collect_logs(&mut self.logs);
        outcome.result
    }

    fn finish<T>(self, tag: &str, result: Result<T>) -> Result<T> {
        #[cfg(test)]
        self.probe.record(Report::Finish(result.is_ok()));
        let eligible = check_output(&self.output);
        if eligible.is_ok() {
            publish(tag, &self.output);
        }
        publish(tag, &self.logs.finish());
        #[cfg(test)]
        self.probe.record(Report::Published);
        let value = result?;
        eligible.context("reading Steel plugin output")?;
        Ok(value)
    }

    fn module(
        &mut self,
        source: &str,
        source_path: &Path,
        sources: SourceParams,
        identity: yinz_steel::worker::Initialization,
        path: &Path,
        tag: &str,
    ) -> Result<()> {
        let context = || format!("evaluating Steel plugin {}", path.display());
        let mut outcome = self
            .worker
            .initialize(identity, source, source_path, sources)
            .with_context(context)?;
        self.output.push_str(&outcome.output);
        outcome.collect_logs(&mut self.logs);
        if outcome.result.is_ok() {
            publish(tag, &self.output);
        }
        if outcome.eval_limit || outcome.result.is_ok() {
            self.output.clear();
        }
        outcome.result.map(|_| ()).map_err(|error| match error {
            EvalError::Setup(error) => error,
            EvalError::Evaluation(error) => error.context(context()),
        })
    }

    fn describe(&mut self, configuration: Value) -> Result<bool> {
        #[cfg(test)]
        self.probe.describe(&configuration);
        let outcome = self.worker.describe(configuration)?;
        self.collect(outcome)
    }

    fn describe_names(&mut self) -> Result<Vec<String>> {
        #[cfg(test)]
        self.probe.record(Report::Names);
        let outcome = self.worker.describe_names()?;
        self.collect(outcome)
    }

    #[cfg(test)]
    fn invoke(&mut self, name: &str, args: Vec<Value>) -> Result<Value> {
        if matches!(name, "yinz-pane-declared?" | "yinz-worker-names") {
            self.probe.record(Report::Invoke(name.into()));
        }
        let outcome = self.worker.invoke(name, args)?;
        self.collect(outcome)
    }

    #[cfg(test)]
    fn value(&mut self, name: &str) -> Result<Value> {
        let outcome = self.worker.value(name)?;
        self.collect(outcome)
    }

    fn load(&mut self, config: Value, initial: bool) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.load(config, initial))?;
        self.collect(outcome)
    }

    fn bind_worker(&mut self, name: String) -> Result<LifecycleResult> {
        let outcome = self.worker.bind_worker(name)?;
        self.collect(outcome)
    }

    fn worker_message(&mut self, name: String, payload: String) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.worker_message(name, payload))?;
        self.collect(outcome)
    }

    fn worker_event(&mut self, event: Value) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.worker_event(event))?;
        self.collect(outcome)
    }

    fn tick(&mut self) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.tick())?;
        self.collect(outcome)
    }
    fn permission_result(
        &mut self,
        client: crate::ClientId,
        id: String,
        result: Result<PermissionStatus, String>,
    ) -> Result<LifecycleResult> {
        let outcome = self.selected(client, !self.entered, |worker, entry| {
            worker.acting(entry).permission_result(id, result)
        })?;
        self.collect(outcome)
    }
    fn retire_client(&mut self, actor: Actor) -> Result<LifecycleResult> {
        let outcome = self.worker.retire_client(actor)?;
        self.collect(outcome)
    }
    fn unload_status(&mut self) -> Result<LifecycleResult> {
        let outcome = self.worker.unload_status()?;
        self.collect(outcome)
    }
    fn cancel(&mut self) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.cancel())?;
        self.collect(outcome)
    }
    fn unload(&mut self) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.unload())?;
        self.collect(outcome)
    }

    fn update(&mut self, event: Value) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.update(event))?;
        self.collect(outcome)
    }

    fn pipe(&mut self, message: Value) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.pipe(message))?;
        self.collect(outcome)
    }

    fn palette(&mut self, message: Value) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.palette(message))?;
        self.collect(outcome)
    }

    fn web(&mut self, request: Value) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.web(request))?;
        self.collect(outcome)
    }

    fn render(&mut self, rows: usize, columns: usize) -> Result<LifecycleResult> {
        let outcome = self.acting(|worker| worker.render(rows, columns))?;
        if !outcome.entry_failed {
            self.output.clear();
        }
        self.collect(outcome)
    }
}

impl SteelPlugin {
    pub fn new(
        source: &str,
        path: &Path,
        env: PluginEnv,
        client_cancel: Arc<AtomicBool>,
    ) -> Result<Self> {
        Self::with_generation(source, path, env, client_cancel, next_generation()?, None)
    }

    fn with_generation(
        source: &str,
        path: &Path,
        mut env: PluginEnv,
        client_cancel: Arc<AtomicBool>,
        generation: u64,
        worker: Option<&str>,
    ) -> Result<Self> {
        let started = Instant::now();
        if env.cancel.load(Ordering::Acquire) || client_cancel.load(Ordering::Acquire) {
            bail!(CANCELLED_BY_HOST);
        }
        let source_path = env
            .resolved_source_path
            .clone()
            .unwrap_or_else(|| path.to_owned());
        let mut location = env.plugin_config.location.clone();
        if let yinz_types::input::layout::RunPluginLocation::Git(repository) = &mut location
            && let Some(commit) = &env.plugin_config.installed_commit
            && !repository.is_local()
        {
            repository.revision = Some(yinz_types::input::git_plugin::GitRevision::Commit(
                commit.clone(),
            ));
        }
        // The session generation registry is local to the host process.
        let sources = SourceParams {
            entry: std::path::absolute(yinz_runtime::builtin_generation::source_path(
                &source_path,
            )?)
            .context("absolute plugin entry")?,
            repository_root: env
                .plugin_config
                .repository_root
                .as_deref()
                .map(yinz_runtime::builtin_generation::source_path)
                .transpose()?,
            location,
        };
        env.generation = Some(generation);
        env.workers
            .get_or_insert_with(|| Arc::new(crate::background_worker::Workers::new(generation)));
        #[cfg(test)]
        crate::reply_verifier::register(&env);
        let host: HostEnv = Arc::default();
        let commands = host.clone();
        let active = Arc::new(Mutex::new(false));
        #[cfg(test)]
        let probe = Probe::new(&source_path, env.client_id, generation, active.clone());
        #[cfg(test)]
        let marker = probe.clone();
        let tag = log_tag(&env.log_identity(), &env.plugin_config.path);
        let stderr = stderr_tag(&tag, generation, worker);
        let resolve = || -> Result<std::path::PathBuf> {
            if let Some(pin) = &env.worker_image {
                return Ok(pin.path().to_owned());
            }
            crate::plugin_authoring::worker::server_executable()
        };
        #[cfg(test)]
        let binary = match env.steel_fixture.as_ref().or(env.strict_peer.as_ref()) {
            Some(path) => path.clone(),
            None => resolve()?,
        };
        #[cfg(not(test))]
        let binary = resolve()?;
        let worker_started = Instant::now();
        let host_callback = move |actor, permission_id, command: Value| {
            #[cfg(test)]
            if let Some(name) = command.as_str().filter(|s| s.starts_with("describe-")) {
                marker.record(Report::Command(name.into()));
            }
            let mut host = commands
                .lock()
                .map_err(|_| anyhow!("Steel host lock poisoned"))?;
            let env = host
                .as_mut()
                .context("host commands are unavailable during module initialization")?;
            dispatch(env, actor, permission_id, command)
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
        let launch = if let Some(image) = env.worker_image.as_ref().and_then(|pin| pin.image()) {
            yinz_steel::worker::Launch::VerifiedImage(image)
        } else {
            yinz_steel::worker::Launch::Strict(&binary)
        };
        let cancellation = [env.cancel.clone(), client_cancel.clone()];
        #[cfg(test)]
        let runtime = if env.reduced_steel {
            Runtime::reduced_test(true, host_callback, report)
        } else if env.owned_steel {
            Runtime::owned_test(&binary, host_callback, report)
        } else if env.steel_fixture.is_some() {
            Runtime::historical_with_stderr(&binary, host_callback, report)
        } else {
            Runtime::launch(launch, cancellation, host_callback, report)
        };
        #[cfg(not(test))]
        let runtime = Runtime::launch(launch, cancellation, host_callback, report);
        log::info!(
            "startup: {} plugin={} client={} generation={generation} phase=worker_ready elapsed={:?} ok={}",
            env.log_identity(), env.plugin_id, env.client_id, worker_started.elapsed(), runtime.is_ok()
        );
        let runtime = runtime?;
        env.runner = runtime.ready().cloned();
        if worker.is_some() {
            env.require_capability("workers")?;
        }
        #[cfg(test)]
        let mut runtime = runtime;
        #[cfg(test)]
        source_observation::report(
            &source_path,
            generation,
            source_observation::Phase::Ready(&mut runtime),
        );
        let identity = crate::host_bridge::server_identity(&env.server_session)?;
        let initialization = yinz_steel::worker::Initialization {
            plugin: yinz_plugin_protocol::v1::Plugin {
                id: env.plugin_id.get(),
                generation,
                location: env.plugin_config.location.clone(),
            },
            role: worker.map_or(yinz_plugin_protocol::v1::Role::Parent, |name| {
                yinz_plugin_protocol::v1::Role::Worker(yinz_plugin_protocol::v1::Worker {
                    name: name.into(),
                })
            }),
            server: yinz_steel::ServerMetadata {
                binary: identity.server_binary,
                session: Some(identity.server_session),
                incarnation: Some(identity.server_incarnation.to_owned()),
            },
        };
        if env.cancel.load(Ordering::Acquire) || client_cancel.load(Ordering::Acquire) {
            bail!(CANCELLED_BY_HOST)
        }
        let interrupt = runtime.interruption_handle();
        let watcher = {
            #[cfg(test)]
            let interrupted = probe.clone();
            let interrupt = interrupt.clone();
            let active = active.clone();
            let cancel = env.cancel.clone();
            let tripped = env.cancel_tripped.clone();
            let client_cancel = client_cancel.clone();
            get_tokio_runtime().spawn(async move {
                loop {
                    {
                        let active = active.lock().unwrap_or_else(|error| error.into_inner());
                        if *active
                            && (cancel.load(Ordering::Acquire)
                                || client_cancel.load(Ordering::Acquire))
                        {
                            tripped.store(true, Ordering::Release);
                            interrupt.interrupt();
                            #[cfg(test)]
                            {
                                drop(active);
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
            active,
            client_cancel,
            repl_pipe: None,
            #[cfg(test)]
            next_repl_poll: None,
            disposed: false,
            render_owners: Default::default(),
            first_render_started: Some(started),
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
        let evaluation_started = Instant::now();
        let initialized = plugin.with_runtime(false, |runtime| {
            runtime.module(
                source,
                &source_path,
                sources,
                initialization,
                path,
                &log_tag(&log_identity, path),
            )?;
            #[cfg(test)]
            source_observation::report(
                &source_path,
                generation,
                source_observation::Phase::Evaluated(&mut runtime.worker),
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
            .expect("Steel environment is absent only during a scoped call")
    }

    pub fn env_mut(&mut self) -> &mut PluginEnv {
        self.env
            .as_mut()
            .expect("Steel environment is absent only during a scoped call")
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn client_cancel(&self) -> Arc<AtomicBool> {
        self.client_cancel.clone()
    }

    pub fn is_disposed(&self) -> bool {
        self.disposed || self.client_cancel.load(Ordering::Acquire)
    }

    fn with_runtime<T: Default>(
        &mut self,
        allow_host: bool,
        call: impl FnOnce(&mut Callback<'_>) -> Result<T>,
    ) -> Result<T> {
        if self.is_disposed() {
            return Ok(T::default());
        }
        if self.thread != thread::current().id() {
            bail!("Steel plugin must run on its pinned executor thread");
        }
        let log_tag = log_tag(&self.env().log_identity(), &self.env().plugin_config.path);
        let client = self.env().client_id;
        {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if self.env().cancel.load(Ordering::Acquire) {
                bail!(CANCELLED_BY_HOST);
            }
            *active = true;
        }
        let session = self.env().senders.session.clone();
        let retired: Vec<_> = self
            .render_owners
            .extract_if(|owner| !session.has_render_recipient(*owner))
            .collect();
        let _scope = ActiveScope(self.active.clone());
        let result = RUNTIMES.with(|runtimes| {
            let mut runtimes = runtimes
                .try_borrow_mut()
                .context("reentrant Steel execution")?;
            let runtime = runtimes
                .get_mut(&self.generation)
                .context("Steel runtime is no longer available")?;
            let mut callback = Callback::new(
                runtime,
                allow_host.then_some(&mut self.env),
                self.host.clone(),
                client,
            );
            #[cfg(test)]
            {
                callback.probe = self.probe.clone();
            }
            let result = (|| {
                for owner in retired {
                    callback.retire_client(actor_context(owner))?;
                }
                call(&mut callback)
            })();
            callback.finish(&log_tag, result)
        });
        drop(_scope);
        #[cfg(test)]
        self.probe.record(Report::Inactive);
        result
    }

    fn with_lifecycle(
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
        let configuration =
            serde_json::to_value(configuration).context("encoding Steel configuration")?;
        let started = Instant::now();
        let loaded = self.with_lifecycle(|runtime| runtime.load(configuration, initial_render));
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
        // Permission prompts can hold resize events, so load's render request needs its own tick.
        // A headless plugin gets it too: the tick also polls the deferred work `load` started,
        // and it never renders an instance without a pane.
        self.env()
            .senders
            .send_to_plugin(PluginInstruction::PluginTick(
                self.env().plugin_id,
                self.env().client_id,
                self.generation,
            ))
            .context("scheduling initial Steel render")
    }

    pub fn update(&mut self, event: &Event) -> Result<bool> {
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback(format!(
            "Update({:?})",
            yinz_types::data::EventType::from(event)
        ));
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
        let event = crate::event::event_to_json(event)?;
        self.call_for_redraw(|runtime| {
            let mut result = runtime.update(event)?;
            let mut changed = result.render_requested;
            for completion in completions {
                result = deliver_permission(runtime, completion)?;
                changed |= result.render_requested;
            }
            result.render_requested = changed;
            Ok(result)
        })
    }

    fn permission_completions(&mut self) -> Result<Vec<crate::permissions::Completion>> {
        if self.is_disposed() {
            return Ok(vec![]);
        }
        if self.env().cancel.load(Ordering::Acquire) {
            bail!(CANCELLED_BY_HOST);
        }
        if let Some(workers) = self.env().workers.clone()
            && workers.parent_generation == self.generation
        {
            return workers.take_permission_completions(self.env_mut());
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
                changed |= deliver_permission(runtime, completion)?.render_requested;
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
        self.try_lifecycle(|runtime| deliver_permission(runtime, completion))
    }

    pub fn pipe(&mut self, message: &PipeMessage) -> Result<bool> {
        self.deliver_pipe(message, None)
    }

    pub(crate) fn deliver_pipe(
        &mut self,
        message: &PipeMessage,
        access: Option<&crate::pipes::ReplDelivery>,
    ) -> Result<bool> {
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Pipe");
        if let Some(changed) = self.repl_pipe(message, access)? {
            return Ok(changed);
        }
        self.env().require_capability("pipe")?;
        let message = serde_json::to_value(message).context("encoding Steel pipe message")?;
        self.call_for_redraw(|runtime| runtime.pipe(message))
    }

    pub fn palette(&mut self, message: &yinz_types::command_palette::Message) -> Result<bool> {
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Palette");
        self.env().require_capability("palette")?;
        let message = serde_json::to_value(message).context("encoding Steel palette message")?;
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
            && self.render_owners.remove(&client)
        {
            self.with_runtime(false, |runtime| {
                runtime.retire_client(actor_context(client))?;
                Ok(())
            })?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn render(&mut self, rows: usize, columns: usize) -> Result<Vec<u8>> {
        Ok(self.render_optional(rows, columns)?.unwrap_or_default())
    }

    pub fn render_optional(&mut self, rows: usize, columns: usize) -> Result<Option<Vec<u8>>> {
        self.env().require_capability("render")?;
        #[cfg(test)]
        let _callback = crate::reply_verifier::callback("Render");
        let client = self.env().client_id;
        self.render_owners.insert(client);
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
        Ok(frame)
    }

    pub fn dispose_with_cleanup(&mut self, run_unload: bool) {
        if self.disposed {
            return;
        }
        self.env().close_web();
        if run_unload
            && self.thread == thread::current().id()
            && !self.is_disposed()
            && !self.env().cancel_tripped.load(Ordering::Acquire)
            && self
                .env()
                .workers
                .as_ref()
                .is_none_or(|workers| workers.parent_generation == self.generation)
        {
            self.env().cancel.store(false, Ordering::Release);
            let replies = self
                .replies
                .as_ref()
                .expect("live Steel reply mailbox")
                .begin_cleanup();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let interrupt = self.interrupt.clone();
            let (finished, completion) = std::sync::mpsc::channel();
            let watchdog = thread::spawn(move || {
                if matches!(
                    completion.recv_timeout(Duration::from_secs(2)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    interrupt.interrupt();
                }
            });
            #[cfg(test)]
            let _callback = crate::reply_verifier::callback("Unload");
            self.with_runtime(true, |runtime| {
                runtime.unload()?;
                loop {
                    if runtime.unload_status()?.unloaded == Some(true) {
                        runtime.cancel()?;
                        return Ok(());
                    }
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        bail!("Steel unload exceeded its two-second deadline");
                    }
                    if let Ok((client, event)) =
                        replies.recv_timeout(remaining.min(Duration::from_millis(10)))
                    {
                        let event = crate::event::event_to_json(&event)?;
                        let outcome = runtime.selected(client, true, |worker, entry| {
                            worker.acting(entry).update(event)
                        })?;
                        runtime.collect(outcome)?;
                    }
                }
            })
            .context("unloading Steel plugin")
            .non_fatal();
            let _ = finished.send(());
            let _ = watchdog.join();
        }
        crate::testing::cancel_instance(self.env());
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
            .context("removing disposed Steel pane-output subscriptions")
            .non_fatal();
        self.env()
            .senders
            .send_to_screen(yinz_bus::screen::ScreenInstruction::CommandPalette(
                yinz_bus::command_palette::Instruction::Dispose {
                    plugin_id: self.env().plugin_id,
                    generation: self.generation,
                },
            ))
            .context("removing disposed Steel palette providers")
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
                .context("queuing Steel disposal on its pinned executor")
                .non_fatal();
        }
    }
}

impl Drop for SteelPlugin {
    fn drop(&mut self) {
        self.dispose_with_cleanup(true);
    }
}

pub(crate) fn dispose_generation(generation: u64) {
    RUNTIMES.with(|runtimes| runtimes.borrow_mut().remove(&generation));
}

fn dispatch(
    env: &mut PluginEnv,
    actor: Option<Actor>,
    permission_id: Option<String>,
    command: Value,
) -> Result<Value> {
    let Some(actor) = actor else {
        return dispatch_command(env, command, permission_id);
    };
    let client = match actor.generation {
        Some(generation) => {
            let id =
                uuid::Uuid::parse_str(&generation).context("invalid Steel callback context")?;
            let client = crate::ClientId::for_attachment(
                actor.id,
                yinz_types::render_negotiation::AttachmentGeneration(*id.as_bytes()),
            );
            anyhow::ensure!(
                env.issued_actors.contains(&client),
                "unknown Steel acting attachment"
            );
            client
        },
        None => {
            let client = crate::ClientId::new(actor.id);
            anyhow::ensure!(
                env.issued_actors.contains(&client)
                    || (env.client_id.generation().is_none() && env.issued_actors.is_empty()),
                "missing Steel acting attachment"
            );
            client
        },
    };
    let previous = std::mem::replace(&mut env.client_id, client);
    let result = dispatch_command(env, command, permission_id);
    env.client_id = previous;
    result
}

fn dispatch_command(
    env: &mut PluginEnv,
    value: Value,
    permission_id: Option<String>,
) -> Result<Value> {
    if env.cancel.load(Ordering::Acquire) {
        env.cancel_tripped.store(true, Ordering::Release);
        bail!(CANCELLED_BY_HOST);
    }
    let command =
        yinz_plugin_protocol::decode_command(value).context("invalid yinz command or arguments")?;
    let command_type = CommandType::from(&command);
    if let PluginCommand::RequestPluginPermissions(permissions) = command {
        let workers = env.workers.clone().context("missing Steel coordinator")?;
        let request = crate::permissions::Request::new(
            env.generation.context("missing Steel generation")?,
            env.client_id,
            permissions,
            permission_id.unwrap_or_default(),
        );
        #[cfg(test)]
        let key = (&request).into();
        workers.request_permissions(env, request)?;
        #[cfg(test)]
        let _accepted = crate::reply_verifier::request("Accepted", key);
        #[cfg(test)]
        let _command = crate::reply_verifier::command(env, command_type);
        let reply = yinz_plugin_protocol::TypedReply::Unit(());
        #[cfg(test)]
        crate::reply_verifier::preflight(&command_type, &reply);
        let result = yinz_plugin_protocol::encode_host_reply(&command_type, reply);
        #[cfg(test)]
        if let Ok(v) = &result {
            crate::reply_verifier::wire(&command_type, v)
        }
        return result;
    }
    if let (PermissionStatus::Denied, Some(permission)) = check_command_permission(env, &command) {
        if permission_answer_pending(env) {
            bail!("'{command_type}' requires '{permission}'; wait for PermissionRequestResult before calling it");
        }
        bail!("'{command_type}' requires '{permission}'; request it with RequestPluginPermissions");
    }
    let started = Instant::now();
    #[cfg(test)]
    let _steel = crate::reply_verifier::command(env, command_type);
    let result = run_plugin_command(env, command);
    let elapsed = started.elapsed();
    if elapsed >= Duration::from_secs(1) {
        log::warn!(
            "{} Steel host command {command_type} took {elapsed:?}",
            env.log_identity()
        );
    }
    match result.map_err(|error| {
        if error.is::<crate::response::GuestError>() {
            error
        } else {
            error.context("yinz command failed")
        }
    })? {
        DecodedResponse::Json(value) => Ok(value),
        DecodedResponse::Bytes(bytes) => {
            let result = yinz_plugin_protocol::encode_host_reply(
                &command_type,
                yinz_plugin_protocol::TypedReply::FsRead(bytes),
            );
            #[cfg(test)]
            if let Ok(v) = &result {
                crate::reply_verifier::wire(&command_type, v)
            }
            result
        },
    }
}

fn deliver_permission(
    runtime: &mut Callback<'_>,
    completion: crate::permissions::Completion,
) -> Result<LifecycleResult> {
    #[cfg(test)]
    let _permission = crate::reply_verifier::request("Permission", (&completion.request).into());
    runtime.permission_result(
        completion.request.client,
        completion.request.id,
        completion.result,
    )
}

#[cfg(test)]
#[path = "unit/host.rs"]
mod tests;
