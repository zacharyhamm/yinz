//! Action readiness is independent of the lifetime of the reader. An observer
//! owns no recorder producer and keeps draining even after a successful match.
use super::*;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread::JoinHandle,
    time::Instant,
};
use teardown::Teardown;

// Finish outside unwind so a missing action cannot suppress the original
// verifier failure. Never catch a panic from an assertion or a predicate.
macro_rules! observed {
    ($guard:expr, $result:expr $(,)?) => {
        match $result {
            Ok(value) => value,
            Err(error) => $guard.fail(error),
        }
    };
}

pub(super) struct Log<T> {
    events: Watched<Vec<T>>,
    ended: Arc<AtomicBool>,
    deadline: Instant,
}

impl<T> std::ops::Deref for Log<T> {
    type Target = Watched<Vec<T>>;
    fn deref(&self) -> &Self::Target {
        &self.events
    }
}

impl<T: std::fmt::Debug> Log<T> {
    pub fn wait<R>(&self, what: &str, predicate: impl Fn(&[T]) -> Option<R>) -> Result<R, String> {
        self.described(what, predicate, |log| format!("{log:?}"))
    }

    pub fn described<R>(
        &self,
        what: &str,
        predicate: impl Fn(&[T]) -> Option<R>,
        describe: impl Fn(&[T]) -> String,
    ) -> Result<R, String> {
        self.events.wait_deadline(
            self.deadline,
            |events| {
                predicate(events).map(Ok).or_else(|| {
                    self.ended.load(Ordering::Acquire).then(|| {
                        Err(format!(
                            "observer ended before {what}: {}",
                            describe(events)
                        ))
                    })
                })
            },
            |events| format!("action timeout waiting for {what}: {}", describe(events)),
        )?
    }

    pub fn seen(
        &self,
        what: &str,
        count: usize,
        matches: impl Fn(&T) -> bool,
    ) -> Result<(), String> {
        self.seen_since(0, what, count, matches)
    }

    pub fn seen_since(
        &self,
        checkpoint: usize,
        what: &str,
        count: usize,
        matches: impl Fn(&T) -> bool,
    ) -> Result<(), String> {
        self.wait(
            &format!("{count} {what} after index {checkpoint}"),
            |events| {
                (events
                    .iter()
                    .skip(checkpoint)
                    .filter(|e| matches(e))
                    .count()
                    >= count)
                    .then_some(())
            },
        )
    }
}

impl Log<ScreenInstruction> {
    pub fn handled(&self, id: crate::PluginId, outcomes: &[&str]) -> Result<(), String> {
        self.described(
            &format!("plugin {id} to render {outcomes:?} or crash"),
            |log| handled(log, id, outcomes),
            describe_renders,
        )
    }
    pub fn permissions(&self) -> Result<(), String> {
        self.seen("permission answer", 1, |e| {
            matches!(e, ScreenInstruction::RequestPluginPermissions(..))
        })
    }

    pub fn render(&self, text: &str) -> Result<String, String> {
        self.described(
            &format!("render containing {text:?}"),
            |events| {
                rendered_assets(events)
                    .into_iter()
                    .map(|(_, frame)| frame)
                    .find(|frame| frame.contains(text))
            },
            describe_renders,
        )
    }
}

