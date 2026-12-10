//! The production native window, surface-free, as an update participant for the root
//! coordinator tests (#257). It attaches to a real session as a local CLI window, serves the
//! coordinator's participant requests through its own `Updates`, and runs the production
//! two-phase restart: capture, record, probes, authorize, release and detach. Only the exec is
//! a seam. A successful exec never returns, as a replaced image never does; an injected
//! failure returns the retryable `exec-failed` refusal, and the window recovers as production
//! code does.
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

/// One participant per test process: the exec seam is a function pointer.
static LAUNCHES: Mutex<Option<mpsc::Sender<Launch>>> = Mutex::new(None);
static FAILURES: AtomicUsize = AtomicUsize::new(0);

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
    if let Some(launches) = LAUNCHES.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = launches.send(launch);
    }
    if failed {
        return anyhow::Error::new(NativeInputError::ExecFailed(nix::libc::ENOEXEC))
            .context("exec pinned native resume executable (injected)");
    }
    // The image was replaced: nothing of this window runs again.
    loop {
        std::thread::park();
    }
}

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
        let (send, launches) = mpsc::channel();
        *LAUNCHES.lock().unwrap_or_else(|e| e.into_inner()) = Some(send);
        FAILURES.store(failures, Ordering::SeqCst);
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
                    app.last_measured_geometry = Some(Geometry {
                        cell: SizeInPixels {
                            width: 8,
                            height: 18,
                        },
                        grid: Size { cols: 80, rows: 24 },
                    });
                    app.open_connection(None, Host::YinzCli)?;
                    app.updates
                        .as_mut()
                        .context("a local CLI window participates in updates")?
                        .set_test_executable(installation);
                    let _ = attached.send(Ok(()));
                    drive(&mut app, &wakes, &thread_stop, &thread_restart_failures)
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

/// The event loop's work without a surface: one wake at a time, then the timed steps
/// `about_to_wait` runs. Restart failures move to `failures` as they happen.
fn drive(
    app: &mut App,
    wakes: &mpsc::Receiver<u64>,
    stop: &AtomicBool,
    failures: &Mutex<Vec<String>>,
) -> Result<()> {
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
        app.restart_tick(now);
        app.successor_tick(now);
        app.recovery_tick(now, SystemTime::now());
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
