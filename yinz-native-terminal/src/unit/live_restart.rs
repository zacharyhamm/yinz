//! The production native window, surface-free, as an update participant for the root
//! coordinator tests (#257). It attaches to a real session as a local CLI window, serves the
//! coordinator's participant requests through its own `Updates`, and runs the production
//! two-phase restart: capture, record, probes, authorize, release and detach. Only the exec is
//! a seam: the first `failures` execs return the retryable `exec-failed` refusal, and the
//! window recovers as production code does. Otherwise an in-process fixture parks forever, as a
//! replaced image never returns, and the real-process shim (#428) execs the pinned image
//! through the production [`BoundRecord::exec`].
//!
//! [`run_resume_surface_free`] is the production successor without a surface: the shim's
//! leased entry admits through it, so reopen, provisional attachment, promotion and the
//! successor's decisions all run unchanged.
//!
//! For the release-update acceptance (#258) the driver reports each window's visible text to
//! an installed observer when it changes, and types queued fixture text through the production
//! typed-text path, as an IME commit does. Queued keys go through the production key path, so a
//! case can choose from the session's palette (#1130).
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use yinz_client::update::resume::{
    AttemptTicket, BoundRecord, ExecutableIdentity, NativeInputError, PinnedExecutable,
};
use yinz_types::update_client::NativeGrant;

/// What one launch handed to the exec seam.
#[derive(Debug, Clone)]
pub struct Launch {
    /// The bound record's original path.
    pub record: std::path::PathBuf,
    /// The pinned image the window would exec.
    pub executable: ExecutableIdentity,
    /// The leased entry arguments that follow `--resume-client <original>`.
    pub entry: Vec<std::ffi::OsString>,
    /// The destination grant the attempt was authorized with.
    pub grant: NativeGrant,
    /// Whether the seam injected an exec failure.
    pub failed: bool,
}

/// How a source window launches.
#[derive(Clone, Default)]
pub struct SourceOptions {
    /// The prepared installation the window reports, when not its own executable.
    pub installation: Option<std::path::PathBuf>,
    /// How many execs fail with the retryable `exec-failed` before one runs.
    pub failures: usize,
    /// Exec the pinned image for real instead of parking, as the shim does.
    pub real_exec: bool,
    /// Called with each launch on the window thread, before any exec.
    pub on_launch: Option<fn(&Launch)>,
    /// How a surface-free window reaches other SSH hosts, as the launcher's hooks let a window
    /// of the `yinz` command. Without them it reaches none.
    pub hooks: Option<crate::RemoteHooks>,
}

/// One participant per test process: the exec seam is a function pointer.
static LAUNCHES: Mutex<Option<mpsc::Sender<Launch>>> = Mutex::new(None);
static FAILURES: AtomicUsize = AtomicUsize::new(0);
static REAL_EXEC: AtomicBool = AtomicBool::new(false);
static ON_LAUNCH: Mutex<Option<fn(&Launch)>> = Mutex::new(None);

fn exec(
    record: &BoundRecord,
    executable: &PinnedExecutable,
    ticket: &AttemptTicket,
    grant: &NativeGrant,
) -> anyhow::Error {
    let failed = FAILURES
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
            left.checked_sub(1)
        })
        .is_ok();
    let launch = Launch {
        record: record.path(),
        executable: executable.identity(),
        entry: ticket.entry_args(),
        grant: grant.clone(),
        failed,
    };
    let on_launch = *ON_LAUNCH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(on_launch) = on_launch {
        on_launch(&launch);
    }
    if let Some(launches) = LAUNCHES.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = launches.send(launch);
    }
    if failed {
        return anyhow::Error::new(NativeInputError::ExecFailed(nix::libc::ENOEXEC))
            .context("exec pinned native resume executable (injected)");
    }
    if REAL_EXEC.load(Ordering::SeqCst) {
        return restart::exec(record, executable, ticket, grant);
    }
    // The image was replaced: nothing of this window runs again.
    loop {
        std::thread::park();
    }
}

/// Arm the exec seam for this process's one source window.
fn install_seam(options: &SourceOptions) {
    FAILURES.store(options.failures, Ordering::SeqCst);
    REAL_EXEC.store(options.real_exec, Ordering::SeqCst);
    *ON_LAUNCH.lock().unwrap_or_else(|e| e.into_inner()) = options.on_launch;
}

/// Run the production winit window, attached to `session` as a local CLI window that
/// launches as `options` says, until it exits. Only the exec is the seam; a successful exec
/// replaces this process. The window uses its own executable as its installation.
pub fn run_desktop_source(
    paths: yinz_runtime::RuntimePaths,
    session: &str,
    options: SourceOptions,
) -> Result<()> {
    anyhow::ensure!(
        options.installation.is_none(),
        "a desktop source window installs from its own executable"
    );
    anyhow::ensure!(
        options.hooks.is_none(),
        "a desktop source window has no way to reach SSH hosts"
    );
    install_seam(&options);
    super::run_with(
        Arc::new(paths),
        TerminalArgs {
            session_name: Some(session.to_owned()),
            ..Default::default()
        },
        CliArgs::default(),
        None,
        None,
        Host::YinzCli,
        Ok(()),
        None,
        |app| app.exec = exec,
    )
    .map(|_| ())
}

