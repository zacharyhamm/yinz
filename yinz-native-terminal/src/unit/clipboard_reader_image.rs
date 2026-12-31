use super::*;
#[cfg(target_os = "macos")]
use std::fs;

// Helpers re-executed through the real builder. libtest runs them only by exact
// name, and their names never match the selected suites.
const FAKE: &str = "input::clipboard_helper::tests::clipboard_reader_stub_fake";
const BLOCK: &str = "input::clipboard_helper::tests::clipboard_reader_stub_block";
const STALLED_OWNER: &str = "input::clipboard_helper::tests::clipboard_reader_stub_stalled_owner";
#[cfg(target_os = "linux")]
const RUN: &str = "input::clipboard_helper::tests::clipboard_reader_stub_run";
#[cfg(target_os = "linux")]
const REPORT: &str = "input::clipboard_helper::tests::clipboard_reader_stub_report";
#[cfg(target_os = "linux")]
const INTERMEDIATE: &str = "input::clipboard_helper::tests::clipboard_reader_stub_intermediate";
/// Selects the fake reader's reply mutation.
const MUTATION: &str = "YINZ_TEST_CLIPBOARD_MUTATION";

/// The arguments after the reader flag, exactly as the real builder produced them.
fn stub_args() -> ReaderArgs {
    let args: Vec<OsString> = std::env::args_os().collect();
    let flag = args
        .iter()
        .position(|arg| arg == ARG)
        .expect("reader flag in helper arguments");
    assert_eq!(
        args[flag - 1],
        "--",
        "reader flag must follow libtest's filters"
    );
    parse_reader_args(&args[flag + 1..]).unwrap()
}

/// The private channel. Helpers report only here: stdout and stderr are null and
/// RLIMIT_FSIZE makes regular-file writes fatal.
fn stub_channel() -> UnixStream {
    UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap())
}

fn block_forever() -> ! {
    loop {
        std::thread::park();
    }
}

fn reader_env(key: &str) -> String {
    std::env::var(key).unwrap_or_default()
}

/// A programmable reader. It decodes the real request with the real `receive` and
/// answers with the real reply types, after at most one mutation from MUTATION.
/// Its text echoes the bound displays, the requested seat and the budget.
#[test]
#[ignore = "clipboard reader re-exec helper"]
fn clipboard_reader_stub_fake() {
    let args = stub_args();
    assert_eq!(args.protocol, Protocol::Correlated);
    let displays = format!(
        "{}|{}",
        reader_env("DISPLAY"),
        reader_env("WAYLAND_DISPLAY")
    );
    let mutation = reader_env(MUTATION);
    if mutation == "stall" || displays.contains(&format!("stall-{}", args.mode.as_arg())) {
        block_forever();
    }
    let mut stream = stub_channel();
    let deadline = Instant::now() + Duration::from_secs(30);
    let request: ReaderRequest = receive(&mut stream, deadline).unwrap();
    let text = match mutation.as_str() {
        "oversized" => "x".repeat(MAX_RESUME_BYTES + 1),
        _ => format!(
            "display={};wayland={};seat={};budget={}",
            reader_env("DISPLAY"),
            reader_env("WAYLAND_DISPLAY"),
            request
                .seat
                .as_ref()
                .map(|seat| format!("{}:{}", seat.global, seat.name))
                .unwrap_or_default(),
            request.budget_ms
        ),
    };
    let body = match args.mode {
        Mode::WaylandSeat => Body::Seat(Some(WaylandSeat {
            global: 7,
            name: format!("budget-{}", request.budget_ms),
        })),
        _ => Body::Text(ClipboardText::Text(text.clone())),
    };
    let mut reply = ReaderReply {
        version: PROTOCOL,
        nonce: request.nonce,
        mode: args.mode,
        desktop: request.desktop,
        image: request.image,
        body,
    };
    match mutation.as_str() {
        "legacy" => return send(&mut stream, &ClipboardText::Text(text), deadline).unwrap(),
        "silent" => return,
        "header" => {
            let header = (MESSAGE_LIMIT as u32 + 1).to_be_bytes();
            return write_all(&mut stream, &header, deadline).unwrap();
        },
        "truncated" => {
            let payload = serde_json::to_vec(&reply).unwrap();
            let header = (payload.len() as u32).to_be_bytes();
            write_all(&mut stream, &header, deadline).unwrap();
            return write_all(&mut stream, &payload[..payload.len() - 1], deadline).unwrap();
        },
        "version" => reply.version = PROTOCOL + 1,
        "nonce" => reply.nonce = uuid::Uuid::new_v4(),
        "mode" => {
            reply.mode = if args.mode == Mode::Primary {
                Mode::Regular
            } else {
                Mode::Primary
            }
        },
        "desktop" => reply.desktop = Desktop::X11(b":99".to_vec()),
        "image" => reply.image = Some(ImageId { dev: 1, ino: 2 }),
        _ => {},
    }
    if mutation == "early-exit" {
        std::process::exit(3);
    }
    send(&mut stream, &reply, deadline).unwrap();
    if mutation == "exit" {
        std::process::exit(3);
    }
}

