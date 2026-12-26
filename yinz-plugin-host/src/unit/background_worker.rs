use super::*;
use crate::reply_verifier as rv;
use crate::{update_quiescence::PauseGate, PluginInstruction};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use yinz_bus::screen::ScreenInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_test_support::Watched;
use yinz_types::data::CommandType;
use yinz_types::render_negotiation::AttachmentGeneration;

const CLIENT: ClientId = ClientId::new(1);

#[test]
fn oversized_posts_count_retained_capacity_of_both_strings() {
    let (sender, receiver) = mpsc::channel();
    let used = Arc::default();
    for (name, payload) in [
        (String::with_capacity(POST_BUDGET), String::new()),
        (String::new(), String::with_capacity(POST_BUDGET)),
    ] {
        let error = post_job(&sender, &used, CLIENT, name, payload).unwrap_err();
        assert!(error.to_string().contains("64 MiB queue budget"));
        assert_eq!(used.load(Ordering::Relaxed), 0);
        assert!(receiver.try_recv().is_err());
    }
}

#[test]
fn cumulative_posts_recover_capacity_on_dequeue_and_preserve_fifo() {
    let (sender, receiver) = mpsc::channel();
    let used = Arc::default();
    let post = |name: &str| {
        post_job(
            &sender,
            &used,
            CLIENT,
            name.into(),
            String::with_capacity(POST_BUDGET / 2 - POST_OVERHEAD - name.len()),
        )
    };
    post("first").unwrap();
    post("second").unwrap();
    assert_eq!(used.load(Ordering::Relaxed), POST_BUDGET);
    assert!(post("refused").is_err());
    let Message::Job(client, name, payload, reservation) = receiver.recv().unwrap() else {
        panic!("expected post");
    };
    assert_eq!((client, name.as_str()), (CLIENT, "first"));
    drop(reservation);
    // The executing job may still own its payload; only queued jobs count.
    post("third").unwrap();
    drop(payload);
    for expected in ["second", "third"] {
        let Message::Job(_, name, _, _) = receiver.recv().unwrap() else {
            panic!("expected post");
        };
        assert_eq!(name, expected);
    }
    assert_eq!(used.load(Ordering::Relaxed), 0);
}

#[test]
fn empty_posts_are_bounded_and_shutdown_releases_the_queue() {
    let (sender, receiver) = mpsc::channel();
    let used = Arc::default();
    for _ in 0..POST_BUDGET / POST_OVERHEAD {
        post_job(&sender, &used, CLIENT, String::new(), String::new()).unwrap();
    }
    assert!(post_job(&sender, &used, CLIENT, String::new(), String::new()).is_err());
    assert_eq!(
        used.load(Ordering::Relaxed),
        POST_BUDGET / POST_OVERHEAD * POST_OVERHEAD
    );
    drop(receiver);
    assert_eq!(used.load(Ordering::Relaxed), 0);
}

