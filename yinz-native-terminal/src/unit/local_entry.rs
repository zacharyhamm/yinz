//! Runs a graphical entry without a desktop: its wired window goes to a test's driver in place of
//! the event loop, see [`Runner`].
use super::*;
use std::cell::Cell;

/// What stands in for the event loop: the window as its entry wired it, before any session is
/// opened, the wakes posted to it and the host its session would open as. winit's `exiting` is not
/// imitated; a driver that needs it calls [`App::release_run`].
type Driver = Box<dyn FnOnce(&mut App, &Receiver<u64>, Host) -> Result<()>>;

thread_local! {
    static DRIVER: Cell<Option<Driver>> = const { Cell::new(None) };
}

pub(super) struct Observed {
    driver: Driver,
    wake: mpsc::Sender<u64>,
    wakes: Receiver<u64>,
}

impl Observed {
    /// The driver [`drive`] installed for the next window of this thread.
    pub(super) fn take() -> Option<Self> {
        let driver = DRIVER.take()?;
        let (wake, wakes) = mpsc::channel();
        Some(Self {
            driver,
            wake,
            wakes,
        })
    }

    pub(super) fn wake(&self) -> ReaderWake {
        let wake = self.wake.clone();
        Arc::new(move |id| wake.send(id).is_ok())
    }

    pub(super) fn run(self, app: &mut App, host: Host) -> Result<()> {
        (self.driver)(app, &self.wakes, host)
    }
}

/// Run the entry `open` with `driver` in place of its window's event loop.
pub(super) fn drive<T>(
    open: impl FnOnce() -> Result<T>,
    driver: impl FnOnce(&mut App, &Receiver<u64>, Host) -> Result<()> + 'static,
) -> Result<T> {
    DRIVER.set(Some(Box::new(driver)));
    let ended = open();
    let undriven = DRIVER.take().is_some();
    let ended = ended?;
    anyhow::ensure!(!undriven, "expected graphical window startup");
    Ok(ended)
}

/// [`drive`] `open` and return what `read` sees of its window, which then ends.
fn inspect<R: 'static>(
    open: impl FnOnce() -> Result<()>,
    read: impl FnOnce(&App, Host) -> R + 'static,
) -> Result<R> {
    let (tx, rx) = mpsc::channel();
    drive(open, move |app, _, host| {
        tx.send(read(app, host))
            .map_err(|_| anyhow!("the window's observer is gone"))
    })?;
    rx.try_recv().context("read the graphical window")
}

#[cfg(test)]
pub(super) fn capture_host(open: impl FnOnce() -> Result<()>) -> Result<Host> {
    inspect(open, |_, host| host)
}

#[cfg(feature = "attachment-test-support")]
pub fn exercise_cli_window_entry(open: impl FnOnce() -> Result<()>) -> Result<()> {
    exercise_cli_window_hooks(open).map(drop)
}

/// Check that `open` enters a CLI window that takes part in updates, and return its hooks.
#[cfg(feature = "attachment-test-support")]
pub fn exercise_cli_window_hooks(
    open: impl FnOnce() -> Result<()>,
) -> Result<Option<crate::RemoteHooks>> {
    let (host, hooks) = inspect(open, |app, host| (host, app.hooks))?;
    anyhow::ensure!(
        matches!(host, Host::YinzCli),
        "CLI must enable local update participation"
    );
    Ok(hooks)
}

/// What the tests of the graphical entries share. An entry subscribes to signals, whose handlers
/// belong to the process, so each of these tests runs in a re-executed one.
#[cfg(test)]
pub(super) mod route {
    use super::*;
    use crate::remote::{Reattach, RemoteExit, RemoteHooks};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use yinz_client::remote_sessions::{PreparedRemote, RemoteTarget};
    use yinz_client::update::resume::{
        open_input, BoundRecord, Direction, ExecutableIdentity, Executables, NativeInput,
    };
    use yinz_types::update_client::{NativeClaim, NativeGrant};

    pub(in crate::window) const SIGTERM_STATUS: i32 = 143;