/// The content area every surface-free window measures.
fn fixture_geometry() -> Geometry {
    Geometry {
        cell: SizeInPixels {
            width: 8,
            height: 18,
        },
        grid: Size { cols: 80, rows: 24 },
    }
}

/// Run the production successor of an admitted bound input without a surface, until the
/// window exits. See the module documentation.
pub(crate) fn run_resume_surface_free(
    paths: Arc<yinz_runtime::RuntimePaths>,
    state: crate::resume::NativeResume,
    grant: NativeGrant,
    record: reopen::Record,
    transport: reopen::Transport,
) -> Result<i32> {
    let (wake, wakes) = mpsc::channel();
    let args = TerminalArgs {
        session_name: state
            .target
            .name
            .as_ref()
            .map(|name| name.as_str().to_owned()),
        ..Default::default()
    };
    let opts = CliArgs::default();
    let mut config = load_native_config(&opts, &paths).unwrap_or_else(|error| {
        log::warn!("reopening with default configuration: {error:#}");
        Default::default()
    });
    config.0.terminal = state.settings.clone();
    let mut app = App::new(
        paths,
        args,
        opts,
        config,
        Arc::new(move |id| wake.send(id).is_ok()),
        Clipboard::in_memory,
    )?;
    app.last_measured_geometry = Some(fixture_geometry());
    app.install_reopen(state, grant, record, transport);
    let mut exited = false;
    if let Err(error) = app.start_reopen() {
        app.reopen_failed(error, || exited = true);
    }
    app.exit_requested |= exited;
    let failures = Mutex::new(Vec::new());
    let driven = drive(&mut app, &wakes, &AtomicBool::new(false), &failures, true);
    app.cancel_reopen();
    app.discard_native_record();
    app.release_attachment();
    match (driven, app.error.take(), app.cancelled) {
        (Err(error), _, _) | (Ok(()), Some(error), _) => Err(error),
        (Ok(()), None, Some(status)) => Ok(status),
        (Ok(()), None, None) => Ok(0),
    }
}

/// How a fixture window opens its attachment.
type Connect = Box<dyn FnOnce(&mut App) -> Result<()> + Send>;

/// A surface-free production window attached as a native update participant.
pub struct NativeParticipant {
    stop: Arc<AtomicBool>,
    /// Every launch the window's restarts reached, in order.
    pub launches: Option<mpsc::Receiver<Launch>>,
    failure: Arc<Mutex<Option<String>>>,
    restart_failures: Arc<Mutex<Vec<String>>>,
}

