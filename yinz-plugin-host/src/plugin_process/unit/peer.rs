//! Real host deliveries to the independent public v1 fixture.
use super::client::Observation;
use super::*;
use crate::plugin_process::client::runner::Payload;
use crate::{
    reply_verifier as rv,
    test_env::{notification, queued, test_env},
    ClientId,
};
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use yinz_types::{
    data::PermissionType, input::layout::PluginUserConfiguration,
    render_negotiation::AttachmentGeneration,
};

pub(crate) fn spec(path: &Path, mode: &str) -> RunnerSpec {
    RunnerSpec {
        path: path.to_owned(),
        label: "fixture".into(),
        required: if mode == "host-parent" {
            &["render"]
        } else {
            &[]
        },
        recipe: Recipe::Command {
            server_environment: std::env::vars_os,
            env: Default::default(),
            program: std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap().into(),
            args: vec![mode.into(), "one argument".into()],
            payload: Payload {
                root: path.parent().unwrap().to_owned(),
                entry: (mode == "host-parent").then(|| path.to_owned()),
                runner: json!([17,{"opaque":true}]),
            },
        },
    }
}

#[derive(Default, Clone)]
pub(crate) struct Trace {
    frames: Arc<Mutex<[Vec<u8>; 2]>>,
    validated: Arc<AtomicUsize>,
}

impl Trace {
    pub(crate) fn observe(&self, path: &Path) -> source_observation::Observation {
        self.install(path, None)
    }

    fn install(&self, path: &Path, gate: Option<Hold>) -> source_observation::Observation {
        let trace = self.clone();
        source_observation::observe(path, move |_, phase| {
            if let source_observation::Phase::Ready(runtime) = phase {
                let trace = trace.clone();
                let frames = trace.frames.clone();
                runtime.trace_wire(move |write, bytes| {
                    let mut frames = frames.lock().unwrap();
                    let dst = &mut frames[usize::from(write)];
                    assert!(dst.len() + bytes.len() < 1 << 20);
                    dst.extend_from_slice(bytes);
                });
                let gate = gate.clone();
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if let Some(gate) = &gate {
                    assert!(gate.status.set(Box::new(runtime.reaped_status())).is_ok());
                }
                runtime.observe(move |event| {
                    if matches!(event, Observation::Validated) {
                        trace.validated.fetch_add(1, Ordering::Release);
                    }
                    if let Some(gate) = &gate
                        && matches!(event, Observation::HostEnd(_))
                        && gate.enabled.swap(false, Ordering::AcqRel)
                    {
                        gate.entered.send(()).unwrap();
                        gate.wait
                            .recv_timeout(rv::default_timeout())
                            .expect("release held callback");
                    }
                    Instant::now()
                });
            }
        })
    }
    pub(crate) fn check(&self, generation: u64, names: &[&str], completed: usize) {
        let frames = self.frames.lock().unwrap();
        let mut writes = frames[1].as_slice();
        let v::HostMessage::Initialize(init) = v::CODEC.read_json(&mut writes).unwrap() else {
            panic!()
        };
        assert_eq!(init.plugin.generation, generation);
        let identity =
            crate::host_bridge::server_identity(&crate::ServerSession::Fixed(Default::default()))
                .unwrap();
        assert_eq!(init.server.binary, identity.server_binary);
        assert_eq!(init.server.session, Some(identity.server_session));
        assert_eq!(
            init.server.incarnation.as_deref(),
            Some(identity.server_incarnation)
        );
        let mut calls = vec![];
        while !writes.is_empty() {
            match v::CODEC.read_json(&mut writes).unwrap() {
                v::HostMessage::Call(c) => {
                    assert_eq!(c.generation, generation);
                    let op = serde_json::to_value(c.operation).unwrap();
                    calls.push(
                        op.as_str()
                            .or_else(|| op.as_object()?.keys().next().map(String::as_str))
                            .unwrap()
                            .to_string(),
                    );
                },
                v::HostMessage::HostReply(_) => {},
                _ => panic!("duplicate startup"),
            }
        }
        assert_eq!(calls, names);
        assert_eq!(self.validated.load(Ordering::Acquire), completed);
        let mut reads = frames[0].as_slice();
        let mut terminals = 0;
        while !reads.is_empty() {
            match v::CODEC.read_json(&mut reads).unwrap() {
                v::RunnerMessage::Finished(f) => {
                    assert!(f.value.is_ok());
                    terminals += 1;
                },
                v::RunnerMessage::HostCall(_) => {},
                _ => panic!("duplicate handshake"),
            }
        }
        assert_eq!(terminals, 1 + completed);
    }
}

type Status =
    Arc<std::sync::OnceLock<Box<dyn Fn() -> Option<std::process::ExitStatus> + Send + Sync>>>;
