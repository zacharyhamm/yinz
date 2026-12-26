//! A native window or headless capture whose forward is prepared over SSH off the window loop.
//!
//! The run moves through one atomic state: preparing, then attached or cancelled. Signals,
//! window close and the attach transition race on it, so exactly one of them decides how a
//! signal arriving between a finished preparation and the attachment is handled.
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use yinz_client::remote_sessions::PreparedRemote;
use yinz_runtime::errors::prelude::*;

/// How a remote run ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// A detach, session exit or window close after the attachment.
    Normally,
    /// A signal (128+N) or a close or Esc before the attachment (130).
    Cancelled(i32),
}

/// The process-wide exit the launcher owns. `publish` records a signal's status before any
/// forward is released; `terminate` ends the process, running its forward cleanup.
#[derive(Clone, Copy)]
pub struct RemoteExit {
    pub publish: fn(i32),
    pub terminate: fn(i32) -> !,
}

/// Prepares the forward, honoring the flag; the instant, when given, bounds the whole run.
pub type Prepare =
    Box<dyn FnOnce(&AtomicBool, Option<Instant>) -> anyhow::Result<PreparedRemote> + Send>;

/// Prepares a replacement forward to the same host and the session named, for a window that
/// lost its forward after the first frame. It always attaches to that existing session: it
/// never creates or resurrects one. It honors the flag and finishes by the instant.
pub type Reattach =
    Arc<dyn Fn(&str, &AtomicBool, Instant) -> anyhow::Result<PreparedRemote> + Send + Sync>;

/// What a remote window's connections use from the Yinz configuration of the machine it runs
/// on, read together at launch, or when a host is picked or switched to. Recovery and a restart's
/// successor reuse the captured value rather than reading the configuration again. The remote
/// host's configuration never supplies it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteSettings {
    /// The environment of every SSH invocation.
    pub env: yinz_types::envs::EnvironmentVariables,
    /// The configured transport. The launcher that prepares the connection acts on it.
    pub transport: yinz_types::input::native_terminal::RemoteTransport,
    /// Requested cadence, retained even on a host that only supports the legacy interval.
    pub quic_keep_alive_ms: yinz_types::input::native_terminal::QuicKeepAlive,
}

/// A remote CLI window's update participation (#260). Only the `yinz terminal --remote`
/// launcher passes it: `settings` is what its preparation reads, which the window's restart
/// record carries so the successor reattaches with it. Embedders never pass it, so their
/// windows decline updates.
#[derive(Clone)]
pub struct RemoteUpdates {
    pub settings: Arc<std::sync::OnceLock<RemoteSettings>>,
}

/// Prepares the forward to the session chosen on a host, with the window's settings, by the
/// instant and honoring the flag.
pub type PreparePicked = fn(
    &yinz_runtime::RuntimePaths,
    &str,
    yinz_client::remote_sessions::RemoteTarget,
    &RemoteSettings,
    Instant,
    &AtomicBool,
) -> anyhow::Result<PreparedRemote>;

/// How a window reaches a host that its launcher did not prepare, and how a signal ends it. Every
/// graphical window of the `yinz` command has them, whether launched, picked, remote or an update's
/// successor. An embedder's window and one that only shows an error have none.
///
/// `reattach` builds the launcher's attach-only [`Reattach`] to a host with the given settings,
/// which never creates or resurrects a session: a remote window's successor (#260), a picked
/// session's recovery and a switch that a session request prepares, on any host, use it.
/// `prepare` makes the picker's first connection and that of a `SwitchSession` on the window's own
/// host, which may create or restore the session. Only the launcher knows which executable is
/// `yinz`, so it acts on the settings' transport. `exit` ends the process for a signal.
#[derive(Clone, Copy)]
pub struct RemoteHooks {
    pub reattach: fn(&yinz_runtime::RuntimePaths, String, RemoteSettings) -> Reattach,
    pub prepare: PreparePicked,
    pub exit: RemoteExit,
}

/// Starts the signal handler once the window can be woken, with the hook that wakes it.
pub(crate) type StartSignals = Box<dyn FnOnce(Box<dyn Fn() + Send>) -> Result<Subscription>>;

const PREPARING: u8 = 0;
const ATTACHED: u8 = 1;
const CANCELLED: u8 = 2;

/// How long a window may take to close after a signal before the process is ended for it.
pub(crate) const SIGNAL_GRACE: Duration = Duration::from_secs(2);

/// The run's shared state between the main thread, the preparation worker and the signals.
#[derive(Default)]
pub(crate) struct Attachment {
    pub(crate) shutdown: Arc<crate::window::session_requests::Shutdown>,
    state: AtomicU8,
    status: AtomicI32,
    /// Set on cancellation, and passed to `prepare_remote`, which stops on it.
    pub(crate) cancelled: AtomicBool,
}