fn reader<T: Send + 'static>(
    teardown: &Teardown,
    role: &'static str,
    rx: Receiver<(T, ErrorContext)>,
    exit: impl Fn(&T) -> bool + Send + 'static,
    mut prepare: impl FnMut(T) -> T + Send + 'static,
) -> (Log<T>, JoinHandle<()>) {
    let log = Log {
        events: Watched::new(vec![]),
        ended: Arc::default(),
        deadline: teardown.deadline,
    };
    let events = log.events.clone();
    // Wake action waiters on every exit, including a handler panic. The
    // actual panic is collected by the owner from the native join.
    struct End<T>(Watched<Vec<T>>, Arc<AtomicBool>);
    impl<T> Drop for End<T> {
        fn drop(&mut self) {
            let _guard = self.0.lock();
            self.1.store(true, Ordering::Release);
        }
    }
    let signal = End(events.clone(), log.ended.clone());
    let life = teardown.owner.life.clone();
    let end = teardown.owner.deadline;
    let stop = teardown
        .migration
        .as_ref()
        .map_or_else(crossbeam::channel::never, |(_, rx)| rx.clone());
    let thread = std::thread::Builder::new()
        .name(role.into())
        .spawn(move || {
            let _signal = signal;
            let mut received = false;
            loop {
                if Instant::now() >= end {
                    life.error(format!("{role} drain timeout"));
                    break;
                }
                // Prefer any queued traffic over a migration stop signal.
                let event = crossbeam::channel::select_biased! {
                    recv(rx) -> item => match item {
                        Ok((event, _)) => event,
                        Err(_) => break,
                    },
                    recv(stop) -> _ => break,
                    default(end.saturating_duration_since(Instant::now())) => continue,
                };
                if exit(&event) {
                    received = true;
                    life.mark("received exit");
                    if role == "proxy" {
                        life.mark("proxy exit");
                        break;
                    }
                }
                let event = prepare(event);
                events.lock().push(event);
            }
            if !received {
                life.error(format!("missing {role} shutdown receipt"));
            }
            life.mark("observer end");
        })
        .unwrap();
    (log, thread)
}

fn detach_pty(mut event: PtyInstruction) -> PtyInstruction {
    match event {
        PtyInstruction::SpawnTerminal(..) => {
            let snapshot = event.snapshot_copy().expect("ordinary launch snapshot");
            drop(event);
            snapshot
        },
        // The layout fixture assigns the terminal on the original after
        // taking its snapshot. Reservations have a separate completion.
        PtyInstruction::SpawnInPlaceTerminal(..) => event,
        _ => {
            event.release_completion();
            event
        },
    }
}

pub(super) fn grant_if_requested(
    permission: PermissionType,
) -> impl Fn(&[PermissionType]) -> PermissionStatus {
    move |requested| {
        if requested.contains(&permission) {
            PermissionStatus::Granted
        } else {
            PermissionStatus::Denied
        }
    }
}

impl Teardown {
    pub fn fail(self, error: String) -> ! {
        self.owner.error(error);
        self.finish();
        unreachable!("collection must report the observation error")
    }

    pub fn screen_with(
        &self,
        rx: Receiver<(ScreenInstruction, ErrorContext)>,
        mut handle: impl FnMut(&ScreenInstruction) + Send + 'static,
    ) -> Log<ScreenInstruction> {
        let (log, thread) = reader(
            self,
            "screen",
            rx,
            |e| matches!(e, ScreenInstruction::Exit),
            move |event| {
                handle(&event);
                if matches!(event, ScreenInstruction::OpenInitialTabs { .. }) {
                    return event;
                }
                let snapshot = event.clone();
                drop(event);
                snapshot
            },
        );
        self.observe("screen", thread);
        log
    }

    pub fn screen_log(
        &self,
        rx: Receiver<(ScreenInstruction, ErrorContext)>,
    ) -> Log<ScreenInstruction> {
        self.screen_with(rx, |_| {})
    }

    pub fn answers(
        &self,
        rx: Receiver<(ScreenInstruction, ErrorContext)>,
        cache: PathBuf,
        sender: &SenderWithContext<PluginInstruction>,
        answer: impl Fn(&[PermissionType]) -> PermissionStatus + Send + 'static,
    ) -> Log<ScreenInstruction> {
        self.answers_with(rx, cache, sender, answer, |_| {})
    }