    thread_local! {
        /// What the window thread's next call of the `reattach` hook returns.
        static REATTACH: RefCell<Option<Reattach>> = const { RefCell::new(None) };
        static ASKED: RefCell<Vec<(String, crate::RemoteSettings)>> =
            const { RefCell::new(Vec::new()) };
    }
    static PUBLISHED: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    /// The `prepare` hook runs on a window's connecting thread, so its answers are found by the
    /// socket directory of the window that asks. Each test's window has its own.
    static PREPARE: Mutex<BTreeMap<PathBuf, Preparing>> = Mutex::new(BTreeMap::new());

    /// What one window's `prepare` hook was asked for, and what its next call does.
    #[derive(Default)]
    struct Preparing {
        answer: Option<PrepareAnswer>,
        asked: Vec<PrepareAsked>,
    }

    /// Prepares the forward to a target, with the settings, by the deadline, unless cancelled.
    type PrepareAnswer = Box<
        dyn FnOnce(
                RemoteTarget,
                &crate::RemoteSettings,
                Instant,
                &AtomicBool,
            ) -> Result<PreparedRemote>
            + Send,
    >;
    type PrepareAsked = (String, RemoteTarget, crate::RemoteSettings);

    fn prepare(
        paths: &yinz_runtime::RuntimePaths,
        host: &str,
        target: RemoteTarget,
        settings: &crate::RemoteSettings,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<PreparedRemote> {
        let answer = {
            let mut windows = PREPARE.lock().unwrap();
            let window = windows.entry(paths.socket_dir().to_owned()).or_default();
            window
                .asked
                .push((host.to_owned(), target.clone(), settings.clone()));
            window.answer.take()
        };
        match answer {
            Some(answer) => answer(target, settings, deadline, cancelled),
            None => Err(anyhow!("prepare {host}")),
        }
    }

    /// A launcher's hooks. `terminate` fails the re-executed test: no window here may outlast its
    /// grace.
    pub(in crate::window) const HOOKS: RemoteHooks = RemoteHooks {
        reattach: |_, host, settings| {
            ASKED.with_borrow_mut(|asked| asked.push((host.clone(), settings)));
            REATTACH
                .take()
                .unwrap_or_else(|| Arc::new(move |_, _, _| Err(anyhow!("reattach to {host}"))))
        },
        prepare,
        exit: RemoteExit {
            publish: |status| PUBLISHED.lock().unwrap().push(status),
            terminate: |status| {
                eprintln!("the window was terminated with {status}");
                std::process::exit(97)
            },
        },
    };

    /// The statuses published since the last call.
    pub(in crate::window) fn published() -> Vec<i32> {
        std::mem::take(&mut PUBLISHED.lock().unwrap())
    }

    /// The hosts and settings the `reattach` hook was asked for since the last call.
    pub(in crate::window) fn asked() -> Vec<(String, crate::RemoteSettings)> {
        ASKED.take()
    }

    /// Let the next forward this thread's window asks for come from `reattach`.
    pub(in crate::window) fn answer_with(reattach: Reattach) {
        REATTACH.set(Some(reattach));
    }

    /// Let the next forward that `app` prepares come from `answer`.
    pub(in crate::window) fn prepare_with(
        app: &App,
        answer: impl FnOnce(
                RemoteTarget,
                &crate::RemoteSettings,
                Instant,
                &AtomicBool,
            ) -> Result<PreparedRemote>
            + Send
            + 'static,
    ) {
        let mut windows = PREPARE.lock().unwrap();
        let window = windows
            .entry(app.paths.socket_dir().to_owned())
            .or_default();
        window.answer = Some(Box::new(answer));
    }

    /// What the `prepare` hook was asked for by `app` since the last call.
    pub(in crate::window) fn prepare_asked(app: &App) -> Vec<PrepareAsked> {
        PREPARE
            .lock()
            .unwrap()
            .get_mut(app.paths.socket_dir())
            .map_or_else(Vec::new, |window| std::mem::take(&mut window.asked))
    }

    /// A [`Reattach`] that hands out `forward` once, after `ready` returns.
    pub(in crate::window) fn forward_after(
        forward: yinz_client::remote_sessions::PreparedRemote,
        ready: impl FnOnce() + Send + 'static,
    ) -> Reattach {
        let answer = Mutex::new(Some((forward, ready)));
        Arc::new(move |_, _, _| {
            let (forward, ready) = answer.lock().unwrap().take().context("a second attempt")?;
            ready();
            Ok(forward)
        })
    }

    /// Stage a switch to the session "work" on the SSH host "other" over what `reattach` prepares.
    pub(in crate::window) fn stage_remote(app: &mut App, reattach: Reattach) -> u64 {
        answer_with(reattach);
        let id = app.next_connection_id;
        app.next_connection_id += 1;
        let staged = PendingSwitch::stage_remote(app, id, "other".into(), "work".into()).unwrap();
        app.pending_switch = Some(staged);
        id
    }

    /// [`drive`] with [`HOOKS`]' window kept from being terminated by a slow machine.
    pub(in crate::window) fn enter<T>(
        open: impl FnOnce() -> Result<T>,
        driver: impl FnOnce(&mut App, &Receiver<u64>) + 'static,
    ) -> Result<T> {
        crate::remote::TEST_SIGNAL_GRACE.set(Some(Duration::from_secs(600)));
        drive(open, move |app, wakes, _| {
            assert_unconnected(app);
            driver(app, wakes);
            Ok(())
        })
    }

    /// The entry reached no desktop clipboard and attached to nothing before its loop.
    fn assert_unconnected(app: &App) {
        assert!(app.clipboard.lock().unwrap().in_memory_mode());
        assert!(app.sender.is_none() && app.prepared.is_none() && app.pending_switch.is_none());
        assert!(app.connecting.is_none() && app.picker.is_none());
    }

    /// The window holds [`HOOKS`], told apart by calling each one, and handles signals.
    pub(in crate::window) fn assert_hooked(app: &App) {
        let hooks = app.hooks.expect("the window has no hooks");
        let (never, now) = (AtomicBool::new(false), Instant::now());
        let reattach = (hooks.reattach)(&app.paths, "elsewhere".into(), Default::default());
        let error = reattach("work", &never, now).unwrap_err();
        assert_eq!(error.to_string(), "reattach to elsewhere");
        let target = yinz_client::remote_sessions::RemoteTarget::Attach("work".into());
        let settings = Default::default();
        let error =
            (hooks.prepare)(&app.paths, "elsewhere", target, &settings, now, &never).unwrap_err();
        assert_eq!(error.to_string(), "prepare elsewhere");
        prepare_asked(app);
        published();
        (hooks.exit.publish)(7);
        assert_eq!(published(), [7]);
        assert!(app.attachment.is_some());
        asked();
    }

    pub(in crate::window) fn assert_unhooked(app: &App) {
        assert!(app.hooks.is_none() && app.attachment.is_none());
    }

    /// Send this process SIGTERM and deliver wakes, as the event loop does, until the window
    /// exits for it. Without a subscription the signal ends the re-executed test.
    pub(in crate::window) fn signal(app: &mut App, wakes: &Receiver<u64>) {
        use nix::sys::signal::{kill, Signal};
        kill(nix::unistd::Pid::this(), Signal::SIGTERM).unwrap();
        let mut exited = false;
        while !exited {
            let id = wakes
                .recv_timeout(yinz_test_support::default_timeout())
                .expect("the signal woke no window");
            app.dispatch_user_event(id, || exited = true);
        }
        assert_eq!(app.cancelled, Some(SIGTERM_STATUS));
    }

    /// How a successor's run ends before its promotion.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(in crate::window) enum Ending {
        Signal,
        /// winit could not create the window.
        NoWindow,
        Close,
    }