/// An owner that accepts the read and never delivers data, so the read returns at
/// the reader's own deadline, as the X11 conversion loop and the Wayland pipe read do.
struct StalledOwner;

impl ReaderHost for StalledOwner {
    fn desktop(&self) -> Desktop {
        Desktop::X11(b":4".to_vec())
    }

    fn verify_image(&self, requested: Option<ImageId>) -> Result<Option<ImageId>, ()> {
        Ok(requested)
    }

    fn supports(&self, _: Mode) -> bool {
        true
    }

    fn receives_seat(&self) -> bool {
        false
    }

    fn read(&self, _: Mode, _: Option<&WaylandSeat>, deadline: Instant) -> Body {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        Body::Text(ClipboardText::Indeterminate)
    }
}

/// The real `serve` with the real budget, over a stalled owner. It exits 1 on
/// failure, as the reader entry does.
#[test]
#[ignore = "clipboard reader re-exec helper"]
fn clipboard_reader_stub_stalled_owner() {
    let args = stub_args();
    let mut stream = stub_channel();
    let deadline = Instant::now() + reader_budget(args.protocol);
    let served = serve(&mut stream, args, &StalledOwner, deadline, &mut |_| {});
    std::process::exit(if served.is_ok() { 0 } else { 1 });
}

/// A reader that never reads its request, leaving its own timer as the only clock.
#[test]
#[ignore = "clipboard reader re-exec helper"]
fn clipboard_reader_stub_block() {
    stub_args();
    block_forever();
}

/// The real reader entry, run as a libtest helper.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "clipboard reader re-exec helper"]
fn clipboard_reader_stub_run() {
    run(stub_args()).unwrap();
}

/// Longer than any test may run, so load cannot end it. Tests of an expiry set their own.
const REQUEST_BUDGET: Duration = Duration::from_secs(300);

fn request(mode: Mode) -> ReaderRequest {
    ReaderRequest {
        version: PROTOCOL,
        nonce: uuid::Uuid::new_v4(),
        mode,
        desktop: Desktop::X11(b":4".to_vec()),
        seat: None,
        image: Some(ImageId { dev: 1, ino: 2 }),
        budget_ms: REQUEST_BUDGET.as_millis() as u64,
    }
}

fn reply_to(request: &ReaderRequest, body: Body) -> ReaderReply {
    ReaderReply {
        version: request.version,
        nonce: request.nonce,
        mode: request.mode,
        desktop: request.desktop.clone(),
        image: request.image,
        body,
    }
}

fn text(value: &str) -> Body {
    Body::Text(ClipboardText::Text(value.into()))
}

fn is_text(result: Result<Body, Rejection>, expected: &str) -> bool {
    matches!(result, Ok(Body::Text(ClipboardText::Text(text))) if text == expected)
}

#[test]
fn native_capture_reader_validation_names_each_rejection() {
    let request = request(Mode::Regular);
    let encode = |reply: &ReaderReply| serde_json::to_vec(reply).unwrap();
    // Positive control: the unmodified pair is accepted.
    let valid = encode(&reply_to(&request, text("valid")));
    assert!(is_text(validate_reply(&request, &valid), "valid"));
    assert!(is_text(
        validate_reply(&request, &encode(&reply_to(&request, text("")))),
        ""
    ));
    // Each negative case changes one field of the same pair.
    type Mutation = fn(&mut ReaderReply);
    let cases: [(Mutation, Rejection); 7] = [
        (|reply| reply.version = PROTOCOL + 1, Rejection::Version),
        (|reply| reply.nonce = uuid::Uuid::new_v4(), Rejection::Nonce),
        (|reply| reply.mode = Mode::Primary, Rejection::Mode),
        (
            |reply| reply.desktop = Desktop::Wayland(b"/run/user/1/wayland-0".to_vec()),
            Rejection::Desktop,
        ),
        (
            |reply| reply.image = Some(ImageId { dev: 1, ino: 3 }),
            Rejection::Image,
        ),
        (|reply| reply.image = None, Rejection::Image),
        (|reply| reply.body = Body::Seat(None), Rejection::Frame),
    ];
    for (mutate, expected) in cases {
        let mut reply = reply_to(&request, text("valid"));
        mutate(&mut reply);
        assert_eq!(
            validate_reply(&request, &encode(&reply)).err(),
            Some(expected)
        );
    }
    // Bare replies from the shipped entry are recognized as unversioned.
    for legacy in [
        serde_json::to_vec(&ClipboardText::Text("valid".into())).unwrap(),
        serde_json::to_vec(&ClipboardText::Indeterminate).unwrap(),
        serde_json::to_vec(&Some(WaylandSeat {
            global: 7,
            name: "A".into(),
        }))
        .unwrap(),
        b"null".to_vec(),
    ] {
        assert_eq!(
            validate_reply(&request, &legacy).err(),
            Some(Rejection::Unversioned)
        );
    }
    assert_eq!(
        validate_reply(&request, &valid[..valid.len() - 1]).err(),
        Some(Rejection::Frame)
    );
    let mut extended: serde_json::Value = serde_json::from_slice(&valid).unwrap();
    extended["extra"] = true.into();
    assert_eq!(
        validate_reply(&request, &serde_json::to_vec(&extended).unwrap()).err(),
        Some(Rejection::Frame)
    );
    extended["version"] = (PROTOCOL + 1).into();
    assert_eq!(
        validate_reply(&request, &serde_json::to_vec(&extended).unwrap()).err(),
        Some(Rejection::Version)
    );
    let oversized = encode(&reply_to(&request, text(&"x".repeat(MAX_RESUME_BYTES + 1))));
    assert!(matches!(
        validate_reply(&request, &oversized),
        Ok(Body::Text(ClipboardText::TooLarge))
    ));
    let seat = request_for_seat();
    let probe = reply_to(
        &seat,
        Body::Seat(Some(WaylandSeat {
            global: 7,
            name: "A".into(),
        })),
    );
    assert!(matches!(
        validate_reply(&seat, &encode(&probe)),
        Ok(Body::Seat(Some(WaylandSeat { global: 7, .. })))
    ));
}