#[test]
fn send_failure_releases_the_reservation() {
    let (sender, receiver) = mpsc::channel();
    let used = Arc::default();
    drop(receiver);
    for _ in 0..2 {
        let error = post_job(
            &sender,
            &used,
            CLIENT,
            String::new(),
            String::with_capacity(POST_BUDGET - POST_OVERHEAD),
        )
        .unwrap_err();
        assert!(error.to_string().contains("stopped"));
        assert_eq!(used.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn concurrent_senders_cannot_exceed_the_budget() {
    let (sender, receiver) = mpsc::channel();
    let used = Arc::default();
    let accepted = AtomicUsize::new(0);
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|threads| {
        for _ in 0..8 {
            threads.spawn(|| {
                start.wait();
                for _ in 0..16 {
                    if post_job(
                        &sender,
                        &used,
                        CLIENT,
                        String::new(),
                        String::with_capacity(POST_BUDGET / 64 - POST_OVERHEAD),
                    )
                    .is_ok()
                    {
                        accepted.fetch_add(1, Ordering::Relaxed);
                    }
                    assert!(used.load(Ordering::Relaxed) <= POST_BUDGET);
                }
            });
        }
    });
    assert_eq!(accepted.load(Ordering::Relaxed), 64);
    assert_eq!(used.load(Ordering::Relaxed), POST_BUDGET);
    assert_eq!(receiver.try_iter().count(), 64);
    assert_eq!(used.load(Ordering::Relaxed), 0);
}

// Register the stopper before spawning the task. Field order closes the
// only release sender before Owner collects both joins, even during unwind.
pub(crate) struct Task {
    _release: crossbeam::channel::Sender<()>,
    pub(crate) owner: rv::Owner,
    pub(crate) workers: Arc<Workers>,
}

impl Task {
    pub(crate) fn new() -> Self {
        Self::with_parent(0)
    }
    fn with_parent(generation: u64) -> Self {
        let owner = rv::Owner::new();
        let workers = Arc::new(Workers::new(generation));
        let registry = workers.clone();
        let (release, wait) = crossbeam::channel::bounded(1);
        owner.life.handle(
            "stop",
            std::thread::spawn(move || {
                let _ = wait.recv_timeout(rv::default_timeout());
                registry.stop();
            }),
        );
        Self {
            _release: release,
            owner,
            workers,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    Spawn,
    Capture(bool, String, String),
    Bind,
    Bound(bool),
    Job(String),
    Turn { busy: bool, waiting: usize },
}

type Notice = (Step, Option<mpsc::Sender<()>>);
static OBSERVERS: LazyLock<Mutex<HashMap<PathBuf, mpsc::Sender<Notice>>>> =
    LazyLock::new(Default::default);

pub(crate) fn observe(path: &Path, step: Step) {
    let sender = OBSERVERS.lock().unwrap().get(path).cloned();
    let Some(sender) = sender else { return };
    // Only gate guest entry. Never hold the registry lock across a wait.
    if matches!(step, Step::Bind | Step::Job(_)) && !FAIL_SPAWN.lock().unwrap().contains_key(path) {
        let (release, wait) = mpsc::channel();
        if sender.send((step, Some(release))).is_ok() {
            assert_ne!(
                wait.recv_timeout(rv::default_timeout()),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
        }
    } else {
        let _ = sender.send((step, None));
    }
}

static FAIL_SPAWN: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

pub(super) fn check_spawn(path: &Path, name: &str) -> Result<()> {
    if FAIL_SPAWN
        .lock()
        .unwrap()
        .get(path)
        .is_some_and(|target| target == name)
    {
        bail!("injected spawn failure for {name}");
    }
    Ok(())
}

pub(crate) struct Observations {
    path: PathBuf,
    notices: mpsc::Receiver<Notice>,
}

impl Observations {
    pub(crate) fn new(path: &Path) -> Self {
        let (tx, notices) = mpsc::channel();
        assert!(OBSERVERS
            .lock()
            .unwrap()
            .insert(path.to_owned(), tx)
            .is_none());
        Self {
            path: path.to_owned(),
            notices,
        }
    }

    pub(crate) fn next(&self, expected: Step) -> Option<mpsc::Sender<()>> {
        let (step, release) = self.notices.recv_timeout(rv::default_timeout()).unwrap();
        assert_eq!(step, expected);
        release
    }

    pub(crate) fn no_more(&self) {
        assert!(matches!(
            self.notices.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    pub(crate) fn fail_spawn(&self, name: &str) {
        FAIL_SPAWN
            .lock()
            .unwrap()
            .insert(self.path.clone(), name.into());
    }

    pub(crate) fn spawned(&self) {
        self.next(Step::Spawn);
    }
}

impl Drop for Observations {
    fn drop(&mut self) {
        FAIL_SPAWN.lock().unwrap().remove(&self.path);
        OBSERVERS.lock().unwrap().remove(&self.path);
    }
}

struct Logs(Watched<Vec<(log::Level, String)>>);
impl log::Log for Logs {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        self.0
            .lock()
            .push((record.level(), record.args().to_string()));
    }
    fn flush(&self) {}
}
static LOGS: LazyLock<Logs> = LazyLock::new(|| Logs(Watched::new(vec![])));
static INSTALL: LazyLock<()> = LazyLock::new(|| {
    log::set_logger(&*LOGS).unwrap();
    log::set_max_level(log::LevelFilter::Info);
});

type Inbox<T> = channels::Receiver<(T, yinz_types::diagnostics::ErrorContext)>;
pub(crate) struct Live {
    _trace: Option<crate::plugin_process::source_observation::Observation>,
    // Disconnect outstanding entry gates and resume pauses before collecting joins.
    observations: Observations,
    pub(crate) task: Task,
    _dir: tempfile::TempDir,
    pub(crate) identity: String,
    pub(crate) tag: String,
    pub(crate) generation: u64,
    pub(crate) actor: ClientId,
    parent: PluginEnv,
    used: Arc<AtomicUsize>,
    _instructions: Inbox<PluginInstruction>,
    _screen: Inbox<ScreenInstruction>,
    gate: PauseGate,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.gate.resume();
    }
}

pub(crate) const A_BYTES: usize = POST_OVERHEAD + 17 + 31;
pub(crate) const B_BYTES: usize = POST_OVERHEAD + 23 + 43;

impl Live {
    pub(crate) fn start(source: &str, trace: Option<&crate::plugin_process::peer::Trace>) -> Self {
        Self::start_script("host-worker", source, trace)
    }

    fn start_script(
        script: &str,
        source: &str,
        trace: Option<&crate::plugin_process::peer::Trace>,
    ) -> Self {
        LazyLock::force(&INSTALL);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("worker.kdl");
        std::fs::write(&path, source).unwrap();
        let task = Task::with_parent(if trace.is_some() {
            next_generation().unwrap()
        } else {
            0
        });
        let _trace = trace.map(|t| t.observe(&path));
        let spec = crate::plugin_process::peer::spec(&path, script);
        let observations = Observations::new(&path);
        let mut env = crate::test_env::test_env();
        env.plugin_config.path = path.with_file_name("plugin.kdl");
        env.resolved_source_path = Some(path.clone());
        let identity = env.log_identity();
        let tag = format!(
            "{identity} [{}:{}]",
            "fixture",
            env.plugin_config.path.display()
        );
        let (tx, instructions) = channels::unbounded();
        env.senders.to_plugin = Some(SenderWithContext::new(tx));
        let (tx, screen) = channels::unbounded();
        env.senders.to_screen = Some(SenderWithContext::new(tx));
        let actor = ClientId::for_attachment(2, AttachmentGeneration([2; 16]));
        let other = ClientId::for_attachment(9, AttachmentGeneration([9; 16]));
        for client in [actor, other] {
            env.senders.session.register_attachment(client);
        }
        env.client_id = actor;
        env.owner_client_id = actor;
        env.workers = Some(task.workers.clone());
        let mut parent = crate::test_env::test_env();
        parent.instance_id = env.instance_id;
        parent.permissions = env.permissions.clone();
        parent.client_id = actor;
        parent.owner_client_id = actor;
        parent.workers = env.workers.clone();
        parent.senders = env.senders.clone();
        parent.cancel = env.cancel.clone();
        task.owner.witness.watch(&[CommandType::GetPluginIds]);
        {
            let _scope = task.owner.scope();
            task.workers.spawn("task".into(), spec, env).unwrap();
        }
        observations.spawned();
        let generation = task.workers.generations().unwrap()[0];
        let used = task.workers.workers.lock().unwrap()["task"]
            .queued_bytes
            .clone();
        Self {
            observations,
            _trace,
            task,
            _dir: dir,
            identity,
            tag,
            generation,
            actor,
            parent,
            used,
            _instructions: instructions,
            _screen: screen,
            gate: Default::default(),
        }
    }

    pub(crate) fn hold(&self, step: Step) -> mpsc::Sender<()> {
        self.observations.next(step).unwrap()
    }

    pub(crate) fn enter(&self, step: Step) {
        self.hold(step).send(()).unwrap();
    }

    pub(crate) fn bound(&self, busy: bool) {
        self.observations.next(Step::Bound(busy));
    }

    pub(crate) fn bind(&self) {
        self.observations
            .next(Step::Capture(true, "eval-out".into(), "eval-log".into()));
        self.enter(Step::Bind);
        self.observations
            .next(Step::Capture(false, "bind-out".into(), "bind-log".into()));
        self.bound(true);
    }

    pub(crate) fn charge(&self, n: usize) {
        assert_eq!(self.used.load(Ordering::Relaxed), n);
    }

    pub(crate) fn post(&self, name: &str) {
        let (n, p) = if name == "A" { (17, 31) } else { (23, 43) };
        let mut job = String::with_capacity(n);
        job.push_str(name);
        let mut payload = String::with_capacity(p);
        payload.push_str("payload");
        self.task
            .workers
            .post("task", self.actor, job, payload)
            .unwrap();
    }

    pub(crate) fn send(&self, message: Message) {
        self.task.workers.send(self.generation, message);
    }

    pub(crate) fn turn(&mut self, busy: bool, waiting: usize, bytes: usize) {
        self.observations.next(Step::Turn { busy, waiting });
        self.charge(bytes);
        if busy {
            assert!(!self.task.owner.wait(|_| true).has("idle"));
        }
    }

    pub(crate) fn idle(&mut self) {
        self.turn(false, 0, 0);
        assert!(self.task.owner.wait(|_| true).has("idle"));
    }

    pub(crate) fn records(&self) -> Vec<(log::Level, String)> {
        LOGS.0
            .lock()
            .iter()
            .filter(|(_, line)| line.starts_with(&self.identity))
            .cloned()
            .collect()
    }

    pub(crate) fn finish(self, live: bool) -> rv::Report {
        let before = self.records();
        let witness = self.task.owner.witness.clone();
        let used = self.used.clone();
        let identity = self.identity.clone();
        drop(self);
        let report = witness.snapshot();
        report.clean();
        let id = report.id("worker:task");
        assert_eq!(report.joined(report.id("stop")), Some(true));
        assert_eq!(report.joined(id), Some(true));
        assert!(
            report
                .events
                .iter()
                .any(|e| matches!(e,rv::Event::Send(t,"worker exit",ok) if *t==id && *ok==live)),
            "{report:?}"
        );
        assert_eq!(used.load(Ordering::Relaxed), 0);
        let after: Vec<_> = LOGS
            .0
            .lock()
            .iter()
            .filter(|(_, line)| line.starts_with(&identity))
            .cloned()
            .collect();
        assert_eq!(after, before, "late worker effects");
        assert!(!after.iter().any(|(_, line)| line.ends_with("guest unload")
            || line.contains("worker already has a pending job")));
        report
    }
}

#[test]
fn v1_partial_spawn_and_stop_join_all() {
    let task = Task::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("worker.kdl");
    let source = "";
    std::fs::write(&path, source).unwrap();
    let obs = Observations::new(&path);
    let spawn = || {
        let mut env = crate::test_env::test_env();
        env.workers = Some(task.workers.clone());
        let _scope = task.owner.scope();
        task.workers.spawn(
            "task".into(),
            crate::plugin_process::peer::spec(&path, "host-worker"),
            env,
        )
    };
    spawn().unwrap();
    obs.spawned();
    let first = task.workers.generations().unwrap();
    let gate = obs.next(Step::Bind).unwrap();
    assert!(spawn().unwrap_err().to_string().contains("already running"));
    assert_eq!(task.workers.generations().unwrap(), first);
    gate.send(()).unwrap();
    obs.spawned();
    obs.next(Step::Bound(true));
    task.workers.stop();
    assert!(task.workers.generations().unwrap().is_empty());
    assert!(spawn().unwrap_err().to_string().contains("closed"));
    let witness = task.owner.witness.clone();
    drop(task);
    let report = witness.snapshot();
    assert_eq!(report.joined(report.id("worker:task")), Some(true));
}

#[test]
fn ordinary_named_worker_binding() {
    let trace = crate::plugin_process::peer::Trace::default();
    let mut w = Live::start("", Some(&trace));
    let g = w.generation;
    let parent = w.task.workers.parent_generation;
    assert_ne!(g, 0);
    assert_ne!(parent, 0);
    assert_ne!(parent, g);
    assert!(w.task.workers.contains(g));
    assert_eq!(w.task.workers.workers.lock().unwrap()["task"].generation, g);
    w.observations
        .next(Step::Capture(true, "eval-out".into(), "eval-log".into()));
    let release = w.hold(Step::Bind);
    let module = format!(
        "{} [fixture:{}] eval-out",
        w.identity,
        w.observations.path.display()
    );
    let expected = [
        module,
        format!("{} eval-log", w.tag),
        format!("{} bind-out", w.tag),
        format!("{} bind-log", w.tag),
    ];

    let records = |worker: &Live| {
        worker
            .records()
            .into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
    };
    assert_eq!(records(&w), expected[..2]);
    trace.check(g, &[], 0);
    release.send(()).unwrap();
    w.observations
        .next(Step::Capture(false, "bind-out".into(), "bind-log".into()));
    w.bound(true);
    assert_eq!(records(&w), expected);
    w.post("A");
    w.turn(true, 1, A_BYTES);
    trace.check(g, &[], 0);
    w.send(Message::Tick);
    let release = w.hold(Step::Job("A".into()));
    trace.check(g, &["Tick"], 1);
    w.charge(A_BYTES);
    release.send(()).unwrap();
    w.turn(true, 0, A_BYTES);
    trace.check(g, &["Tick", "Message"], 2);
    w.send(Message::Tick);
    w.idle();
    w.observations.no_more();
    let registry = w.task.workers.clone();
    let instance = w.parent.instance_id;
    let actor = w.actor;
    let report = w.finish(true);
    let id = report.id("worker:task");
    assert!(report.events.iter().any(|e|matches!(e,rv::Event::Runtime(t,site) if *t==id && site.generation==Some(g) && site.parent==Some(parent) && site.instance==instance && site.actor==actor)));
    assert!(!report.has("worker failure logged"));
    assert!(report.marked(id, "runtime removed"));
    assert!(report.marked(id, "worker returned"));
    assert!(!registry.contains(g));
    assert!(registry.generations().unwrap().is_empty());
    assert!(
        matches!(crate::test_env::notification(g,actor,Event::InputReceived),PluginInstruction::PluginEvent(_,_,generation,_) if generation==g)
    );
    trace.check(g, &["Tick", "Message", "Tick"], 3);
}

#[test]
fn a_worker_gets_the_event_after_one_that_cannot_be_sent() {
    let trace = crate::plugin_process::peer::Trace::default();
    let mut w = Live::start_script("host-worker-event", "", Some(&trace));
    w.bind();
    for _ in 0..2 {
        let too_large = crate::plugin_process::peer::too_large();
        w.send(Message::Event(w.actor, too_large, None));
        // The worker is as busy as before a skipped event.
        w.turn(true, 0, 0);
    }
    w.send(Message::Event(w.actor, Event::ConfigWasWrittenToDisk, None));
    w.turn(false, 0, 0);
    trace.check(w.generation, &["Event"], 1);
    let skipped = w
        .records()
        .into_iter()
        .filter(|(level, line)| {
            *level == log::Level::Error && line.contains("skipped the event RunCommandResult")
        })
        .count();
    assert_eq!(skipped, 1, "one line for each type: {:?}", w.records());
    w.finish(true);
}

impl Workers {
    pub(crate) fn worker_state(&self, name: &str) -> (u64, Arc<AtomicUsize>, Arc<AtomicBool>) {
        let workers = self.workers.lock().unwrap();
        let worker = &workers[name];
        (
            worker.generation,
            worker.queued_bytes.clone(),
            worker.cancel.clone(),
        )
    }

    pub(crate) fn barrier(&self, generation: u64) {
        let (send, receive) = mpsc::channel();
        self.send(
            generation,
            Message::Probe(Box::new(move || send.send(()).unwrap())),
        );
        receive.recv_timeout(rv::default_timeout()).unwrap();
    }
}