    // Service fixture-specific handshakes before publishing their requests.
    pub fn answers_with(
        &self,
        rx: Receiver<(ScreenInstruction, ErrorContext)>,
        cache: PathBuf,
        sender: &SenderWithContext<PluginInstruction>,
        answer: impl Fn(&[PermissionType]) -> PermissionStatus + Send + 'static,
        handle: impl Fn(&ScreenInstruction) + Send + 'static,
    ) -> Log<ScreenInstruction> {
        let sender = sender.clone();
        self.screen_with(rx, move |e| {
            if let ScreenInstruction::RequestPluginPermissions(_, request) = e {
                sender
                    .send_required(PluginInstruction::PermissionAnswer {
                        request_id: request.request_id,
                        status: answer(&request.permissions),
                        cache_path: Some(cache.clone()),
                    })
                    .expect("enqueue permission answer before publishing readiness");
            } else {
                handle(e);
            }
        })
    }

    pub fn grant(
        &self,
        rx: Receiver<(ScreenInstruction, ErrorContext)>,
        cache: PathBuf,
        sender: &SenderWithContext<PluginInstruction>,
        permission: PermissionType,
    ) -> Log<ScreenInstruction> {
        self.answers(rx, cache, sender, grant_if_requested(permission))
    }

    // Control and the outgoing service bus are distinct. Publish forwarded
    // traffic only after enqueue, including permission answers behind cache.
    pub fn event_proxy(
        &self,
        events: &SenderWithContext<PluginInstruction>,
        rx: Receiver<(PluginInstruction, ErrorContext)>,
        control: &SenderWithContext<PluginInstruction>,
        intercept: impl Fn(&PluginInstruction) -> bool + Send + 'static,
    ) -> Log<PluginInstruction> {
        let control = control.clone();
        let life = self.owner.life.clone();
        let (log, thread) = reader(
            self,
            "proxy",
            rx,
            |e| matches!(e, PluginInstruction::Exit),
            move |event| {
                if intercept(&event) {
                    return event;
                }
                let copy = event.clone();
                if control.send_required(event).is_err() {
                    life.error("proxy forwarding disconnected");
                }
                copy
            },
        );
        self.proxy(events, thread);
        log
    }

    pub fn server_log(
        &self,
        rx: Receiver<(ServerInstruction, ErrorContext)>,
    ) -> Log<ServerInstruction> {
        let (log, thread) = reader(
            self,
            "server",
            rx,
            |e| matches!(e, ServerInstruction::KillSession),
            |event| event.clone(),
        );
        self.observe("server", thread);
        log
    }

    pub fn pty_with(
        &self,
        rx: Receiver<(PtyInstruction, ErrorContext)>,
        mut place: impl FnMut(&mut PtyInstruction) + Send + 'static,
        mut before_publish: impl FnMut(&PtyInstruction) + Send + 'static,
    ) -> Log<PtyInstruction> {
        let (log, thread) = reader(
            self,
            "pty",
            rx,
            |e| matches!(e, PtyInstruction::Exit),
            move |mut event| {
                place(&mut event);
                let snapshot = detach_pty(event);
                before_publish(&snapshot);
                snapshot
            },
        );
        self.observe("pty", thread);
        log
    }

    pub fn pty_log(&self, rx: Receiver<(PtyInstruction, ErrorContext)>) -> Log<PtyInstruction> {
        self.pty_with(rx, |_| {}, |_| {})
    }

    pub fn jobs_log(&mut self, rx: Receiver<(BackgroundJob, ErrorContext)>) -> Log<BackgroundJob> {
        let (log, thread) = reader(
            self,
            "jobs",
            rx,
            |e| matches!(e, BackgroundJob::Exit),
            std::convert::identity,
        );
        self.jobs(&log, thread);
        log
    }

    pub fn watch_launch(&mut self, command: Cmd) {
        self.launch = teardown::Launch::Pending;
        self.witness().watch(&[command]);
    }