impl Attachment {
    /// Move from preparing to attached. False when a cancellation already won, in which case
    /// the caller releases what it prepared and ends with [`Attachment::cancelled_status`].
    pub(crate) fn attach(&self) -> bool {
        self.state
            .compare_exchange(PREPARING, ATTACHED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Record `status`, raise the flag, and try to cancel the preparation. True when the run
    /// had not attached; false when it had, and the caller ends the attachment instead.
    pub(crate) fn cancel(&self, status: i32) -> bool {
        let _ = self
            .status
            .compare_exchange(0, status, Ordering::AcqRel, Ordering::Acquire);
        self.cancelled.store(true, Ordering::Release);
        match self
            .state
            .compare_exchange(PREPARING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => true,
            Err(state) => state == CANCELLED,
        }
    }

    /// The status of the first cancellation, once one happened.
    pub(crate) fn cancelled_status(&self) -> Option<i32> {
        if !self.cancelled.load(Ordering::Acquire) {
            return None;
        }
        match self.status.load(Ordering::Acquire) {
            0 => None,
            status => Some(status),
        }
    }
}

/// Handle the run's signals. The first one publishes 128+N before anything is released, then
/// cancels. Before the attachment that only stops the preparation and wakes the window; after
/// it, a headless run (no `grace`) terminates at once, and a window is woken to close and is
/// terminated only if it has not within `grace`. Later signals change nothing.
pub(crate) fn coordinate(
    signals: impl IntoIterator<Item = i32>,
    attachment: &Attachment,
    publish: &dyn Fn(i32),
    terminate: &dyn Fn(i32),
    wake: &dyn Fn(),
    grace: Option<Duration>,
    wait: impl Fn(Duration),
) {
    let mut handled = false;
    for signal in signals {
        if handled {
            log::info!("yinz terminal ignored signal {signal} while ending");
            continue;
        }
        handled = true;
        let status = 128 + signal;
        publish(status);
        log::info!("yinz terminal received signal {signal}");
        if attachment.cancel(status) {
            wake();
            continue;
        }
        match grace {
            None => terminate(status),
            Some(grace) => {
                wake();
                wait(grace);
                terminate(status);
            },
        }
    }
}

pub(crate) struct Subscription {
    shutdown: Arc<crate::window::session_requests::Shutdown>,
    handle: signal_hook::iterator::Handle,
    worker: Option<std::thread::JoinHandle<()>>,
    finished: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        // Keep the signal route installed until normal return has fenced child cleanup too.
        self.shutdown.drain(false);
        *self.finished.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.finished.1.notify_all();
        self.handle.close();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            log::error!("native signal watcher panicked");
        }
    }
}

pub(crate) fn graphical_signals(
    attachment: Arc<Attachment>,
    exit: RemoteExit,
    wake: Box<dyn Fn() + Send>,
) -> Result<Subscription> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    let signals = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP, SIGQUIT])
        .context("subscribe to graphical terminal signals")?;
    watch_signals(attachment, exit, wake, signals)
}

/// A wake installed once the window's event loop exists. A signal before then only cancels
/// the preparation that `Attachment::cancelled` stops.
#[derive(Clone, Default)]
pub(crate) struct LateWake(Arc<std::sync::Mutex<Option<Wake>>>);

type Wake = Box<dyn Fn() + Send>;

impl LateWake {
    pub(crate) fn install(&self, wake: Box<dyn Fn() + Send>) {
        *self.0.lock().unwrap_or_else(|error| error.into_inner()) = Some(wake);
    }

    pub(crate) fn hook(&self) -> Box<dyn Fn() + Send> {
        let slot = self.0.clone();
        Box::new(move || {
            if let Some(wake) = &*slot.lock().unwrap_or_else(|error| error.into_inner()) {
                wake();
            }
        })
    }
}

