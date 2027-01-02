//! The shim itself; see `main.rs`.
use std::{
    ffi::OsString,
    io::Write,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, OnceLock},
    time::{Duration, Instant},
};
use yinz_client::remote_sessions::{self, PreparedRemote, RemoteTarget};
use yinz_client::update::resume::{
    self, ExecutableIdentity, NativeCallbacks, NativeClaim, NativeInput,
};
use yinz_native_terminal::restart_fixture::{self as fx, HoldPoint, Input, Launch, Observed};
use yinz_native_terminal::{Reattach, RemoteSettings};
use yinz_runtime::RuntimePaths;
use yinz_types::input::native_terminal::RemoteTransport;
use yinz_types::update_client::{
    NATIVE_EXPECT_ARG, NATIVE_INPUT_SUPPORT_ARG, NATIVE_REMOTE_TARGET_SUPPORT_ARG, RESUME_ARG,
};

/// The app that the tests open in a pane.
#[cfg(target_os = "linux")]
#[path = "../../yinz-display/src/unit/test_app.rs"]
mod wayland_app;

/// The real `yinz` that serves every invocation the shim does not handle itself.
const YINZ_ENV: &str = "YINZ_TEST_NATIVE_RESTART_YINZ";
/// `headless` (the default) or `desktop`.
const SURFACE_ENV: &str = "YINZ_TEST_NATIVE_RESTART_SURFACE";
/// The armed ordering points, see `main.rs`.
const HOLDS_ENV: &str = "YINZ_TEST_NATIVE_RESTART_HOLDS";

/// Write one JSON line and flush it, so it is out before any exec or kill.
fn report(event: serde_json::Value) {
    let mut line = event.to_string();
    line.push('\n');
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(line.as_bytes());
    let _ = stdout.flush();
}

fn pid() -> u32 {
    std::process::id()
}

/// Block for one unbuffered stdin byte. False at end of input.
fn wait_for_byte() -> bool {
    loop {
        let mut byte = [0u8; 1];
        match nix::unistd::read(std::io::stdin(), &mut byte) {
            Ok(1) => return true,
            Err(nix::errno::Errno::EINTR) => {},
            _ => return false,
        }
    }
}

fn die() -> ! {
    // SIGKILL, so nothing is cleaned up, as a crash would leave it.
    let _ = nix::sys::signal::kill(nix::unistd::getpid(), nix::sys::signal::Signal::SIGKILL);
    std::process::exit(137);
}

fn desktop() -> bool {
    std::env::var(SURFACE_ENV).is_ok_and(|surface| surface == "desktop")
}

/// The ordering points armed for this process's attempt.
struct Holds {
    points: Vec<(String, Option<u64>)>,
    sequence: Option<u64>,
}

static HOLDS: OnceLock<Holds> = OnceLock::new();

impl Holds {
    fn from_env(sequence: Option<u64>) -> Self {
        let points = std::env::var(HOLDS_ENV)
            .unwrap_or_default()
            .split(',')
            .filter(|point| !point.is_empty())
            .map(|point| match point.split_once('@') {
                Some((name, "*")) => (name.to_owned(), None),
                Some((name, sequence)) => (name.to_owned(), sequence.parse().ok()),
                None => (point.to_owned(), None),
            })
            .collect();
        Self { points, sequence }
    }

    fn armed(&self, name: &str) -> bool {
        self.points.iter().any(|(point, sequence)| {
            point == name && sequence.is_none_or(|s| Some(s) == self.sequence)
        })
    }

    fn get() -> Option<&'static Self> {
        HOLDS.get()
    }
}

/// Hold here until the test writes a byte.
fn hold(point: &str) {
    report(serde_json::json!({ "event": "hold", "point": point, "pid": pid() }));
    let released = wait_for_byte();
    report(serde_json::json!({ "event": "released", "point": point, "eof": !released }));
}

fn hold_point(point: HoldPoint) {
    let name = match point {
        HoldPoint::AfterConsume => "after-consume",
        HoldPoint::SourceHeld => "source-held",
        HoldPoint::BeforePromotion => "before-promotion",
    };
    if Holds::get().is_some_and(|holds| holds.armed(name)) {
        hold(name);
    }
}