    pub fn key_reply(&mut self, command: Cmd, client: ClientId) -> Result<(), String> {
        let at = "Update(Key)";
        if !self.owner.until(self.deadline, |r| {
            r.checked.iter().any(|check| {
                let origin = &check.origin;
                let Some(site) = &origin.site else {
                    return false;
                };
                let registered = r.events.iter().any(|e| {
                    matches!(e,
                    Fact::Spawn(id, role, name) if *id == origin.thread
                        && role == &origin.role && name == &origin.name)
                });
                let runtime = r.events.iter().any(|e| {
                    matches!(e,
                    Fact::Runtime(id, live) if *id == origin.thread && live == site)
                });
                origin.command == command
                    && origin.at(at)
                    && origin.role.starts_with("slot:")
                    && site.actor == client
                    && site.plugin == PLUGIN
                    && site.generation.is_some()
                    && site.parent == site.generation
                    && registered
                    && runtime
            })
        }) {
            return Err(format!(
                "missing granted {command:?} {at} reply or originating slot: {:?}",
                self.owner.snapshot()
            ));
        }
        let report = self.owner.snapshot();
        let origin = report.one(command, at);
        if matches!(self.launch, teardown::Launch::Pending) {
            use yinz_plugin_protocol::{LaunchReplyModel, ReplyModel};
            let checked = report.checked.iter().find(|c| &c.origin == origin).unwrap();
            let expected = if command == Cmd::NewPane {
                ReplyModel::Unit
            } else {
                ReplyModel::Launch(LaunchReplyModel::NullableTerminal)
            };
            self.launch = teardown::Launch::Executor(origin.thread);
            if checked.model != expected || !checked.null {
                return Err(format!(
                    "expected null {expected:?} for {command:?}: {checked:?}"
                ));
            }
        }
        Ok(())
    }
}

use rv::{Event as Fact, Fault, Report};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    time::Duration,
};
const CLIENT: ClientId = ClientId::new(1);
const PLUGIN: crate::PluginId = crate::PluginId::new(0);

