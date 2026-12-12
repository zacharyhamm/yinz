//! Real host deliveries to the independent public v1 fixture.
use super::*;
use crate::{
    reply_verifier as rv,
    test_env::{notification, queued, test_env},
    ClientId,
};
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use yinz_steel::runner_client::Payload;
use yinz_steel::worker::Observation;
use yinz_types::{
    data::PermissionType, input::layout::PluginUserConfiguration,
    render_negotiation::AttachmentGeneration,
};

pub(crate) fn spec(path: &Path, mode: &str) -> RunnerSpec {
    RunnerSpec {
        path: path.to_owned(),
        label: "fixture",
        reserved_pipe: None,
        required: if mode == "host-parent" {
            &["render"]
        } else {
            &[]
        },
        recipe: Recipe::Command {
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
        let error = result.as_ref().unwrap_err().to_string();
        if self.expire_clock {
            assert_eq!(error, "Steel unload exceeded its two-second deadline");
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
    for expire_clock in [true, false] {
        let direct = rv::direct().unwrap();
        let witness = direct.witness();
        witness.watch(&[CommandType::GetPluginIds]);
        let dir = tempfile::tempdir().unwrap();
        let path = path(&dir);
        let trace = Trace::default();
        let gate = Gate::new(&trace, &path);
        let mut plugin =
            PluginProcess::start(spec(&path, "host-pending"), test_env(), Arc::default()).unwrap();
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