    impl Ending {
        pub(in crate::window) const ALL: [Self; 3] = [Self::Signal, Self::NoWindow, Self::Close];

        /// End the run as the event loop does, `exiting` included.
        pub(in crate::window) fn drive(self, app: &mut App, wakes: &Receiver<u64>) {
            let mut exited = false;
            match self {
                Self::Signal => {
                    signal(app, wakes);
                    exited = true;
                },
                Self::NoWindow => app.open_failed(anyhow!("no window"), || exited = true),
                Self::Close => app
                    .event(WindowEvent::CloseRequested, || exited = true)
                    .unwrap(),
            }
            assert!(exited, "{self:?}");
            // A close withdraws the claim itself. The others leave that to `exiting`.
            assert_eq!(app.reopen.is_some(), self != Self::Close, "{self:?}");
            app.release_run();
            assert!(app.reopen.is_none());
        }

        pub(in crate::window) fn assert_reported(self, ended: Result<i32>) {
            match self {
                Self::Signal => {
                    assert_eq!(ended.unwrap(), SIGTERM_STATUS);
                    assert_eq!(published(), [SIGTERM_STATUS]);
                },
                Self::NoWindow => assert_eq!(ended.unwrap_err().to_string(), "no window"),
                Self::Close => assert_eq!(ended.unwrap(), yinz_client::INTERRUPTED_EXIT_STATUS),
            }
        }
    }