// The load answer gates readiness. The key answer gates a second, independent
// effect. Neither the shadow fault nor the logger supplies a guest reply.
const PROBE: &str = r#"
(yinz-declare-pane)
(define state "pending")
(define (load config)
  (define ids (yinz-command "GetPluginIds"))
  (yinz-command (hash "Subscribe" '("Key")))
  (yinz-then (yinz-wait-for-permissions '("ChangeApplicationState" "RunCommands"))
    (lambda (_)
      (when (and (= 0 (hash-ref ids "plugin_id")) (= 1 (hash-ref ids "client_id")))
        (set! state "armed")))))
(define (update event)
  (when (and (hash? event) (hash-contains? event "Key"))
    (when (json-null? (yinz-command (hash "SwitchToMode" "Tab")))
      (yinz-command (hash "SetSelectable" #f))
      (set! state "key checked")))
  #t)
(define (render rows cols) state)
"#;

fn start(sender: &SenderWithContext<PluginInstruction>, path: &std::path::Path, source: &str) {
    let file = path.join("probe.scm");
    std::fs::write(&file, source).unwrap();
    sender
        .send_required(PluginInstruction::AddClient(CLIENT))
        .unwrap();
    script_harness::load(sender, script_harness::run_plugin(&file));
}

fn key(sender: &SenderWithContext<PluginInstruction>) {
    sender
        .send_required(PluginInstruction::Update(vec![(
            Some(PLUGIN),
            Some(CLIENT),
            Event::Key(KeyWithModifier::new(BareKey::Char('a'))),
        )]))
        .unwrap();
}

fn collection(r: &Report, readers: &[&str]) {
    assert_eq!(r.finished, Some(std::thread::current().id()));
    assert!(r.disconnected);
    let plugin = r.id("plugin");
    let slot = r.id("slot:0");
    for event in &r.events {
        if let Fact::Spawn(id, _, _) = event {
            assert_eq!(r.joined(*id), Some(true), "{r:?}");
        }
    }
    for mark in ["plugin exit", "plugin cleanup"] {
        assert!(r.marked(plugin, mark));
    }
    for mark in ["shutdown", "receiver dropped", "departed"] {
        assert!(r.marked(slot, mark));
    }
    assert!(r
        .events
        .iter()
        .any(|e| matches!(e, Fact::Send(t, "shutdown", true) if *t == slot)));
    let sent = |role: &str| {
        r.events
            .iter()
            .position(|e| matches!(e, Fact::Send(t, name, true) if *t == plugin && *name == role))
            .unwrap()
    };
    let joined = |role| {
        r.events
            .iter()
            .position(|e| matches!(e, Fact::Joined(t, true, _) if *t == r.id(role)))
            .unwrap()
    };
    let disconnected = r
        .events
        .iter()
        .position(|e| matches!(e, Fact::Mark(_, "disconnected")))
        .unwrap();
    assert!(sent("plugin") < joined("plugin") && joined("plugin") < disconnected);
    for role in readers {
        let id = r.id(role);
        assert!(sent(role) < joined(role));
        assert!(
            r.marked(id, "received exit") && r.marked(id, "observer end"),
            "{r:?}"
        );
        if *role == "proxy" {
            assert!(joined("screen") < sent(role) && r.marked(id, "proxy exit"));
        }
        if *role == "jobs" {
            assert!(disconnected < sent(role) && r.has("terminal jobs Exit"));
        }
    }
}

fn finish_fault(t: Teardown, fault: Fault, cmd: Cmd, readers: &[&str]) {
    let witness = t.witness();
    let before = witness.snapshot();
    let original = before.one(cmd, "Update(Key)");
    assert_eq!(&before.first.as_ref().unwrap().origin, original);
    assert_eq!(original.site().actor, CLIENT);
    assert_eq!(original.site().plugin, PLUGIN);
    assert_eq!(original.thread, before.id("slot:0"));
    let panic = catch_unwind(AssertUnwindSafe(|| t.finish())).unwrap_err();
    let report = witness.snapshot();
    assert_eq!(report.fault(fault, panic), original);
    report.completed();
    collection(&report, readers);
}

fn mode_fault(fault: Fault, proxy: bool) {
    let dir = tempdir().unwrap();
    let (events, rx) = channels::unbounded();
    let events = SenderWithContext::new(events);
    let (sender, server, screen, mut t) = if proxy {
        owned_services(
            None,
            None,
            None,
            Default::default(),
            Some(events.clone()),
            None,
            None,
            None,
        )
    } else {
        owned_server(None, None)
    };
    let traffic = proxy.then(|| t.event_proxy(&events, rx, &sender, |_| false));
    let server = t.server_log(server);
    let screen = t.grant(
        screen,
        dir.path().join("permissions.kdl"),
        if proxy { &events } else { &sender },
        PermissionType::ChangeApplicationState,
    );
    t.witness().inject(fault, Cmd::SwitchToMode, |o| {
        o.at("Update(Key)") && o.site().plugin == PLUGIN
    });
    start(&sender, dir.path(), PROBE);
    observed!(t, screen.render("armed"));
    if let Some(traffic) = traffic {
        observed!(t, traffic.wait("forwarded permission request, grant and replay", |log| {
            // RequestPermissions caches the plugin's events before prompting.
            let request = log.iter().position(|i| matches!(i, PluginInstruction::RequestPermissions { plugin_id, client_id, .. } if *plugin_id == PLUGIN && *client_id == CLIENT))?;
            let grant = log.iter().position(|i| matches!(i, PluginInstruction::PermissionAnswer { status: PermissionStatus::Granted, .. }))?;
            let replay = log.iter().any(|i| matches!(i, PluginInstruction::ApplyCachedEvents { plugin_ids, .. } if plugin_ids.contains(&PLUGIN)));
            (request < grant && replay).then_some(())
        }));
    }
    key(&sender);
    observed!(t, server.seen("ChangeMode", 1, |i| matches!(i, ServerInstruction::ChangeMode(client, InputMode::Tab, _) if *client == CLIENT)));
    observed!(t, screen.render("key checked"));
    observed!(t, screen.seen("SetSelectable", 1, |e| matches!(e, ScreenInstruction::SetSelectable(PaneId::Plugin(id), false) if *id == PLUGIN)));
    observed!(t, t.key_reply(Cmd::SwitchToMode, CLIENT));
    let readers: &[&str] = if proxy {
        &["server", "screen", "proxy"]
    } else {
        &["server", "screen"]
    };
    finish_fault(t, fault, Cmd::SwitchToMode, readers);
    drop(events);
}

#[test]
fn legacy_logger_mismatch() {
    for fault in rv::BOTH {
        mode_fault(fault, false);
    }
}

#[test]
fn legacy_proxy_mismatch() {
    for fault in rv::BOTH {
        mode_fault(fault, true);
    }
}

#[test]
fn legacy_jobs_mismatch() {
    let source = PROBE.replace(r#"(hash "SwitchToMode" "Tab")"#,
        r#"(hash "RunCommand" (list '("/usr/bin/true") (hash) "." (hash "probe" "legacy") json-null json-null))"#);
    for fault in rv::BOTH {
        let dir = tempdir().unwrap();
        let (sender, jobs, screen, mut t) = owned_jobs(None, None);
        let jobs = t.jobs_log(jobs);
        let screen = t.grant(
            screen,
            dir.path().join("permissions.kdl"),
            &sender,
            PermissionType::RunCommands,
        );
        t.witness()
            .inject(fault, Cmd::RunCommand, |o| o.at("Update(Key)"));
        start(&sender, dir.path(), &source);
        observed!(t, screen.render("armed"));
        key(&sender);
        observed!(t, jobs.seen("RunCommand", 1, |job| matches!(job, BackgroundJob::RunCommand(p,c,exe,_,_,_,context,_,_,_) if *p == PLUGIN && *c == CLIENT && exe == "/usr/bin/true" && context.get("probe").is_some_and(|s| s=="legacy"))));
        observed!(t, screen.render("key checked"));
        observed!(t, t.key_reply(Cmd::RunCommand, CLIENT));
        finish_fault(t, fault, Cmd::RunCommand, &["screen", "jobs"]);
        assert!(matches!(jobs.lock().last(), Some(BackgroundJob::Exit)));
    }
}

#[test]
fn legacy_missing_action() {
    for (mismatch, held) in [(true, false), (true, true), (false, false)] {
        let dir = tempdir().unwrap();
        let (sender, server, screen, mut t) = owned_server(None, None);
        let mut server = t.server_log(server);
        let screen = t.grant(
            screen,
            dir.path().join("permissions.kdl"),
            &sender,
            PermissionType::ChangeApplicationState,
        );
        let w = t.witness();
        if mismatch {
            w.inject(Fault::Wire, Cmd::GetPluginIds, |o| o.at("Load"));
        } else {
            w.watch(&[Cmd::GetPluginIds]);
        }
        start(&sender, dir.path(), PROBE);
        observed!(t, screen.render("armed"));
        assert!(t.owner.until(t.deadline, |r| !r.checked.is_empty()
            && r.first.is_some() == mismatch));
        let prior = w.snapshot();
        let original = prior.one(Cmd::GetPluginIds, "Load");
        assert_eq!(original.site().actor, CLIENT);
        assert_eq!(original.site().plugin, PLUGIN);
        if held {
            let (release, gate) = channels::bounded(1);
            t.owner.expired = Some(release);
            t.owner.drain_limit = Some(Duration::from_millis(100));
            let producer = t.owner.producer();
            t.observe(
                "held",
                std::thread::spawn(move || {
                    gate.recv_timeout(Duration::from_secs(10)).unwrap();
                    drop(producer);
                }),
            );
        }
        // Withhold the key. First observe unrelated traffic, then run the
        // missing predicate on the very same short deadline with live senders.
        let end = t.deadline.min(Instant::now() + Duration::from_millis(250));
        server.deadline = end;
        let send_noise = |t: &Teardown, text: &str| {
            t.server()
                .try_send((
                    ServerInstruction::LogError(vec![text.into()], CLIENT, None),
                    yinz_runtime::errors::get_current_ctx(),
                ))
                .unwrap()
        };
        send_noise(&t, "noise");
        observed!(
            t,
            server.seen("LogError", 1, |e| matches!(
                e,
                ServerInstruction::LogError(..)
            ))
        );
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let sent = std::cell::Cell::new(false);
            let result = server.wait("1 ChangeMode", |events| {
                if !sent.replace(true) {
                    send_noise(&t, "more noise");
                }
                events
                    .iter()
                    .any(|e| matches!(e, ServerInstruction::ChangeMode(..)))
                    .then_some(())
            });
            assert!(Instant::now() >= end && Instant::now() < end + Duration::from_secs(2));
            assert!(!server.ended.load(Ordering::Acquire));

            observed!(t, result);
            key(&sender);
            t.finish();
        }))
        .unwrap_err();

        let report = w.snapshot();
        assert!(Instant::now() >= end && Instant::now() < end + Duration::from_secs(10));
        assert_eq!(report.errors.len(), 1 + usize::from(held), "{report:?}");
        assert!(
            report.errors[0].contains("action timeout waiting for 1 ChangeMode")
                && report.errors[0].contains("noise")
        );
        if held {
            assert_eq!(report.errors[1], "recorder timeout");
            assert_eq!(report.joined(report.id("held")), Some(true));
        }
        assert!(!server
            .lock()
            .iter()
            .any(|i| matches!(i, ServerInstruction::ChangeMode(..))));
        assert!(!rendered_assets(&screen.lock())
            .iter()
            .any(|(_, frame)| frame.contains("key checked")));
        assert_eq!(report.first, prior.first);
        if mismatch {
            assert_eq!(report.fault(Fault::Wire, panic), original);
        } else {
            assert!(report.first.is_none());
        }
        collection(&report, &["screen", "server"]);
    }
}

#[test]
fn legacy_pty_release() {
    use yinz_bus::{pty::ClientTabIndexOrPaneId, route::NotificationEnd};
    use yinz_types::data::NewPanePlacement;

    let (_, rx, screen, t) = owned_pty(None, None, None);
    t.screen_log(screen);
    let launch = |n| {
        let (tx, answer) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(tx);
        completion.set_exit_status(n);
        let instruction = PtyInstruction::SpawnTerminal(
            None,
            Some(format!("launch {n}")),
            NewPanePlacement::NoPreference { borderless: None },
            false,
            ClientTabIndexOrPaneId::ClientId(CLIENT),
            Some(completion),
            false,
        );
        (instruction, answer)
    };
    let (first, first_reply) = launch(1);
    let (second, second_reply) = launch(2);
    let (last, last_reply) = launch(3);
    let mut replies = [first_reply, second_reply, last_reply]
        .into_iter()
        .enumerate();
    let mut late = Some((t.pty_sender(), last));
    let log = t.pty_with(
        rx,
        |_| {},
        move |snapshot| {
            // Synchronous check immediately before publication. Even a drop
            // directly after pushing the snapshot would be too late.
            match snapshot {
                PtyInstruction::SpawnTerminal(_, name, _, _, _, Some(_), _) => {
                    let (index, mut answer) = replies.next().unwrap();
                    let n = index as i32 + 1;
                    assert_eq!(answer.try_recv().unwrap().exit_status, Some(n));
                    assert_eq!(*name, Some(format!("launch {n}")));
                },
                PtyInstruction::Exit => {
                    let (sender, last) = late.take().unwrap();
                    sender.send_required(last).unwrap();
                },
                _ => panic!("unexpected PTY snapshot: {snapshot:?}"),
            }
        },
    );
    t.pty_sender().send_required(first).unwrap();
    observed!(
        t,
        log.seen("first launch", 1, |i| matches!(
            i,
            PtyInstruction::SpawnTerminal(..)
        ))
    );
    t.pty_sender().send_required(second).unwrap();
    let witness = t.witness();
    t.finish();
    let report = witness.snapshot();
    report.clean();
    assert!(report.marked(report.id("pty"), "received exit"));
    assert!(matches!(
        log.lock().as_slice(),
        [
            PtyInstruction::SpawnTerminal(..),
            PtyInstruction::SpawnTerminal(..),
            PtyInstruction::Exit,
            PtyInstruction::SpawnTerminal(..)
        ]
    ));
}