#[derive(Clone)]
struct Hold {
    status: Status,
    enabled: Arc<AtomicBool>,
    entered: crossbeam::channel::Sender<()>,
    wait: crossbeam::channel::Receiver<()>,
}
pub(crate) struct Gate {
    status: Status,
    enabled: Arc<AtomicBool>,
    entered: crossbeam::channel::Receiver<()>,
    release: crossbeam::channel::Sender<()>,
    _hook: source_observation::Observation,
}
impl Gate {
    pub(crate) fn new(trace: &Trace, path: &Path) -> Self {
        let (tx, entered) = crossbeam::channel::bounded(1);
        let (release, wait) = crossbeam::channel::bounded(1);
        let enabled = Arc::new(AtomicBool::new(false));
        let status = Status::default();
        let hook = trace.install(
            path,
            Some(Hold {
                status: status.clone(),
                enabled: enabled.clone(),
                entered: tx,
                wait,
            }),
        );
        Self {
            status,
            enabled,
            entered,
            release,
            _hook: hook,
        }
    }
    pub(crate) fn reaped(&self) {
        use std::os::unix::process::ExitStatusExt;
        assert!(self.status.get().unwrap()()
            .expect("owned child reaped")
            .signal()
            .is_some());
    }
    pub(crate) fn enable(&self) {
        self.enabled.store(true, Ordering::Release);
    }
    pub(crate) fn wait(&self) {
        self.entered.recv_timeout(rv::default_timeout()).unwrap();
    }
}
impl Drop for Gate {
    fn drop(&mut self) {
        let _ = self.release.try_send(());
    }
}

fn path(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().canonicalize().unwrap().join("entry.data")
}
pub(crate) fn removed(generation: u64) {
    assert!(!RUNTIMES.with_borrow(|m| m.contains_key(&generation)));
    assert!(
        matches!(notification(generation,ClientId::new(1),Event::InputReceived),PluginInstruction::PluginEvent(_,_,g,_) if g==generation)
    );
}

