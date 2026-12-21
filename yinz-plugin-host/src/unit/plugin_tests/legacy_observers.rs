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

use rv::Event as Fact;
const PLUGIN: crate::PluginId = crate::PluginId::new(0);