fn observed(event: &Observed) {
    let line = match event {
        Observed::Promoted => serde_json::json!({ "event": "promoted" }),
        Observed::Deferred => serde_json::json!({ "event": "deferred" }),
        Observed::Requested(transition) => {
            serde_json::json!({ "event": "requested", "transition": format!("{transition:?}") })
        },
        Observed::Decision {
            transition,
            refusal,
        } => serde_json::json!({
            "event": "decision",
            "transition": format!("{transition:?}"),
            "refusal": refusal,
        }),
        Observed::Consumed => serde_json::json!({ "event": "consumed" }),
        Observed::Retired { complete } => {
            serde_json::json!({ "event": "retired", "complete": complete })
        },
        Observed::Relinquished { why } => {
            serde_json::json!({ "event": "relinquished", "why": why })
        },
        Observed::Fallback { error } => serde_json::json!({ "event": "fallback", "error": error }),
        Observed::Screen { text } => {
            serde_json::json!({ "event": "screen", "pid": pid(), "text": text })
        },
        Observed::Notice { text } => serde_json::json!({ "event": "notice", "text": text }),
        Observed::Locked(locked) => serde_json::json!({ "event": "locked", "locked": locked }),
        Observed::App { pane, picture } => serde_json::json!({
            "event": "app",
            "pane": pane,
            "size": picture.map(|(width, height, _)| [width, height]),
            // The test app counts its pictures in their colour.
            "count": picture.map(|(_, _, pixel)| pixel & 0x00ff_ffff),
        }),
        Observed::AppSupport { refusal } => {
            serde_json::json!({ "event": "app-support", "refusal": refusal })
        },
        #[cfg(target_os = "linux")]
        Observed::DetachedApp(event) => detached_app(event),
    };
    report(line);
}

#[cfg(target_os = "linux")]
fn detached_app(event: &fx::AppEvent) -> serde_json::Value {
    let (what, app) = match event {
        fx::AppEvent::Started {
            result: Err(error), ..
        } => return serde_json::json!({ "event": "app-failed", "error": error }),
        fx::AppEvent::Started {
            result: Ok((app, _)),
            ..
        } => ("app-started", app),
        fx::AppEvent::Found(app, _) => ("app-found", app),
        fx::AppEvent::Settled(app) => ("app-settled", app),
        fx::AppEvent::Ended(app) => ("app-ended", app),
    };
    serde_json::json!({ "event": what, "app": app.as_str() })
}

/// The app that a stdin line starts, if it does.
#[cfg(target_os = "linux")]
fn app_request(kind: &str, value: &str) -> Option<fx::AppRequest> {
    if kind != "app-start" {
        return None;
    }
    let args: Vec<String> = serde_json::from_str(value).ok()?;
    let mut args = args.into_iter().map(OsString::from);
    Some(fx::AppRequest {
        program: args.next()?,
        args: args.collect(),
    })
}

fn interrupted() {
    report(serde_json::json!({ "event": "interrupted", "pid": pid() }));
    die();
}

fn launched(launch: &Launch) {
    report(serde_json::json!({
        "event": "launch",
        "pid": pid(),
        "record": launch.record,
        "executable": launch.executable,
        "entry": launch.entry.iter().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>(),
        "grant": launch.grant,
        "failed": launch.failed,
    }));
}

pub(super) fn main() {
    #[cfg(target_os = "linux")]
    if let Ok(part) = std::env::var(wayland_app::PART) {
        return wayland_app::run(&part);
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = match args.first().and_then(|arg| arg.to_str()) {
        Some(RESUME_ARG) => resume_entry(&args[1..]),
        Some(NATIVE_INPUT_SUPPORT_ARG) => print_report(resume::support_report(true)),
        Some(NATIVE_REMOTE_TARGET_SUPPORT_ARG) => {
            print_report(resume::remote_target_support_report(true))
        },
        Some("source") => match source(&args[1..]) {
            Ok(code) => code,
            Err(error) => {
                report(serde_json::json!({ "event": "stopped", "error": format!("{error:#}") }));
                1
            },
        },
        _ => forward(&args),
    };
    std::process::exit(code);
}

fn print_report(report: anyhow::Result<String>) -> i32 {
    match report {
        Ok(report) => {
            println!("{report}");
            0
        },
        Err(error) => {
            eprintln!("Error: {error:#}");
            1
        },
    }
}

/// Hand every other invocation to the real `yinz` unchanged.
fn forward(args: &[OsString]) -> i32 {
    let Some(yinz) = std::env::var_os(YINZ_ENV) else {
        eprintln!("native_restart: {YINZ_ENV} is not set");
        return 64;
    };
    let error = std::process::Command::new(yinz).args(args).exec();
    eprintln!("native_restart: forward to yinz: {error}");
    127
}

fn process_paths() -> anyhow::Result<RuntimePaths> {
    let paths = RuntimePaths::from_process()?;
    yinz_runtime::logging::configure_logger(&paths)?;
    Ok(paths)
}

/// The children of this process, ended or not, that nobody has reaped.
fn children() -> Vec<u32> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        false,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    system
        .processes()
        .iter()
        .filter(|(_, process)| {
            process
                .parent()
                .is_some_and(|parent| parent.as_u32() == pid())
        })
        .map(|(child, _)| child.as_u32())
        .collect()
}