#[test]
fn ordinary_host_lifecycle() {
    let direct = rv::direct().unwrap();
    let witness = direct.witness();
    witness.watch(&[CommandType::GetPluginIds, CommandType::GetLayoutDir]);
    let dir = tempfile::tempdir().unwrap();
    let path = path(&dir);
    let trace = Trace::default();
    let _hook = trace.observe(&path);
    let mut env = test_env();
    env.plugin_own_cache_dir = dir.path().to_owned();
    env.layout_dir = Some("/fixture/layouts".into());
    let (tx, rx) = yinz_runtime::channels::unbounded();
    env.senders.to_plugin = Some(yinz_runtime::channels::SenderWithContext::new(tx));
    let (id, owner) = (env.plugin_id, env.client_id);
    let process = PluginProcess::start(spec(&path, "host-parent"), env, Arc::default()).unwrap();
    let generation = process.generation();
    assert!(queued(generation, owner, Event::InputReceived)
        .claim()
        .is_some());
    let (map, running) = tests::register_parent(process);
    let mut plugin = running.lock().unwrap();
    plugin
        .load(&PluginUserConfiguration::new(BTreeMap::from([(
            "fixture".into(),
            "plain".into(),
        )])))
        .unwrap();
    let next = || rx.recv_timeout(rv::default_timeout()).unwrap().0;
    let tick = || {
        assert!(
            matches!(next(),PluginInstruction::PluginTick(p,c,g) if (p,c,g)==(id,owner,generation))
        )
    };
    let PluginInstruction::RequestPermissions {
        plugin_id,
        instance_id,
        client_id,
        permissions,
    } = next()
    else {
        panic!("missing request")
    };
    assert_eq!(
        (plugin_id, instance_id, client_id),
        (id, plugin.instance_id, owner)
    );
    assert_eq!(permissions, [PermissionType::ReadApplicationState]);
    tick();
    let target = map.permission_instance(id, instance_id).unwrap();
    assert_eq!(target.owner, owner);
    let mut grants = target.host.permissions().unwrap_or_default();
    grants.extend(&permissions);
    target.host.set_permissions(grants);
    target.workers.unwrap().permission_answer(
        &plugin.env().senders,
        id,
        owner,
        &permissions,
        PermissionStatus::Granted,
    );
    assert!(plugin
        .env()
        .permissions
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .contains(&permissions[0]));
    tick();
    assert!(plugin
        .update(&Event::PermissionRequestResult(PermissionStatus::Granted))
        .unwrap());
    tick();
    assert!(rx.try_recv().is_err());
    let a = ClientId::for_attachment(2, AttachmentGeneration([2; 16]));
    let b = ClientId::for_attachment(2, AttachmentGeneration([3; 16]));
    for (client, previous, redraw) in [(a, None, false), (b, Some(a), true)] {
        assert_eq!(
            plugin.env().senders.session.register_attachment(client),
            previous
        );
        plugin.env_mut().client_id = client;
        assert_eq!(plugin.update(&Event::InputReceived).unwrap(), redraw);
    }
    tests::assert_sites(&witness, plugin.env(), &[b, a, b, b]);
    assert_eq!(plugin.env().client_id, b);
    assert_eq!(plugin.env().owner_client_id, owner);
    assert!(rx.try_recv().is_err());
    assert_eq!(
        map.permission_instance(id, instance_id).unwrap().owner,
        owner
    );
    assert_eq!(plugin.render_optional(5, 40).unwrap(), None);
    assert!(plugin.plugin_tick().unwrap());
    assert_eq!(plugin.render_optional(5, 40).unwrap().unwrap(), b"settled");
    let start = Instant::now();
    plugin.dispose();
    assert!(start.elapsed() < Duration::from_secs(2));
    drop(plugin);
    drop(map);
    drop(running);
    removed(generation);
    trace.check(
        generation,
        &[
            "Load",
            "Update",
            "PermissionResult",
            "Update",
            "Update",
            "Render",
            "Tick",
            "Render",
            "Unload",
            "UnloadStatus",
            "Cancel",
        ],
        11,
    );
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn interrupt_during_host_reply() {
    let _direct = rv::direct().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = path(&dir);
    let trace = Trace::default();
    let gate = Gate::new(&trace, &path);
    let (tx, rx) = crossbeam::channel::bounded(1);
    let _interrupt = describe_observation::observe(&path, move |_, _, _, event| {
        if event == Report::Interrupted {
            let _ = tx.try_send(());
        }
    });
    let mut plugin =
        PluginProcess::start(spec(&path, "host-interrupt"), test_env(), Arc::default()).unwrap();
    let generation = plugin.generation();
    assert!(
        queued(generation, plugin.env().client_id, Event::InputReceived)
            .claim()
            .is_some()
    );
    let cancel = plugin.env().cancel.clone();
    let tripped = plugin.env().cancel_tripped.clone();
    gate.enable();
    thread::scope(|s| {
        let stop = s.spawn(move || {
            gate.wait();
            cancel.store(true, Ordering::Release);
            rx.recv_timeout(rv::default_timeout()).unwrap();
            assert!(tripped.load(Ordering::Acquire));
            gate.reaped();
            drop(gate);
        });
        assert!(plugin.update(&Event::InputReceived).is_err());
        stop.join().unwrap();
    });
    assert!(plugin.tick().is_err());
    plugin.dispose_with_cleanup(true);
    drop(plugin);
    removed(generation);
    trace.check(generation, &["Update"], 0);
}

// A private observation on one process. Only the interval and clock reading
// are injectable. The real watchdog owns the interrupt and joins on disposal.
#[derive(Clone)]
pub(crate) struct CleanupProbe {
    label: &'static str,
    expire_clock: bool,
    start: crossbeam::channel::Receiver<()>,
    interrupted: crossbeam::channel::Sender<()>,
    events: Arc<Mutex<Vec<String>>>,
    status: Status,
}
impl CleanupProbe {
    fn record(&self, event: impl Into<String>) {
        self.events.lock().unwrap().push(event.into());
    }
    pub(super) fn arm(&self, grace: Duration) -> Duration {
        assert_eq!(grace, Duration::from_secs(2));
        if self.expire_clock {
            return rv::default_timeout();
        }
        self.start.recv_timeout(rv::default_timeout()).unwrap();
        Duration::from_millis(1)
    }
    pub(super) fn after_pending(&self, deadline: Instant, grace: Duration) -> Instant {
        self.record("pending");
        if self.expire_clock {
            deadline
        } else {
            deadline - grace
        }
    }
    pub(super) fn interrupted(&self) {
        self.record("watchdog");
        self.interrupted.send(()).unwrap();
    }
    pub(super) fn outcome(&self, result: &Result<()>) {
        let failure = result.as_ref().unwrap_err();
        assert_eq!(
            failure.to_string(),
            format!("unloading {} plugin", self.label)
        );
        let error = failure.root_cause().to_string();
        if self.expire_clock {
            assert_eq!(
                error,
                format!("{} unload exceeded its two-second deadline", self.label)
            );
        } else {
            assert!(
                error.contains("interrupted") || error.contains("exited"),
                "{error}"
            );
        }
        self.record("failed");
    }
    pub(super) fn joined(&self) {
        self.record("joined");
    }
    pub(super) fn retired(&self) {
        use std::os::unix::process::ExitStatusExt;
        assert!(self.status.get().unwrap()().unwrap().signal().is_some());
        self.record("final");
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn pending_unload_grace_retires_process() {
    capture_history();
    for expire_clock in [true, false] {
        let direct = rv::direct().unwrap();
        let witness = direct.witness();
        witness.watch(&[CommandType::GetPluginIds]);
        let dir = tempfile::tempdir().unwrap();
        let path = path(&dir);
        let trace = Trace::default();
        let gate = Gate::new(&trace, &path);
        let mut env = test_env();
        env.resolved_source_path = Some(path.clone());
        let mut plugin =
            PluginProcess::start(spec(&path, "host-pending"), env, Arc::default()).unwrap();
        let g = plugin.generation();
        let actor = ClientId::for_attachment(3, AttachmentGeneration([4; 16]));
        let reply = queued(g, actor, Event::InputReceived);
        if expire_clock {
            assert!(reply.claim().is_some());
        }
        let (tx, start) = crossbeam::channel::bounded(1);
        let (interrupted, rx) = crossbeam::channel::bounded(1);
        let events = Arc::new(Mutex::new(vec![]));
        plugin.cleanup_probe = Some(CleanupProbe {
            label: "fixture",
            expire_clock,
            start,
            interrupted,
            events: events.clone(),
            status: gate.status.clone(),
        });
        gate.enable();
        let started = Instant::now();
        thread::scope(|scope| {
            if !expire_clock {
                scope.spawn(move || {
                    gate.wait();
                    tx.send(()).unwrap();
                    rx.recv_timeout(rv::default_timeout()).unwrap();
                    gate.reaped();
                });
            }
            plugin.dispose_with_cleanup(true);
        });
        assert!(started.elapsed() < rv::default_timeout());
        assert!(plugin.is_disposed());
        if !expire_clock {
            tests::assert_sites(&witness, plugin.env(), &[actor]);
        }
        drop(plugin);
        removed(g);
        {
            let history = history(&path);
            assert!(history.contains("unloading fixture plugin"), "{history}");
            assert!(!history.contains("Steel"), "{history}");
            if expire_clock {
                assert!(history.contains("fixture unload exceeded its two-second deadline"));
            } else {
                assert!(
                    history.contains("interrupted") || history.contains("exited"),
                    "{history}"
                );
            }
        }
        if expire_clock {
            assert_eq!(
                *events.lock().unwrap(),
                ["pending", "failed", "joined", "final"]
            );
            trace.check(g, &["Unload", "UnloadStatus"], 2);
        } else {
            assert_eq!(
                *events.lock().unwrap(),
                ["pending", "watchdog", "failed", "joined", "final"]
            );
            trace.check(g, &["Unload", "UnloadStatus", "Update"], 2);
        }
    }
}

/// Output larger than any event can carry.
pub(crate) fn too_large() -> Event {
    let output = vec![0; yinz_types::compact_bytes::MAX_BYTES + 1];
    Event::RunCommandResult(Some(0), output, vec![], Default::default())
}

/// The runner has seen neither the event nor its actor, so the permission result that came with it
/// is the first call.
#[test]
fn a_permission_result_arrives_when_its_event_cannot_be_sent() {
    let _direct = rv::direct().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = path(&dir);
    let trace = Trace::default();
    let _hook = trace.observe(&path);
    let mut plugin =
        PluginProcess::start(spec(&path, "host-lone-answer"), test_env(), Arc::default()).unwrap();
    let generation = plugin.generation();
    let completion = crate::permissions::Completion {
        request: crate::permissions::Request::new(
            generation,
            plugin.env().client_id,
            vec![PermissionType::ReadApplicationState],
            "read".into(),
        ),
        result: Ok(PermissionStatus::Granted),
    };
    // JSON writes each of these characters as six bytes, which is more than a frame holds.
    let event = Value::String("\u{1}".repeat(client::MAX_FRAME / 6 + 1));
    let mut unsent = None;
    let state = plugin
        .with_lifecycle(|runtime| {
            let state;
            (state, unsent) = runtime
                .update_with_permissions(Op::Update(v::Event { event }), vec![completion])?;
            Ok(state)
        })
        .unwrap();
    let unsent = format!("{:#}", anyhow!(unsent.expect("the event fits in no frame")));
    assert!(unsent.contains("frame payload exceeds"), "{unsent}");
    assert!(state.render_requested);
    trace.check(generation, &["PermissionResult"], 1);
    plugin.dispose_with_cleanup(false);
}

#[test]
fn unload_goes_on_after_a_reply_that_cannot_be_sent() {
    capture_history();
    let _direct = rv::direct().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = path(&dir);
    let trace = Trace::default();
    let _hook = trace.observe(&path);
    let mut env = test_env();
    env.resolved_source_path = Some(path.clone());
    let owner = env.owner_client_id;
    let mut plugin =
        PluginProcess::start(spec(&path, "host-unload-event"), env, Arc::default()).unwrap();
    let generation = plugin.generation();
    let _replies = [
        queued(generation, owner, too_large()),
        queued(generation, owner, Event::ConfigWasWrittenToDisk),
    ];
    plugin.dispose_with_cleanup(true);
    trace.check(
        generation,
        &[
            "Unload",
            "UnloadStatus",
            "UnloadStatus",
            "Update",
            "UnloadStatus",
            "Cancel",
        ],
        6,
    );
    let history = history(&path);
    assert!(
        history.contains("skipped the event RunCommandResult"),
        "{history}"
    );
    assert!(!history.contains("unloading fixture plugin"), "{history}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod registry {
    use super::*;
    use crate::plugin_process::client::runner::with_startup_probe;
    use crate::runner_registry::{Input, RunnerRegistry};
    use std::{
        ffi::OsString,
        fs,
        os::unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::PermissionsExt,
            process::{CommandExt, ExitStatusExt},
        },
        path::PathBuf,
        process::{Command, Stdio},
    };
    use yinz_config::config::Config;

    const KEY: &str = "custom\nrunner";
    fn peer() -> PathBuf {
        PathBuf::from(std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap())
            .canonicalize()
            .unwrap()
    }
    fn tokens(mode: &str) -> Vec<OsString> {
        [mode, "", "two words", "$literal*"]
            .into_iter()
            .map(Into::into)
            .collect()
    }
    pub(crate) fn table(
        program: &Path,
        mode: &str,
        path: Option<&str>,
    ) -> crate::runner_registry::RunnerRegistry {
        let path = path.map(|p| format!("PATH {p:?};")).unwrap_or_default();
        let text = format!(
            r#"plugin_runners {{ {KEY:?} {program:?} "{mode}" "" "two words" "$literal*" {{
            env {{ {path} YINZ_FIXTURE_SENTINEL "configured"; YINZ_PLUGIN_RUNNER "wrong"; YINZ_PLUGIN_ID "0"; }}
        }}; }}"#
        );
        RunnerRegistry(
            Config::from_kdl(&text, None).unwrap().plugin_runners,
            std::env::vars_os,
        )
    }
    fn input(root: &Path) -> Input {
        Input::Configured {
            root: root.into(),
            entry: root.join("entry.data"),
            runner: json!([17,{"opaque":true}]),
        }
    }
    pub(crate) fn selected(registry: &RunnerRegistry, root: &Path) -> Result<RunnerSpec> {
        registry.resolve(KEY, &root.join("entry.data"), input(root), &["render"])
    }
    fn command(
        root: &Path,
        program: &Path,
        mode: &str,
        path: Option<&str>,
        exec: bool,
    ) -> RunnerSpec {
        let registry = table(program, mode, path);
        if exec {
            registry
                .resolve(
                    "exec",
                    &root.join("entry.data"),
                    Input::Exec {
                        program: program.into(),
                        args: tokens(mode),
                        root: root.into(),
                        runner: json!([17,{"opaque":true}]),
                    },
                    &[],
                )
                .unwrap()
        } else {
            selected(&registry, root).unwrap()
        }
    }
    #[test]
    fn plugin_runners_registry_inputs() {
        let root = Path::new("/fixture");
        let mut registry = table(&peer(), "registry-ok", None);
        for key in ["steel", "exec"] {
            registry.0.insert(key.into(), registry.0[KEY].clone());
            assert!(registry.resolve(key, root, input(root), &[]).is_err());
        }
        assert!(registry
            .resolve("missing", root, input(root), &[])
            .err()
            .unwrap()
            .to_string()
            .contains("missing"));
        assert!(selected(&registry, Path::new("relative")).is_err());
        for exec in [false, true] {
            let spec = command(root, &peer(), "registry-ok", None, exec);
            let Recipe::Command { args, payload, .. } = spec.recipe else {
                panic!()
            };
            let mut expected = tokens("registry-ok");
            if !exec {
                expected.push(root.join("entry.data").into_os_string());
            }
            assert_eq!(args, expected);
            assert_eq!(payload.entry, (!exec).then(|| root.join("entry.data")));
        }
    }

    fn isolated(body: impl FnOnce(&Path, &Path)) {
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        if std::env::var_os("YINZ_RUNNER_TEST_CHILD").is_some() {
            // This process runs only this case. Bound even a wedged child harness.
            unsafe {
                libc::alarm(60);
            }
            let _direct = rv::direct().unwrap();
            body(&cwd, &cwd.join("root"));
            assert_eq!(std::env::var("YINZ_PLUGIN_ID").unwrap(), "inherited-id");
            assert_eq!(
                std::env::var("YINZ_PLUGIN_RUNNER").unwrap(),
                "inherited-key"
            );
            println!("registry-child-ok");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        for path in ["root", "root/rel", "rel", "I", "A", "B"] {
            fs::create_dir(cwd.join(path)).unwrap();
        }
        fs::write(cwd.join("root/entry.data"), "").unwrap();
        let current = thread::current();
        let name = current.name().unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .current_dir(&cwd)
            .env("YINZ_RUNNER_TEST_CHILD", "1")
            .env("PATH", cwd.join("I"))
            .env("YINZ_FIXTURE_SENTINEL", "inherited")
            .env("YINZ_FIXTURE_BYTES", OsString::from_vec(vec![0xff]))
            .env("YINZ_PLUGIN_ID", "inherited-id")
            .env("YINZ_PLUGIN_RUNNER", "inherited-key")
            .env("YINZ_TEST_V1_RUNNER", peer())
            .output()
            .unwrap();
        assert!(
            result.status.success()
                && String::from_utf8_lossy(&result.stdout).contains("registry-child-ok"),
            "{result:?}"
        );
    }
    fn read(path: PathBuf) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
    fn success(root: &Path, program: &Path, expected: &Path, path: Option<&str>, exec: bool) {
        let spec = command(root, program, "registry-ok", path, exec);
        let mut process = PluginProcess::start(spec, test_env(), Arc::default()).unwrap();
        let observed = read(root.join("observed.json"));
        let entry = &observed["entry"];
        let mut argv = vec![program.as_os_str().to_owned()];
        argv.extend(tokens("registry-ok"));
        if !exec {
            argv.push(root.join("entry.data").into_os_string());
        }
        assert_eq!(
            entry["args"],
            json!(argv.iter().map(|a| a.as_bytes()).collect::<Vec<_>>())
        );
        assert_eq!(entry["exe"], json!(expected.canonicalize().unwrap()));
        assert_eq!(entry["cwd"], json!(root));
        assert_eq!(entry["key"], if exec { "exec" } else { KEY });
        assert_eq!(
            entry["sentinel"],
            if exec { "inherited" } else { "configured" }
        );
        assert_eq!(entry["bytes"], json!([255]));
        assert_eq!(
            observed["init"]["plugin"]["generation"],
            process.generation()
        );
        assert_eq!(process.env().runner.as_ref().unwrap().runner.name, "script");
        assert!(process.tick().unwrap());
        process.dispose_with_cleanup(false);
    }

    #[test]
    fn plugin_runners_ordinary_identity() {
        isolated(|_, root| {
            for exec in [false, true] {
                success(root, &peer(), &peer(), None, exec);
            }
        });
    }

    fn install(dir: &Path) -> PathBuf {
        let target = dir.join("probe-404");
        fs::copy(peer(), &target).unwrap();
        target
    }
    #[test]
    fn plugin_runners_path_precedence() {
        isolated(|cwd, root| {
            let i = install(&cwd.join("I"));
            let a = install(&cwd.join("A"));
            let b = install(&cwd.join("B"));
            let name = Path::new("probe-404");
            for (path, expected, exec) in [
                (Some("../A:../B"), &a, false),
                (Some("../B:../A"), &b, false),
                (None, &i, false),
                (Some("../B"), &i, true),
                (Some("missing:../B"), &b, false),
                (Some("entry.data:../B"), &b, false),
            ] {
                success(root, name, expected, path, exec);
            }
            fs::set_permissions(&a, fs::Permissions::from_mode(0o644)).unwrap();
            success(root, name, &b, Some("../A:../B"), false);
        });
    }
    #[test]
    fn plugin_runners_path_root_segments() {
        isolated(|cwd, root| {
            install(cwd);
            install(&cwd.join("rel"));
            install(&cwd.join("B"));
            let here = install(root);
            let rel = install(&root.join("rel"));
            for (path, expected) in [
                ("rel:../B", &rel),
                (":../B", &here),
                ("missing:", &here),
                ("", &here),
            ] {
                success(root, Path::new("probe-404"), expected, Some(path), false);
            }
            success(root, Path::new("rel/probe-404"), &rel, Some("../B"), false);
        });
    }
    fn failure(spec: RunnerSpec, env: PluginEnv) -> (anyhow::Error, String) {
        let Recipe::Command { program, args, .. } = &spec.recipe else {
            panic!()
        };
        let argv = std::iter::once(program.as_os_str())
            .chain(args.iter().map(|a| a.as_os_str()))
            .collect::<Vec<_>>();
        let prefix = format!("runner {:?} command {argv:?}", spec.label);
        let count = runtime_count();
        let error = PluginProcess::start(spec, env, Arc::default())
            .err()
            .unwrap();
        let message = format!("{error:#}");
        assert!(message.starts_with(&prefix), "{message}");
        assert!(!message.contains("Steel worker") && !message.contains("YINZ_FIXTURE_SENTINEL"));
        assert_eq!(runtime_count(), count);
        (error, message)
    }
    fn spawn_failure(spec: RunnerSpec, errno: i32, code: &str) {
        let (cause, error) = failure(spec, test_env());
        let io = cause.root_cause().downcast_ref::<std::io::Error>().unwrap();
        assert_eq!(io.raw_os_error(), Some(errno), "{error}");
        assert!(
            error.contains(&format!("failed to spawn ({code},"))
                && error.contains("stderr=<unavailable>"),
            "{error}"
        );
    }
    #[test]
    fn plugin_runners_path_direct_errno() {
        isolated(|cwd, root| {
            install(&cwd.join("I"));
            let relative = Path::new("entry.data/probe-404");
            for program in [relative, &root.join(relative)] {
                for exec in [false, true] {
                    spawn_failure(
                        command(root, program, "registry-ok", Some("../I"), exec),
                        libc::ENOTDIR,
                        "ENOTDIR",
                    );
                }
            }
            assert!(!root.join("observed.json").exists());
        });
    }
    #[test]
    fn plugin_runners_path_errors() {
        isolated(|cwd, root| {
            let path = "../A:../B";
            let spec = |path| {
                command(
                    root,
                    Path::new("probe-404"),
                    "registry-ok",
                    Some(path),
                    false,
                )
            };
            spawn_failure(spec(path), libc::ENOENT, "ENOENT");
            spawn_failure(spec("entry.data"), libc::ENOENT, "ENOENT");
            let a = cwd.join("A/probe-404");
            fs::write(&a, "no executable format").unwrap();
            fs::set_permissions(&a, fs::Permissions::from_mode(0o644)).unwrap();
            spawn_failure(spec(path), libc::EACCES, "EACCES");
            spawn_failure(spec("../A:entry.data:missing"), libc::EACCES, "EACCES");
            install(&cwd.join("B"));
            fs::set_permissions(&a, fs::Permissions::from_mode(0o755)).unwrap();
            spawn_failure(spec(path), libc::ENOEXEC, "ENOEXEC");
            assert!(!root.join("observed.json").exists());
        });
    }

    struct Logs(Mutex<Vec<String>>);
    static LOGS: Logs = Logs(Mutex::new(Vec::new()));
    impl log::Log for Logs {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, record: &log::Record<'_>) {
            self.0.lock().unwrap().push(record.args().to_string());
        }
        fn flush(&self) {}
    }

    fn startup_faults(modes: &[&'static str]) {
        let _direct = rv::direct().unwrap();
        log::set_logger(&LOGS).unwrap();
        log::set_max_level(log::LevelFilter::Info);
        for exec in [true, false] {
            for &mode in modes {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path().canonicalize().unwrap();
                let flag = root.join("closed");
                let env = test_env();
                let cancelled = env.cancel.clone();
                let writes = Arc::new(Mutex::new(Vec::new()));
                let sent = writes.clone();
                let reaped = Arc::new(std::sync::OnceLock::new());
                let retired = reaped.clone();
                let spec = command(&root, &peer(), mode, None, exec);
                LOGS.0.lock().unwrap().clear();
                let before = Instant::now();
                let error = with_startup_probe(
                    move |runtime, start, deadline| {
                        assert!(start >= before && start <= Instant::now());
                        assert_eq!(deadline - start, Duration::from_secs(30));
                        let pid = runtime.runner_pid();
                        if matches!(mode, "registry-exit" | "registry-closed") {
                            loop {
                                let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
                                let result = unsafe {
                                    libc::waitid(
                                        libc::P_PID,
                                        pid as _,
                                        &mut info,
                                        libc::WNOHANG | libc::WEXITED | libc::WNOWAIT,
                                    )
                                };
                                if result != 0
                                    && std::io::Error::last_os_error().kind()
                                        == std::io::ErrorKind::Interrupted
                                {
                                    continue;
                                }
                                assert_eq!(result, 0);
                                if mode == "registry-exit" && info.si_signo != 0 {
                                    assert_eq!(unsafe { info.si_status() }, 23);
                                    break;
                                }
                                if flag.exists() {
                                    break;
                                }
                                assert!(Instant::now() < deadline);
                                thread::yield_now();
                            }
                        }
                        runtime.trace_wire(move |write, bytes| {
                            if write {
                                sent.lock().unwrap().extend_from_slice(bytes)
                            }
                        });
                        let expired = AtomicBool::new(false);
                        runtime.observe(move |event| {
                            match event {
                                Observation::Send(d) | Observation::Receive(d) => {
                                    assert_eq!(d, deadline)
                                },
                                Observation::Read if mode == "registry-expire" => {
                                    expired.store(true, Ordering::Release)
                                },
                                Observation::Read if mode == "registry-cancel" => {
                                    cancelled.store(true, Ordering::Release)
                                },
                                _ => {},
                            }
                            if expired.load(Ordering::Acquire) {
                                deadline + Duration::from_secs(1)
                            } else {
                                Instant::now()
                            }
                        });
                        Box::new(move |runtime| {
                            retired.set(runtime.reaped_status()().unwrap()).unwrap()
                        })
                    },
                    || failure(spec, env).1,
                );
                let status = reaped.get().unwrap();
                if mode == "registry-exit" {
                    assert_eq!(status.code(), Some(23));
                }
                assert!(error.contains("offers protocol [1]"), "{error}");
                let cause = match mode {
                    "registry-version" => {
                        assert!(error.contains("runner script 2 selected protocol 2"));
                        "unsupported Ready selection 2"
                    },
                    "registry-malformed" => {
                        assert!(error.contains("runner script 2 selected protocol 1"));
                        "decode runner Ready"
                    },
                    "registry-expire" => "deadline",
                    "registry-cancel" => "cancelled",
                    "registry-closed" => {
                        if error.contains("Broken pipe") {
                            "write runner request"
                        } else {
                            "closed input"
                        }
                    },
                    "registry-silent" => "stderr=<empty>",
                    "registry-late" => "late\\xff",
                    "registry-overflow" => "(truncated)",
                    _ => "exited before Ready",
                };
                if !matches!(mode, "registry-version" | "registry-malformed") {
                    assert!(error.contains("runner unknown unknown selected protocol unknown"));
                }
                assert!(error.contains(cause), "{error}");
                let count = usize::from(mode != "registry-silent");
                assert_eq!(error.matches("unique-prefix").count(), count);
                let logs = LOGS.0.lock().unwrap();
                let label = if exec { "exec" } else { "custom\\nrunner" };
                assert_eq!(
                    logs.iter()
                        .filter(|l| l.contains("unique-prefix")
                            && l.contains(label)
                            && l.contains("generation="))
                        .count(),
                    count
                );
                let bytes = writes.lock().unwrap();
                let hello = v::CODEC
                    .encode_json(&v::HostMessage::Hello(v::Hello::default()))
                    .unwrap();
                assert!(hello.starts_with(&bytes));
                if !matches!(mode, "registry-closed" | "registry-exit") {
                    assert_eq!(*bytes, hello);
                }
                assert!(!root.join("observed.json").exists());
            }
        }
    }
    #[test]
    fn plugin_runners_rejected_ready() {
        startup_faults(&["registry-version", "registry-malformed"]);
    }
    #[test]
    fn plugin_runners_ready_expiry() {
        startup_faults(&["registry-expire"]);
    }
    #[test]
    fn plugin_runners_exit_before_hello() {
        startup_faults(&["registry-exit", "registry-closed"]);
    }
    #[test]
    fn plugin_runners_spawn_and_early_exit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("file name");
        fs::write(&file, "ordinary file").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        for exec in [false, true] {
            spawn_failure(
                command(&root, &root.join("missing"), "registry-ok", None, exec),
                libc::ENOENT,
                "ENOENT",
            );
            spawn_failure(
                command(&root, &file, "registry-ok", None, exec),
                libc::EACCES,
                "EACCES",
            );
        }
        startup_faults(&["registry-silent", "registry-late", "registry-overflow"]);
    }
    #[test]
    fn manifest_check_deadline_through_silent_describe() {
        use yinz_plugin_authoring::manifest;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("entry"), "").unwrap();
        let selection =
            yinz_config::plugins::ManifestSelection::new(root.join("plugin.kdl")).unwrap();
        let config = Config::from_kdl(
            &format!(r#"plugin_runners {{ custom {:?} "probe-stall"; }}"#, peer()),
            None,
        )
        .unwrap();
        let (mut report, launch) = manifest::check(
            &selection,
            None,
            Some("runner \"custom\"\nentrypoint \"entry\""),
            &config.plugin_runners,
            None,
        );
        let receives = Arc::new(AtomicUsize::new(0));
        let phases = receives.clone();
        let error = with_startup_probe(
            move |runtime, start, deadline| {
                assert_eq!(deadline - start, Duration::from_secs(30));
                let expired = AtomicBool::new(false);
                runtime.observe(move |event| {
                    match event {
                        Observation::Send(d) => assert_eq!(d, deadline),
                        Observation::Receive(d) => {
                            assert_eq!(d, deadline);
                            phases.fetch_add(1, Ordering::Relaxed);
                        },
                        Observation::Blocked if phases.load(Ordering::Relaxed) == 3 => {
                            expired.store(true, Ordering::Relaxed)
                        },
                        _ => {},
                    }
                    if expired.load(Ordering::Relaxed) {
                        deadline + Duration::from_secs(1)
                    } else {
                        Instant::now()
                    }
                });
                Box::new(|_| {})
            },
            || {
                crate::probe_manifest(
                    launch.unwrap(),
                    &config.plugin_runners,
                    yinz_types::input::layout::RunPluginLocation::File(selection.selected),
                    &BTreeMap::new(),
                    Arc::default(),
                    &mut report,
                )
            },
        )
        .unwrap_err();
        assert_eq!(receives.load(Ordering::Relaxed), 3);
        assert!(format!("{error:#}").contains("deadline"), "{error:#}");
    }

    #[test]
    fn plugin_runners_ordinary_deadlines() {
        startup_faults(&["registry-cancel"]);
        let _direct = rv::direct().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut process = PluginProcess::start(
            command(&root, &peer(), "registry-call", None, false),
            test_env(),
            Arc::default(),
        )
        .unwrap();
        let bytes = Arc::new(AtomicUsize::new(0));
        let sent = bytes.clone();
        let status = RUNTIMES.with_borrow_mut(|map| {
            let runtime = map.get_mut(&process.generation()).unwrap().test_runtime();
            let expired = AtomicBool::new(false);
            runtime.observe(move |event| {
                if matches!(event, Observation::Read) {
                    expired.store(true, Ordering::Release);
                }
                Instant::now()
                    + Duration::from_secs(if expired.load(Ordering::Acquire) {
                        31
                    } else {
                        0
                    })
            });
            runtime.trace_wire(move |write, b| {
                if write {
                    sent.fetch_add(b.len(), Ordering::Relaxed);
                }
            });
            runtime.reaped_status()
        });
        let error = process.tick().unwrap_err();
        assert!(format!("{error:#}").contains("deadline"));
        assert!(status().is_some());
        let count = bytes.load(Ordering::Relaxed);
        assert!(count > 0 && process.tick().is_err());
        assert_eq!(bytes.load(Ordering::Relaxed), count);
        process.dispose_with_cleanup(false);
    }

    #[test]
    fn plugin_runners_owned_group_interrupt() {
        use std::{io::BufRead, os::fd::AsRawFd};
        struct Guard(std::process::Child);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let _direct = rv::direct().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = fs::File::create(root.join("sentinel")).unwrap();
        let fd = file.as_raw_fd();
        assert!(fd > 2);
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
        let mut process = PluginProcess::start(
            command(&root, &peer(), "registry-ok", None, false),
            test_env(),
            Arc::default(),
        )
        .unwrap();
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, 0);
        file.sync_all().unwrap();
        let (pid, status) = RUNTIMES.with_borrow_mut(|map| {
            let runtime = map.get_mut(&process.generation()).unwrap().test_runtime();
            (runtime.runner_pid() as i32, runtime.reaped_status())
        });
        assert_ne!(pid, unsafe { libc::getpgrp() });
        assert_eq!(unsafe { libc::getpgid(pid) }, pid);
        let mut member = Guard(
            Command::new(peer())
                .arg("registry-member")
                .process_group(pid)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        std::io::BufReader::new(member.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), pid.to_string());
        assert!(process.tick().unwrap());
        process.interrupt.interrupt();
        assert_eq!(status().unwrap().signal(), Some(libc::SIGKILL));
        assert_eq!(member.0.wait().unwrap().signal(), Some(libc::SIGKILL));
        assert!(process.tick().is_err());
        process.dispose_with_cleanup(false);
    }
}

