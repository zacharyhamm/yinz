//! Fixture-local synchronous reply checks. Recorder lifetime and native thread
//! lifetime are deliberately separate: neither is evidence for the other.
use crate::{plugin_map::PluginEnv, ClientId, PluginId};
use crossbeam::channel::{bounded, unbounded, Receiver, Sender, TryRecvError};
use serde_json::Value;
use std::{
    cell::RefCell,
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll, Wake, Waker},
    thread::{self, JoinHandle, ThreadId},
    time::{Duration, Instant},
};
use yinz_bus::plugins::PluginInstanceId;
use yinz_plugin_protocol::{
    decode_typed_reply, encode_host_reply, encode_typed_reply, reply_model, ReplyModel, TypedReply,
};
use yinz_types::data::CommandType;

type Panic = Box<dyn std::any::Any + Send>;
fn short(s: impl ToString) -> String {
    s.to_string().chars().take(180).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Site {
    pub plugin: PluginId,
    pub instance: PluginInstanceId,
    pub generation: Option<u64>,
    pub parent: Option<u64>,
    pub actor: ClientId,
}
impl Site {
    pub fn new(env: &PluginEnv) -> Self {
        Self {
            plugin: env.plugin_id,
            instance: env.instance_id,
            generation: env.generation,
            parent: env.workers.as_ref().map(|w| w.parent_generation),
            actor: env.client_id,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub generation: u64,
    pub id: String,
    pub actor: ClientId,
}
impl From<&crate::permissions::Request> for Key {
    fn from(r: &crate::permissions::Request) -> Self {
        Self {
            generation: r.generation,
            id: short(&r.id),
            actor: r.client,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    pub sequence: u64,
    pub site: Option<Site>,
    pub command: CommandType,
    pub callbacks: Vec<String>,
    pub request: Option<Key>,
    pub role: String,
    pub thread: ThreadId,
    pub name: String,
}
impl Origin {
    pub fn at(&self, label: &str) -> bool {
        self.callbacks.last().is_some_and(|s| s == label)
    }
    pub fn site(&self) -> &Site {
        self.site.as_ref().expect("dispatch site")
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Model,
    Decode,
    Encode,
    Unequal,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub origin: Origin,
    pub expected: ReplyModel,
    pub actual: ReplyModel,
    pub stage: Stage,
    pub detail: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    Model,
    Wire,
}
pub(crate) const BOTH: [Fault; 2] = [Fault::Model, Fault::Wire];
#[derive(Clone, Debug)]
pub(crate) struct Checked {
    pub origin: Origin,
    pub model: ReplyModel,
    pub null: bool,
}
enum Record {
    Mismatch(Failure),
    Clean(Checked),
    Injected(Fault, bool),
}
type Injection = (Fault, Box<dyn Fn(&Origin) -> bool + Send + Sync>);
#[derive(Default)]
struct Filter {
    commands: Vec<CommandType>,
    inject: Option<Injection>,
    panic: Option<(String, Panic)>,
    hold: Option<(String, Gate)>,
}
#[derive(Clone)]
pub(crate) struct Producer {
    tx: Sender<Record>,
    failed: Arc<AtomicBool>,
    filter: Arc<Mutex<Filter>>,
    pub life: Life,
}
#[derive(Clone, Default)]
struct Local {
    producer: Option<Producer>,
    role: String,
    site: Option<Site>,
    kind: Option<CommandType>,
    callbacks: Vec<String>,
    request: Option<Key>,
    sequence: u64,
    model: Option<ReplyModel>,
}
thread_local! {
    static LOCAL: RefCell<Local> = RefCell::default();
    // Distinguish repeated calls under the same callback, even when an
    // extra initial render races the test's observation of the first frame.
    static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
// Scopes never hold the TLS borrow across a callback. A binary result
// crosses one extra scope before Steel projects its compact marker.
#[must_use]
pub(crate) struct Scope(Option<Local>);
impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(mut old) = self.0.take() {
            if old.kind == Some(CommandType::FsRead)
                && LOCAL.with_borrow(|l| l.model == Some(ReplyModel::FsRead) && l.site == old.site)
            {
                old.model = Some(ReplyModel::FsRead);
                old.sequence = LOCAL.with_borrow(|l| l.sequence)
            }
            LOCAL.replace(old);
        }
    }
}
pub(crate) fn capture() -> Option<Producer> {
    LOCAL.with_borrow(|l| l.producer.clone())
}

// Only the outer synchronous caller owns collection. In particular, leave
// an executor's role and the entire in-flight callback context untouched.
#[must_use]
pub(crate) fn direct() -> Option<Direct> {
    if capture().is_some() {
        return None;
    }
    let owner = Owner::new();
    Some(Direct {
        _scope: owner.scope(),
        owner,
    })
}

pub(crate) struct Direct {
    // Field order releases the TLS producer before Owner drains, even on unwind.
    _scope: Scope,
    owner: Owner,
}

impl Direct {
    pub fn witness(&self) -> Witness {
        self.owner.witness.clone()
    }

    pub fn finish_fault(self, faults: &[Fault]) -> Report {
        let witness = self.witness();
        let pending = witness.snapshot();
        assert!(pending.first.is_some() && pending.finished.is_none() && !pending.disconnected);
        let panic = catch_unwind(AssertUnwindSafe(|| drop(self))).expect_err("missing mismatch");
        let report = witness.snapshot();
        report.failure_check(faults, panic);
        assert_eq!(report.first, pending.first);
        report.direct_completed();
        report
    }
}

pub(crate) fn enter(producer: Option<Producer>, role: impl Into<String>) -> Scope {
    Scope(Some(LOCAL.replace(Local {
        producer,
        role: role.into(),
        ..Default::default()
    })))
}
fn scope(update: impl FnOnce(&mut Local)) -> Scope {
    LOCAL.with_borrow_mut(|l| {
        if l.producer.is_none() {
            return Scope(None);
        }
        let old = l.clone();
        update(l);
        Scope(Some(old))
    })
}
pub(crate) fn callback(label: impl Into<String>) -> Scope {
    scope(|l| l.callbacks.push(short(label.into())))
}
pub(crate) fn request(label: &str, key: Key) -> Scope {
    scope(|l| {
        l.callbacks.push(label.into());
        l.request = Some(key)
    })
}
pub(crate) fn command(env: &PluginEnv, kind: CommandType) -> Scope {
    scope(|l| {
        l.site = Some(Site::new(env));
        l.kind = Some(kind);
        l.model = None;
    })
}
pub(crate) fn restored(previous: ClientId, env: &PluginEnv) {
    if let Some(p) = capture() {
        p.life.event(Event::Restored(previous, Site::new(env)))
    }
}
pub(crate) fn register(env: &PluginEnv) {
    if let Some(p) = capture() {
        p.life
            .event(Event::Runtime(thread::current().id(), Site::new(env)))
    }
}
pub(crate) fn enqueued(r: &crate::permissions::Request) {
    if let Some(p) = capture() {
        p.life.event(Event::Enqueue(
            r.into(),
            short(format!("{:?}", r.permissions)),
        ))
    }
}
fn current(kind: &CommandType) -> Option<(Producer, Origin)> {
    LOCAL.with_borrow(|l| {
        Some((
            l.producer.clone()?,
            Origin {
                sequence: l.sequence,
                site: l.site.clone(),
                command: l.kind.unwrap_or(*kind),
                callbacks: l.callbacks.clone(),
                request: l.request.clone(),
                role: l.role.clone(),
                thread: thread::current().id(),
                name: short(thread::current().name().unwrap_or_default()),
            },
        ))
    })
}
impl Producer {
    fn record(&self, r: Record) {
        let _ = self.tx.send(r);
        self.life.notify();
    }
    fn fail(&self, o: &Origin, actual: ReplyModel, stage: Stage, detail: String) {
        if !self.failed.swap(true, Ordering::Relaxed) {
            self.record(Record::Mismatch(Failure {
                origin: o.clone(),
                expected: reply_model(&o.command),
                actual,
                stage,
                detail,
            }))
        }
    }
    fn take(&self, o: &Origin, fault: Fault) -> bool {
        let mut f = self.filter.lock().unwrap_or_else(|e| e.into_inner());
        if f.inject
            .as_ref()
            .is_some_and(|(kind, target)| *kind == fault && target(o))
        {
            f.inject.take();
            true
        } else {
            false
        }
    }
    fn check(&self, o: &Origin, r: &TypedReply) {
        if r.model() != reply_model(&o.command) {
            self.fail(o, r.model(), Stage::Model, String::new())
        }
    }
}
pub(crate) fn preflight(kind: &CommandType, r: &TypedReply) {
    LOCAL.with_borrow_mut(|l| {
        if l.producer.is_some() {
            l.sequence = NEXT.with(|n| n.replace(n.get().wrapping_add(1)))
        }
    });
    let Some((p, o)) = current(kind) else { return };
    if p.take(&o, Fault::Model) {
        let shadow = if reply_model(kind) == ReplyModel::Unit {
            TypedReply::Boolean(false)
        } else {
            TypedReply::Unit(())
        };
        p.check(&o, &shadow);
        p.record(Record::Injected(
            Fault::Model,
            encode_host_reply(kind, shadow).is_err(),
        ));
    }
    p.check(&o, r);
    LOCAL.with_borrow_mut(|l| l.model = Some(r.model()));
}
type Diagnostic = (Stage, String);
fn compare(original: &Value, encoded: anyhow::Result<Value>) -> Result<(), Diagnostic> {
    match encoded {
        Err(e) => Err((Stage::Encode, short(format!("{e:#}")))),
        Ok(v) if &v != original => Err((Stage::Unequal, "bare JSON changed on round trip".into())),
        Ok(_) => Ok(()),
    }
}
fn check_wire(kind: &CommandType, original: &Value, copy: Value) -> Result<(), Diagnostic> {
    let decoded =
        decode_typed_reply(kind, copy).map_err(|e| (Stage::Decode, short(format!("{e:#}"))))?;
    compare(original, encode_typed_reply(kind, decoded))
}
pub(crate) fn wire(kind: &CommandType, value: &Value) {
    let Some((p, o)) = current(kind) else { return };
    // FsRead is projected outside run_plugin_command. Its preflight is
    // recorded before the raw Vec transfer in the surrounding Steel scope.
    let model = LOCAL.with_borrow_mut(|l| l.model.take());
    let kind = &o.command;
    let actual = model.unwrap_or_else(|| reply_model(kind));
    if p.take(&o, Fault::Wire) {
        let result = check_wire(kind, value, Value::Bool(false));
        if let Err((stage, detail)) = &result {
            p.fail(&o, actual, *stage, detail.clone())
        }
        p.record(Record::Injected(
            Fault::Wire,
            matches!(result, Err((Stage::Decode, _))),
        ));
    }
    if let Err((stage, detail)) = check_wire(kind, value, value.clone()) {
        p.fail(&o, actual, stage, detail)
    } else if model == Some(reply_model(kind))
        && p.filter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .commands
            .contains(kind)
    {
        p.record(Record::Clean(Checked {
            origin: o,
            model: actual,
            null: value.is_null(),
        }))
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Event {
    Restored(ClientId, Site),
    Runtime(ThreadId, Site),
    Enqueue(Key, String),
    Spawn(ThreadId, String, String),
    Started(ThreadId, ThreadId),
    Mark(ThreadId, &'static str),
    Send(ThreadId, &'static str, bool),
    Submitted(ThreadId),
    Unconfirmed(ThreadId),
    Joined(ThreadId, bool, Instant),
    Expired(ThreadId),
    Released(ThreadId, Instant),
}
enum Message {
    Fact(Event),
    Handle(String, JoinHandle<()>),
    Worker(ThreadId, Instant, thread::Result<()>),
    Error(String),
}
struct Bell(Sender<()>);
impl Wake for Bell {
    fn wake(self: Arc<Self>) {
        let _ = self.0.try_send(());
    }
}
#[derive(Clone)]
pub(crate) struct Life {
    tx: Sender<Message>,
    bell: Arc<Bell>,
}
impl Life {
    fn notify(&self) {
        let _ = self.bell.0.try_send(());
    }
    fn send(&self, m: Message) {
        let _ = self.tx.send(m);
        self.notify();
    }
    pub fn event(&self, event: Event) {
        self.send(Message::Fact(event))
    }
    pub fn mark(&self, s: &'static str) {
        self.event(Event::Mark(thread::current().id(), s))
    }
    pub fn error(&self, s: impl Into<String>) {
        self.send(Message::Error(s.into()))
    }
    pub fn handle(&self, role: impl Into<String>, handle: JoinHandle<()>) {
        self.send(Message::Handle(role.into(), handle))
    }
    pub fn sent(&self, id: ThreadId, what: &'static str, ok: bool) {
        self.event(Event::Send(id, what, ok))
    }
    pub fn worker(&self, role: String, t: &thread::Thread) {
        self.event(spawn(role, t))
    }
    pub fn joining(&self, id: ThreadId) {
        self.event(Event::Started(id, thread::current().id()))
    }
    pub fn joined(&self, id: ThreadId, result: thread::Result<()>) {
        self.send(Message::Worker(id, Instant::now(), result))
    }
}
fn spawn(role: String, t: &thread::Thread) -> Event {
    Event::Spawn(t.id(), role, short(t.name().unwrap_or_default()))
}
pub(crate) fn mark(s: &'static str) {
    if let Some(p) = capture() {
        p.life.mark(s)
    }
}
pub(crate) struct Departure;
impl Drop for Departure {
    fn drop(&mut self) {
        mark("departed")
    }
}
// This guard owns the queue. Closure departure alone would be too early
// to prove a subsequent Shutdown send will fail.
pub(crate) struct Inbox<T>(pub Option<std::sync::mpsc::Receiver<T>>);
impl<T> Drop for Inbox<T> {
    fn drop(&mut self) {
        if let Some(rx) = self.0.take() {
            drop(rx);
            mark("receiver dropped")
        }
    }
}
pub(crate) fn returning(label: &'static str) {
    if let Some(p) = capture() {
        p.life.mark(label);
        let mut f = p.filter.lock().unwrap_or_else(|e| e.into_inner());
        if f.panic
            .as_ref()
            .is_some_and(|(role, _)| LOCAL.with_borrow(|l| &l.role == role))
            && let Some((_, payload)) = f.panic.take()
        {
            drop(f);
            resume_unwind(payload)
        }
    }
}
pub(crate) fn worker_dispose(cancelled: bool) {
    if let Some(p) = capture() {
        let mut f = p.filter.lock().unwrap_or_else(|e| e.into_inner());
        if f.hold
            .as_ref()
            .is_some_and(|(role, _)| LOCAL.with_borrow(|l| &l.role == role))
            && let Some((_, gate)) = f.hold.take()
        {
            drop(f);
            if cancelled {
                p.life.mark("cancelled")
            }
            gate.wait()
        }
    }
}

#[derive(Default, Clone, Debug)]
pub(crate) struct Report {
    pub first: Option<Failure>,
    pub checked: Vec<Checked>,
    injections: Vec<(Fault, bool)>,
    pub events: Vec<Event>,
    pub errors: Vec<String>,
    pub disconnected: bool,
    pub finished: Option<ThreadId>,
    pub address: Option<usize>,
    pub native_failure: Option<usize>,
}
impl Report {
    pub fn id(&self, role: &str) -> ThreadId {
        let ids: Vec<_> = self
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Spawn(id, r, _) if r == role => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 1, "{role} {self:?}");
        ids[0]
    }
    pub fn joined(&self, id: ThreadId) -> Option<bool> {
        self.events.iter().find_map(|e| match e {
            Event::Joined(t, ok, _) if *t == id => Some(*ok),
            _ => None,
        })
    }
    pub fn settled(&self, id: ThreadId) -> bool {
        self.joined(id).is_some()
            || self
                .events
                .iter()
                .any(|e| matches!(e,Event::Unconfirmed(t) if *t==id))
    }
    pub fn marked(&self, id: ThreadId, label: &str) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e,Event::Mark(t,s) if *t==id && *s==label))
    }
    pub fn has(&self, label: &str) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e,Event::Mark(_,s) if *s==label))
    }
    pub fn completed(&self) {
        assert_eq!(self.finished, Some(thread::current().id()), "{self:?}");
        assert!(self.disconnected && self.errors.is_empty(), "{self:?}");
        for event in &self.events {
            if let Event::Spawn(id, _, _) = event {
                assert_eq!(self.joined(*id), Some(true), "{self:?}")
            }
        }
    }
    pub fn clean(&self) {
        self.completed();
        assert!(self.first.is_none(), "{self:?}")
    }
    pub fn one(&self, kind: CommandType, at: &str) -> &Origin {
        let checks: Vec<_> = self
            .checked
            .iter()
            .filter(|c| c.origin.command == kind && c.origin.at(at))
            .collect();
        assert_eq!(checks.len(), 1, "{kind} {at} {self:?}");
        self.verify(checks[0])
    }
    fn verify_model(c: &Checked) {
        let o = &c.origin;
        assert_eq!(c.model, reply_model(&o.command));
        if c.model == ReplyModel::Unit {
            assert!(c.null)
        }
    }
    pub fn verify<'a>(&self, c: &'a Checked) -> &'a Origin {
        Self::verify_model(c);
        let o = &c.origin;
        assert!(
            self.events.iter().any(
                |e| matches!(e,Event::Spawn(id,r,n) if *id==o.thread && *r==o.role && *n==o.name)
            ),
            "{self:?}"
        );
        self.verify_runtime(o);
        o
    }
    fn verify_runtime(&self, o: &Origin) {
        let live = o.site();
        assert!(
            self.events.iter().any(|e| {
                matches!(e, Event::Runtime(t, s)
                if *t == o.thread && s.plugin == live.plugin
                    && s.instance == live.instance && s.generation == live.generation
                    && s.parent == live.parent)
            }),
            "{self:?}"
        );
    }
    pub fn direct_completed(&self) {
        self.completed();
        assert!(capture().is_none());
        let caller = thread::current();
        assert!(!self
            .events
            .iter()
            .any(|e| matches!(e, Event::Spawn(..) | Event::Joined(..))));
        for c in &self.checked {
            Self::verify_model(c);
            let o = &c.origin;
            assert_eq!(o.role, "owner");
            assert_eq!(o.thread, caller.id());
            assert_eq!(o.name, short(caller.name().unwrap_or_default()));
            if o.site().generation.is_some() {
                self.verify_runtime(o);
            } else {
                assert_eq!(o.site().parent, None);
                assert!(!self.events.iter().any(|e| matches!(e, Event::Runtime(..))));
            }
        }
    }
    pub fn injected(&self, faults: &[Fault]) {
        assert_eq!(
            self.injections,
            faults.iter().map(|&f| (f, true)).collect::<Vec<_>>()
        );
    }
    pub fn fault(&self, fault: Fault, panic: Panic) -> &Origin {
        self.verify(self.failure_check(&[fault], panic))
    }
    fn failure_check(&self, faults: &[Fault], panic: Panic) -> &Checked {
        let failure = panic
            .downcast::<Failure>()
            .unwrap_or_else(|p| resume_unwind(p));
        assert_eq!(self.address, Some((&*failure as *const Failure) as usize));
        assert_eq!(self.first.as_ref(), Some(&*failure));
        self.injected(faults);
        let f = self.first.as_ref().unwrap();
        assert_eq!(f.expected, reply_model(&f.origin.command));
        match faults[0] {
            Fault::Model => {
                assert_eq!(f.stage, Stage::Model);
                assert!(f.detail.is_empty());
                assert_eq!(
                    f.actual,
                    if f.expected == ReplyModel::Unit {
                        ReplyModel::Boolean
                    } else {
                        ReplyModel::Unit
                    }
                );
            },
            Fault::Wire => {
                assert_eq!(f.stage, Stage::Decode);
                assert_eq!(f.actual, f.expected);
                assert!(f
                    .detail
                    .starts_with(&format!("decoding {} success reply", f.origin.command)))
            },
        }
        let checks: Vec<_> = self
            .checked
            .iter()
            .filter(|c| c.origin == f.origin)
            .collect();
        assert_eq!(checks.len(), 1, "{self:?}");
        checks[0]
    }
}
#[derive(Clone)]
pub(crate) struct Witness {
    report: Arc<Mutex<Report>>,
    records: Receiver<Record>,
    filter: Arc<Mutex<Filter>>,
}
impl Witness {
    pub fn watch(&self, commands: &[CommandType]) {
        self.filter
            .lock()
            .unwrap()
            .commands
            .extend_from_slice(commands)
    }
    pub fn inject(
        &self,
        fault: Fault,
        kind: CommandType,
        target: impl Fn(&Origin) -> bool + Send + Sync + 'static,
    ) {
        self.watch(std::slice::from_ref(&kind));
        self.filter.lock().unwrap().inject =
            Some((fault, Box::new(move |o| o.command == kind && target(o))))
    }
    pub fn panic_plugin(&self, p: Panic) {
        self.filter.lock().unwrap().panic = Some(("plugin".into(), p))
    }
    pub fn panic_worker(&self, name: &str, panic: Panic) {
        self.filter.lock().unwrap().panic = Some((format!("worker:{name}"), panic))
    }
    pub fn hold_worker(&self, name: &str, gate: Gate) {
        self.filter.lock().unwrap().hold = Some((format!("worker:{name}"), gate))
    }
    fn update(&self, f: impl FnOnce(&mut Report)) {
        f(&mut self.report.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn drain(&self) {
        self.update(|r| {
            if !r.disconnected {
                for _ in 0..256 {
                    match self.records.try_recv() {
                        Ok(Record::Clean(c)) => r.checked.push(c),
                        Ok(Record::Injected(f, ok)) => r.injections.push((f, ok)),
                        Ok(Record::Mismatch(f)) => {
                            r.first.get_or_insert(f);
                        },
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            r.disconnected = true;
                            r.events
                                .push(Event::Mark(thread::current().id(), "disconnected"));
                            break;
                        },
                    }
                }
            }
        })
    }
    pub fn snapshot(&self) -> Report {
        self.drain();
        self.report.lock().unwrap().clone()
    }
}

type Task = tokio::task::JoinHandle<(Instant, thread::Result<()>)>;
pub(crate) type Audit = Arc<Mutex<Option<Task>>>;
struct Pending {
    id: ThreadId,
    task: Task,
}
fn poll(
    task: &mut Task,
    bell: &Arc<Bell>,
) -> Poll<Result<(Instant, thread::Result<()>), tokio::task::JoinError>> {
    let waker = Waker::from(bell.clone());
    std::pin::Pin::new(task).poll(&mut Context::from_waker(&waker))
}
pub(crate) fn reap(audit: Audit) {
    let mut task = audit.lock().unwrap().take().unwrap();
    let (tx, rx) = bounded(1);
    let bell = Arc::new(Bell(tx));
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        if let Poll::Ready(r) = poll(&mut task, &bell) {
            r.unwrap().1.unwrap();
            break;
        }
        rx.recv_deadline(end).unwrap()
    }
}