/// The settings of a remote source, which its successor takes from the record: this process's
/// `PATH`, which names the fixture's ssh, as the launcher's configured environment would.
fn remote_settings(transport: RemoteTransport) -> RemoteSettings {
    RemoteSettings {
        env: yinz_types::envs::EnvironmentVariables::from_data(std::collections::HashMap::from([
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ])),
        transport,
        quic_keep_alive_ms: Default::default(),
    }
}

/// A forward to `target` on `host` with a window's settings, as `yinz terminal` prepares every one.
fn connect(
    sockets: &Path,
    host: &str,
    target: RemoteTarget,
    settings: &RemoteSettings,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> anyhow::Result<PreparedRemote> {
    // This process is not `yinz`, which runs its own image as the tunnel's helper.
    let helper = match settings.transport {
        RemoteTransport::Ssh => None,
        RemoteTransport::Quic => std::env::var_os(YINZ_ENV).map(PathBuf::from),
    };
    remote_sessions::prepare_remote(
        sockets,
        host,
        target,
        helper.as_deref().map(|helper| remote_sessions::QuicTunnel {
            helper,
            keep_alive: settings.quic_keep_alive_ms,
        }),
        &settings.env,
        deadline,
        cancelled,
    )
}

/// The launcher's attach-only reattachment (#260), as `yinz terminal --remote` builds it:
/// each attempt prepares a forward to the existing session with the recorded settings.
fn remote_reattach(paths: &RuntimePaths, host: String, settings: RemoteSettings) -> Reattach {
    let sockets = paths.socket_dir().to_owned();
    Arc::new(move |name, cancelled, deadline| {
        let target = RemoteTarget::Attach(name.to_owned());
        connect(&sockets, &host, target, &settings, deadline, cancelled)
    })
}

fn remote_hooks() -> yinz_native_terminal::RemoteHooks {
    yinz_native_terminal::RemoteHooks {
        reattach: remote_reattach,
        prepare: |paths, host, target, settings, deadline, cancelled| {
            connect(
                paths.socket_dir(),
                host,
                target,
                settings,
                deadline,
                cancelled,
            )
        },
        exit: yinz_native_terminal::RemoteExit {
            publish: |_| {},
            terminate: |status| std::process::exit(status),
        },
    }
}

/// The production source window, until it execs or stops.
fn source(args: &[OsString]) -> anyhow::Result<i32> {
    let mut session = None;
    let mut host = None;
    let mut transport = RemoteTransport::Ssh;
    let mut failures = 0;
    let mut args = args.iter().map(|arg| arg.to_string_lossy().into_owned());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--session" => session = args.next(),
            "--remote" => host = args.next(),
            "--transport" => {
                transport = match args.next().as_deref() {
                    Some("ssh") => RemoteTransport::Ssh,
                    Some("quic") => RemoteTransport::Quic,
                    other => anyhow::bail!("unknown transport {other:?}"),
                };
            },
            "--fail-execs" => {
                failures = args
                    .next()
                    .and_then(|count| count.parse().ok())
                    .ok_or_else(|| anyhow::anyhow!("--fail-execs needs a count"))?;
            },
            other => anyhow::bail!("unknown source argument {other:?}"),
        }
    }
    let session = session.ok_or_else(|| anyhow::anyhow!("source needs --session"))?;
    let paths = process_paths()?;
    // The source window's screens, so a case sees pane content before the update (#258).
    fx::set_observer(observed);
    let holds = HOLDS.get_or_init(|| Holds::from_env(None));
    fx::set_hold(hold_point);
    if holds.points.is_empty() {
        std::thread::spawn(read_input);
    }
    let options = fx::SourceOptions {
        installation: None,
        failures,
        real_exec: true,
        on_launch: Some(launched),
        hooks: (!desktop()).then(remote_hooks),
    };
    if let Some(host) = host {
        let settings = remote_settings(transport);
        let reattach = remote_reattach(&paths, host.clone(), settings.clone());
        if desktop() {
            return remote_desktop_source(paths, host, session, settings, reattach);
        }
        let participant = fx::NativeParticipant::attach_remote(
            paths, &host, &session, reattach, settings, options,
        )?;
        report(serde_json::json!({ "event": "attached", "pid": pid(), "remote": host }));
        return watch(|| participant.failure(), || participant.restart_failures());
    }
    if desktop() {
        return desktop_source(paths, &session, options);
    }
    let participant =
        fx::NativeParticipant::attach_with(paths, Default::default(), &session, options)?;
    report(serde_json::json!({ "event": "attached", "pid": pid() }));
    watch(|| participant.failure(), || participant.restart_failures())
}