#[cfg(test)]
thread_local! {
    /// Replaces [`SIGNAL_GRACE`] for the subscriptions this thread starts, so a loaded machine
    /// cannot run it out in a test of something else.
    pub(crate) static TEST_SIGNAL_GRACE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

fn signal_grace() -> Duration {
    #[cfg(test)]
    if let Some(grace) = TEST_SIGNAL_GRACE.get() {
        return grace;
    }
    SIGNAL_GRACE
}

fn watch_signals(
    attachment: Arc<Attachment>,
    exit: RemoteExit,
    wake: Box<dyn Fn() + Send>,
    mut signals: signal_hook::iterator::Signals,
) -> Result<Subscription> {
    let shutdown = attachment.shutdown.clone();
    let handle = signals.handle();
    let finished = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let released = finished.clone();
    let grace = signal_grace();
    let worker = std::thread::Builder::new()
        .name("native-remote-signals".into())
        .spawn(move || {
            coordinate(
                signals.forever(),
                &attachment,
                &exit.publish,
                &|status| {
                    if !*released.0.lock().unwrap_or_else(|e| e.into_inner()) {
                        (exit.terminate)(status);
                    }
                },
                &|| {
                    attachment.shutdown.drain(true);
                    wake();
                },
                Some(grace),
                |duration| {
                    let done = released.0.lock().unwrap_or_else(|e| e.into_inner());
                    drop(
                        released
                            .1
                            .wait_timeout_while(done, duration, |done| !*done)
                            .unwrap_or_else(|e| e.into_inner()),
                    );
                },
            );
        })
        .context("start native remote signal handler")?;
    Ok(Subscription {
        shutdown,
        handle,
        worker: Some(worker),
        finished,
    })
}

/// Attach a native window, or a headless capture, to the session `prepare` reaches on `host`.
/// SIGINT, SIGTERM, SIGHUP and SIGQUIT are handled for the whole run. The forward is released
/// when the attachment ends, however it ends. A window that loses its forward after its first
/// frame replaces it through `reattach`; headless and duration-limited captures end on loss.
/// `hooks` give the window its way to other hosts, and end the process for a signal.
///
/// With `updates`, an interactive window takes part in in-place updates and restarts in place
/// (#260); recording, duration-limited and headless runs still decline.
#[expect(
    clippy::too_many_arguments,
    reason = "the launcher's inputs, passed through once"
)]
pub fn run_remote(
    paths: Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    host: String,
    prepare: Prepare,
    reattach: Reattach,
    hooks: RemoteHooks,
    updates: Option<RemoteUpdates>,
) -> Result<Ended> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    let exit = hooks.exit;
    let started = Instant::now();
    // Registered first: a signal before the handler thread starts stays pending for it.
    let signals = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP, SIGQUIT])
        .context("register native remote signals")?;
    let attachment = Arc::new(Attachment::default());
    let limit = args
        .duration_secs
        .map(|seconds| started + Duration::from_secs(seconds));
    if args.headless {
        // Headless runs keep the existing process-lifetime exit subscription.
        let watched = attachment.clone();
        let mut signals = signals;
        std::thread::Builder::new()
            .name("native-remote-signals".into())
            .spawn(move || {
                coordinate(
                    signals.forever(),
                    &watched,
                    &exit.publish,
                    &|status| (exit.terminate)(status),
                    &|| {},
                    None,
                    std::thread::sleep,
                );
            })
            .context("start headless remote signal handler")?;
        return headless(&args, &host, prepare, &attachment, started, limit);
    }
    crate::window::run_remote(
        paths,
        args,
        opts,
        host,
        prepare,
        reattach,
        hooks,
        attachment.clone(),
        limit,
        Box::new(move |wake| watch_signals(attachment, exit, wake, signals)),
        updates,
    )
}

/// Handle a remote successor's signals from before its preparation (#260): a signal while the
/// forward is prepared cancels that preparation; once the window runs it wakes the window,
/// which closes, and the process ends after [`SIGNAL_GRACE`] as a launched window does.
pub(crate) fn successor_signals(
    attachment: Arc<Attachment>,
    exit: RemoteExit,
    wake: &LateWake,
) -> Result<Subscription> {
    graphical_signals(attachment, exit, wake.hook())
}

/// Prepare on this thread, where no event loop runs, then capture from `started`, so a bounded
/// run's duration includes the connection time.
pub(crate) fn headless(
    args: &yinz_cli::args::TerminalArgs,
    host: &str,
    prepare: Prepare,
    attachment: &Attachment,
    started: Instant,
    limit: Option<Instant>,
) -> Result<Ended> {
    let prepared = match prepare(&attachment.cancelled, limit) {
        Ok(prepared) => prepared,
        Err(error) => {
            if let Some(status) = attachment.cancelled_status() {
                log::info!("yinz terminal preparation for {host} cancelled: {error:#}");
                return Ok(Ended::Cancelled(status));
            }
            if limit.is_some_and(|limit| Instant::now() >= limit) {
                log::error!("preparing {host} outlasted the capture: {error:#}");
                return Err(crate::session::Recorder::new(args.record.as_deref())
                    .before_first_repaint("Capture duration elapsed"));
            }
            return Err(error);
        },
    };
    if !attachment.attach() {
        drop(prepared);
        return Ok(Ended::Cancelled(
            attachment
                .cancelled_status()
                .unwrap_or(yinz_client::INTERRUPTED_EXIT_STATUS),
        ));
    }
    let attached = prepared
        .connect()
        .and_then(|stream| {
            crate::session::forwarded(
                stream,
                Some(prepared.host().to_owned()),
                Some(prepared.over_quic()),
                prepared.session().as_str().to_owned(),
                args,
                &Default::default(),
                args.opening_size(),
                // A capture ends on a lost forward, so its writes stay unbounded.
                crate::session::Limits::default(),
                // A capture never takes part in updates.
                crate::session::Participation::Declined,
            )
        })
        .and_then(|connection| crate::session::headless_since(connection, args, started));
    drop(prepared);
    attached.map(|()| Ended::Normally)
}
