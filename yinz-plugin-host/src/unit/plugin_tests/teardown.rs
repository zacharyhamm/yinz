//! Plugin-thread endpoints owned until collected shutdown.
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
    Sink,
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
struct Outputs {
    pty: SenderWithContext<PtyInstruction>,
    plugin: SenderWithContext<PluginInstruction>,
    screen: SenderWithContext<ScreenInstruction>,
    server: Option<Sender<(ServerInstruction, ErrorContext)>>,
}

pub(super) enum Launch {
    None,
    Pending,
    Executor(std::thread::ThreadId),
}

pub(super) struct Setup {
    pub owner: Owner,
    timeout: Duration,
}

impl Setup {
    pub fn new() -> Self {
        // A malformed override panics. Validate it before a plugin can start
        // without a Teardown guard to send Exit during unwind.
        let timeout = yinz_test_support::default_timeout();
        Self {
            owner: Owner::new(),
            timeout,
        }
    }
}

#[must_use]
pub(super) struct Teardown {
    pub owner: Owner,
    outputs: Option<Outputs>,
    id: std::thread::ThreadId,
    pub real_pty: bool,
    pub migration: Option<(Sender<()>, Receiver<()>)>,
    pub deadline: Instant,
    pub launch: Launch,
    writer: SenderWithContext<PtyWriteInstruction>,
    early: AtomicBool,
    jobs: Option<SenderWithContext<BackgroundJob>>,
    jobs_required: bool,
    log: Option<Watched<Vec<BackgroundJob>>>,
    proxy: Mutex<Option<SenderWithContext<PluginInstruction>>>,
    pub done: Option<Arc<AtomicBool>>,
    pub server_limit: Duration,
    pub release: Option<Sender<()>>,
}
impl Teardown {
    pub fn new(Setup { owner, timeout }: Setup, ends: Ends) -> Self {
        let id = ends.thread.thread().id();
        owner.life.handle("plugin", ends.thread);
        Self {
            deadline: Instant::now() + rv::remaining(timeout),
            real_pty: false,
            migration: None,
            launch: Launch::None,
            owner,
            outputs: Some(Outputs {
                plugin: ends.plugin,
                pty: ends.pty,
                screen: ends.screen,
                server: match ends.server {
                    Server::Observed(raw) => Some(raw),
                    Server::Sink => None,
                },
            }),

            writer: ends.writer,
            id,
            jobs_required: ends.jobs.is_some(),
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
    pub fn pty_sender(&self) -> SenderWithContext<PtyInstruction> {
        self.outputs.as_ref().unwrap().pty.clone()
    }
    pub fn server(&self) -> Sender<(ServerInstruction, ErrorContext)> {
        self.outputs
            .as_ref()
            .unwrap()
            .server
            .clone()
            .expect("observed server")
    }
    pub fn discard_server(&mut self) {
        self.outputs.as_mut().unwrap().server = None;
    }
    pub fn exit(&self) {
        if let Some(outputs) = &self.outputs {
            self.request_exit(outputs);
        }
    }
    fn request_exit(&self, outputs: &Outputs) {
        if !self.early.swap(true, Ordering::Relaxed) {
            let sent = outputs
                .plugin
                .send_required(PluginInstruction::Exit)
                .is_ok();
            self.owner.fact(Fact::Send(self.id, "plugin", sent));
            if !sent {
                self.owner.error("plugin disconnected")
            }
        }
    }
    pub fn finish(self) {
        drop(self)
    }
}

impl Drop for Teardown {
    fn drop(&mut self) {
        self.owner.start(Instant::now());
        let Some(outputs) = self.outputs.take() else {
            self.owner.error("missing shutdown endpoints");
            return;
        };
        let sent = outputs.pty.send_required(PtyInstruction::Exit).is_ok();
        let role = if self.real_pty { "pty" } else { "dummy pty" };
        self.owner.fact(Fact::Send(self.id, role, sent));
        if self.real_pty && !sent {
            self.owner.error("pty disconnected");
        }
        self.owner.fact(Fact::Send(
            self.id,
            "dummy writer",
            self.writer.send_required(PtyWriteInstruction::Exit).is_ok(),
        ));
        if let Some(server) = &outputs.server {
            let result = server.send_deadline(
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
        self.request_exit(&outputs);
        let sent = outputs
            .screen
            .send_required(ScreenInstruction::Exit)
            .is_ok();
        self.owner.fact(Fact::Send(self.id, "screen", sent));
        if !sent {
            self.owner.error("screen disconnected")
        }
        let id = self.id;
        drop(outputs);
        if !self.owner.until(self.owner.by(6), |r| r.settled(id)) {
            self.owner.error("missing plugin join")
        }
        if let Some(done) = &self.done {
            done.store(true, Ordering::Relaxed);
            self.owner.mark("screen done")
        }
        let r = self.owner.snapshot();
        for step in ["plugin exit", "plugin cleanup"] {
            if !r.marked(id, step) {
                self.owner.error(format!("missing {step}"))
            }
        }
        // A nullable launch still has a waiting executor. Keep the owner's
        // producer until the originating native thread has actually returned.
        match self.launch {
            Launch::Executor(slot) => {
                if !self.owner.until(self.owner.by(6), |r| {
                    r.joined(slot) == Some(true)
                        && ["shutdown", "receiver dropped", "departed"]
                            .iter()
                            .all(|m| r.marked(slot, m))
                        && r.events
                            .iter()
                            .any(|e| matches!(e, Fact::Send(t, "shutdown", true) if *t == slot))
                }) {
                    self.owner
                        .error(format!("incomplete launch executor {slot:?} before drain"));
                }
            },
            Launch::Pending => self.owner.error("missing launch executor"),
            Launch::None => {},
        }
        self.owner.drain();
        // ResumeAfterUpdate keeps a clone of the entire bus for its 60 s
        // readiness timer. After cleanup and drain it can only send to plugin.
        // Disconnect the stop channel so both readers drain their queues.
        self.migration.take();
        exit_jobs(&self.owner, id, self.jobs.take());
        let joined = |r: &rv::Report, role: &str| {
            r.events
                .iter()
                .any(|e| matches!(e,Fact::Spawn(t,name,_) if name==role && r.joined(*t).is_some()))
        };
        if let Some(proxy) = self
            .proxy
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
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
        if self.jobs_required {
            let Some(log) = &self.log else {
                self.owner.error("missing jobs observer");
                return;
            };
            if !self
                .owner
                .snapshot()
                .events
                .iter()
                .any(|e| matches!(e,Fact::Spawn(_,s,_) if s=="jobs"))
            {
                self.owner.error("missing jobs observer");
            } else if self.owner.until(self.owner.by(10), |r| joined(r, "jobs")) {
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
                self.owner.error("jobs observer join timeout")
            }
        }
        // Owner drops next and reports only after collecting all remaining joins.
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

#[test]
fn malformed_wait_fails_without_collection_errors() {
    // Exercise one caller of each builder in isolation so the bad override
    // cannot affect other tests, and inspect the captured unwind diagnostics.
    for test in [
        "plugin_tests::focused_pane_commands::resize_focused_pane_plugin_command",
        "plugin_tests::mode_and_tab_commands::switch_to_mode_plugin_command",
        "plugin_tests::open_and_session_commands::open_file_plugin_command",
        "plugin_tests::run_and_pipe_commands::run_command_plugin_command",
    ] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(yinz_test_support::TIMEOUT_ENV_VAR, "5s")
            .output()
            .expect("run plugin fixture with a malformed wait");
        let diagnostic = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.status.success(), "{test} accepted the invalid wait");
        assert!(
            diagnostic.contains("YINZ_TEST_WAIT_TIMEOUT_MS must be a whole number of milliseconds")
                && !diagnostic.contains("reply collection:"),
            "{test} produced unexpected diagnostics: {diagnostic}"
        );
    }
}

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
    assert_eq!(r.errors, ["jobs disconnected", "missing jobs observer"]);
    assert!(r.disconnected);
    // A connected sink accepts Exit even when registration was omitted
    // entirely or only the log was installed without its reader handle.
    for log_only in [false, true] {
        let (_sender, rx, _screen, mut t) = owned_jobs(None, None);
        let w = t.witness();
        if log_only {
            t.log = Some(Watched::new(vec![]));
        }
        assert!(catch_unwind(AssertUnwindSafe(|| t.finish())).is_err());
        let r = w.snapshot();
        assert_eq!(r.errors, ["missing jobs observer"]);
        assert!(r.disconnected && !r.has("terminal jobs Exit"));
        assert_eq!(r.joined(r.id("plugin")), Some(true));
        assert!(matches!(rx.try_recv(), Ok((BackgroundJob::Exit, _))));
    }
    super::batching::submission_failure(false);
}
#[test]
fn teardown_preserves_unrelated_unwind() {
    super::batching::submission_failure(true);

    // Fail before a wrapper is constructed or finish can be requested.
    let (_sender, rx, screen, t) = owned_jobs(None, None);
    let w = t.witness();
    let panic = catch_unwind(AssertUnwindSafe(move || {
        let mut teardown = t;
        let log = Watched::new(vec![]);
        teardown.jobs(&log, log_until_disconnect(&log, rx));
        teardown.observe(
            "screen",
            log_until_disconnect(&Watched::new(vec![]), screen),
        );
        std::panic::panic_any("early setup assertion")
    }))
    .unwrap_err();
    assert_eq!(*panic.downcast::<&str>().unwrap(), "early setup assertion");
    let r = w.snapshot();
    r.clean();
    assert!(r.has("terminal jobs Exit"));
    for role in ["plugin", "jobs", "screen"] {
        assert_eq!(r.joined(r.id(role)), Some(true));
    }
}