fn request_for_seat() -> ReaderRequest {
    ReaderRequest {
        image: None,
        desktop: Desktop::Wayland(b"/run/user/1/wayland-0".to_vec()),
        ..request(Mode::WaylandSeat)
    }
}

fn fake_reply(mutation: &str) -> Result<Body, Rejection> {
    let program = ReaderProgram::libtest_helper(FAKE);
    request_reply(
        |budget| {
            let mut command = command(&program, Mode::Regular, budget);
            command.env(MUTATION, mutation);
            Some(command)
        },
        Mode::Regular,
        &Desktop::X11(b":4".to_vec()),
        None,
        None,
        Instant::now() + Duration::from_secs(20),
    )
}

#[test]
fn native_capture_reader_protocol_rejects_each_mismatch_end_to_end() {
    // Positive control through the same builder, channel and validation.
    let accepted = fake_reply("none");
    assert!(
        matches!(&accepted, Ok(Body::Text(ClipboardText::Text(text))) if text.starts_with("display=")),
        "{:?}",
        accepted.err()
    );
    for (mutation, expected) in [
        ("legacy", Rejection::Unversioned),
        ("version", Rejection::Version),
        ("nonce", Rejection::Nonce),
        ("mode", Rejection::Mode),
        ("desktop", Rejection::Desktop),
        ("image", Rejection::Image),
        ("exit", Rejection::Exit),
        ("early-exit", Rejection::Exit),
        ("header", Rejection::Frame),
        ("truncated", Rejection::Frame),
        ("silent", Rejection::Frame),
    ] {
        assert_eq!(fake_reply(mutation).err(), Some(expected), "{mutation}");
    }
    let Ok(Body::Text(oversized)) = fake_reply("oversized") else {
        panic!("oversized reply was not decoded");
    };
    assert!(matches!(oversized, ClipboardText::TooLarge));
    let mut state = ClipboardState::unavailable();
    state.regular = ClipboardText::Text("previous".into());
    #[cfg(target_os = "linux")]
    ClipboardRead::Regular(oversized).apply(&mut state);
    #[cfg(not(target_os = "linux"))]
    super::super::clipboard::ClipboardRead::Complete(ClipboardState {
        memory: false,
        regular: oversized,
        primary: ClipboardText::Unsupported,
    })
    .apply(&mut state);
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
}

#[test]
fn native_capture_reader_failing_past_its_budget_is_a_deadline() {
    // The reader's read returns at its own budget, which ends before `until`. Its
    // reply then misses that budget, and it exits with an error before `until`.
    let program = ReaderProgram::libtest_helper(STALLED_OWNER);
    let until = Instant::now() + Duration::from_secs(1);
    let result = request_reply(
        |budget| Some(command(&program, Mode::Regular, budget)),
        Mode::Regular,
        &Desktop::X11(b":4".to_vec()),
        None,
        None,
        until,
    );
    assert_eq!(result.err(), Some(Rejection::Deadline));
    // Generous: the bound is the deadline plus the reap margin.
    assert!(Instant::now() < until + REAP_MARGIN + Duration::from_secs(1));
}

/// Answers every read with a fixed text, so a refused request is distinguishable.
struct Scripted;

impl ReaderHost for Scripted {
    fn desktop(&self) -> Desktop {
        Desktop::X11(b":4".to_vec())
    }

    fn verify_image(&self, requested: Option<ImageId>) -> Result<Option<ImageId>, ()> {
        requested.map_or(Ok(None), |_| Err(()))
    }

    fn supports(&self, _: Mode) -> bool {
        true
    }

    fn receives_seat(&self) -> bool {
        false
    }

    fn read(&self, _: Mode, _: Option<&WaylandSeat>, _: Instant) -> Body {
        text("served")
    }
}

/// Serve one request in process over a socket pair.
fn serve_once(
    args: ReaderArgs,
    host: &dyn ReaderHost,
    request: Option<&ReaderRequest>,
) -> (Vec<u8>, Vec<Instant>) {
    let (mut parent, mut child) = UnixStream::pair().unwrap();
    // The reader has to replace this with the request's shorter budget.
    let deadline = Instant::now() + 2 * REQUEST_BUDGET;
    if let Some(request) = request {
        send(&mut parent, request, deadline).unwrap();
    }
    let mut rearmed = Vec::new();
    serve(&mut child, args, host, deadline, &mut |until| {
        rearmed.push(until)
    })
    .unwrap();
    // A missing reply ends the read at once.
    drop(child);
    (read_frame(&mut parent, deadline).unwrap(), rearmed)
}

