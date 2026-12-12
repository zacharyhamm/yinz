//! Owned plugin-thread endpoints. Legacy tests retain their FnOnce and
//! caller-owned receivers, including their original jobs shutdown convention.
use super::*;
use crossbeam::channel::{SendTimeoutError, Sender};
use rv::{Event as Fact, Owner};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
// Jobs fixtures route unused server traffic to a live sink. Only fixtures
// with a real server reader need a bounded KillSession send during collection.
pub(super) enum Server {
    Observed(Sender<(ServerInstruction, ErrorContext)>),
    Sink(SenderWithContext<ServerInstruction>),
}

pub(super) struct Ends {
    pub plugin: SenderWithContext<PluginInstruction>,
    pub screen: SenderWithContext<ScreenInstruction>,
    pub server: Server,
    pub pty: SenderWithContext<PtyInstruction>,
    pub writer: SenderWithContext<PtyWriteInstruction>,
    pub jobs: Option<SenderWithContext<BackgroundJob>>,
    pub thread: JoinHandle<()>,
}
impl Ends {
    pub fn legacy(self) {
        let _ = self.pty.send(PtyInstruction::Exit);
        let _ = self.writer.send(PtyWriteInstruction::Exit);
        let _ = self.screen.send(ScreenInstruction::Exit);
        let server = match self.server {
            Server::Observed(raw) => SenderWithContext::new(raw),
            Server::Sink(sink) => sink,
        };
        let _ = server.send(ServerInstruction::KillSession);
        let _ = self.plugin.send(PluginInstruction::Exit);
        if let Some(jobs) = self.jobs {
            let _ = jobs.send(BackgroundJob::Exit);
        }
        join_plugin_thread(self.thread);
    }
}
#[must_use]
pub(super) struct Teardown {
    pub owner: Owner,
    plugin: SenderWithContext<PluginInstruction>,
    id: std::thread::ThreadId,
    screen: SenderWithContext<ScreenInstruction>,
    pub server: Option<Sender<(ServerInstruction, ErrorContext)>>,
    pty: SenderWithContext<PtyInstruction>,
    writer: SenderWithContext<PtyWriteInstruction>,
    pub no_server: bool,
    early: AtomicBool,
    jobs: Option<SenderWithContext<BackgroundJob>>,
    log: Option<Watched<Vec<BackgroundJob>>>,
    proxy: Mutex<Option<SenderWithContext<PluginInstruction>>>,
    pub done: Option<Arc<AtomicBool>>,
    pub server_limit: Duration,
    pub release: Option<Sender<()>>,
}
impl Teardown {
    pub fn new(owner: Owner, ends: Ends) -> Self {
        let id = ends.thread.thread().id();
        owner.life.handle("plugin", ends.thread);
        Self {
            owner,
            plugin: ends.plugin,
            pty: ends.pty,
            writer: ends.writer,
            id,
            screen: ends.screen,
            server: match ends.server {
                Server::Observed(raw) => Some(raw),
                Server::Sink(_) => None,
            },
            no_server: ends.jobs.is_some(),
            early: AtomicBool::default(),
            jobs: ends.jobs,
            log: None,
            proxy: Mutex::default(),
            done: None,
            server_limit: Duration::from_secs(1),
            release: None,
        }
    }
    pub fn witness(&self) -> rv::Witness {
        self.owner.witness.clone()
    }
    pub fn observe(&self, role: &str, h: JoinHandle<()>) {
        self.owner.life.handle(role, h)
    }
    pub fn jobs(&mut self, log: &Watched<Vec<BackgroundJob>>, h: JoinHandle<()>) {
        self.log = Some(log.clone());
        self.observe("jobs", h)
    }
    pub fn proxy(&self, sender: &SenderWithContext<PluginInstruction>, h: JoinHandle<()>) {
        *self.proxy.lock().unwrap() = Some(sender.clone());
        self.observe("proxy", h)
    }
    pub fn exit(&self) {
        if !self.early.swap(true, Ordering::Relaxed) {
            let sent = self.plugin.send_required(PluginInstruction::Exit).is_ok();
            self.owner.fact(Fact::Send(self.id, "plugin", sent));
            if !sent {
                self.owner.error("plugin disconnected")
            }
        }
    }
    pub fn finish(mut self) {
        self.owner.start(Instant::now());
        // Both dummy receivers have already been dropped by the builders.
        self.owner.fact(Fact::Send(
            self.id,
            "dummy pty",
            self.pty.send_required(PtyInstruction::Exit).is_ok(),
        ));
        self.owner.fact(Fact::Send(
            self.id,
            "dummy writer",
            self.writer.send_required(PtyWriteInstruction::Exit).is_ok(),
        ));
        if !self.no_server {
            let result = self.server.as_ref().unwrap().send_deadline(
                (
                    ServerInstruction::KillSession,
                    yinz_runtime::errors::get_current_ctx(),
                ),
                (Instant::now() + self.server_limit).min(self.owner.by(1)),
            );
            self.owner
                .fact(Fact::Send(self.id, "server", result.is_ok()));
            match result {
                Err(SendTimeoutError::Timeout((ServerInstruction::KillSession, _))) => {
                    self.owner.error("KillSession timeout")
                },
                Err(_) => self.owner.error("server disconnected"),
                Ok(()) => {},
            }
            if let Some(tx) = self.release.take() {
                let _ = tx.try_send(());
            }
        } else {
            self.owner.mark("no server")
        }
        self.exit();
        let sent = self.screen.send_required(ScreenInstruction::Exit).is_ok();
        self.owner.fact(Fact::Send(self.id, "screen", sent));
        if !sent {
            self.owner.error("screen disconnected")
        }
        let id = self.id;
        drop(self.server);
        drop(self.plugin);
        drop(self.screen);
        if !self.owner.until(self.owner.by(6), |r| r.settled(id)) {
            self.owner.error("missing plugin join")
        }
        if let Some(done) = self.done {
            done.store(true, Ordering::Relaxed);
            self.owner.mark("screen done")
        }
        let r = self.owner.snapshot();
        for step in ["plugin exit", "plugin cleanup"] {
            if !r.marked(id, step) {
                self.owner.error(format!("missing {step}"))
            }
        }
        self.owner.drain();
        exit_jobs(&self.owner, id, self.jobs.take());
        let joined = |r: &rv::Report, role: &str| {
            r.events
                .iter()
                .any(|e| matches!(e,Fact::Spawn(t,name,_) if name==role && r.joined(*t).is_some()))
        };
        if let Some(proxy) = self.proxy.into_inner().unwrap_or_else(|e| e.into_inner()) {
            if !self.owner.until(self.owner.by(9), |r| joined(r, "screen")) {
                self.owner.error("screen not joined before proxy")
            }
            let sent = proxy.send_required(PluginInstruction::Exit).is_ok();
            self.owner.fact(Fact::Send(id, "proxy", sent));
            if !sent {
                self.owner.error("proxy disconnected")
            }
            drop(proxy);
            if !self.owner.until(self.owner.by(10), |r| {
                joined(r, "proxy") && r.has("proxy exit")
            }) {
                self.owner.error("missing proxy Exit")
            }
        }
        if let Some(log) = self.log {
            if self
                .owner
                .snapshot()
                .events
                .iter()
                .any(|e| matches!(e,Fact::Spawn(_,s,_) if s=="jobs"))
                && self.owner.until(self.owner.by(10), |r| joined(r, "jobs"))
            {
                let log = log.lock();
                if !matches!(log.last(), Some(BackgroundJob::Exit))
                    || log
                        .iter()
                        .filter(|j| matches!(j, BackgroundJob::Exit))
                        .count()
                        != 1
                {
                    self.owner.error("missing terminal jobs Exit")
                } else {
                    self.owner.mark("terminal jobs Exit")
                }
            } else {
                self.owner.error("missing jobs observer")
            }
        }
        self.owner.finish()
    }
}
fn exit_jobs(
    owner: &Owner,
    id: std::thread::ThreadId,
    jobs: Option<SenderWithContext<BackgroundJob>>,
) {
    if let Some(jobs) = jobs {
        let r = owner.snapshot();
        let plugin = r
            .events
            .iter()
            .position(|e| matches!(e,Fact::Joined(t,true,_) if *t==id));
        let closed = r
            .events
            .iter()
            .position(|e| matches!(e, Fact::Mark(_, "disconnected")));
        if !matches!((plugin,closed),(Some(a),Some(b)) if a<b) {
            owner.error("early jobs Exit")
        }
        owner.mark("jobs Exit attempt");
        let sent = jobs.send_required(BackgroundJob::Exit).is_ok();
        owner.fact(Fact::Send(id, "jobs", sent));
        if !sent {
            owner.error("jobs disconnected")
        }
    }
}

