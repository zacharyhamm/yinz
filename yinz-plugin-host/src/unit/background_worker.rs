use super::*;
use crate::reply_verifier as rv;
use crate::{update_quiescence::PauseGate, PluginInstruction};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use yinz_bus::screen::ScreenInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_test_support::Watched;
use yinz_types::data::{CommandType, PermissionStatus, PermissionType};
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
    pub(crate) other: ClientId,
    parent: PluginEnv,
    used: Arc<AtomicUsize>,
    instructions: Inbox<PluginInstruction>,
    screen: Inbox<ScreenInstruction>,
    gate: PauseGate,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.gate.resume();
    }
}

pub(crate) const A_BYTES: usize = POST_OVERHEAD + 17 + 31;
pub(crate) const B_BYTES: usize = POST_OVERHEAD + 23 + 43;
pub(crate) const BOTH: usize = A_BYTES + B_BYTES;

impl Live {
    pub(crate) fn new(source: &str) -> Self {
        Self::with_transport(source, false)
    }

    pub(crate) fn with_transport(source: &str, native: bool) -> Self {
        Self::start(source, native, None)
    }
    fn start(
        source: &str,
        native: bool,
        trace: Option<&crate::plugin_process::peer::Trace>,
    ) -> Self {
        LazyLock::force(&INSTALL);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("worker.scm");
        std::fs::write(&path, source).unwrap();
        let task = Task::with_parent(if trace.is_some() {
            next_generation().unwrap()
        } else {
            0
        });
        let _trace = trace.map(|t| t.observe(&path));
        let spec = if trace.is_some() {
            crate::plugin_process::peer::spec(&path, "host-worker")
        } else {
            crate::steel::spec(source.into(), &path)
        };
        let observations = Observations::new(&path);
        let mut env = crate::test_env::test_env();
        env.owned_steel = native;
        env.plugin_config.path = path.with_file_name("configured.scm");
        env.resolved_source_path = Some(path.clone());
        let identity = env.log_identity();
        let tag = format!(
            "{identity} [{}:{}]",
            if trace.is_some() { "fixture" } else { "steel" },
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
            task.workers.spawn("task".into(), spec, env, None).unwrap();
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
            other,
            parent,
            used,
            instructions,
            screen,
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
        self.enter(Step::Bind);
        self.bound(false);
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

    pub(crate) fn resolve(&self) {
        self.send(Message::Event(
            self.other,
            Event::CustomMessage("done".into(), "".into()),
            None,
        ));
    }

    pub(crate) fn pause(&self) -> mpsc::Receiver<()> {
        self.task
            .workers
            .pause_for_update(&self.gate)
            .unwrap()
            .pop()
            .unwrap()
    }

    pub(crate) fn turn(&mut self, busy: bool, waiting: usize, bytes: usize) {
        self.observations.next(Step::Turn { busy, waiting });
        self.charge(bytes);
        if busy {
            assert!(!self.task.owner.wait(|_| true).has("idle"));
        }
    }

    pub(crate) fn queue(&mut self) {
        self.bind();
        self.post("A");
        self.enter(Step::Job("A".into()));
        self.turn(true, 0, A_BYTES);
        self.post("B");
        self.turn(true, 1, BOTH);
    }

    pub(crate) fn successor(&self) {
        let release = self.hold(Step::Job("B".into()));
        self.charge(B_BYTES);
        release.send(()).unwrap();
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

    pub(crate) fn lines(&self) -> Vec<String> {
        self.records()
            .into_iter()
            .filter_map(|(level, line)| {
                let body = line.strip_prefix(&self.tag)?.strip_prefix(' ')?;
                assert_eq!(level, log::Level::Info);
                Some(body.to_owned())
            })
            .collect()
    }

    pub(crate) fn failed(&mut self, reason: &str) {
        let prefix = format!("{} Plugin worker task failed: ", self.identity);
        // Steel diagnostics can span several records. The first line alone
        // does not guarantee that the logger has received the cause yet.
        LOGS.0
            .wait_until("worker failure", rv::default_timeout(), |records| {
                records
                    .iter()
                    .any(|(level, line)| *level == log::Level::Error && line.starts_with(&prefix))
                    .then_some(())
            });
        let report = self.task.owner.wait(|r| r.has("worker failure logged"));
        let records = self.records();
        let errors: Vec<_> = records
            .iter()
            .filter(|(level, _)| *level == log::Level::Error)
            .map(|(_, line)| line)
            .collect();
        assert!(
            errors.first().is_some_and(|line| line.starts_with(&prefix)),
            "{records:?}"
        );
        assert!(
            errors.iter().any(|line| line.contains(reason)),
            "{records:?}"
        );
        self.charge(0);
        let error = self
            .task
            .workers
            .post("task", self.actor, "late".into(), String::new())
            .unwrap_err();
        assert_eq!(error.root_cause().to_string(), "Plugin worker has stopped");
        self.charge(0);
        assert!(!report.has("idle"));
        assert!(report.marked(report.id("worker:task"), "runtime removed"));
        assert!(self.screen.try_iter().any(|(i,_)| matches!(
            i, ScreenInstruction::UnsubscribePaneOutput(id,Some(g)) if g==self.generation && id==self.parent.plugin_id
        )));
        self.observations.no_more();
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

const SHADOWS: [&str; 3] = [
    "",
    "(define yinz-worker-pending #t)",
    "(define yinz-worker-pending #f)",
];

fn deferred(shadow: &str, job: &str) -> Live {
    Live::new(&format!(
        r#"
        {shadow}
        (define gate (yinz-deferred))
        (define settled #f)
        (define poll yinz-async-poll)
        (define (actor) (hash-ref (yinz-command "GetPluginIds") "client_id"))
        (define (finish value)
          (set! settled (actor))
          (yinz-log "settled"))
        (yinz-register-workers (hash "task" (lambda (name payload)
          (if (equal? name "A")
            (begin (yinz-log "A") (yinz-then {job} finish))
            (if (and (equal? name "B") (equal? settled 2) (= (actor) 2))
                (yinz-log "B") (error "wrong settlement"))))))
        (yinz-register-worker-events (lambda (event)
          (when (= (actor) 9) (yinz-log "event"))
          (when (hash-contains? event "CustomMessage") (yinz-resolve! gate json-null))
          #f))"#
    ))
}

fn verify_drain(worker: &mut Live, scope: &str, via_event: bool) {
    worker.successor();
    worker.idle();
    let lines = worker.lines();
    if via_event {
        assert_eq!(lines, ["A", "event", "settled", "B"]);
    } else {
        assert_eq!(lines, ["A", "settled", "B"]);
    }
    let r = worker.task.owner.snapshot();
    let job = r.one(CommandType::GetPluginIds, "Job");
    assert_eq!(job.callbacks, ["Job"]);
    assert_eq!(job.site().actor, worker.actor);
    let settlement = r.one(CommandType::GetPluginIds, scope);
    assert_eq!(settlement.site().actor, worker.actor);
    assert_eq!(settlement.site().generation, Some(worker.generation));
    assert!(settlement.sequence < job.sequence);
}

#[test]
fn typed_worker_ops_tick_drains_fifo() {
    for shadow in SHADOWS {
        let mut worker = deferred(
            shadow,
            r#"(begin
            (set! yinz-async-poll (lambda ()
              (set! yinz-async-poll poll)
              (let ((dirty (poll)))
                (%async-enqueue %async-actor #f (lambda () (yinz-resolve! gate json-null)))
                dirty))) gate)"#,
        );
        worker.queue();
        assert_eq!(worker.lines(), ["A"]);
        worker.send(Message::Tick);
        verify_drain(&mut worker, "Tick", false);
        worker.finish(true);
    }
}

#[test]
fn typed_worker_ops_private_permission_drains_fifo() {
    use crate::permissions::{Completion, Request};
    use PermissionStatus::Granted;
    for shadow in SHADOWS {
        let mut w = deferred(shadow, r#"(yinz-wait-for-permissions (list "ReadFiles"))"#);
        w.queue();
        let permissions = vec![PermissionType::ReadFiles];
        assert_eq!(
            w.task.workers.permissions.lock().unwrap().requested(),
            Some(permissions.clone())
        );
        let report = w.task.owner.snapshot();
        let requests: Vec<_> = report
            .events
            .iter()
            .filter_map(|e| match e {
                rv::Event::Enqueue(key, ps) => Some((key, ps)),
                _ => None,
            })
            .collect();
        assert_eq!(requests.len(), 1);
        let (key, ps) = requests[0];
        assert_eq!(ps, "[ReadFiles]");
        assert_eq!((key.generation, key.actor), (w.generation, w.actor));
        assert!(!key.id.is_empty());
        assert!(w.instructions.try_iter().any(|(msg, _)| matches!(
            msg, PluginInstruction::RequestPermissions{client_id, permissions:ref p, ..}
                if client_id==w.actor && p==&permissions
        )));
        w.task.workers.permission_answer(
            &w.parent.senders,
            w.parent.plugin_id,
            w.actor,
            &permissions,
            Granted,
        );
        assert!(w.instructions.try_iter().any(
            |(msg, _)| matches!(msg,PluginInstruction::PluginTick(_,client,0) if client==w.actor)
        ));
        w.send(Message::Event(
            w.other,
            Event::PermissionRequestResult(Granted),
            None,
        ));
        w.turn(true, 1, BOTH);
        assert_eq!(w.lines(), ["A", "event"]);
        for (generation, id) in [(0, key.id.clone()), (w.generation, "wrong".into())] {
            w.send(Message::Permission(Completion {
                request: Request::new(generation, w.actor, permissions.clone(), id),
                result: Ok(Granted),
            }));
            w.turn(true, 1, BOTH);
            assert_eq!(w.lines(), ["A", "event"]);
        }
        assert!(w
            .task
            .workers
            .take_permission_completions(&mut w.parent)
            .unwrap()
            .is_empty());
        verify_drain(&mut w, "Permission", true);
        let other = w.other;
        let report = w.finish(true);
        assert_eq!(
            report
                .one(CommandType::GetPluginIds, "Permission")
                .request
                .as_ref(),
            Some(key)
        );
        assert_eq!(
            report
                .one(CommandType::GetPluginIds, "Event(PermissionRequestResult)")
                .site()
                .actor,
            other
        );
    }
}

#[test]
fn typed_worker_ops_pending_binding_fifo() {
    for shadow in &SHADOWS[1..] {
        let mut w = deferred(shadow, "gate");
        w.queue();
        assert_eq!(w.lines(), ["A"]);
        w.resolve();
        w.successor();
        w.idle();
        assert_eq!(w.lines(), ["A", "event", "settled", "B"]);
        let report = w.finish(true);
        assert_eq!(
            report.one(CommandType::GetPluginIds, "Job").callbacks,
            ["Job"]
        );
    }
}

#[test]
fn typed_worker_ops_busy_bind_holds_first_post() {
    let mut w = Live::new(
        r#"
        (define gate (yinz-deferred))
        (yinz-register-workers (hash "task" (lambda (name payload)
            (yinz-log name)
            (if (equal? name "bootstrap") gate (void)))))
        (define bind yinz-worker-bind)
        (set! yinz-worker-bind (lambda (name)
           (bind name) (yinz-worker-message "bootstrap" "")))
        (yinz-register-worker-events (lambda (_) (yinz-resolve! gate json-null) #f))"#,
    );
    w.enter(Step::Bind);
    w.bound(true);
    w.post("A");
    w.turn(true, 1, A_BYTES);
    assert_eq!(w.lines(), ["bootstrap"]);
    w.resolve();
    w.enter(Step::Job("A".into()));
    w.idle();
    assert_eq!(w.lines(), ["bootstrap", "A"]);
    w.finish(true);
}

#[test]
fn typed_worker_ops_pause_and_resume() {
    let mut w = deferred("", "gate");
    w.queue();
    let arrival = w.pause();
    w.turn(true, 1, BOTH);
    assert!(matches!(arrival.try_recv(), Err(mpsc::TryRecvError::Empty)));
    w.resolve();
    let entry = w.hold(Step::Job("B".into()));
    w.charge(B_BYTES);
    assert!(matches!(arrival.try_recv(), Err(mpsc::TryRecvError::Empty)));
    entry.send(()).unwrap();
    arrival.recv_timeout(rv::default_timeout()).unwrap();
    w.charge(0);
    assert_eq!(w.lines(), ["A", "event", "settled", "B"]);
    w.post("B");
    w.charge(B_BYTES);
    w.observations.no_more();
    w.gate.resume();
    w.turn(false, 0, B_BYTES);
    w.successor();
    w.idle();
    assert_eq!(w.lines(), ["A", "event", "settled", "B", "B"]);
    w.finish(true);

    for cancel in [true, false] {
        let mut w = deferred("", "gate");
        w.queue();
        if cancel {
            w.parent.cancel.store(true, Ordering::Release);
            w.resolve();
        } else {
            w.send(Message::Exit);
        }
        w.task.owner.wait(|r| r.has("worker returned"));
        w.charge(0);
        assert_eq!(w.lines(), ["A"]);
        w.observations.no_more();
        w.finish(false);
    }
}

impl Live {
    pub(crate) fn resume_after(&self, arrival: mpsc::Receiver<()>) {
        arrival.recv_timeout(rv::default_timeout()).unwrap();
        self.charge(0);
        self.gate.resume();
    }
}

#[test]
fn v1_partial_spawn_and_stop_join_all() {
    let task = Task::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("worker.scm");
    let source = r#"(yinz-register-workers (hash "task" (lambda (a b) #f)))"#;
    std::fs::write(&path, source).unwrap();
    let obs = Observations::new(&path);
    let spawn = || {
        let mut env = crate::test_env::test_env();
        env.workers = Some(task.workers.clone());
        let _scope = task.owner.scope();
        task.workers.spawn(
            "task".into(),
            crate::steel::spec(source.into(), &path),
            env,
            None,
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
    obs.next(Step::Bound(false));
    task.workers.stop();
    assert!(task.workers.generations().unwrap().is_empty());
    assert!(spawn().unwrap_err().to_string().contains("closed"));
    let witness = task.owner.witness.clone();
    drop(task);
    let report = witness.snapshot();
    assert_eq!(report.joined(report.id("worker:task")), Some(true));
}

#[test]
fn worker_claim_order() {
    let mut worker = Live::new(
        r#"
    (yinz-register-workers (hash "task" (lambda (name payload) #f)))
    (yinz-register-worker-events (lambda (event)
      (unless (hash-contains? event "CustomMessage") (error "filtered event reached worker"))
      (yinz-log "entered") #f))"#,
    );
    worker.bind();
    let mut ids = vec![];
    for (client, event) in [
        (
            ClientId::for_attachment(2, AttachmentGeneration([3; 16])),
            Event::PermissionRequestResult(PermissionStatus::Granted),
        ),
        (worker.actor, Event::InputReceived),
        (worker.actor, Event::CustomMessage("ok".into(), "".into())),
    ] {
        let reply = crate::test_env::queued(worker.generation, client, event.clone());
        ids.push(reply);
        worker.send(Message::Event(client, event, Some(reply)));
    }
    let pending = crate::test_env::queued(worker.generation, worker.actor, Event::InputReceived);
    let (tx, rx) = mpsc::channel();
    worker.send(Message::Probe(Box::new(move || {
        tx.send(ids.into_iter().all(|i| i.claim().is_none()) && pending.claim().is_some())
            .unwrap();
    })));
    assert!(rx.recv_timeout(rv::default_timeout()).unwrap());
    worker.turn(false, 0, 0);
    worker.turn(false, 0, 0);
    assert_eq!(worker.lines(), ["entered"]);
    worker.finish(true);
}

#[test]
fn ordinary_named_worker_binding() {
    let trace = crate::plugin_process::peer::Trace::default();
    let mut w = Live::start("", false, Some(&trace));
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