// Each nextest test has its own test thread. Successive fixtures on that
// thread share the same outer bound. Keep a reserve for final reporting.
thread_local! {
    static TEST_END: std::cell::OnceCell<Instant> = const { std::cell::OnceCell::new() };
}
pub(crate) fn remaining(limit: Duration) -> Duration {
    TEST_END.with(|end| {
        // Shared wait helpers are also used by legacy fixtures without an owner.
        end.get().map_or(limit, |end| {
            limit.min((*end - Duration::from_secs(12)).saturating_duration_since(Instant::now()))
        })
    })
}

pub(crate) fn default_timeout() -> Duration {
    remaining(yinz_test_support::default_timeout())
}

#[must_use]
pub(crate) struct Owner {
    pub witness: Witness,
    pub life: Life,
    producer: Option<Producer>,
    messages: Receiver<Message>,
    wake: Receiver<()>,
    pending: Vec<Pending>,
    panics: Vec<(ThreadId, Panic)>,
    pub audit: Option<Audit>,
    draining: Mutex<Option<Sender<()>>>,
    pub deadline: Instant,
    start: Option<Instant>,
    pub drain_limit: Option<Duration>,
    pub expired: Option<Sender<()>>,
    hold: Option<Hold>,
}
impl Owner {
    pub fn new() -> Self {
        let deadline =
            TEST_END.with(|end| *end.get_or_init(|| Instant::now() + Duration::from_secs(57)));
        let (tx, messages) = unbounded();
        let (signal, wake) = bounded(1);
        let life = Life {
            tx,
            bell: Arc::new(Bell(signal)),
        };
        let (tx, records) = unbounded();
        let filter = Arc::default();
        let producer = Producer {
            tx,
            filter: Arc::clone(&filter),
            failed: Arc::default(),
            life: life.clone(),
        };
        Self {
            witness: Witness {
                report: Arc::default(),
                records,
                filter,
            },
            life,
            producer: Some(producer),
            messages,
            wake,
            pending: vec![],
            panics: vec![],
            audit: None,
            draining: Mutex::default(),
            deadline,
            start: None,
            drain_limit: None,
            expired: None,
            hold: None,
        }
    }
    pub fn scope(&self) -> Scope {
        enter(self.producer.clone(), "owner")
    }
    pub fn producer(&self) -> Option<Producer> {
        self.producer.clone()
    }
    pub fn start(&mut self, at: Instant) {
        self.start.get_or_insert(at);
    }
    // Absolute offsets from the same start, including the late-result
    // window. No observer or retired slot gets a fresh timeout.
    pub fn by(&self, s: u64) -> Instant {
        (self.start.unwrap_or_else(Instant::now) + Duration::from_secs(s)).min(self.deadline)
    }
    pub fn mark(&self, s: &'static str) {
        self.fact(Event::Mark(thread::current().id(), s))
    }
    pub fn fact(&self, e: Event) {
        self.witness.update(|r| r.events.push(e))
    }
    pub fn error(&self, s: impl Into<String>) {
        self.witness.update(|r| r.errors.push(s.into()))
    }
    pub fn snapshot(&self) -> Report {
        self.witness.snapshot()
    }
    fn submit(&mut self, role: String, h: JoinHandle<()>) {
        let id = h.thread().id();
        self.fact(spawn(role.clone(), h.thread()));
        self.fact(Event::Submitted(id));
        let life = self.life.clone();
        let audit = if role == "screen" {
            self.audit.take()
        } else {
            None
        };
        let task = catch_unwind(AssertUnwindSafe(move || {
            let task =
                yinz_bus::global_async_runtime::get_tokio_runtime().spawn_blocking(move || {
                    life.joining(id);
                    let result = h.join();
                    (Instant::now(), result)
                });
            if let Some(slot) = audit {
                *slot.lock().unwrap() = Some(task);
                resume_unwind(Box::new("submission probe"));
            }
            task
        }));
        match task {
            Ok(task) => self.pending.push(Pending { id, task }),
            Err(p) => {
                self.fact(Event::Unconfirmed(id));
                self.error(format!("submission {role} {id:?}: {}", diagnostic(&p)))
            },
        }
    }
    fn cutoff(&self, r: &Report, id: ThreadId) -> Instant {
        if let Some(hold) = &self.hold
            && hold.target == id
            && let Some(end) = hold.cutoff
        {
            return end;
        }
        let role = r
            .events
            .iter()
            .find_map(|e| match e {
                Event::Spawn(t, role, _) if *t == id => Some(role.as_str()),
                _ => None,
            })
            .unwrap_or_default();
        self.by(match role {
            "plugin" => 6,
            s if s.starts_with("slot:") || s.starts_with("worker:") => 8,
            _ => 10,
        })
    }
    fn expire(&self, id: ThreadId) {
        self.witness.update(|r| {
            if !r
                .events
                .iter()
                .any(|e| matches!(e,Event::Expired(t) if *t==id))
            {
                r.events.push(Event::Expired(id));
                r.errors.push(format!("join timeout {id:?}"))
            }
        })
    }
    fn joined(&mut self, id: ThreadId, at: Instant, result: thread::Result<()>) {
        if self.start.is_some() && at > self.cutoff(&self.snapshot(), id) {
            self.expire(id)
        }
        self.fact(Event::Joined(id, result.is_ok(), at));
        if let Err(p) = result {
            if let Some(f) = p.downcast_ref::<Failure>() {
                self.witness
                    .update(|r| r.native_failure = Some((f as *const Failure) as usize))
            }
            self.error(format!("panic {id:?} {}", diagnostic(&p)));
            self.panics.push((id, p));
        }
    }
    fn sweep(&mut self) {
        for _ in 0..256 {
            match self.messages.try_recv() {
                Ok(Message::Fact(e)) => self.fact(e),
                Ok(Message::Handle(role, h)) => self.submit(role, h),
                Ok(Message::Worker(id, at, result)) => self.joined(id, at, result),
                Ok(Message::Error(s)) => self.error(s),
                Err(_) => break,
            }
        }
        let mut i = 0;
        while i < self.pending.len() {
            if let Poll::Ready(result) = poll(&mut self.pending[i].task, &self.life.bell) {
                let id = self.pending.swap_remove(i).id;
                match result {
                    Ok((at, r)) => self.joined(id, at, r),
                    Err(e) => {
                        self.fact(Event::Unconfirmed(id));
                        self.error(format!("join task {id:?}: {e}"))
                    },
                }
            } else {
                i += 1
            }
        }
        self.witness.drain();
    }
    pub fn until(&mut self, end: Instant, predicate: impl Fn(&Report) -> bool) -> bool {
        loop {
            self.sweep();
            let r = self.snapshot();
            let now = Instant::now();
            let mut next = end;
            if self.start.is_some() {
                let cap = self.by(8);
                if let Some(h) = &mut self.hold {
                    h.progress(&r, cap)
                }
                for e in &r.events {
                    if let Event::Spawn(id, _, _) = e
                        && !r.settled(*id)
                        && !r
                            .events
                            .iter()
                            .any(|e| matches!(e,Event::Expired(t) if t==id))
                    {
                        let cutoff = self.cutoff(&r, *id);
                        if now >= cutoff {
                            self.expire(*id);
                            self.life.notify()
                        } else {
                            next = next.min(cutoff)
                        }
                    }
                }
            }
            if predicate(&r) && self.messages.is_empty() {
                return true;
            }
            if now >= end {
                self.sweep();
                return predicate(&self.snapshot());
            }
            // A sender can disappear without publishing any final message.
            // Select the recorder itself until we see actual Disconnected.
            let mut ready = crossbeam::channel::Select::new();
            ready.recv(&self.messages);
            if !r.disconnected {
                ready.recv(&self.witness.records);
            }
            let bell = ready.recv(&self.wake);
            if ready.ready_deadline(next) == Ok(bell) {
                let _ = self.wake.try_recv();
            }
        }
    }
    pub fn wait(&mut self, predicate: impl Fn(&Report) -> bool) -> Report {
        assert!(
            self.until(
                Instant::now() + remaining(Duration::from_secs(10)),
                predicate
            ),
            "missing receipt: {:?}",
            self.snapshot()
        );
        self.snapshot()
    }
    pub fn on_drain(&self, signal: Sender<()>) {
        *self.draining.lock().unwrap() = Some(signal)
    }
    pub fn drain(&mut self) {
        self.start(Instant::now());
        self.producer.take();
        self.mark("draining");
        if let Some(tx) = self
            .draining
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = tx.try_send(());
        }
        let end = self
            .drain_limit
            .map_or(self.by(7), |d| (Instant::now() + d).min(self.by(7)));
        if !self.until(end, |r| r.disconnected) {
            self.error("recorder timeout");
            self.mark("recorder timeout");
            if let Some(tx) = self.expired.take() {
                let _ = tx.try_send(());
            }
        }
    }
    pub fn finish(self) {
        drop(self)
    }
}