#[test]
fn native_capture_reader_serves_legacy_and_correlated_requests() {
    let legacy = ReaderArgs {
        mode: Mode::Regular,
        protocol: Protocol::Legacy,
    };
    let correlated = ReaderArgs {
        protocol: Protocol::Correlated,
        ..legacy
    };
    // The shipped entry keeps its bare reply.
    #[cfg(target_os = "linux")]
    {
        let unknown = DesktopHost {
            source: Source::Unknown,
        };
        let (frame, _) = serve_once(legacy, &unknown, None);
        assert_eq!(frame, br#""indeterminate""#);
        let request = ReaderRequest {
            desktop: Desktop::Unknown,
            image: None,
            ..request(Mode::Regular)
        };
        let (frame, _) = serve_once(correlated, &unknown, Some(&request));
        assert!(matches!(
            validate_reply(&request, &frame),
            Ok(Body::Text(ClipboardText::Indeterminate))
        ));
    }
    let (frame, _) = serve_once(legacy, &Scripted, None);
    assert_eq!(frame, br#"{"text":"served"}"#);

    let matched = ReaderRequest {
        image: None,
        ..request(Mode::Regular)
    };
    let started = Instant::now();
    let (frame, rearmed) = serve_once(correlated, &Scripted, Some(&matched));
    assert!(is_text(validate_reply(&matched, &frame), "served"));
    let reply: serde_json::Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(reply["nonce"], matched.nonce.to_string());
    assert_eq!(reply["version"], PROTOCOL);
    // The reader adopts the request's budget.
    assert_eq!(rearmed.len(), 1);
    assert!(rearmed[0] >= started + REQUEST_BUDGET);
    assert!(rearmed[0] <= Instant::now() + REQUEST_BUDGET);

    let refused = |request: ReaderRequest, expected: Rejection| {
        let (frame, _) = serve_once(correlated, &Scripted, Some(&request));
        let reply: ReaderReply = serde_json::from_slice(&frame).unwrap();
        assert!(matches!(
            reply.body,
            Body::Text(ClipboardText::Indeterminate)
        ));
        assert_eq!(validate_reply(&request, &frame).err(), Some(expected));
    };
    refused(
        ReaderRequest {
            image: None,
            ..request(Mode::Primary)
        },
        Rejection::Mode,
    );
    refused(
        ReaderRequest {
            image: None,
            desktop: Desktop::X11(b":5".to_vec()),
            ..request(Mode::Regular)
        },
        Rejection::Desktop,
    );
    refused(request(Mode::Regular), Rejection::Image);
}

#[test]
fn native_capture_reader_reports_exec_failure() {
    let program = ReaderProgram::new("/nonexistent/yinz-clipboard-reader");
    let error = command(&program, Mode::Regular, Duration::from_secs(1))
        .stdin(Stdio::null())
        .spawn()
        .unwrap_err();
    // std reported the exec error through its preserved close-on-exec pipe.
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        request_reply(
            |budget| Some(command(&program, Mode::Regular, budget)),
            Mode::Regular,
            &Desktop::Unknown,
            None,
            None,
            Instant::now() + Duration::from_secs(2),
        )
        .err(),
        Some(Rejection::Exit)
    );
}

/// Poll on a helper thread until `observe` yields, waiting through `Watched::wait_until`.
fn wait_on<T: Clone + Send + 'static>(
    what: &str,
    timeout: Duration,
    mut observe: impl FnMut() -> Option<T> + Send + 'static,
) -> T {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let found = yinz_test_support::Watched::new(None);
    let stop = Arc::new(AtomicBool::new(false));
    let poller = {
        let (found, stop) = (found.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Some(value) = observe() {
                    *found.lock() = Some(value);
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    let value = found.wait_until(what, timeout, Option::clone);
    stop.store(true, Ordering::Relaxed);
    poller.join().unwrap();
    value
}

/// Wait for a process this test reaps but did not spawn, returning its raw status.
#[cfg(target_os = "linux")]
fn wait_for_orphan(pid: libc::pid_t, timeout: Duration) -> libc::c_int {
    wait_on("the orphaned reader to exit", timeout, move || {
        let mut raw = 0;
        // SAFETY: waitpid writes one status through a valid pointer.
        (unsafe { libc::waitpid(pid, &mut raw, libc::WNOHANG) } == pid).then_some(raw)
    })
}

#[test]
fn native_capture_reader_timer_ends_a_reader_whose_parent_masked_the_alarm() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let budget = Duration::from_millis(500);
    // This isolated copy ignores SIGALRM, and the spawning thread also blocks it.
    // SAFETY: only this re-executed test process changes the disposition.
    unsafe { libc::signal(libc::SIGALRM, libc::SIG_IGN) };
    let (status, elapsed) = std::thread::spawn(move || {
        // SAFETY: pthread_sigmask changes only this thread's mask.
        unsafe {
            let mut alarm = std::mem::zeroed::<libc::sigset_t>();
            libc::sigemptyset(&mut alarm);
            libc::sigaddset(&mut alarm, libc::SIGALRM);
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, &alarm, std::ptr::null_mut()),
                0
            );
        }
        let (_parent, peer) = UnixStream::pair().unwrap();
        let started = Instant::now();
        // No reader_reply: the parent never kills this reader.
        let mut child = command(&ReaderProgram::libtest_helper(BLOCK), Mode::Regular, budget)
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .spawn()
            .unwrap();
        // Block the spawning thread, which the parent-death signal follows.
        let status = wait_on("the reader timer", Duration::from_secs(20), move || {
            child.try_wait().unwrap()
        });
        (status, started.elapsed())
    })
    .join()
    .unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(
        status.signal(),
        Some(libc::SIGALRM),
        "reader status {status:?}"
    );
    assert!(elapsed >= budget + TIMER_GRACE, "{elapsed:?}");
}