#[test]
fn slow_host_command_preserves_manifest_tag() {
    capture_history();
    let env = test_env();
    let marker = env.log_identity();
    let command = CommandType::RestartAgentPane;
    warn_slow_host_command(&env, command, Duration::from_millis(999));
    warn_slow_host_command(&env, command, Duration::from_secs(1));

    let tag = log_tag(&marker, "fixture", Path::new("/tools/entry.data"));
    env.manifest_attempt.tag.set(tag.into()).unwrap();
    warn_slow_host_command(&env, command, Duration::from_secs(2));
    let lines = HISTORY.0.lock().unwrap().clone();
    assert_eq!(
        lines,
        [
            format!("{marker} plugin host command {command} took 1s"),
            format!("{marker} [fixture:/tools/entry.data] host command {command} took 2s"),
        ]
    );
}

struct History(Mutex<Vec<String>>);
static HISTORY: History = History(Mutex::new(Vec::new()));
impl log::Log for History {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        HISTORY.0.lock().unwrap().push(record.args().to_string());
    }
    fn flush(&self) {}
}

pub(crate) fn capture_history() {
    log::set_logger(&HISTORY).unwrap();
    log::set_max_level(log::LevelFilter::Info);
}

pub(crate) fn history(path: &Path) -> String {
    use yinz_plugin_authoring::{log_target_tail, LogIdentity, LogTarget};
    use yinz_types::input::layout::RunPluginLocation;
    let other = path.with_file_name("other").join("plugin.kdl");
    let marker = LogIdentity::manifest(&RunPluginLocation::File(other.clone()), &other).marker();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("history");
    let lines = HISTORY.0.lock().unwrap().join("\n");
    std::fs::write(&file, format!("{lines}\n{marker} unrelated-source\n")).unwrap();
    let selected = log_target_tail(&file, &LogTarget::File(path.into()), 1000).unwrap();
    assert!(!selected.contains("unrelated-source"));
    selected
}