// The owner is the last line of defense for raw executor fixtures and setup
// failures. Enclosing guards initiate shutdown before this field is dropped.
impl Drop for Owner {
    fn drop(&mut self) {
        if self.producer.is_some() {
            self.drain()
        }
        let done = |r: &Report| {
            r.disconnected
                && r.events.iter().all(|e| match e {
                    Event::Spawn(id, _, _) => r.settled(*id),
                    _ => true,
                })
        };
        if !self.until(self.by(12), done) {
            let r = self.snapshot();
            for e in &r.events {
                if let Event::Spawn(id, role, _) = e
                    && !r.settled(*id)
                {
                    self.error(format!("unfinished {role} {id:?}"))
                }
            }
            self.error("incomplete collection")
        }
        self.sweep();
        let r = self.snapshot();
        for e in &r.events {
            if let Event::Spawn(id, role, _) = e
                && role.starts_with("slot:")
                && (!r.marked(*id, "receiver dropped")
                    || !r.marked(*id, "departed")
                    || !r.marked(*id, "shutdown")
                    || !r
                        .events
                        .iter()
                        .any(|e| matches!(e,Event::Send(t,"shutdown",true) if t==id)))
            {
                self.error(format!("incomplete shutdown {role} {id:?}"))
            }
        }
        let mut report = self.snapshot();
        let failure = report.first.clone().map(Box::new);
        self.panics.sort_by_key(|(id, _)| {
            (
                !report
                    .events
                    .iter()
                    .any(|e| matches!(e,Event::Spawn(t,s,_) if t==id && s=="plugin")),
                format!("{id:?}"),
            )
        });
        report.address = failure.as_ref().map(|f| (&**f as *const Failure) as usize);
        report.finished = Some(thread::current().id());
        self.witness.update(|r| *r = report.clone());
        if report.first.is_some() || !report.errors.is_empty() {
            eprintln!("reply collection: {report:?}");
        }
        if thread::panicking() {
            return;
        }
        if let Some((_, p)) = std::mem::take(&mut self.panics).into_iter().next() {
            resume_unwind(p)
        }
        if let Some(f) = failure {
            resume_unwind(f)
        }
        assert!(report.errors.is_empty(), "{report:?}")
    }
}
fn diagnostic(p: &Panic) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        short(s)
    } else if let Some(s) = p.downcast_ref::<String>() {
        short(s)
    } else {
        format!("payload {:p}", &**p)
    }
}