/// Record what the reader inherited before it opens any descriptor of its own.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "clipboard reader re-exec helper"]
fn clipboard_reader_stub_report() {
    stub_args();
    // SAFETY: these calls take no pointers or write into local values.
    let (pid, pgid, ppid, alarm_default, alarm_blocked) = unsafe {
        let mut action = std::mem::zeroed::<libc::sigaction>();
        libc::sigaction(libc::SIGALRM, std::ptr::null(), &mut action);
        let mut mask = std::mem::zeroed::<libc::sigset_t>();
        libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut mask);
        (
            libc::getpid(),
            libc::getpgrp(),
            libc::getppid(),
            action.sa_sigaction == libc::SIG_DFL,
            libc::sigismember(&mask, libc::SIGALRM) == 1,
        )
    };
    let limits = std::fs::read_to_string("/proc/self/limits").unwrap();
    let listing = format!("/proc/{pid}/fd");
    let mut fds: Vec<i32> = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.unwrap();
            // Skip the descriptor that lists the directory.
            let target = std::fs::read_link(entry.path()).ok()?;
            (target != std::path::Path::new(&listing))
                .then(|| entry.file_name().to_str().unwrap().parse().unwrap())
        })
        .collect();
    fds.sort_unstable();
    let report = serde_json::json!({
        "pid": pid, "pgid": pgid, "ppid": ppid, "limits": limits, "fds": fds,
        "alarm_default": alarm_default, "alarm_blocked": alarm_blocked,
    });
    send(
        &mut stub_channel(),
        &report,
        Instant::now() + Duration::from_secs(10),
    )
    .unwrap();
    block_forever();
}

/// Spawn the reporting reader through the real builder, forward its report, then
/// block on the spawning thread until the test kills this process.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "clipboard reader re-exec helper"]
fn clipboard_reader_stub_intermediate() {
    let (mut stream, peer) = UnixStream::pair().unwrap();
    // The 60s budget puts the reader's timer and CPU limit far beyond the test.
    let child = command(
        &ReaderProgram::libtest_helper(REPORT),
        Mode::Regular,
        Duration::from_secs(60),
    )
    .stdin(Stdio::from(OwnedFd::from(peer)))
    .spawn()
    .unwrap();
    let report: serde_json::Value =
        receive(&mut stream, Instant::now() + Duration::from_secs(30)).unwrap();
    println!("{report}");
    std::io::stdout().flush().unwrap();
    hold(child);
}

/// Keep the spawning thread, and so the reader's parent-death signal, alive until
/// the test kills this process.
#[cfg(target_os = "linux")]
fn hold(_reader: Child) -> ! {
    block_forever();
}

#[cfg(target_os = "linux")]
#[test]
fn native_capture_reader_is_supervised_before_exec() {
    use std::io::BufRead;
    // Orphans of the killed intermediate reparent to this test process.
    // SAFETY: prctl takes plain integers.
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0);
    let mut intermediate = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", INTERMEDIATE, "--include-ignored", "--nocapture"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = intermediate.stdout.take().unwrap();
    let (found, report) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line.starts_with('{') {
                let _ = found.send(line);
                break;
            }
        }
    });
    let report = report.recv_timeout(Duration::from_secs(30));
    if report.is_err() {
        let _ = intermediate.kill();
        let _ = intermediate.wait();
    }
    let report: serde_json::Value = serde_json::from_str(&report.unwrap()).unwrap();
    let reader = report["pid"].as_i64().unwrap() as libc::pid_t;
    assert_eq!(report["pgid"], report["pid"], "reader leads its own group");
    assert_eq!(report["ppid"], intermediate.id());
    assert_eq!(report["fds"], serde_json::json!([0, 1, 2]));
    assert_eq!(report["alarm_default"], true);
    assert_eq!(report["alarm_blocked"], false);
    let limits = report["limits"].as_str().unwrap();
    for (name, value) in [
        ("Max address space", "268435456"),
        ("Max cpu time", "61"),
        ("Max open files", "64"),
        ("Max file size", "0"),
        ("Max core file size", "0"),
    ] {
        let line = limits
            .lines()
            .find(|line| line.starts_with(name))
            .unwrap_or_else(|| panic!("{name} missing from {limits}"));
        let soft = line[name.len()..].split_whitespace().next().unwrap();
        assert_eq!(soft, value, "{line}");
    }
    assert!(limits
        .lines()
        .any(|line| line.starts_with("Max cpu time") && line.contains(" 62 ")));
    intermediate.kill().unwrap();
    intermediate.wait().unwrap();
    // Its timer and CPU limit are a minute away, so only PDEATHSIG explains SIGKILL.
    let status = wait_for_orphan(reader, Duration::from_secs(10));
    assert!(
        libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGKILL,
        "reader status {status:#x}"
    );
}