use super::script_harness::Harness;
use std::panic::{catch_unwind, AssertUnwindSafe};

fn mismatch() -> Harness {
    let mut h = Harness::new(
        "scm",
        r#"
(yinz-declare-pane)
(define (load cfg) (yinz-command "GetPluginIds"))
(define (render r c) "ready-for-collection")"#,
        PermissionStatus::Granted,
    );
    h.witness()
        .inject(rv::Fault::Model, Cmd::GetPluginIds, |o| o.at("Load"));
    h.load();
    h.rendered("ready-for-collection");
    h.teardown
        .as_mut()
        .unwrap()
        .owner
        .wait(|r| r.first.is_some() && !r.checked.is_empty());
    h
}
#[test]
fn held_producer_preserves_failure() {
    let mut h = mismatch();
    let w = h.witness();
    let prior = w.snapshot().first;
    let owner = &mut h.teardown.as_mut().unwrap().owner;
    let (tx, rx) = channels::bounded(1);
    owner.expired = Some(tx);
    owner.drain_limit = Some(Duration::from_millis(100));
    let producer = owner.producer();
    owner.life.handle(
        "held",
        std::thread::spawn(move || {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
            drop(producer)
        }),
    );
    let panic = catch_unwind(AssertUnwindSafe(|| h.finish())).unwrap_err();
    let r = w.snapshot();
    assert_eq!(r.first, prior);
    assert_eq!(r.errors, ["recorder timeout"]);
    assert!(r.disconnected);
    assert_eq!(r.joined(r.id("held")), Some(true));
    r.fault(rv::Fault::Model, panic);
}
#[test]
fn mixed_failure_retains_first_mismatch() {
    let h = mismatch();
    let w = h.witness();
    let prior = w.snapshot().first;
    {
        let _s = h.owned().owner.scope();
        assert!(crate::response::granted(
            &Cmd::Subscribe,
            yinz_plugin_protocol::TypedReply::Boolean(false)
        )
        .is_err())
    }
    w.panic_plugin(Box::new("plugin panic"));
    h.owned()
        .observe("panic", std::thread::spawn(|| panic!("observer panic")));
    let panic = catch_unwind(AssertUnwindSafe(|| h.finish())).unwrap_err();
    let r = w.snapshot();
    assert_eq!(prior, r.first);
    assert_eq!(r.errors.len(), 2, "{r:?}");
    assert!(r.disconnected);
    for role in ["plugin", "panic"] {
        assert_eq!(r.joined(r.id(role)), Some(false))
    }
    for role in ["slot:0", "screen", "server"] {
        assert_eq!(r.joined(r.id(role)), Some(true))
    }
    assert_eq!(*panic.downcast::<&str>().unwrap(), "plugin panic");
}
#[test]
fn jobs_exit_requires_join_then_disconnect() {
    for early in [false, true] {
        let (_sender, rx, _screen, mut t) = owned_jobs(None, None);
        let log = Watched::new(vec![]);
        t.jobs(&log, log_until_disconnect(&log, rx));
        if early {
            exit_jobs(&t.owner, t.id, t.jobs.take());
        }
        let w = t.witness();
        let result = catch_unwind(AssertUnwindSafe(|| t.finish()));
        let r = w.snapshot();
        assert!(r.has("terminal jobs Exit") && r.disconnected);
        assert_eq!(r.joined(r.id("plugin")), Some(true));
        assert_eq!(result.is_err(), early);
        if early {
            assert_eq!(r.errors, ["early jobs Exit"])
        } else {
            r.clean()
        }
    }
}
#[test]
fn teardown_preserves_independent_failures() {
    let (_sender, rx, _screen, t) = owned_jobs(None, None);
    drop(rx);
    let w = t.witness();
    assert!(catch_unwind(AssertUnwindSafe(|| t.finish())).is_err());
    let r = w.snapshot();
    assert_eq!(r.errors, ["jobs disconnected"]);
    assert!(r.disconnected);
    // The jobs sink is connected, but its expected reader was never registered.
    let (_sender, _rx, _screen, mut t) = owned_jobs(None, None);
    let w = t.witness();
    t.log = Some(Watched::new(vec![]));
    assert!(catch_unwind(AssertUnwindSafe(|| t.finish())).is_err());
    assert_eq!(w.snapshot().errors, ["missing jobs observer"]);
    super::batching::submission_failure(false);
}
#[test]
fn teardown_preserves_unrelated_unwind() {
    super::batching::submission_failure(true)
}