/// Report restart failures as they happen until the window stops. A successful exec replaces
/// this process, so it never returns then.
fn watch(
    failure: impl Fn() -> Option<String>,
    restart_failures: impl Fn() -> Vec<String>,
) -> anyhow::Result<i32> {
    let mut reported = 0;
    loop {
        let failures = restart_failures();
        for failure in &failures[reported..] {
            report(serde_json::json!({ "event": "restart-failed", "error": failure }));
        }
        reported = failures.len();
        if let Some(failure) = failure() {
            report(serde_json::json!({ "event": "stopped", "error": failure }));
            return Ok(1);
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

/// The window of `yinz terminal --remote`. Its exec is not the seam, so no case updates it.
fn remote_desktop_source(
    paths: RuntimePaths,
    host: String,
    session: String,
    settings: RemoteSettings,
    reattach: Reattach,
) -> anyhow::Result<i32> {
    let args = yinz_cli::args::TerminalArgs {
        session_name: Some(session.clone()),
        ..Default::default()
    };
    let first = reattach.clone();
    report(serde_json::json!({ "event": "attached", "pid": pid(), "remote": host }));
    yinz_native_terminal::run_remote(
        Arc::new(paths),
        args,
        Default::default(),
        host,
        Box::new(move |cancelled, _| {
            let deadline = Instant::now() + remote_sessions::CONNECT_BUDGET;
            first(&session, cancelled, deadline)
        }),
        reattach,
        remote_hooks(),
        Some(yinz_native_terminal::RemoteUpdates {
            settings: Arc::new(OnceLock::from(settings)),
        }),
    )?;
    report(serde_json::json!({ "event": "stopped", "status": 0 }));
    Ok(0)
}

fn desktop_source(
    paths: RuntimePaths,
    session: &str,
    options: fx::SourceOptions,
) -> anyhow::Result<i32> {
    // The test waits for the window's participant in the server's inventory.
    report(serde_json::json!({ "event": "attached", "pid": pid() }));
    fx::run_desktop_source(paths, session, options)?;
    report(serde_json::json!({ "event": "stopped", "status": 0 }));
    Ok(0)
}

/// Press a key by its name or character, with modifiers before it: `ctrl shift enter`.
fn press(name: &str, chord: &str, repeats: usize) {
    let (modifiers, key) = chord.rsplit_once(' ').unwrap_or(("", chord));
    let mut held = fx::ModifiersState::empty();
    for modifier in modifiers.split_whitespace() {
        held |= match modifier {
            "ctrl" => fx::ModifiersState::CONTROL,
            "shift" => fx::ModifiersState::SHIFT,
            "alt" => fx::ModifiersState::ALT,
            "super" => fx::ModifiersState::SUPER,
            _ => panic!("unknown modifier {modifier}"),
        };
    }
    let key = match key {
        "enter" => fx::Key::Named(fx::NamedKey::Enter),
        "escape" => fx::Key::Named(fx::NamedKey::Escape),
        "tab" => fx::Key::Named(fx::NamedKey::Tab),
        "up" => fx::Key::Named(fx::NamedKey::ArrowUp),
        "left" => fx::Key::Named(fx::NamedKey::ArrowLeft),
        "delete" => fx::Key::Named(fx::NamedKey::Delete),
        "insert" => fx::Key::Named(fx::NamedKey::Insert),
        "f5" => fx::Key::Named(fx::NamedKey::F5),
        character => fx::Key::Character(character.into()),
    };
    fx::queue_input(Input::Key {
        key,
        modifiers: held,
        repeats,
    });
    report(serde_json::json!({ "event": "pressed", "key": name }));
}

/// Give the window the input that each stdin line names, until end of input: `type:<text>` types
/// `<text>` and a newline, `field:<text>` omits the newline, `key:<key>` presses a key such as
/// `enter` or `ctrl p`, `hold:<count> <key>` lets it repeat, and `clipboard:<text>` puts `<text>`
/// into the clipboard. Only a window without a surface takes those. The `app-` lines are for any
/// window, see `main.rs`. Reads are unbuffered, as for held points, so what is written after an
/// exec is the successor's.
fn read_input() {
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        match nix::unistd::read(std::io::stdin(), &mut byte) {
            Ok(1) if byte[0] == b'\n' => {
                let line = String::from_utf8_lossy(&std::mem::take(&mut line)).into_owned();
                #[cfg(target_os = "linux")]
                if let Some((kind, value)) = line.split_once(':')
                    && let Some(request) = app_request(kind, value)
                {
                    fx::queue_app_request(request);
                    continue;
                }
                match line.split_once(':') {
                    Some((kind @ ("type" | "field"), text)) => {
                        let suffix = if kind == "type" { "\n" } else { "" };
                        fx::queue_input(Input::Text(format!("{text}{suffix}")));
                        report(serde_json::json!({ "event": "typed", "text": text }));
                    },
                    Some(("clipboard", text)) => fx::queue_input(Input::Clipboard(text.into())),
                    // A digit is a bookmark of the window.
                    Some(("key", key)) if matches!(key.as_bytes(), [b'1'..=b'9']) => {
                        press(key, &format!("ctrl shift {key}"), 0);
                    },
                    Some(("key", key)) => press(key, key, 0),
                    Some(("hold", key)) => {
                        // How often it repeats, and the key.
                        let (repeats, key) = key.split_once(' ').expect("a count and a key");
                        press(key, key, repeats.parse().expect("a count"));
                    },
                    _ => report(serde_json::json!({ "event": "ignored-line", "line": line })),
                }
            },
            Ok(1) => line.push(byte[0]),
            Err(nix::errno::Errno::EINTR) => {},
            _ => return,
        }
    }
}

/// The attempt sequence the leased entry names, if any.
fn attempt_sequence(args: &[OsString]) -> Option<u64> {
    let expect = args.iter().position(|arg| arg == NATIVE_EXPECT_ARG)?;
    args.get(expect + 2)?.to_str()?.parse().ok()
}

/// The production leased entry and admission, with this attempt's ordering points armed.
fn resume_entry(args: &[OsString]) -> i32 {
    let sequence = attempt_sequence(args);
    report(serde_json::json!({
        "event": "entered",
        "pid": pid(),
        "children": children(),
        "running": ExecutableIdentity::current().ok(),
        "sequence": sequence,
    }));
    let holds = HOLDS.get_or_init(|| Holds::from_env(sequence));
    if holds.armed("pre-admission") {
        // Example-only: nothing of the production entry has run yet.
        hold("pre-admission");
    }
    if holds.armed("before-consume") {
        fx::arm_consume_gate();
        std::thread::spawn(|| {
            let opened = wait_for_byte();
            fx::open_consume_gate();
            report(serde_json::json!({ "event": "gate-open", "eof": !opened }));
        });
    }
    if holds.armed("interrupt-consume") {
        resume::test_hooks::set_consume_interruption(interrupted);
    }
    fx::set_hold(hold_point);
    fx::set_observer(observed);
    if holds.points.is_empty() {
        // Held points own stdin bytes: an unheld successor reads input lines (#258).
        std::thread::spawn(read_input);
    }
    let paths = match process_paths() {
        Ok(paths) => Arc::new(paths),
        Err(error) => {
            report(
                serde_json::json!({ "event": "refused", "code": null, "error": format!("{error:#}") }),
            );
            return 1;
        },
    };
    let admit: Box<dyn FnOnce(Arc<RuntimePaths>, NativeInput) -> anyhow::Result<i32>> = if desktop()
    {
        Box::new(yinz_native_terminal::admit_native_input)
    } else {
        Box::new(|paths, input| fx::admit_surface_free_with(paths, input, remote_hooks()))
    };
    let native = NativeCallbacks {
        reopen: Box::new(|_: Arc<RuntimePaths>, _: NativeClaim| {
            anyhow::bail!("the native_restart shim admits only bound records")
        }),
        admit,
    };
    match resume::entry(paths, args, Some(native)) {
        Ok(status) => {
            report(serde_json::json!({ "event": "exit", "status": status }));
            status
        },
        Err(error) => {
            report(serde_json::json!({
                "event": "refused",
                "code": resume::input_error(&error).map(|error| error.code()),
                "error": format!("{error:#}"),
            }));
            eprintln!("{}", resume::entry_failure_report(&error));
            1
        },
    }
}