// A held thread and its independent failsafe share no recorder producers.
pub(crate) struct Gate {
    life: Life,
    release: Receiver<()>,
    end: Instant,
}
impl Gate {
    pub fn wait(self) {
        self.life.mark("held");
        if self.release.recv_deadline(self.end).is_err() {
            self.life.error("gate escape")
        }
        self.life
            .event(Event::Released(thread::current().id(), Instant::now()));
    }
}
struct Hold {
    target: ThreadId,
    sibling: Option<ThreadId>,
    cutoff: Option<Instant>,
    close: Option<Sender<((), yinz_types::diagnostics::ErrorContext)>>,
    release: Option<Sender<()>>,
    observer: ThreadId,
}
impl Hold {
    fn progress(&mut self, r: &Report, cap: Instant) {
        if self.cutoff.is_none()
            && r.marked(self.target, "held")
            && r.events
                .iter()
                .any(|e| matches!(e,Event::Started(t,_) if *t==self.target))
        {
            self.cutoff = Some(cap.min(Instant::now() + Duration::from_millis(100)));
        }
        if r.events
            .iter()
            .any(|e| matches!(e,Event::Expired(t) if *t==self.target))
        {
            self.close.take();
            if r.joined(self.observer) == Some(true)
                && self
                    .sibling
                    .is_none_or(|t| r.disconnected && r.joined(t) == Some(true))
                && let Some(tx) = self.release.take()
            {
                let _ = tx.try_send(());
            }
        }
    }
}
impl Owner {
    pub fn hold(&mut self, target: ThreadId, sibling: Option<ThreadId>) -> Gate {
        let (close, rx) = unbounded();
        let observer =
            crate::plugin_tests::log_until_disconnect(&yinz_test_support::Watched::new(vec![]), rx);
        let id = observer.thread().id();
        self.life.handle("observer", observer);
        let (tx, rx) = bounded(1);
        let (open, release) = bounded(1);
        let life = self.life.clone();
        let start = Instant::now();
        self.life.handle(
            "releaser",
            thread::spawn(move || {
                if rx.recv_deadline(start + Duration::from_secs(4)).is_err() {
                    life.error("emergency release")
                }
                life.mark("opening");
                let _ = open.try_send(());
            }),
        );
        self.hold = Some(Hold {
            target,
            sibling,
            cutoff: None,
            close: Some(close),
            release: Some(tx),
            observer: id,
        });
        Gate {
            life: self.life.clone(),
            release,
            end: start + Duration::from_secs(5),
        }
    }
}
impl Report {
    pub fn held(&self, id: ThreadId) {
        let index = |f: &dyn Fn(&Event) -> bool| {
            self.events
                .iter()
                .position(f)
                .unwrap_or_else(|| panic!("{self:?}"))
        };
        let expiry = index(&|e| matches!(e,Event::Expired(t) if *t==id));
        let observer = index(&|e| matches!(e,Event::Joined(t,true,_) if *t==self.id("observer")));
        let opening = index(&|e| matches!(e, Event::Mark(_, "opening")));
        let released = index(&|e| matches!(e,Event::Released(t,_) if *t==id));
        let joined = index(&|e| matches!(e,Event::Joined(t,_,_) if *t==id));
        assert!(index(&|e| matches!(e,Event::Started(t,_) if *t==id)) < expiry);
        assert!(index(&|e| matches!(e,Event::Mark(t,"held") if *t==id)) < expiry);
        assert!(
            expiry < observer && observer < opening && opening < released,
            "{self:?}"
        );
        // The release message can still be queued when the join task is ready.
        // Compare the TLS (or worker) release and native return at their sources.
        assert!(
            matches!(
                (&self.events[released], &self.events[joined]),
                (Event::Released(_, release), Event::Joined(_, _, returned)) if release <= returned
            ),
            "{self:?}"
        );
        assert_eq!(
            self.events
                .iter()
                .filter(|e| matches!(e, Event::Expired(_)))
                .count(),
            1
        );
        assert_eq!(self.joined(self.id("releaser")), Some(true));
        assert!(
            self.errors.iter().all(|s| s.starts_with("join timeout")
                || s.starts_with("panic ")
                || s.starts_with("incomplete shutdown")),
            "{self:?}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pinned_executor::tests::create_test_executor,
        response::{granted, DecodedResponse},
    };
    use yinz_plugin_protocol::LaunchReply;
    #[test]
    fn repeated_owners_reserve_collection_time() {
        // Start at the setup cutoff without sleeping or shortening teardown.
        let now = Instant::now();
        let end = now + Duration::from_secs(12);
        TEST_END.with(|cell| cell.set(end).unwrap());
        for _ in 0..2 {
            let mut owner = Owner::new();
            assert_eq!(owner.deadline, end);
            assert!(default_timeout().is_zero());
            assert!(remaining(Duration::from_secs(30)).is_zero());
            owner.start(now);
            assert_eq!(owner.by(6), now + Duration::from_secs(6));
            assert_eq!(owner.by(12), end);
            let witness = owner.witness.clone();
            owner.finish();
            witness.snapshot().clean();
        }
    }

    #[test]
    fn model_and_wire_stages_preserve_original() {
        let owner = Owner::new();
        let w = owner.witness.clone();
        w.watch(&[CommandType::OpenCommandPane]);
        {
            let _s = owner.scope();
            let raw = vec![255, 0, 128];
            let ptr = raw.as_ptr();
            let DecodedResponse::Bytes(bytes) =
                granted(&CommandType::FsRead, TypedReply::FsRead(raw)).unwrap()
            else {
                panic!()
            };
            assert_eq!(ptr, bytes.as_ptr());
            assert!(granted(
                &CommandType::OpenCommandPane,
                TypedReply::Launch(LaunchReply::NullableTerminal(None))
            )
            .unwrap()
            .expect_json()
            .is_null());
            assert!(granted(
                &CommandType::OpenCommandPane,
                TypedReply::Launch(LaunchReply::NullablePlugin(None))
            )
            .is_err());
        }
        let panic = catch_unwind(AssertUnwindSafe(|| owner.finish())).unwrap_err();
        let r = w.snapshot();
        r.completed();
        assert_eq!(r.checked.len(), 1);
        assert!(r.checked[0].null);
        let f = panic.downcast::<Failure>().unwrap();
        assert_eq!(f.stage, Stage::Model);
        assert_ne!(f.actual, f.expected);
        assert_eq!(
            compare(&Value::Null, Ok(Value::Bool(true))).unwrap_err().0,
            Stage::Unequal
        );
        let (stage, detail) =
            compare(&Value::Null, Err(anyhow::anyhow!("x".repeat(1000)))).unwrap_err();
        assert_eq!(stage, Stage::Encode);
        assert!(detail.len() <= 180);
        let (stage, detail) =
            check_wire(&CommandType::GetPluginIds, &Value::Null, Value::Null).unwrap_err();
        assert_eq!(stage, Stage::Decode);
        assert!(detail.len() <= 180);
    }
    #[test]
    fn isolated_owners_and_reused_slots() {
        let a = Owner::new();
        let b = Owner::new();
        let wa = a.witness.clone();
        let wb = b.witness.clone();
        wa.watch(&[CommandType::Subscribe]);
        wb.watch(&[CommandType::SetSelectable]);
        let first = PluginId::new(1);
        let second = PluginId::new(2);
        let pool = {
            let _outer = a.scope();
            assert!(catch_unwind(AssertUnwindSafe(|| {
                let _inner = b.scope();
                granted(&CommandType::SetSelectable, TypedReply::Unit(())).unwrap();
                panic!("restore")
            }))
            .is_err());
            granted(&CommandType::Subscribe, TypedReply::Unit(())).unwrap();
            create_test_executor(2)
        };
        pool.register_plugin(first);
        let other = pool.clone();
        let producer = b.producer();
        a.life.handle(
            "registrar",
            thread::spawn(move || {
                let _s = enter(producer, "other");
                for _ in 0..2 {
                    assert_eq!(other.register_plugin(second), 1);
                    other.execute_for_plugin(second, |_, _, _| {
                        granted(&CommandType::Subscribe, TypedReply::Unit(())).unwrap();
                    });
                    other.unregister_plugin(second);
                }
            }),
        );
        drop(pool);
        a.finish();
        b.finish();
        let a = wa.snapshot();
        let b = wb.snapshot();
        a.clean();
        b.clean();
        assert_eq!(a.checked.len(), 3);
        assert_eq!(b.checked.len(), 1);
        assert_ne!(a.checked[1].origin.thread, a.checked[2].origin.thread);
        for check in &a.checked[1..] {
            assert_eq!(check.origin.role, "slot:1");
            assert_eq!(a.joined(check.origin.thread), Some(true))
        }
        assert!(capture().is_none());
    }
}