impl Drop for NativeParticipant {
    fn drop(&mut self) {
        // A thread parked in a successful exec stays parked until the process ends.
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl NativeParticipant {
    /// Attach to `session` as a local CLI window whose prepared installation is
    /// `installation`. The first `failures` execs fail with `exec-failed`.
    pub fn attach(
        paths: yinz_runtime::RuntimePaths,
        opts: CliArgs,
        session: &str,
        installation: std::path::PathBuf,
        failures: usize,
    ) -> Result<Self> {
        let selected = [(session.into(), Duration::ZERO)];
        Self::spawn(
            paths,
            opts,
            session,
            SourceOptions {
                installation: Some(installation),
                failures,
                ..Default::default()
            },
            Box::new(move |app| {
                // The fixture already saw READY-first. Avoid a second 500 ms discovery probe under load.
                let connection = session::connect_listed(
                    &app.paths,
                    &app.args,
                    &app.opts,
                    app.connection_geometry.seed,
                    None,
                    None,
                    app.local_participation(Host::YinzCli),
                    &selected,
                )?;
                app.open_connection(Some(connection), Host::YinzCli)
            }),
        )
    }

    /// Attach to `session` as a local CLI window that launches as `options` says.
    pub fn attach_with(
        paths: yinz_runtime::RuntimePaths,
        opts: CliArgs,
        session: &str,
        options: SourceOptions,
    ) -> Result<Self> {
        Self::spawn(
            paths,
            opts,
            session,
            options,
            Box::new(|app| live_window::open_running(app, Host::YinzCli)),
        )
    }

    /// Attach to `session` on `host` as the `yinz terminal --remote` window does (#260):
    /// through a forward `reattach` prepares with `settings`, attach-only, as an update participant
    /// whose lost forward is replaced through `reattach`.
    pub fn attach_remote(
        paths: yinz_runtime::RuntimePaths,
        host: &str,
        session: &str,
        reattach: crate::remote::Reattach,
        settings: crate::remote::RemoteSettings,
        options: SourceOptions,
    ) -> Result<Self> {
        let host = host.to_owned();
        Self::spawn(
            paths,
            CliArgs::default(),
            session,
            options,
            Box::new(move |app| {
                let name = app.args.session_name.clone().unwrap_or_default();
                let prepared = reattach(
                    &name,
                    &AtomicBool::new(false),
                    Instant::now() + yinz_client::remote_sessions::CONNECT_BUDGET,
                )
                .context("prepare the remote source window's forward")?;
                app.remote_updates = Some(Arc::new(std::sync::OnceLock::from(settings)));
                app.recovery = Some(super::recovery::Recovery::new(host.clone(), reattach));
                let connection = session::forwarded(
                    prepared.connect()?,
                    Some(host),
                    Some(prepared.over_quic()),
                    prepared.session().as_str().to_owned(),
                    &app.args,
                    &Default::default(),
                    fixture_geometry().grid,
                    session::Limits {
                        write_timeout: Some(yinz_client::remote_recovery::WRITE_TIMEOUT),
                        staged_until: None,
                    },
                    app.remote_participation(),
                )?;
                app.prepared = Some(prepared);
                app.open_connection(Some(connection), Host::YinzCli)
            }),
        )
    }

    fn spawn(
        paths: yinz_runtime::RuntimePaths,
        opts: CliArgs,
        session: &str,
        options: SourceOptions,
        connect: Connect,
    ) -> Result<Self> {
        let (send, launches) = mpsc::channel();
        *LAUNCHES.lock().unwrap_or_else(|e| e.into_inner()) = Some(send);
        install_seam(&options);
        let SourceOptions {
            installation,
            hooks,
            real_exec,
            ..
        } = options;
        let stop = Arc::new(AtomicBool::new(false));
        let (attached, ready) = mpsc::channel();
        let session = session.to_owned();
        let thread_stop = stop.clone();
        let failure = Arc::new(Mutex::new(None));
        let thread_failure = failure.clone();
        let restart_failures = Arc::new(Mutex::new(Vec::new()));
        let thread_restart_failures = restart_failures.clone();
        std::thread::Builder::new()
            .name("native-participant".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    let (wake, wakes) = mpsc::channel();
                    let paths = Arc::new(paths);
                    let mut config = load_native_config(&opts, &paths)?;
                    config.1.disable_splash_screen = Some(true);
                    let mut app = App::new(
                        paths,
                        TerminalArgs {
                            session_name: Some(session),
                            rows: Some(24),
                            cols: Some(80),
                            ..Default::default()
                        },
                        opts,
                        config,
                        Arc::new(move |id| wake.send(id).is_ok()),
                        Clipboard::in_memory,
                    )?;
                    app.splash = None;
                    app.exec = exec;
                    app.hooks = hooks;
                    app.last_measured_geometry = Some(fixture_geometry());
                    connect(&mut app)?;
                    let updates = app
                        .updates
                        .as_mut()
                        .context("a CLI window participates in updates")?;
                    if let Some(installation) = installation {
                        updates.set_test_executable(installation);
                    }
                    let _ = attached.send(Ok(()));
                    drive(
                        &mut app,
                        &wakes,
                        &thread_stop,
                        &thread_restart_failures,
                        real_exec,
                    )
                };
                let stopped = match run() {
                    Ok(()) if thread_stop.load(Ordering::Relaxed) => return,
                    Ok(()) => "the native window exited".to_owned(),
                    Err(error) => format!("{error:#}"),
                };
                // The test process may have no logger: say why the window is gone.
                eprintln!("native participant fixture stopped: {stopped}");
                *thread_failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(stopped.clone());
                let _ = attached.send(Err(stopped));
            })
            .context("start native participant")?;
        ready
            .recv_timeout(Duration::from_secs(30))
            .context("native participant never attached")?
            .map_err(|error| anyhow!(error))?;
        Ok(Self {
            stop,
            launches: Some(launches),
            failure,
            restart_failures,
        })
    }