/// Processes whose parent is this test process.
#[cfg(target_os = "linux")]
fn children() -> Vec<libc::pid_t> {
    let me = std::process::id().to_string();
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            let pid: libc::pid_t = name.to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let ppid = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?;
            (ppid == me).then_some(pid)
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn silent_x11_display() -> (std::net::TcpListener, String) {
    (50..400)
        .find_map(|display| {
            std::net::TcpListener::bind(("127.0.0.1", 6000 + display))
                .ok()
                .map(|listener| (listener, format!("127.0.0.1:{display}")))
        })
        .expect("free X11 TCP display")
}

#[cfg(target_os = "linux")]
#[test]
fn native_capture_stalled_providers_end_within_the_deadline() {
    // Both providers accept a connection and never answer.
    let (_x11, display) = silent_x11_display();
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("wayland-silent");
    let _wayland = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let program = ReaderProgram::libtest_helper(RUN);
    let seat = WaylandSeat {
        global: 1,
        name: "seat0".into(),
    };
    for (source, modes) in [
        (Source::X11(display.into()), [Mode::Regular, Mode::Primary]),
        (Source::Wayland(socket), [Mode::WaylandSeat, Mode::Regular]),
    ] {
        let desktop = source.desktop();
        for mode in modes {
            let seat = (matches!(source, Source::Wayland(_)) && mode != Mode::WaylandSeat)
                .then_some(&seat);
            let until = Instant::now() + Duration::from_secs(1);
            let result = request_reply(
                |budget| source.reader(&program, mode, budget),
                mode,
                &desktop,
                seat,
                None,
                until,
            );
            assert_eq!(
                result.err(),
                Some(Rejection::Deadline),
                "{source:?} {mode:?}"
            );
            // Generous: the bound is the deadline plus the reap margin.
            assert!(Instant::now() < until + REAP_MARGIN + Duration::from_secs(1));
            assert_eq!(children(), Vec::<libc::pid_t>::new(), "reader was reaped");
        }
        let mut state = ClipboardState::unavailable();
        let deadline = Instant::now() + Duration::from_secs(2);
        snapshot_with_reader(&source, &program, deadline, &mut |value| {
            value.apply(&mut state)
        });
        assert!(Instant::now() < deadline + REAP_MARGIN + Duration::from_secs(1));
        assert!(matches!(state.regular, ClipboardText::Indeterminate));
        assert!(matches!(state.primary, ClipboardText::Indeterminate));
        assert_eq!(children(), Vec::<libc::pid_t>::new());
    }
}

fn fields(text: &ClipboardText) -> std::collections::HashMap<String, String> {
    let ClipboardText::Text(text) = text else {
        panic!("expected reader text");
    };
    text.split(';')
        .filter_map(|field| field.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn native_paste_arboard_reader_inherits_display_names_without_the_window_socket() {
    for mode in [Mode::ArboardRegular, Mode::ArboardPrimary] {
        assert!(parse_reader_args(&[mode.as_arg().into()]).is_err());
        let program = ReaderProgram::libtest_helper(RUN);
        let reader = Source::Unknown.reader(&program, mode, TIMEOUT).unwrap();
        let env: std::collections::HashMap<_, _> = reader.get_envs().collect();
        assert_eq!(env[OsStr::new("WAYLAND_SOCKET")], None);
        assert!(!env.contains_key(OsStr::new("DISPLAY")));
        assert!(!env.contains_key(OsStr::new("WAYLAND_DISPLAY")));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_capture_linux_binds_each_read_to_the_opened_display() {
    let x = Source::from_displays(Some(":2".into()), None, None, None);
    let w = Source::from_displays(
        None,
        Some("wayland-3".into()),
        Some("/run/test".into()),
        None,
    );
    let ambiguous = Source::from_displays(Some(":2".into()), Some("wayland-3".into()), None, None);
    let program = ReaderProgram::libtest_helper(FAKE);
    let budget = Duration::from_secs(5);
    assert!(ambiguous.reader(&program, Mode::Regular, budget).is_none());
    for (source, key, value, absent) in [
        (x, "DISPLAY", ":2", "WAYLAND_DISPLAY"),
        (w, "WAYLAND_DISPLAY", "/run/test/wayland-3", "DISPLAY"),
    ] {
        let reader = source.reader(&program, Mode::Regular, budget).unwrap();
        let env: std::collections::HashMap<_, _> = reader.get_envs().collect();
        assert_eq!(env[OsStr::new(key)], Some(OsStr::new(value)));
        assert_eq!(env[OsStr::new(absent)], None);
        // Both providers could answer. The reader reports the display it was bound to.
        let result = request_reply(
            |budget| source.reader(&program, Mode::Regular, budget),
            Mode::Regular,
            &source.desktop(),
            None,
            None,
            Instant::now() + Duration::from_secs(10),
        );
        let Ok(Body::Text(text)) = result else {
            panic!("bound reader failed: {:?}", result.err());
        };
        let reported = fields(&text);
        let (bound, other) = if key == "DISPLAY" {
            ("display", "wayland")
        } else {
            ("wayland", "display")
        };
        assert_eq!(reported[bound], value);
        assert_eq!(reported[other], "");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_capture_stalled_offer_preserves_other_selection() {
    let program = ReaderProgram::libtest_helper(FAKE);
    for stall in ["regular", "primary"] {
        // The fake stalls the reader whose mode appears in its bound display.
        let source = Source::X11(format!("stall-{stall}").into());
        let mut state = ClipboardState::unavailable();
        snapshot_with_reader(
            &source,
            &program,
            Instant::now() + Duration::from_secs(4),
            &mut |value| value.apply(&mut state),
        );
        let (stalled, available) = if stall == "regular" {
            (state.regular, state.primary)
        } else {
            (state.primary, state.regular)
        };
        assert!(matches!(stalled, ClipboardText::Indeterminate));
        assert!(fields(&available)["display"].starts_with("stall-"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_capture_wayland_requests_the_original_seat_for_both_offers() {
    let root = tempfile::tempdir().unwrap();
    let program = ReaderProgram::libtest_helper(FAKE);
    let total = Duration::from_secs(4);
    let mut state = ClipboardState::unavailable();
    snapshot_with_reader(
        &Source::Wayland(root.path().join("wayland-echo")),
        &program,
        Instant::now() + total,
        &mut |value| value.apply(&mut state),
    );
    let regular = fields(&state.regular);
    let primary = fields(&state.primary);
    // The fake names the probed seat after the probe's budget.
    let seat = &regular["seat"];
    assert_eq!(
        seat, &primary["seat"],
        "both offers request the probed seat"
    );
    let probe: u128 = seat.strip_prefix("7:budget-").unwrap().parse().unwrap();
    assert!(probe <= total.as_millis() / 4, "probe budget {probe}ms");
    // The probe cap leaves both offers most of the capture.
    for offer in [&regular, &primary] {
        let budget: u128 = offer["budget"].parse().unwrap();
        assert!(budget >= total.as_millis() / 4, "offer budget {budget}ms");
    }

    // A stalled probe ends at its share instead of consuming the capture.
    let started = Instant::now();
    let mut state = ClipboardState::unavailable();
    snapshot_with_reader(
        &Source::Wayland(root.path().join("stall-wayland-seat")),
        &program,
        started + total,
        &mut |value| value.apply(&mut state),
    );
    assert!(started.elapsed() < total / 4 + REAP_MARGIN + Duration::from_millis(500));
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
    assert!(matches!(state.primary, ClipboardText::Indeterminate));
}

#[cfg(target_os = "macos")]
#[test]
fn native_resume_clipboard_reader_opens_displaced_running_macos_image() {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, fs::MetadataExt},
    };
    const CHILD: &str = "YINZ_TEST_CLIPBOARD_READER_EXCHANGE";
    if let Some(directory) = std::env::var_os(CHILD) {
        let directory = std::path::PathBuf::from(directory);
        let installed = directory.join("reader-test");
        assert_eq!(
            installed.canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        let before = open_reader_image().unwrap().metadata().unwrap();
        let installed = CString::new(installed.as_os_str().as_bytes()).unwrap();
        let staged = CString::new(directory.join("successor").as_os_str().as_bytes()).unwrap();
        // SAFETY: both nul-terminated paths are private fixture entries on the same volume.
        let exchanged =
            unsafe { libc::renamex_np(installed.as_ptr(), staged.as_ptr(), libc::RENAME_SWAP) };
        assert_eq!(exchanged, 0, "{}", std::io::Error::last_os_error());
        let source = open_reader_image().unwrap();
        let after = source.metadata().unwrap();
        assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
        let reader = directory.join("reader-link");
        assert!(link_reader_image(&source, &reader).unwrap());
        assert_eq!(fs::metadata(&reader).unwrap().ino(), before.ino());
        // The process that answers through the link proves it runs the pinned image.
        let pinned = image_id(&source).unwrap();
        let answer = |image| {
            let program = ReaderProgram::libtest_helper_at(&reader, IMAGE);
            request_reply(
                |budget| Some(command(&program, Mode::Regular, budget)),
                Mode::Regular,
                &Desktop::MacPasteboard,
                None,
                Some(image),
                Instant::now() + Duration::from_secs(20),
            )
        };
        assert!(is_text(answer(pinned), "pinned"));
        let displaced = ImageId {
            ino: pinned.ino + 1,
            ..pinned
        };
        assert_eq!(answer(displaced).err(), Some(Rejection::Image));
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let installed = directory.path().join("reader-test");
    fs::copy(std::env::current_exe().unwrap(), &installed).unwrap();
    yinz_test_support::write_warm_script(&directory.path().join("successor"), "exit 1");
    let result = Command::new(installed)
        .args([
            "--exact",
            "input::clipboard_helper::tests::native_resume_clipboard_reader_opens_displaced_running_macos_image",
        ])
        .env(CHILD, directory.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
}

#[cfg(target_os = "macos")]
const IMAGE: &str = "input::clipboard_helper::tests::clipboard_reader_stub_image";

/// Verifies its image with the real macOS check, then answers without touching
/// the general pasteboard.
#[cfg(target_os = "macos")]
struct PinnedImage;

#[cfg(target_os = "macos")]
impl ReaderHost for PinnedImage {
    fn desktop(&self) -> Desktop {
        Desktop::MacPasteboard
    }

    fn verify_image(&self, requested: Option<ImageId>) -> Result<Option<ImageId>, ()> {
        DesktopHost.verify_image(requested)
    }

    fn supports(&self, mode: Mode) -> bool {
        mode == Mode::Regular
    }

    fn receives_seat(&self) -> bool {
        false
    }

    fn read(&self, _: Mode, _: Option<&WaylandSeat>, _: Instant) -> Body {
        text("pinned")
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "clipboard reader re-exec helper"]
fn clipboard_reader_stub_image() {
    let args = stub_args();
    let budget = timer_remaining().map_or(TIMEOUT, |left| left.saturating_sub(TIMER_GRACE));
    serve(
        &mut stub_channel(),
        args,
        &PinnedImage,
        Instant::now() + budget,
        &mut |_| {},
    )
    .unwrap();
}

#[cfg(target_os = "macos")]
const LIMITS: &str = "input::clipboard_helper::tests::clipboard_reader_stub_limits";

/// Report the limits the reader runs under, and try each one.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "clipboard reader re-exec helper"]
fn clipboard_reader_stub_limits() {
    stub_args();
    let limit = |resource| {
        let mut value = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit writes one local rlimit.
        assert_eq!(unsafe { libc::getrlimit(resource, &mut value) }, 0);
        value.rlim_cur
    };
    // Opening descriptors past the limit fails instead of succeeding.
    let opened = (0..512)
        .map_while(|_| fs::File::open("/dev/null").ok())
        .collect::<Vec<_>>()
        .len();
    let report = serde_json::json!({
        "cpu": limit(libc::RLIMIT_CPU),
        "files": limit(libc::RLIMIT_NOFILE),
        "size": limit(libc::RLIMIT_FSIZE),
        "core": limit(libc::RLIMIT_CORE),
        "opened": opened,
        "timer": timer_remaining().map(|left| left.as_millis() as u64),
    });
    send(
        &mut stub_channel(),
        &report,
        Instant::now() + Duration::from_secs(10),
    )
    .unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn native_capture_macos_reader_runs_under_enforced_bounds() {
    let budget = Duration::from_secs(3);
    let (mut parent, peer) = UnixStream::pair().unwrap();
    let mut child = command(
        &ReaderProgram::libtest_helper(LIMITS),
        Mode::Regular,
        budget,
    )
    .stdin(Stdio::from(OwnedFd::from(peer)))
    .spawn()
    .unwrap();
    let report: serde_json::Value =
        receive(&mut parent, Instant::now() + Duration::from_secs(20)).unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(report["cpu"], 4);
    assert_eq!(report["files"], 256);
    assert_eq!(report["size"], 0);
    assert_eq!(report["core"], 0);
    assert!(report["opened"].as_u64().unwrap() < 256, "{report}");
    // The timer armed before exec survived it.
    assert!(report["timer"].as_u64().unwrap() > 0, "{report}");
}

// The pasteboard runs in another process. The parent enforces the same
// exchange deadline on both platforms, even when the reader never replies.
#[test]
fn native_capture_pasteboard_reader_respects_the_callers_deadline() {
    assert_eq!(
        request_reply(
            |_| panic!("launched the reader after the capture budget was exhausted"),
            Mode::Regular,
            &Desktop::MacPasteboard,
            None,
            None,
            Instant::now(),
        )
        .err(),
        Some(Rejection::Deadline)
    );
    let until = Instant::now() + Duration::from_secs(1);
    let program = ReaderProgram::libtest_helper(BLOCK);
    assert_eq!(
        request_reply(
            |budget| Some(command(&program, Mode::Regular, budget)),
            Mode::Regular,
            &Desktop::MacPasteboard,
            None,
            None,
            until,
        )
        .err(),
        Some(Rejection::Deadline)
    );
    assert!(Instant::now() < until + REAP_MARGIN + Duration::from_secs(1));
}

#[cfg(target_os = "macos")]
#[test]
fn native_capture_reader_refuses_wrong_image_and_unlinked_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    fs::write(&path, b"wrong image").unwrap();
    let file = fs::File::open(&path).unwrap();
    assert!(!matches_running_image(&file).unwrap());
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"replacement entry").unwrap();
    let link = dir.path().join("reader");
    assert!(!link_reader_image(&file, &link).unwrap());
    assert!(!link.exists());
}