    /// The CLI's v3 state, without what would load the desktop's fonts.
    pub(in crate::window) fn resume_state() -> resume::NativeResume {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../src/unit/fixtures/client-resume-native-v3.json"
        ))
        .unwrap();
        let mut state: resume::NativeResume =
            serde_json::from_value(fixture["state"].clone()).unwrap();
        state.clipboard.memory = true;
        state.settings.system_fonts = Some(false);
        state.fonts = effective_font_options(&state.settings, state.zoom, state.scale);
        state
    }

    /// The bound record of a window that is being replaced, and the input that admits its
    /// successor's current attempt.
    pub(in crate::window) struct BoundRoute {
        pub(in crate::window) record: BoundRecord,
        pub(in crate::window) path: PathBuf,
        pub(in crate::window) grant: NativeGrant,
        pub(in crate::window) input: NativeInput,
    }

    /// Write `state` as a bound record under `root`.
    pub(in crate::window) fn bound_route(
        root: &std::path::Path,
        state: &resume::NativeResume,
    ) -> BoundRoute {
        let running = ExecutableIdentity::current().unwrap();
        let records = root.join("records");
        std::fs::create_dir(&records).unwrap();
        std::fs::set_permissions(
            &records,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let copy: resume::NativeResume =
            serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
        let mut record = copy
            .write_bound_in(
                &records,
                Executables {
                    forward: running,
                    rollback: running,
                },
            )
            .unwrap();
        let claim = NativeClaim {
            attempt: uuid::Uuid::new_v4(),
            generation: 3,
            destination: yinz_types::session_update::ServerIdentity {
                server_pid: 1,
                server_instance: "successor-test-destination".into(),
            },
        };
        let ticket = record.authorize(Direction::Forward, &claim).unwrap();
        let path = record.path();
        let input = open_input(&path, &ticket).unwrap();
        let grant = NativeGrant {
            revision: yinz_types::update_client::NATIVE_RESUME_REVISION,
            operation: state.operation.to_string(),
            source_client: state.source_client,
            claim: input.grant().clone(),
        };
        BoundRoute {
            record,
            path,
            grant,
            input,
        }
    }

    /// Listen on the socket of the running session `state` names and answer the one probe that
    /// admission makes. The caller accepts whatever connects after it.
    pub(in crate::window) fn answer_probe(
        paths: &yinz_runtime::RuntimePaths,
        state: &resume::NativeResume,
    ) -> std::os::unix::net::UnixListener {
        use interprocess::os::unix::uds_local_socket::Stream;
        let socket = paths
            .socket_path(state.target.name.as_ref().unwrap())
            .unwrap();
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let probed = listener.try_clone().unwrap();
        std::thread::spawn(move || {
            let (probe, _) = probed.accept().unwrap();
            let mut receiver = yinz_ipc::ipc::IpcReceiverWithContext::<ClientToServerMsg>::new(
                Stream::from(probe).into(),
            );
            let mut sender = receiver.get_sender::<ServerToClientMsg>().unwrap();
            assert!(matches!(
                receiver.recv_client_msg().msg(),
                Some((ClientToServerMsg::ConnStatus, _))
            ));
            sender
                .send_server_msg(super::super::tests::advertisement(None))
                .unwrap();
        });
        listener
    }
}