    /// Why the window stopped, if it failed or exited: a test asserts there is none.
    pub fn failure(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Every restart the window refused, abandoned or failed to exec, in order. Each one
    /// reconnects the window instead of stopping it, so [`Self::failure`] never shows it.
    pub fn restart_failures(&self) -> Vec<String> {
        self.restart_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// The window's visible text: each row's text with trailing blanks trimmed, and blank
/// trailing rows dropped.
fn visible_text(app: &App) -> String {
    let screen = app.state.screen();
    let size = screen.size();
    let rows: Vec<String> = (0..size.rows)
        .map(|row| {
            let mut text = String::new();
            for col in 0..size.cols {
                screen.push_text_to(row, col, &mut text);
            }
            text.trim_end_matches(|c: char| c.is_whitespace() || c == '\0')
                .to_owned()
        })
        .collect();
    let used = rows
        .iter()
        .rposition(|row| !row.is_empty())
        .map_or(0, |last| last + 1);
    rows[..used].join("\n")
}

/// The fixture's view and hands (#258): report the visible text, the notice and Locked mode to an
/// installed observer when they change, and give the window the queued input through the
/// production paths.
fn observe_and_type(
    app: &mut App,
    shown: &mut Option<String>,
    noticed: &mut Option<String>,
    locked: &mut bool,
) -> Result<()> {
    use super::successor::hooks;
    if hooks::observed() {
        // The surface-free observer shows the entire host, without clipping.
        let text = if let Some(Notice::Ssh(host, fits)) = app.requests.ssh_prompt() {
            *fits = true;
            let text = format!("SSH confirmation for {}", host.escape_default());
            app.requests.prompt_presented(true);
            text
        } else {
            visible_text(app)
        };
        if shown.as_deref() != Some(text.as_str()) {
            hooks::observe(hooks::Observed::Screen { text: text.clone() });
            *shown = Some(text);
        }
        if *noticed != app.switch_notice {
            noticed.clone_from(&app.switch_notice);
            hooks::observe(hooks::Observed::Notice {
                text: noticed.clone(),
            });
        }
        if *locked != app.state.locked() {
            *locked = app.state.locked();
            hooks::observe(hooks::Observed::Locked(*locked));
        }
    }
    for input in hooks::take_input() {
        let (logical, modifiers, repeats) = match input {
            hooks::Input::Text(text) => {
                app.type_text(text).context("type fixture text")?;
                continue;
            },
            hooks::Input::Clipboard(text) => {
                app.set_clipboard(text);
                continue;
            },
            hooks::Input::Key {
                key,
                modifiers,
                repeats,
            } => (key, modifiers, repeats),
        };
        // Dispatch above pane input so the local SSH prompt gets first refusal.
        let physical = match logical {
            Key::Named(NamedKey::Enter) => PhysicalKey::Code(winit::keyboard::KeyCode::Enter),
            Key::Named(NamedKey::Escape) => PhysicalKey::Code(winit::keyboard::KeyCode::Escape),
            _ => PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
        };
        let press = keyboard::Press::new(logical, modifiers);
        let presses = (0..=repeats).map(|count| (ElementState::Pressed, count > 0));
        for (state, repeat) in presses.chain([(ElementState::Released, false)]) {
            app.dispatch_key(physical, state, false, repeat, &press, Instant::now())
                .context("dispatch a fixture key")?;
        }
    }
    Ok(())
}

/// The event loop's work without a surface: one wake at a time, then the timed steps
/// `about_to_wait` runs. Restart failures move to `failures` as they happen.
fn drive(
    app: &mut App,
    wakes: &mpsc::Receiver<u64>,
    stop: &AtomicBool,
    failures: &Mutex<Vec<String>>,
    _follow_apps: bool,
) -> Result<()> {
    let mut shown = None;
    let mut noticed = None;
    let mut locked = false;
    #[cfg(target_os = "linux")]
    app.check_app_support();
    while !stop.load(Ordering::Relaxed) {
        match wakes.recv_timeout(Duration::from_millis(10)) {
            Ok(id) => {
                let mut exited = false;
                app.dispatch_user_event(id, || exited = true);
                app.exit_requested |= exited;
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {},
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let now = Instant::now();
        if app.reopen_overdue(now) {
            // As `about_to_wait` does: a successor that did not promote in time falls back.
            let mut exited = false;
            app.reopen_failed(
                yinz_client::update::native_attach::Failure::Expired.into(),
                || exited = true,
            );
            app.exit_requested |= exited;
        }
        app.restart_tick(now);
        app.successor_tick(now);
        app.recovery_tick(now, SystemTime::now());
        app.bookmark_tick(now);
        observe_and_type(app, &mut shown, &mut noticed, &mut locked)?;
        // A simulated exec parks the window forever, so its watcher would recreate
        // .apps when the fixture removes the socket tree.
        #[cfg(target_os = "linux")]
        if _follow_apps {
            // Each turn stands in for a frame.
            app.follow_pane_apps();
            app.pane_apps_presented();
        }
        if !app.restart_failures.is_empty() {
            let mut failures = failures.lock().unwrap_or_else(|e| e.into_inner());
            for failure in app.restart_failures.drain(..) {
                // The test process may have no logger: say why the restart did not launch.
                eprintln!("native participant restart failed: {failure}");
                failures.push(failure);
            }
        }
        if let Some(error) = &app.error {
            bail!("the native window failed: {error:#}");
        }
        if app.exit_requested {
            break;
        }
    }
    Ok(())
}
