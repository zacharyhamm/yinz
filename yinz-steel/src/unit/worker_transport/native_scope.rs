//! One absolute uptime budget per outer libtest, including all subcases.
//! The supervisor owns the only control writer and never locks Process.
use super::*;
use native_fixture::{self as fixture, Image, Witness};
use native_wait::{self as wait, Pulses};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    path::PathBuf,
    thread::{self, JoinHandle},
};
use yinz_test_support::Watched;

const SECOND: u64 = 1_000_000_000;
pub(super) fn now() -> u64 {
    #[cfg(target_os = "linux")]
    let clock = libc::CLOCK_MONOTONIC;
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_UPTIME_RAW;
    let mut time = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::clock_gettime(clock, &mut time) }, 0);
    time.tv_sec as u64 * SECOND + time.tv_nsec as u64
}
pub(super) fn remaining(end: u64) -> Duration {
    Duration::from_nanos(end.saturating_sub(now()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Case {
    Deadline,
    Interrupt,
    Large,
    Eof,
    Unwind,
    Rescue,
    Wrong,
    Terminal,
    Live,
    Main,
    Startup(native_startup::Kind),
}
use Case::*;

#[derive(Clone)]
pub(super) struct Inputs {
    pub vars: BTreeMap<String, String>,
    pub args: Vec<String>,
    pub pin: Arc<fixture::Pin>,
    pub image: Image,
    pub origin: u64,
}

impl Inputs {
    pub fn capture() -> Self {
        let origin = now();
        let vars = env::vars_os()
            .filter_map(|(k, v)| {
                let k = k.into_string().ok()?;
                (k.starts_with("NEXTEST")
                    || k.starts_with("YINZ_STEEL_")
                    || matches!(
                        k.as_str(),
                        "YINZ_COMPILATION_WORKER"
                            | "YINZ_TEST_WORKER_GENERATION"
                            | "YINZ_TEST_CACHE_ROOT"
                    ))
                .then(|| (k, v.to_string_lossy().into_owned()))
            })
            .collect();
        let pin = Arc::new(fixture::Pin::open());
        Self {
            origin,
            vars,
            args: env::args().skip(1).collect(),
            image: pin.image,
            pin,
        }
    }
    fn get(&self, key: &str) -> &str {
        self.vars.get(key).map(String::as_str).unwrap_or("")
    }
    fn generation(&self) -> PathBuf {
        Path::new(self.get("YINZ_TEST_CACHE_ROOT")).join("worker/yinz")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Receipt,
    Runner,
    Config,
    Image,
    Isolation,
    Generation,
}

impl Refusal {
    pub fn explain(&self, input: &Inputs) -> String {
        let reason = match self {
            Self::Receipt | Self::Isolation
                if matches!(input.get("YINZ_STEEL_UNIT"), "unqualified" | "fallback")
                    && !input.get("YINZ_STEEL_REFUSAL").is_empty() =>
            {
                input.get("YINZ_STEEL_REFUSAL")
            },
            Self::Receipt if input.get("YINZ_STEEL_UNIT") == "fallback" => {
                "Cargo fallback cannot qualify this test. Install cargo-nextest 0.9.148 and retry"
            },
            Self::Receipt => {
                "Missing xtask unit receipt. Run cargo x test with cargo-nextest 0.9.148"
            },
            Self::Runner if input.get("NEXTEST_RUN_ID").is_empty() => {
                "Missing NEXTEST_RUN_ID. Check the Nextest installation and rerun through xtask"
            },
            Self::Runner => {
                "Unexpected Nextest run metadata or test arguments. Retry the exact unit selection"
            },
            Self::Config => {
                "Invalid unit.toml snapshot. Check .config/nextest.toml and rerun xtask"
            },
            Self::Image => {
                "Steel test image changed. Rebuild without concurrent builds in this worktree"
            },
            Self::Isolation => {
                "Rescue requires a single test. Select its full name with --exact in bare Cargo"
            },
            Self::Generation => {
                "Missing or mismatched worker generation. Rebuild and rerun through xtask"
            },
        };
        format!("Steel admission refused before launch. {reason}. See docs/PLUGIN_RUNNERS.md")
    }
}

const CONFIG: &[u8] = include_bytes!("../../../../.config/nextest.toml");

pub(super) fn enter(
    input: &Inputs,
    case: Case,
    name: &str,
    stop_at_channels: Option<&mut usize>,
) -> Result<(), Refusal> {
    let get = |key| input.get(key);
    let timed = input.vars.contains_key("YINZ_STEEL_TIMED_CASE");
    let exact = input.args == ["--exact", name, "--nocapture"]
        || input.args == [name, "--exact"]
        || input.args == ["--exact", name]
        || input.args == [name, "--exact", "--nocapture"];
    let bare = !input.vars.keys().any(|k| {
        k.starts_with("NEXTEST")
            || k.starts_with("YINZ_STEEL_")
            || k == "YINZ_TEST_WORKER_GENERATION"
    });
    if case == Rescue && !exact {
        return Err(Refusal::Isolation);
    }
    if input.image != input.pin.image || !input.pin.current() {
        return Err(Refusal::Image);
    }
    if let Startup(kind) = case
        && (bare || kind.name() != name)
    {
        return Err(Refusal::Receipt);
    }
    if !bare && (case != Main || timed) {
        if get("YINZ_STEEL_UNIT") != "qualified" || get("YINZ_TEST_CACHE_ROOT").is_empty() {
            return Err(Refusal::Receipt);
        }
        let run = get("NEXTEST_RUN_ID");
        let group = if case == Main {
            "@global"
        } else {
            "steel-native"
        };
        if !exact
            || run.len() != 36
            || !run.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
            || get("NEXTEST_ATTEMPT_ID") != format!("{run}:yinz-steel${name}")
            || get("NEXTEST") != "1"
            || get("NEXTEST_VERSION") != "0.9.148"
            || get("NEXTEST_PROFILE") != "unit"
            || get("NEXTEST_EXECUTION_MODE") != "process-per-test"
            || get("NEXTEST_RUN_MODE") != "test"
            || get("NEXTEST_TEST_PHASE") != "run"
            || get("NEXTEST_BINARY_ID") != "yinz-steel"
            || get("NEXTEST_TEST_GROUP") != group
            || get("NEXTEST_TEST_NAME") != name
            || get("NEXTEST_TEST_GROUP_SLOT") != if case == Main { "none" } else { "0" }
            || !get("NEXTEST_TEST_THREADS")
                .parse::<usize>()
                .is_ok_and(|threads| threads > 0)
            || get("NEXTEST_ATTEMPT") != "1"
            || get("NEXTEST_TOTAL_ATTEMPTS") != "1"
            || Path::new(get("NEXTEST_WORKSPACE_ROOT"))
                != Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
            || timed && (get("YINZ_STEEL_TIMED_CASE") != name || get("NEXTEST_TEST_THREADS") != "1")
        {
            return Err(Refusal::Runner);
        }
        let path = Path::new(get("YINZ_STEEL_CONFIG"));
        if path != Path::new(get("YINZ_TEST_CACHE_ROOT")).join("unit.toml")
            || !fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.permissions().readonly())
            || !fs::read(path).is_ok_and(|v| v == CONFIG)
        {
            return Err(Refusal::Config);
        }
        let worker = input.generation();
        if !fs::symlink_metadata(&worker).is_ok_and(|m| m.is_file())
            || ["YINZ_COMPILATION_WORKER", "YINZ_TEST_WORKER_GENERATION"]
                .iter()
                .any(|k| Path::new(get(k)) != worker)
        {
            return Err(Refusal::Generation);
        }
    }
    if let Startup(kind) = case {
        if let Some(count) = stop_at_channels {
            *count += 1;
        } else {
            native_startup::run(input, kind);
        }
    } else {
        run(input, case, name, stop_at_channels);
    }
    Ok(())
}

#[derive(Default, Debug)]
struct State {
    events: BTreeMap<&'static str, u64>,
    abort: bool,
    failed: bool,
}

#[derive(Clone)]
pub(super) struct Scope {
    origin: u64,
    state: Watched<State>,
}
impl Scope {
    fn at(&self, seconds: u64) -> u64 {
        self.origin + seconds * SECOND
    }
    pub fn mark(&self, name: &'static str, seconds: u64) {
        let mut state = self.state.lock();
        let at = now();
        assert!(
            at <= self.at(seconds) && state.events.insert(name, at - self.origin).is_none(),
            "{name} {state:?}"
        );
    }
    fn await_event(&self, name: &str, seconds: u64) {
        self.state
            .wait_until(name, remaining(self.at(seconds)), |s| {
                assert!(!s.abort && !s.failed, "aborted at {name}: {s:?}");
                s.events.contains_key(name).then_some(())
            });
        assert!(now() <= self.at(seconds), "late {name}");
    }
    fn helper(&self, body: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
        let state = self.state.clone();
        thread::spawn(move || {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(body)) {
                state.lock().failed = true;
                resume_unwind(payload);
            }
        })
    }
    fn join(&self, handle: JoinHandle<()>, end: u64) -> thread::Result<()> {
        while !handle.is_finished() {
            assert!(now() < end, "outstanding Steel helper {:?}", self.state);
            thread::yield_now();
        }
        handle.join()
    }
}

// Only armed at the tested send, never for setup, Ready or staging probes.
pub(in crate::worker::client) struct Pressure {
    scope: Scope,
    pid: i32,
    fd: i32,
    blocked: Option<(usize, i32, Instant)>,
    seen: bool,
    park: bool,
    forbid: bool,
}
impl Pressure {
    fn new(worker: &mut WorkerRuntime, scope: &Scope, case: Case) -> Self {
        assert!(worker.probe.is_none());
        Self {
            scope: scope.clone(),
            pid: worker.process_id().try_into().unwrap(),
            fd: worker.transport.pipes().0.as_raw_fd(),
            blocked: None,
            seen: false,
            park: case == Interrupt,
            forbid: false,
        }
    }
    pub(in crate::worker::client) fn write(
        &mut self,
        fd: i32,
        pending: usize,
        result: &io::Result<usize>,
    ) {
        assert!(
            !self.forbid && !self.scope.state.lock().events.contains_key("host"),
            "wrote after interruption or EOF"
        );
        if self.seen {
            return;
        }
        assert_eq!(fd, self.fd);
        self.blocked = result
            .as_ref()
            .err()
            .filter(|e| e.kind() == io::ErrorKind::WouldBlock)
            .map(|e| (pending, e.raw_os_error().unwrap(), Instant::now()));
    }
    pub(in crate::worker::client) fn poll(
        &mut self,
        fds: &[libc::pollfd; 3],
        timeout: i32,
        result: i32,
        start: Instant,
        deadline: Instant,
    ) {
        let end = Instant::now();
        let Some((pending, errno, write)) = self.blocked.take() else {
            return;
        };
        if self.seen || timeout <= 0 || result != 0 || fds.iter().any(|fd| fd.revents != 0) {
            return;
        }
        assert!(pending > 0 && errno == libc::EAGAIN);
        assert_eq!((fds[0].fd, fds[0].events), (self.fd, libc::POLLOUT));
        assert!(write <= start && start < end && end < deadline && wait::live(self.pid));
        println!("Steel PID {} pending={pending} errno={errno} poll={:?} timeout={timeout} result={result} write={write:?} start={start:?} end={end:?}", self.pid,fds.map(|f|(f.fd,f.events,f.revents)));
        self.seen = true;
        self.scope.mark("pressure", 35);
        if self.park {
            self.forbid = true;
            self.scope.await_event("reaped", 35);
            assert!(Instant::now() < deadline);
        }
    }
}

struct Owned {
    interrupt: std::sync::Weak<InterruptHandle>,
    guard: Arc<Guard>,
    ack: File,
    identity: Witness,
}

#[derive(Debug)]
struct AfterReady(u32);

fn own(
    scope: &Scope,
    case: Case,
    launch: fixture::Launch,
    send: std::sync::mpsc::Sender<Owned>,
    waiter: Option<wait::Waiter>,
) {
    let (mut runtime, ack, identity) = launch.start();
    let pid = identity.pid;
    let guard = runtime.process.1.clone().unwrap();
    scope.mark("ready", 10);
    let actual = Witness::receive(&ack, scope.at(10));
    let enroll = |child: &Child, expected| {
        guard.enroll(child, actual == expected && child.id() == identity.pid)
    };
    assert_eq!(actual, identity);
    let mut decisions = None;
    if case == Wrong {
        let mut wrong_nonce = identity;
        wrong_nonce.nonce ^= 1;
        let mut wrong_image = identity;
        wrong_image.image[0] ^= 1;
        // Mirror terminate up to the decision, without issuing either signal.
        // Check the decisions after EOF so even an erroneous grant cannot
        // unwind into termination of the still-running refused child.
        decisions = Some(runtime.process.0.inspect(|child| {
            [wrong_nonce, wrong_image].map(|expected| {
                let enrolled = enroll(child, expected);
                assert!(guard
                    .observe(Cause::Terminate, libc::WNOHANG, || child.try_wait())
                    .unwrap()
                    .is_none());
                assert!(wait::live(pid as i32));
                (enrolled, guard.permit(child))
            })
        }));
        scope.mark("refused", 10);
    } else if case == Terminal {
        // The short-cutoff child has no more receipts. Wait for pipe EOF
        // before checking its real wait status, avoiding a busy six-second loop.
        fixture::await_eof(&ack, scope.at(9));
        wait::terminal(pid as i32, 38, scope.at(9));
        assert!(!runtime.process.0.inspect(|child| enroll(child, identity)));
        scope.mark("refused", 10);
    } else {
        assert!(runtime.process.0.inspect(|child| enroll(child, identity)));
        scope.mark("enrolled", 10);
    }
    // Even the final Arc<Process> drop may lock the child. Publish only a
    // weak handle, upgraded on the interrupt helper while the caller is held.
    let interrupt = Arc::new(runtime.interruption_handle());
    send.send(Owned {
        interrupt: Arc::downgrade(&interrupt),
        guard: guard.clone(),
        ack: ack.try_clone().unwrap(),
        identity,
    })
    .unwrap();
    scope.mark("published", 10);
    match case {
        Wrong | Terminal => {
            let code = if case == Wrong { 36 } else { 38 };
            wait::terminal(pid as i32, code, scope.at(10));
            runtime.process.terminate();
            guard.verify(Cause::Terminate, Some(code));
            if case == Wrong {
                let [nonce, image] = decisions.expect("live enrollment and permit decisions");
                println!(
                    "Steel PID {pid} live (enrolled, permitted) nonce={nonce:?} image={image:?}"
                );
                assert_eq!(nonce, (false, false), "wrong nonce");
                assert_eq!(image, (false, false), "wrong image");
            }
            scope.mark("reaped", 10);
        },
        Live => {
            runtime.process.terminate();
            guard.verify(Cause::Terminate, None);
            scope.mark("reaped", 10);

            // Reject a wrong attribution of this same real wait. Both cached
            // cleanup calls must complete while the original panic unwinds.
            drop(interrupt);
            let process = Arc::downgrade(&runtime.process);
            let failure = catch_unwind(AssertUnwindSafe(|| {
                let _runtime = runtime;
                guard.verify(Cause::Drop, None);
            }))
            .unwrap_err();
            assert_eq!(
                failure.downcast_ref::<String>().map(String::as_str),
                Some("Steel wait expected Drop, observed Terminate")
            );
            assert!(process.upgrade().is_none());
            assert_eq!(guard.cleanup(Cause::Terminate).2, 2);
            scope.mark("rejection_unwound", 10);
            return;
        },
        Unwind => {
            let payload = catch_unwind(AssertUnwindSafe(move || {
                let _runtime = runtime;
                std::panic::panic_any(AfterReady(pid));
            }))
            .unwrap_err();
            guard.verify(Cause::Drop, None);
            scope.mark("reaped", 35);
            assert_eq!(payload.downcast_ref::<AfterReady>().unwrap().0, pid);
            scope.mark("unwind", 35);
            return;
        },
        Rescue => {
            waiter.unwrap().run(&guard, || {
                scope.mark("waiting", 35);
                runtime.interruption_handle().interrupt();
                guard.verify(Cause::Terminate, Some(37));
                scope.mark("reaped", 45);
            });
        },
        Large => {
            runtime
                .eval("(define (echo value) value)")
                .unwrap()
                .result
                .unwrap();
            assert_eq!(
                Witness::receive(&ack, scope.at(35)),
                Witness {
                    sequence: 2,
                    ..identity
                }
            );
            runtime.pressure = Some(Pressure::new(&mut runtime, scope, case));
            round_trip(&mut runtime, scope);
            assert!(runtime.pressure.take().unwrap().seen);
            runtime.process.terminate();
            guard.verify(Cause::Terminate, None);
            scope.mark("reaped", 45);
        },
        Eof => {
            runtime.host = Box::new({
                let scope = scope.clone();
                move |_, _, value| {
                    assert_eq!(value, json!("await-531"));
                    scope.mark("host", 35);
                    scope.await_event("release", 45);
                    Ok(Value::Null)
                }
            });
            runtime.pressure = Some(Pressure::new(&mut runtime, scope, case));
            let error = runtime.eval("(yinz-command \"await-531\")").err().unwrap();
            check_exit(&runtime, 36 << 8, error);
            scope.mark("exit_error", 48);
        },
        Interrupt | Deadline => {
            let frame = STEEL_CODEC
                .encode_json(&Request::Call(
                    Load {
                        configuration: json!("x".repeat(8 * 1024 * 1024)),
                        initial_render: false,
                    }
                    .into(),
                ))
                .unwrap();
            let mut sent = 0;
            loop {
                assert!(now() < scope.at(12) && sent < frame.len());
                match runtime.transport.pipes().0.write(&frame[sent..]) {
                    Ok(n) => {
                        assert!(n > 0);
                        sent += n;
                    },
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("fill worker input: {e}"),
                }
            }
            assert!(sent > 0);
            runtime.pressure = Some(Pressure::new(&mut runtime, scope, case));
            let deadline = Instant::now()
                + Duration::from_secs(if case == Deadline { 2 } else { 20 })
                    .min(remaining(scope.at(35)));
            let (x, mut io) = runtime.split();
            let error = x.resume(&mut io, &frame, sent, deadline).unwrap_err();
            assert!(runtime.pressure.take().unwrap().seen);
            if case == Deadline {
                assert!(Instant::now() >= deadline);
                assert_eq!(
                    error.to_string(),
                    "Steel worker exceeded 30 second deadline"
                );
                guard.verify(Cause::Deadline, None);
                scope.mark("reaped", 35);
            } else {
                assert!(Instant::now() < deadline);
                check_exit(&runtime, libc::SIGKILL, error);
            }
            scope.mark("result", 35);
        },
        Main | Startup(_) => unreachable!(),
    }
    drop(runtime);
}

fn check_exit(runtime: &WorkerRuntime, raw: i32, error: anyhow::Error) {
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(runtime.diagnostic(), "");
    assert_eq!(
        error.to_string(),
        format!(
            "Steel worker exited with {}: ",
            std::process::ExitStatus::from_raw(raw)
        )
    );
}

fn supervise(input: &Inputs, case: Case, stop_at_channels: Option<&mut usize>) -> Option<Value> {
    let cutoff = input.origin
        + SECOND
            * match case {
                Wrong => 3,
                Terminal => 6,
                Live => 10,
                _ => 40,
            };
    let (mut control, launch) =
        fixture::channels(input.image, cutoff, case == Large, stop_at_channels)?;
    let scope = Scope {
        origin: input.origin,
        state: Watched::default(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let pulses = (case == Rescue).then(Pulses::install);
    let waiter = pulses.as_ref().map(Pulses::waiter);
    let owner = scope.helper({
        let scope = scope.clone();
        move || own(&scope, case, launch, tx, waiter)
    });
    let mut helper = None;
    let mut owned = None;
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        scope.await_event("ready", 10);
        control.challenge(scope.at(10));
        scope.await_event("published", 10);
        let worker = owned.insert(rx.try_recv().unwrap());
        let pid = worker.identity.pid as i32;
        let work = scope.at(35);
        match case {
            Wrong => {
                control.writer.take();
            },
            Terminal | Live | Unwind | Deadline => {},
            Rescue => {
                scope.await_event("waiting", 35);
                pulses
                    .as_ref()
                    .unwrap()
                    .prove_pending(&worker.guard, work.min(now() + 3 * SECOND));
                scope.mark("retry", 35);
                scope.mark("rescue", 35);
                control.send(fixture::RESCUE, work);
                assert_eq!(
                    Witness::receive(&worker.ack, work),
                    Witness {
                        phase: fixture::RESCUE.into(),
                        ..worker.identity
                    }
                );
                scope.mark("ack", 35);
            },
            Large => {
                control.send(fixture::READ, work);
                scope.await_event("pressure", 35);
                control.send(fixture::NEXT, work);
            },
            Eof | Interrupt => {
                if case == Eof {
                    scope.mark("opened", 35);
                    control.send(fixture::READ, work);
                    assert_eq!(
                        Witness::receive(&worker.ack, work),
                        Witness {
                            phase: fixture::PENDING,
                            ..worker.identity
                        }
                    );
                    scope.mark("pending", 35);
                    scope.await_event("host", 35);
                    assert!(!owner.is_finished() && wait::live(pid));
                    scope.mark("close", 35);
                    control.writer.take();
                    wait::terminal(pid, 36, cutoff);
                    scope.mark("terminal", 40);
                } else {
                    scope.await_event("pressure", 35);
                    assert!(!owner.is_finished() && wait::live(pid));
                }
                let interrupt = worker.interrupt.clone();
                let guard = worker.guard.clone();
                helper = Some(scope.helper({
                    let scope = scope.clone();
                    move || {
                        interrupt
                            .upgrade()
                            .expect("active WorkerRuntime")
                            .interrupt();
                        guard.verify(Cause::Terminate, (case == Eof).then_some(36));
                        scope.mark("reaped", if case == Eof { 45 } else { 35 });
                    }
                }));
                if case == Eof {
                    scope.await_event("reaped", 45);
                    assert!(!owner.is_finished());
                    scope.mark("release", 45);
                }
            },
            Main | Startup(_) => unreachable!(),
        }
        scope.await_event(
            "reaped",
            if matches!(case, Wrong | Live | Terminal) {
                10
            } else {
                45
            },
        );
    }));
    if outcome.is_err() {
        control.writer.take();
        scope.state.lock().abort = true;
    }
    let end = scope.at(if matches!(case, Wrong | Live | Terminal) {
        10
    } else {
        48
    });
    let assistance = helper.map(|h| scope.join(h, end));
    let result = scope.join(owner, end);
    if let Some(pulses) = pulses {
        pulses.restore();
    }
    if let Some(Err(payload)) = assistance {
        resume_unwind(payload);
    }
    if let Err(payload) = result {
        resume_unwind(payload);
    }
    if let Err(payload) = outcome {
        resume_unwind(payload);
    }
    let Owned {
        identity, guard, ..
    } = owned.unwrap();
    guard.clean();
    scope.mark(
        "joined",
        if matches!(case, Wrong | Live | Terminal) {
            10
        } else {
            48
        },
    );
    let wait = match case {
        Eof | Wrong => "WNOHANG:36",
        Terminal => "WNOHANG:38",
        Rescue => "wait:37",
        _ => "wait:SIGKILL",
    };
    Some(
        json!({"pid":identity.pid,"wait":wait,"owner":"Process","helpers":"joined","echild":true,
        "phases":scope.state.lock().events}),
    )
}

fn run(input: &Inputs, case: Case, name: &str, stop_at_channels: Option<&mut usize>) {
    let rows = match case {
        Wrong => [Wrong, Terminal, Live]
            .map(|c| supervise(input, c, None).unwrap())
            .to_vec(),
        Main => {
            let scope = Scope {
                origin: input.origin,
                state: Watched::default(),
            };
            let mut runtime = worker();
            scope.mark("ready", 10);
            let pid = runtime.process_id();
            let _root = initialize_with(
                &mut runtime,
                r#"(define (echo value) value)
                (set! yinz-pane-declared? (lambda (cfg) (echo (hash-ref cfg "text"))))
                (define (update event)
                  (display (utf8-length (yinz-command "large reply"))) #f)"#,
            );
            round_trip(&mut runtime, &scope);
            drop(runtime);
            reaped(pid);
            scope.mark("cleanup", 48);
            vec![
                json!({"pid":pid,"generation":input.generation(),"phases":scope.state.lock().events}),
            ]
        },
        _ => match supervise(input, case, stop_at_channels) {
            Some(row) => vec![row],
            None => return,
        },
    };
    let elapsed = now() - input.origin;
    assert!(elapsed <= 54 * SECOND);
    if input.vars.contains_key("YINZ_STEEL_TIMED_CASE") {
        println!(
            "STEEL531 {}",
            json!({
                "case":name,"run":input.get("NEXTEST_RUN_ID"),"config":input.get("YINZ_STEEL_CONFIG"),
                "image":input.image,"group":input.get("NEXTEST_TEST_GROUP"),"rows":rows,"ns":elapsed,
            })
        );
    }
    assert!(now() - input.origin <= 54 * SECOND, "late Steel report");
}
