use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::ClientScreen;
use yinz_cli::setup::Setup;
use yinz_client::os_input_output::SignalEvent;
use yinz_client::ClientInfo;
use yinz_ipc::ipc::{
    ClientToServerMsg, IpcReceiverWithContext, IpcSenderWithContext, ServerToClientMsg,
};
use yinz_types::input::actions::Action;
use yinz_types::input::options::Options;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::Size;
use {yinz_cli::args::CliAction, yinz_cli::args::CliArgs};
use {yinz_types::data::LayoutInfo, yinz_types::data::SessionConnection};

use crate::client_screen::GridSnapshot;
use crate::fake_client_os_api::{FakeClientHandle, FakeClientOsApi};
use crate::fake_pty::FakePtyHandle;
use crate::fake_server_os_api::FakeServerOsApi;
use crate::{keys, test_env};

const GUEST_MODAL_TITLE: &str = "Nested Yinz session detected";

pub struct TestRunner {
    restored_observer: Option<yinz_server::RestoredAgentObserver>,
    size: Size,
    extra_config_kdl: String,
    config_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    layout: Option<LayoutInfo>,
    env: std::collections::HashMap<String, String>,
    stdout_tap: Option<crossbeam::channel::Sender<Vec<u8>>>,
    skip_concurrency_slot: bool,
    timezone: Option<Option<String>>,
    refuse_sdk_builtins: bool,
}

impl TestRunner {
    pub fn new(size: Size) -> Self {
        TestRunner {
            restored_observer: None,
            size,
            extra_config_kdl: String::new(),
            config_dir: None,
            data_dir: None,
            layout: None,
            env: std::collections::HashMap::new(),
            stdout_tap: None,
            skip_concurrency_slot: false,
            timezone: None,
            refuse_sdk_builtins: false,
        }
    }

    /// Make the in-process server refuse SDK builtins, including the tab bar, as a production
    /// server without a verified executable does.
    pub fn refuse_sdk_builtins(mut self) -> Self {
        self.refuse_sdk_builtins = true;
        self
    }

    /// Override the report, including an explicit missing report, without changing process TZ.
    pub fn with_timezone(mut self, timezone: Option<&str>) -> Self {
        self.timezone = Some(timezone.map(str::to_owned));
        self
    }

    /// The config directory used for config.d and plugins, isolated for each fixture.
    pub fn with_config_dir(mut self, config_dir: PathBuf) -> Self {
        self.config_dir = Some(config_dir);
        self
    }

    /// A private data directory for tests that mutate persistent host files.
    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = Some(data_dir);
        self
    }

    pub fn with_config(mut self, extra_config_kdl: &str) -> Self {
        self.extra_config_kdl.push('\n');
        self.extra_config_kdl.push_str(extra_config_kdl);
        self
    }

    pub fn with_restored_observer(mut self, observer: yinz_server::RestoredAgentObserver) -> Self {
        self.restored_observer = Some(observer);
        self
    }

    pub fn with_layout(mut self, layout: LayoutInfo) -> Self {
        self.layout = Some(layout);
        self
    }

    pub fn with_stdout_tap(mut self, sender: crossbeam::channel::Sender<Vec<u8>>) -> Self {
        self.stdout_tap = Some(sender);
        self
    }

    pub fn skip_concurrency_slot(mut self) -> Self {
        self.skip_concurrency_slot = true;
        self
    }

    pub fn start(self) -> TestSession {
        self.start_session(None)
    }

    /// Run the server in its own process, from its verified image. Use real PTYs with a
    /// scripted shell.
    /// The session ends only after every other child of this process, so end in-process sessions
    /// before it.
    pub fn start_with_plugin_server(self, script: &str) -> TestSession {
        let shell = test_env::init().join(test_env::unique_session_name());
        yinz_test_support::write_warm_script(&shell, script);
        self.start_with_plugin_server_and_shell(&shell)
    }

    /// As `start_with_plugin_server`, with a shell that the test owns and can break.
    pub fn start_with_plugin_server_and_shell(self, shell: &std::path::Path) -> TestSession {
        use std::os::unix::process::CommandExt;
        let binary = yinz_server::plugin_testing::binary().unwrap();
        let mut server = std::process::Command::new(binary);
        // Nextest cancels the test's process group. The server must survive
        // to see EOF on stdin and stop the independently supervised panes.
        server
            .process_group(0)
            .arg("--plugin-test-server")
            .env_remove("YINZ_TEST_WORKER_BINARY")
            .env_remove("YINZ_TEST_WORKER_GENERATION")
            .env("YINZ_TEST_CACHE_DIR", test_env::paths().cache_dir());
        self.with_config(&format!("default_shell \"{}\"", shell.display()))
            .start_session(Some(server))
    }

    fn start_session(self, server: Option<std::process::Command>) -> TestSession {
        test_env::init();
        let session_name = test_env::unique_session_name();
        let config_path = test_env::write_config(&session_name, &self.extra_config_kdl);
        let data_dir = self
            .data_dir
            .unwrap_or_else(|| test_env::init().join("data"));

        let cli_args = CliArgs {
            config: Some(config_path),
            config_dir: self.config_dir.clone(),
            data_dir: Some(data_dir),
            ..Default::default()
        };
        let (config, default_layout_info, config_options, _, _) =
            Setup::from_cli_args(&cli_args, &test_env::paths())
                .expect("failed to load harness config");

        let concurrency_slot = if self.skip_concurrency_slot {
            None
        } else {
            test_env::acquire_concurrency_slot()
        };

        let mut fake_server_os_api = FakeServerOsApi::default();
        fake_server_os_api.refuse_sdk_builtins = self.refuse_sdk_builtins;
        let server_thread: Arc<Mutex<Option<JoinHandle<()>>>> = Arc::new(Mutex::new(None));
        let mut server_owner = None;
        let server_spawner: Box<dyn FnOnce(PathBuf) + Send> = if let Some(mut server) = server {
            let thread = server_thread.clone();
            // Closing the pipe also shuts down the server if the test unwinds.
            let (reader, writer) = std::io::pipe().unwrap();
            server_owner = Some(writer);
            server.stdin(reader).env("YINZ_SESSION_NAME", &session_name);
            Box::new(move |socket| {
                // PTY hosts can outlive the server. Each nextest process owns one such session.
                #[cfg(target_os = "linux")]
                let was_subreaper = {
                    let previous = nix::sys::prctl::get_child_subreaper().unwrap();
                    nix::sys::prctl::set_child_subreaper(true).unwrap();
                    previous
                };
                let mut child = server.arg(socket).spawn().unwrap();
                *thread.lock().unwrap() = Some(std::thread::spawn(move || {
                    let status = child.wait().unwrap();
                    #[cfg(target_os = "linux")]
                    {
                        use nix::errno::Errno;
                        loop {
                            match nix::sys::wait::waitpid(None, None) {
                                Ok(_) | Err(Errno::EINTR) => {},
                                Err(Errno::ECHILD) => break,
                                Err(error) => panic!("reap plugin server descendants: {error}"),
                            }
                        }
                        nix::sys::prctl::set_child_subreaper(was_subreaper).unwrap();
                    }
                    assert!(status.success());
                }));
            })
        } else {
            in_process_server_spawner(
                fake_server_os_api.clone(),
                &server_thread,
                self.restored_observer.clone(),
            )
        };

        let (fake_client_os_api, fake_client_handle) =
            FakeClientOsApi::new_with_env(self.size, Some(server_spawner), self.env);
        let fake_client_os_api = if let Some(timezone) = self.timezone {
            fake_client_os_api.with_timezone(timezone)
        } else {
            fake_client_os_api
        };
        if let Some(stdout_tap) = self.stdout_tap {
            fake_client_handle.client_screen.set_stdout_tap(stdout_tap);
        }
        let layout_info = self.layout.or(default_layout_info);
        let client_thread = spawn_client_thread(
            fake_client_os_api,
            cli_args.clone(),
            config.clone(),
            config_options.clone(),
            ClientInfo::New(session_name.clone().into(), layout_info, None),
            None,
        );

        TestSession {
            restored_observer: self.restored_observer,
            session_name,
            size: self.size,
            cli_args,
            config,
            config_options,
            fake_server_os_api,
            server_thread,
            server_owner,
            main_client: TestClient {
                fake_client_handle,
                thread: Some(client_thread),
            },
            _concurrency_slot: concurrency_slot,
        }
    }
}

fn in_process_server_spawner(
    fake_server_os_api: FakeServerOsApi,
    server_thread: &Arc<Mutex<Option<JoinHandle<()>>>>,
    observer: Option<yinz_server::RestoredAgentObserver>,
) -> Box<dyn FnOnce(std::path::PathBuf) + Send> {
    let server_thread = server_thread.clone();
    Box::new(move |socket_path: std::path::PathBuf| {
        let install_panic_hook = false;
        let join_handle = std::thread::Builder::new()
            .name("in_process_yinz_server".to_string())
            .spawn(move || {
                yinz_server::start_server_impl(
                    test_env::paths(),
                    observer,
                    Box::new(fake_server_os_api),
                    socket_path,
                    install_panic_hook,
                );
            })
            .unwrap();
        *server_thread.lock().unwrap() = Some(join_handle);
    })
}

/// A local CLI pane request with default placement and no overrides.
pub fn new_pane_cli_action(
    command: &[&str],
    floating: bool,
    close_on_exit: bool,
    start_suspended: bool,
    block_until_exit: bool,
) -> CliAction {
    CliAction::NewPane {
        direction: None,
        command: command.iter().map(|part| part.to_string()).collect(),
        plugin: None,
        cwd: None,
        floating,
        in_place: false,
        close_replaced_pane: false,
        pane_id: None,
        name: None,
        close_on_exit,
        start_suspended,
        // Local. A pane on another machine needs a real ssh and a real machine
        // to be on, neither of which this in-process harness has — that is what
        // `yinz-server/tests/remote_pane_ssh.rs` is for.
        remote_host: None,

        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        x: None,
        y: None,
        width: None,
        height: None,
        pinned: None,
        overlay: None,
        modal: None,
        stacked: false,
        blocking: false,
        block_until_exit_success: false,
        block_until_exit_failure: false,
        block_until_exit,
        unblock_condition: None,
        near_current_pane: false,
        no_focus: false,
        borderless: None,
        tab_id: None,
    }
}

fn referenced_contents_files(layout: &str) -> impl Iterator<Item = &str> {
    layout
        .match_indices("contents_file=\"")
        .filter_map(|(start, marker)| {
            let rest = &layout[start + marker.len()..];
            rest.find('"').map(|end| &rest[..end])
        })
}

fn spawn_client_thread(
    fake_client_os_api: FakeClientOsApi,
    cli_args: CliArgs,
    config: yinz_config::config::Config,
    config_options: Options,
    client_info: ClientInfo,
    pane_id_to_focus: Option<yinz_types::data::PaneId>,
) -> JoinHandle<yinz_client::ClientOutcome> {
    std::thread::Builder::new()
        .name("in_process_yinz_client".to_string())
        .spawn(move || {
            let tab_number_to_focus = None;
            let is_a_reconnect = false;
            let start_detached_and_exit = false;
            yinz_client::start_client(
                test_env::paths(),
                Box::new(fake_client_os_api),
                cli_args,
                config,
                config_options,
                client_info,
                tab_number_to_focus,
                pane_id_to_focus,
                is_a_reconnect,
                start_detached_and_exit,
                None, // startup cancellation
            )
        })
        .unwrap()
}

pub struct TestClient {
    fake_client_handle: FakeClientHandle,
    thread: Option<JoinHandle<yinz_client::ClientOutcome>>,
}

#[derive(Clone)]
pub struct GuestResizer {
    size: Arc<Mutex<Size>>,
    signal_tx: crossbeam::channel::Sender<SignalEvent>,
}

impl GuestResizer {
    pub fn resize(&self, new_size: Size) -> bool {
        *self.size.lock().unwrap() = new_size;
        self.signal_tx.send(SignalEvent::Resize).is_ok()
    }
}

impl TestClient {
    pub fn send_stdin(&self, bytes: &[u8]) {
        self.fake_client_handle
            .stdin_tx
            .send(bytes.to_vec())
            .expect("client stdin closed");
    }

    pub fn resize(&self, new_size: Size) {
        *self.fake_client_handle.size.lock().unwrap() = new_size;
        let _ = self.fake_client_handle.signal_tx.send(SignalEvent::Resize);
    }

    pub fn wait_until(
        &self,
        what: &str,
        predicate: impl Fn(&GridSnapshot) -> bool,
    ) -> GridSnapshot {
        self.fake_client_handle
            .client_screen
            .wait_until(what, predicate)
    }

    pub fn wait_until_raw_output(&self, what: &str, predicate: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        self.fake_client_handle
            .client_screen
            .wait_until_raw_output(what, predicate)
    }

    pub fn snapshot(&self) -> GridSnapshot {
        self.fake_client_handle.client_screen.snapshot()
    }

    /// See [`ClientScreen::frames_after`](crate::ClientScreen::frames_after).
    pub fn frames_after(&self, start: usize) -> Vec<(Instant, GridSnapshot)> {
        self.fake_client_handle.client_screen.frames_after(start)
    }

    pub fn raw_bytes(&self) -> Vec<u8> {
        self.fake_client_handle.client_screen.raw_bytes()
    }

    pub fn received_server_messages(&self) -> Vec<String> {
        self.fake_client_handle.received_server_messages()
    }

    /// Block until the names of the server messages this client received, in order,
    /// satisfy `predicate`.
    pub fn wait_for_server_messages(&self, what: &str, predicate: impl Fn(&[String]) -> bool) {
        self.fake_client_handle.received_server_messages.wait_until(
            what,
            crate::default_timeout(),
            |messages| predicate(messages).then_some(()),
        );
    }

    pub fn quit(mut self) {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            self.fake_client_handle.quit_client();
        }
        self.join();
    }

    fn join(&mut self) -> Option<SessionConnection> {
        self.thread.take().and_then(join_client_thread_with_timeout)
    }
}

fn join_client_thread_with_timeout(
    join_handle: JoinHandle<yinz_client::ClientOutcome>,
) -> Option<SessionConnection> {
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("nested_client_join_watchdog".to_string())
        .spawn(move || {
            let result = join_handle.join();
            let _ = done_tx.send(result);
        })
        .unwrap();
    match done_rx.recv_timeout(crate::default_timeout()) {
        Ok(Ok(outcome)) => {
            assert_eq!(outcome.exit_status, 0, "{}", outcome.exit_msg);
            outcome.reconnect_to_session
        },
        Ok(Err(_)) => panic!("client thread panicked"),
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for client thread"),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("client join watchdog disconnected")
        },
    }
}

fn join_server_thread_with_timeout(join_handle: JoinHandle<()>) -> Result<(), String> {
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("nested_server_join_watchdog".to_string())
        .spawn(move || {
            let result = join_handle.join();
            let _ = done_tx.send(result);
        })
        .map_err(|error| format!("start server join watchdog: {error}"))?;
    match done_rx.recv_timeout(crate::default_timeout()) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err("server thread panicked".into()),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "timed out waiting for server thread\n{}",
            crate::test_env::log_tail(80)
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err("server join watchdog disconnected".into())
        },
    }
}

/// Join a CLI client within the harness deadline.
///
/// A CLI action whose completion never comes back would otherwise block the test in `join` until
/// nextest kills it, which reports a bare TIMEOUT that names neither the action nor the state the
/// session was in. This panics instead, with the client's message trail and the log tail.
fn join_cli_client(
    join_handle: JoinHandle<i32>,
    what: &str,
    client_screen: Option<&ClientScreen>,
) -> i32 {
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("cli_client_join_watchdog".to_string())
        .spawn(move || {
            let _ = done_tx.send(join_handle.join());
        })
        .unwrap();
    let timeout = crate::default_timeout();
    match done_rx.recv_timeout(timeout) {
        Ok(Ok(exit_code)) => exit_code,
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "timed out after {timeout:?} waiting for the cli client running {what} to exit\n{}{}\n=== yinz log tail ({}) ===\n{}",
            client_screen
                .map(ClientScreen::server_message_tail)
                .unwrap_or_default(),
            crate::test_env::panics_so_far(),
            crate::test_env::log_file_path().display(),
            crate::test_env::log_tail(40),
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("cli client join watchdog disconnected")
        },
    }
}

/// What the CLI client wrote to standard output, then the errors it was sent, which end it. The
/// message trail alone would include replies that the client reads and does not print.
fn printed_by_cli_client(client_screen: &ClientScreen) -> String {
    let mut printed = String::from_utf8_lossy(&client_screen.raw_bytes()).into_owned();
    for message in client_screen.server_messages().lock().iter() {
        if let Some(error) = message.strip_prefix("LogError: ") {
            printed.push_str(error);
            printed.push('\n');
        }
    }
    printed
}

pub struct TestSession {
    restored_observer: Option<yinz_server::RestoredAgentObserver>,
    session_name: String,
    size: Size,
    cli_args: CliArgs,
    config: yinz_config::config::Config,
    config_options: Options,
    fake_server_os_api: FakeServerOsApi,
    server_thread: Arc<Mutex<Option<JoinHandle<()>>>>,
    server_owner: Option<std::io::PipeWriter>,
    main_client: TestClient,
    _concurrency_slot: Option<test_env::ConcurrencySlot>,
}

pub struct CliClientHandle {
    thread: JoinHandle<i32>,
    client_screen: ClientScreen,
}

/// A `yinz events` client on this session. What it was sent is read off the fake client's
/// message trail, where an `EventUpdate` is recorded with its event type and its JSON.
pub struct EventsClientHandle {
    // Kept so the client thread is owned by something; it ends with the process, since the
    // harness never ends a session.
    _thread: JoinHandle<()>,
    client: FakeClientHandle,
}

impl EventsClientHandle {
    /// Every event type streamed so far, in order.
    pub fn streamed_event_types(&self) -> Vec<String> {
        self.streamed_events()
            .into_iter()
            .map(|(event_type, _)| event_type)
            .collect()
    }

    /// Every event streamed so far, in order, as its type and the JSON it was sent as - what a
    /// real `yinz events --json` prints, one event per line.
    pub fn streamed_events(&self) -> Vec<(String, String)> {
        self.client
            .received_server_messages()
            .iter()
            .filter_map(|message| message.strip_prefix("EventUpdate: "))
            .map(|event| match event.split_once(' ') {
                Some((event_type, event_json)) => (event_type.to_owned(), event_json.to_owned()),
                None => (event.to_owned(), String::new()),
            })
            .collect()
    }

    /// Block until an event of `event_type` has been streamed.
    pub fn wait_for_event(&self, event_type: &str) {
        self.wait_for_event_matching(event_type, |_| true);
    }

    /// Wait for a report describing the expected state, rather than merely its event type.
    pub fn wait_for_event_matching(
        &self,
        event_type: &str,
        predicate: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = std::time::Instant::now() + crate::default_timeout();
        loop {
            let events = self.streamed_events();
            if let Some((_, event_json)) = events
                .iter()
                .find(|(kind, json)| kind == event_type && predicate(json))
            {
                return event_json.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for a matching {event_type} event; streamed: {events:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl CliClientHandle {
    fn new((thread, client_screen): (JoinHandle<i32>, ClientScreen)) -> Self {
        CliClientHandle {
            thread,
            client_screen,
        }
    }

    pub fn wait_for_exit(self) -> i32 {
        self.wait_for_outcome().0
    }

    /// The exit code together with what the client printed, as `run_cli_action_reporting` has it.
    pub fn wait_for_outcome(self) -> (i32, String) {
        let exit_code = join_cli_client(
            self.thread,
            "an asynchronous action",
            Some(&self.client_screen),
        );
        (exit_code, printed_by_cli_client(&self.client_screen))
    }

    /// Whether the client has already returned. A test that asserts a client is *still*
    /// waiting asks this after observing the thing that must not have released it.
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }
}

impl TestSession {
    /// Hold the PTY thread at its next metadata read until the test releases it.
    pub fn hold_next_metadata_collection(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        self.fake_server_os_api.hold_next_metadata_collection()
    }

    /// Hold the thread that sends the next output of a CLI action until the test releases it.
    pub fn hold_next_client_log(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        self.fake_server_os_api.hold_next_client_log()
    }

    pub fn run_cli_action_async(&self, action: CliAction) -> CliClientHandle {
        CliClientHandle::new(self.spawn_cli_client(action))
    }
    pub fn session_name(&self) -> &str {
        &self.session_name
    }

    pub fn session_target(&self) -> yinz_client::session_target::SessionTarget {
        yinz_client::session_target::SessionTarget::local(
            &crate::test_env::paths(),
            &self.session_name().into(),
        )
        .expect("resolve the test session's local socket")
    }

    /// Open an independent connection for agent commands or hook reports.
    pub fn agent_connection(
        &self,
    ) -> (
        IpcSenderWithContext<ClientToServerMsg>,
        IpcReceiverWithContext<ServerToClientMsg>,
    ) {
        let socket = test_env::paths().socket_dir().join(self.session_name());
        let sender = IpcSenderWithContext::new(yinz_ipc::consts::ipc_connect(&socket).unwrap());
        let receiver = sender.get_receiver().unwrap();
        receiver
            .set_recv_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        (sender, receiver)
    }

    /// Check after the caller has received the command result.
    pub fn assert_no_pty_spawn(&self) {
        self.fake_server_os_api.shared_ptys.read(|registry| {
            assert!(
                registry.spawn_queue.is_empty(),
                "{:?}",
                registry.spawn_queue
            )
        });
    }

    /// Claim the next command in worker registration order, which can differ from layout order.
    /// Use `expect_pty_spawn_for` when the test depends on a particular layout pane.
    pub fn expect_pty_spawn(&self) -> FakePtyHandle {
        let terminal_id = self
            .fake_server_os_api
            .shared_ptys
            .wait_for("a pty spawn", |fake_pty_registry| {
                fake_pty_registry.spawn_queue.pop_front()
            });
        FakePtyHandle {
            terminal_id,
            shared_ptys: self.fake_server_os_api.shared_ptys.clone(),
        }
    }

    /// Wait for a particular pane's command, independent of worker registration order.
    /// Other registrations remain available to subsequent expectations.
    pub fn expect_pty_spawn_for(
        &self,
        terminal_id: yinz_types::internal_ids::TerminalId,
    ) -> FakePtyHandle {
        self.fake_server_os_api.shared_ptys.wait_for(
            &format!("a pty spawn for terminal {terminal_id}"),
            |registry| {
                let position = registry
                    .spawn_queue
                    .iter()
                    .position(|id| *id == terminal_id)?;
                registry.spawn_queue.remove(position)
            },
        );
        FakePtyHandle {
            terminal_id,
            shared_ptys: self.fake_server_os_api.shared_ptys.clone(),
        }
    }

    /// How many panes this session let go of, and took up, as *remote* panes.
    ///
    /// The only way a test can tell which road a warp took. The pane's state
    /// travels either way in this harness, so everything else about the pane
    /// that arrives reads the same whether it went by a supervisor socket or by
    /// a broker token — and a remote pane sent down the local road would be a
    /// silent divergence from the real backend, where the two are not
    /// interchangeable at all.
    pub fn remote_warp_counts(&self) -> (usize, usize) {
        self.fake_server_os_api.shared_ptys.remote_warp_counts()
    }

    /// The session names whose orphaned pane supervisors the server asked to
    /// have swept on its way out — one entry per `KillSession` exit, none for
    /// any other exit. `quit` joins the server thread, so the list read after it
    /// is final.
    pub fn set_orphan_sweep_error(&self, error: String) {
        self.fake_server_os_api.set_orphan_sweep_error(error);
    }

    pub fn orphan_sweeps(&self) -> Vec<String> {
        self.fake_server_os_api.orphan_sweeps()
    }

    /// A handle on the next pane this session took over from another one.
    ///
    /// Deliberately not `expect_pty_spawn`: nothing was spawned. The handle
    /// carries this session's terminal id, which is new, but everything it
    /// reaches — the stdin the pane has been sent, the sizes it has been told
    /// about, whether it ever exited — is the same fake process the other
    /// session had.
    pub fn expect_adopted_pty(&self) -> FakePtyHandle {
        let terminal_id = self.fake_server_os_api.shared_ptys.expect_adoption();
        FakePtyHandle {
            terminal_id,
            shared_ptys: self.fake_server_os_api.shared_ptys.clone(),
        }
    }

    /// The client that started the session, for code that takes any client.
    pub fn main_client(&self) -> &TestClient {
        &self.main_client
    }

    pub fn send_stdin(&self, bytes: &[u8]) {
        self.main_client.send_stdin(bytes);
    }

    pub fn stdin_sender(&self) -> crossbeam::channel::Sender<Vec<u8>> {
        self.main_client.fake_client_handle.stdin_tx.clone()
    }

    pub fn resize(&self, new_size: Size) {
        self.main_client.resize(new_size);
    }

    pub fn resize_sender(&self) -> GuestResizer {
        GuestResizer {
            size: self.main_client.fake_client_handle.size.clone(),
            signal_tx: self.main_client.fake_client_handle.signal_tx.clone(),
        }
    }

    pub fn wait_until(
        &self,
        what: &str,
        predicate: impl Fn(&GridSnapshot) -> bool,
    ) -> GridSnapshot {
        self.main_client.wait_until(what, predicate)
    }

    pub fn wait_until_raw_output(&self, what: &str, predicate: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        self.main_client.wait_until_raw_output(what, predicate)
    }

    /// Extract a value from the current grid as soon as the requested content appears.
    pub fn wait_for_grid<T>(&self, what: &str, observe: impl Fn(&GridSnapshot) -> Option<T>) -> T {
        self.main_client
            .fake_client_handle
            .client_screen
            .wait_for_grid(what, observe)
    }

    pub fn snapshot(&self) -> GridSnapshot {
        self.main_client.snapshot()
    }

    /// See [`ClientScreen::frames_after`](crate::ClientScreen::frames_after).
    pub fn frames_after(&self, start: usize) -> Vec<(Instant, GridSnapshot)> {
        self.main_client.frames_after(start)
    }

    pub fn raw_bytes(&self) -> Vec<u8> {
        self.main_client.raw_bytes()
    }

    pub fn received_server_messages(&self) -> Vec<String> {
        self.main_client.received_server_messages()
    }

    pub fn wait_for_server_messages(&self, what: &str, predicate: impl Fn(&[String]) -> bool) {
        self.main_client.wait_for_server_messages(what, predicate)
    }

    pub fn wait_for_app_load(&self) -> GridSnapshot {
        self.main_client.wait_until("app to load", |grid_snapshot| {
            (grid_snapshot.status_bar_appears() || grid_snapshot.contains("Descend:"))
                && grid_snapshot.tab_bar_appears()
                && (grid_snapshot.cursor.is_some() || grid_snapshot.contains(GUEST_MODAL_TITLE))
        })
    }

    pub fn written_files(&self) -> std::collections::HashMap<String, String> {
        self.fake_server_os_api.written_files()
    }

    pub fn take_session_switch(&mut self) -> SessionConnection {
        self.main_client
            .join()
            .expect("client did not request a session switch")
    }

    pub fn attach_client(&self, size: Size) -> TestClient {
        self.attach_client_with_focus(size, None)
    }

    pub fn attach_client_with_focus(
        &self,
        size: Size,
        pane: Option<yinz_types::data::PaneId>,
    ) -> TestClient {
        self.attach_client_options(size, pane, |client| client)
    }

    pub fn attach_client_with_timezone(&self, size: Size, timezone: Option<&str>) -> TestClient {
        let timezone = timezone.map(str::to_owned);
        self.attach_client_options(size, None, |client| client.with_timezone(timezone))
    }

    /// Attach a client that says this about its connection. A real one over SSH would need a host.
    pub fn attach_client_with_over_ssh(&self, size: Size, over_ssh: Option<bool>) -> TestClient {
        self.attach_client_options(size, None, |client| client.with_over_ssh(over_ssh))
    }

    /// Attach a client whose own configuration options (its config file and command line)
    /// are `options`, on top of the harness options.
    pub fn attach_client_with_config_options(&self, size: Size, options: Options) -> TestClient {
        let (fake_client_os_api, fake_client_handle) = FakeClientOsApi::new(size, None);
        let options = self.config_options.merge(options);
        let thread = spawn_client_thread(
            fake_client_os_api,
            self.cli_args.clone(),
            self.config.clone(),
            options.clone(),
            ClientInfo::Attach(self.session_name.clone().into(), options),
            None,
        );
        TestClient {
            fake_client_handle,
            thread: Some(thread),
        }
    }

    fn attach_client_options(
        &self,
        size: Size,
        pane: Option<yinz_types::data::PaneId>,
        customize: impl FnOnce(FakeClientOsApi) -> FakeClientOsApi,
    ) -> TestClient {
        let (fake_client_os_api, fake_client_handle) = FakeClientOsApi::new(size, None);
        let thread = spawn_client_thread(
            customize(fake_client_os_api),
            self.cli_args.clone(),
            self.config.clone(),
            self.config_options.clone(),
            ClientInfo::Attach(
                self.session_name.clone().into(),
                self.config_options.clone(),
            ),
            pane,
        );
        TestClient {
            fake_client_handle,
            thread: Some(thread),
        }
    }

    pub fn attach_watcher(&self, size: Size) -> TestClient {
        let (fake_client_os_api, fake_client_handle) = FakeClientOsApi::new(size, None);
        let thread = spawn_client_thread(
            fake_client_os_api,
            self.cli_args.clone(),
            self.config.clone(),
            self.config_options.clone(),
            ClientInfo::Watch(
                self.session_name.clone().into(),
                self.config_options.clone(),
            ),
            None,
        );
        TestClient {
            fake_client_handle,
            thread: Some(thread),
        }
    }

    pub fn run_cli_action(&self, cli_action: CliAction) -> i32 {
        self.run_cli_action_reporting(cli_action).0
    }

    /// Run a cli action and return its exit code together with what it printed.
    ///
    /// Some actions answer in prose rather than in state — a warp that is refused
    /// says why, and the wording is the whole of what the user gets — so a test
    /// that only saw the exit code could not tell one refusal from another.
    pub fn run_cli_action_reporting(&self, cli_action: CliAction) -> (i32, String) {
        self.run_cli_action_reporting_with_stdin(cli_action, None)
    }

    /// Run a cli action as a program in `pane` would, which the production CLI knows from its
    /// environment.
    pub fn run_cli_action_in_pane(&self, cli_action: CliAction, pane: &FakePtyHandle) -> i32 {
        let what = format!("{cli_action:?}");
        let actions = self.actions_from_cli(cli_action);
        let (handle, client_screen) =
            self.spawn_cli_client_with_actions(actions, None, Some(pane.terminal_id));
        join_cli_client(handle, &what, Some(&client_screen))
    }

    /// `Some` supplies nonterminal stdin, including an empty stream that immediately reaches EOF.
    pub fn run_cli_action_reporting_with_stdin(
        &self,
        cli_action: CliAction,
        stdin: Option<&str>,
    ) -> (i32, String) {
        let what = format!("{cli_action:?}");
        let (handle, client_screen) = self.spawn_cli_client_with_stdin(cli_action, stdin);
        let exit_code = join_cli_client(handle, &what, Some(&client_screen));
        (exit_code, printed_by_cli_client(&client_screen))
    }

    /// Run actions already built - what a CLI action turns into after it has read its own
    /// inputs, for the one CLI action a test cannot drive through `CliAction`: `agent-report
    /// --hook-json` reads the event off stdin, which an in-process client has no way to fake.
    pub fn run_actions_reporting(&self, actions: Vec<Action>) -> (i32, String) {
        let what = format!("{actions:?}");
        let (handle, client_screen) = self.spawn_cli_client_with_actions(actions, None, None);
        let exit_code = join_cli_client(handle, &what, Some(&client_screen));
        (exit_code, printed_by_cli_client(&client_screen))
    }

    fn spawn_cli_client(&self, cli_action: CliAction) -> (JoinHandle<i32>, ClientScreen) {
        self.spawn_cli_client_with_stdin(cli_action, None)
    }

    fn spawn_cli_client_with_stdin(
        &self,
        cli_action: CliAction,
        stdin: Option<&str>,
    ) -> (JoinHandle<i32>, ClientScreen) {
        // The production CLI sends the explicit notification target as the caller pane.
        let caller = match &cli_action {
            CliAction::Notify { pane_id, .. } => pane_id.map(TerminalId::new),
            _ => None,
        };
        let actions = self.actions_from_cli(cli_action);
        self.spawn_cli_client_with_actions(actions, stdin, caller)
    }

    fn actions_from_cli(&self, cli_action: CliAction) -> Vec<Action> {
        yinz_cli::actions::actions_from_cli(
            cli_action,
            yinz_cli::actions::PathResolution::Local(Box::new(|| {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
            })),
            Some(self.config.clone()),
        )
        .expect("failed to build cli actions")
    }

    fn spawn_cli_client_with_actions(
        &self,
        actions: Vec<Action>,
        stdin: Option<&str>,
        caller: Option<TerminalId>,
    ) -> (JoinHandle<i32>, ClientScreen) {
        let (fake_client_os_api, fake_client_handle) = FakeClientOsApi::new(self.size, None);
        let fake_client_os_api = fake_client_os_api.with_cli_stdin(stdin);
        let client_screen = fake_client_handle.client_screen.clone();
        let session_name = self.session_name.clone();
        let handle = std::thread::Builder::new()
            .name("in_process_cli_client".to_string())
            .spawn(move || {
                yinz_client::cli_client::start_cli_client(
                    Box::new(fake_client_os_api),
                    &test_env::paths(),
                    &yinz_types::internal_ids::SessionName::new(&session_name),
                    actions,
                    caller,
                )
            })
            .unwrap();
        (handle, client_screen)
    }

    pub fn save_session(&self) {
        self.run_cli_action(CliAction::SaveSession);
    }

    pub fn wait_for_serialized_session(&self) {
        let session_dir = test_env::paths().session_info_folder(
            &yinz_types::internal_ids::SessionName::new(&self.session_name),
        );
        let deadline = std::time::Instant::now() + crate::default_timeout();
        loop {
            if let Ok(checkpoint) =
                yinz_runtime::session_checkpoint::SessionCheckpoint::read(&session_dir)
            {
                let layout_path = checkpoint.layout_path();
                if let Ok(layout) = std::fs::read_to_string(&layout_path)
                    && referenced_contents_files(&layout)
                        .all(|name| layout_path.parent().unwrap().join(name).exists())
                {
                    return;
                }
            }
            if std::time::Instant::now() >= deadline {
                panic!(
                    "timed out waiting for session serialization in {}",
                    session_dir.display()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// The layout the session has checkpointed once it satisfies `predicate`: periodic saves can
    /// lag whatever changed the session.
    pub fn wait_for_serialized_layout(
        &self,
        what: &str,
        predicate: impl Fn(&str) -> bool,
    ) -> String {
        let session_dir = test_env::paths().session_info_folder(
            &yinz_types::internal_ids::SessionName::new(&self.session_name),
        );
        let deadline = std::time::Instant::now() + crate::default_timeout();
        let mut last_seen = None;
        loop {
            if let Ok(checkpoint) =
                yinz_runtime::session_checkpoint::SessionCheckpoint::read(&session_dir)
                && let Ok(layout) = std::fs::read_to_string(checkpoint.layout_path())
            {
                if predicate(&layout) {
                    return layout;
                }
                last_seen = Some(layout);
            }
            if std::time::Instant::now() >= deadline {
                panic!("timed out waiting for serialized layout: {what}\n{last_seen:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub fn resurrect(&mut self, size: Size) {
        let layout_path = test_env::paths().session_layout_cache_file(
            &yinz_types::internal_ids::SessionName::new(&self.session_name),
        );
        {
            let checkpoint = yinz_runtime::session_checkpoint::SessionCheckpoint::read(
                layout_path.parent().unwrap(),
            )
            .unwrap();
            assert!(
                checkpoint.layout_path().exists(),
                "no serialized layout to resurrect from at {}",
                layout_path.display()
            );
        }
        let mut cli_args = self.cli_args.clone();
        if cli_args.config_dir.is_none() {
            cli_args.config_dir = cli_args
                .config
                .as_ref()
                .and_then(|config| config.parent().map(|parent| parent.to_path_buf()));
        }
        let mut fake_server_os_api = FakeServerOsApi::default();
        fake_server_os_api.refuse_sdk_builtins = self.fake_server_os_api.refuse_sdk_builtins;
        let server_thread: Arc<Mutex<Option<JoinHandle<()>>>> = Arc::new(Mutex::new(None));
        let server_spawner = in_process_server_spawner(
            fake_server_os_api.clone(),
            &server_thread,
            self.restored_observer.clone(),
        );
        let (fake_client_os_api, fake_client_handle) =
            FakeClientOsApi::new(size, Some(server_spawner));
        let client_thread = spawn_client_thread(
            fake_client_os_api,
            cli_args,
            self.config.clone(),
            self.config_options.clone(),
            ClientInfo::Resurrect(self.session_name.clone().into(), layout_path, false, None),
            None,
        );
        self.fake_server_os_api = fake_server_os_api;
        self.server_thread = server_thread;
        self.main_client = TestClient {
            fake_client_handle,
            thread: Some(client_thread),
        };
    }

    pub fn override_layout(&self, layout_name: &str) {
        self.run_cli_action(CliAction::OverrideLayout {
            layout: Some(PathBuf::from(layout_name)),
            layout_string: None,
            layout_dir: None,
            retain_existing_terminal_panes: false,
            retain_existing_plugin_panes: false,
            apply_only_to_active_tab: false,
        });
    }

    pub fn run_suspended_command(&self, command: &[&str]) {
        let start_suspended = true;
        self.run_cli_action(new_pane_cli_action(
            command,
            false,
            false,
            start_suspended,
            false,
        ));
    }

    pub fn run_blocking_command(&self, command: &[&str]) -> CliClientHandle {
        let floating = false;
        let close_on_exit = true;
        let block_until_exit = true;
        CliClientHandle::new(self.spawn_cli_client(new_pane_cli_action(
            command,
            floating,
            close_on_exit,
            false,
            block_until_exit,
        )))
    }

    /// `yinz run --block-until-exit -- <command>` as the CLI spells it, with no
    /// `--close-on-exit`: the pane holds when the command exits, so the exit reaches the hooks
    /// (`pane_exit`, and `agent_exit` for an agent pane), while the client still returns with
    /// the command's status. `run_blocking_command` is the same with the pane closing.
    pub fn run_blocking_command_holding_on_exit(&self, command: &[&str]) -> CliClientHandle {
        let floating = false;
        let close_on_exit = false;
        let block_until_exit = true;
        CliClientHandle::new(self.spawn_cli_client(new_pane_cli_action(
            command,
            floating,
            close_on_exit,
            false,
            block_until_exit,
        )))
    }

    /// `yinz run --block-until-exit --start-suspended`: the command runs once the user presses
    /// Enter in its pane.
    pub fn run_suspended_blocking_command(&self, command: &[&str]) -> CliClientHandle {
        let floating = false;
        let close_on_exit = false;
        let start_suspended = true;
        let block_until_exit = true;
        CliClientHandle::new(self.spawn_cli_client(new_pane_cli_action(
            command,
            floating,
            close_on_exit,
            start_suspended,
            block_until_exit,
        )))
    }

    /// `yinz run --blocking`: waits for the pane's command to exit, with no condition on the
    /// status. Distinct from `run_blocking_command`, whose `--block-until-exit` sets one.
    pub fn run_plain_blocking_command(&self, command: &[&str]) -> CliClientHandle {
        let mut action = new_pane_cli_action(command, false, true, false, false);
        if let CliAction::NewPane { blocking, .. } = &mut action {
            *blocking = true;
        }
        CliClientHandle::new(self.spawn_cli_client(action))
    }

    /// `yinz events [--type ...]`, streaming until the session ends.
    pub fn stream_events(&self, event_types: &[&str]) -> EventsClientHandle {
        let (fake_client_os_api, client) = FakeClientOsApi::new(self.size, None);
        let session_name = self.session_name.clone();
        let events_cli = yinz_cli::args::EventsCli {
            filters: Default::default(),
            text: false,
            event_type: event_types.iter().map(|t| t.to_string()).collect(),
        };
        let thread = std::thread::Builder::new()
            .name("in_process_events_client".to_string())
            .spawn(move || {
                yinz_client::cli_client::start_events_client(
                    Box::new(fake_client_os_api),
                    &test_env::paths(),
                    &yinz_types::internal_ids::SessionName::new(&session_name),
                    events_cli,
                )
            })
            .unwrap();
        EventsClientHandle {
            _thread: thread,
            client,
        }
    }

    pub fn run_blocking_floating_command(&self, command: &[&str]) -> CliClientHandle {
        let floating = true;
        let close_on_exit = true;
        let block_until_exit = true;
        CliClientHandle::new(self.spawn_cli_client(new_pane_cli_action(
            command,
            floating,
            close_on_exit,
            false,
            block_until_exit,
        )))
    }

    pub fn detach_main_client(&mut self) {
        let connected_clients_before_detach = self.fake_server_os_api.connected_client_count();
        self.send_stdin(&keys::ctrl('o'));
        self.send_stdin(&keys::key('d'));
        self.main_client.join();
        if self.server_owner.is_none() {
            self.wait_for_server_to_release_a_client(connected_clients_before_detach);
        }
    }

    fn wait_for_server_to_release_a_client(&self, connected_clients_before_detach: usize) {
        let deadline = std::time::Instant::now() + crate::default_timeout();
        loop {
            if self.fake_server_os_api.connected_client_count() < connected_clients_before_detach {
                return;
            }
            if std::time::Instant::now() >= deadline {
                panic!("timed out waiting for server to release the detached client");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub fn quit(&mut self) {
        if self.main_client.thread.is_some() {
            self.main_client.fake_client_handle.kill_session();
        } else {
            yinz_session::sessions::kill_session(
                &test_env::paths(),
                &yinz_types::internal_ids::SessionName::new(&self.session_name),
            )
            .expect("failed to deliver the integration-test server shutdown request");
        }
        self.wait_for_exit();
    }

    /// Join a session that is already exiting, for example after its final pane closes.
    pub fn wait_for_exit(&mut self) {
        self.main_client.join();
        if let Some(server_thread) = self.server_thread.lock().unwrap().take() {
            join_server_thread_with_timeout(server_thread)
                .unwrap_or_else(|error| panic!("{error}"));
        }
        test_env::assert_no_background_panics();
    }

    fn send_quit_without_joining(&self) {
        let _ = self
            .main_client
            .fake_client_handle
            .signal_tx
            .send(SignalEvent::Quit);
    }
}

impl Drop for TestSession {
    fn drop(&mut self) {
        // Closing the owner pipe asks a real plugin server to shut down. Keep reaping its
        // descendants on a failed assertion, but never raise a second panic during unwind.
        if std::thread::panicking() {
            if self.server_owner.take().is_some() {
                let mut server = self.server_thread.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(thread) = server.take()
                    && let Err(error) = join_server_thread_with_timeout(thread)
                {
                    eprintln!("server cleanup during unwind: {error}");
                }
            } else {
                self.send_quit_without_joining();
            }
            return;
        }

        // A freshly spawned client can still be connecting. An earlier quit
        // signal can be consumed before the client has a server to send it to.
        if self
            .main_client
            .thread
            .as_ref()
            .is_some_and(|t| !t.is_finished())
        {
            self.main_client
                .wait_for_server_messages("client connected before session teardown", |messages| {
                    !messages.is_empty()
                });
        }
        // The last pane may already have left, or the client may be detached.
        // A failed send is fine only if the session actually exits. Check both
        // joins and the panic recorder before releasing the concurrency slot.
        if self.server_owner.take().is_none()
            && self
                .server_thread
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|t| !t.is_finished())
            && (self.main_client.thread.is_none()
                || self
                    .main_client
                    .fake_client_handle
                    .try_kill_session()
                    .is_err())
        {
            let _ = yinz_session::sessions::kill_session(
                &test_env::paths(),
                &yinz_types::internal_ids::SessionName::new(&self.session_name),
            );
        }
        self.wait_for_exit();
    }
}

pub fn normalized(grid_snapshot: &GridSnapshot) -> String {
    let text = replace_unique_session_name(&grid_snapshot.text);
    let text = strip_swap_layout_indication(&text);
    let text = strip_tip_indication(&text);
    let text = strip_status_bar_clock(&text);
    strip_trailing_whitespace(&text)
}

pub fn assert_same_rendered_grid(actual: &GridSnapshot, expected: &GridSnapshot, what: &str) {
    let actual = normalized(actual);
    let expected = normalized(expected);
    assert!(
        actual == expected,
        "{what}\n--- expected grid ---\n{expected}\n--- actual grid ---\n{actual}"
    );
}

/// The status bar's clock, which is the real wall clock and so different on every run.
///
/// Stripped rather than pinned because the alternative is a fake clock reaching all the way
/// into a wasm plugin's `SystemTime::now()`, and what these snapshots are about is the layout
/// around it. The trailing whitespace it leaves behind is taken off by
/// [`strip_trailing_whitespace`], which runs after this.
///
/// What tells the clock apart from a pane line that merely ends in `12:34` is that the bar
/// draws it *flush right*: `render_secondary_info` fits the block into `max_len - 1`, so
/// exactly one background column follows it, and then the edge of whatever the bar is drawn
/// in. That edge is the end of the line for a session's own bar, and the pane border for a
/// nested session's, which is drawn inside a pane and so partway up the grid - the border is
/// put back, along with the rest of the host's row beyond it. Rows reach here padded to the
/// full terminal width (`render_bytes` writes every cell, and [`strip_trailing_whitespace`]
/// runs after this), so a run of padding between a clock shape and the end of a line is what
/// says it is a pane's own text and not the bar's clock.
///
/// What comes *before* it is not constrained to a space - on a tight line the block abuts the
/// arrow separator - only to a non-digit, so a longer number ending in a clock shape is left
/// alone. The date half is optional because a narrow terminal sheds it and keeps the time.
fn strip_status_bar_clock(text: &str) -> String {
    regex::Regex::new(
        r"(?m)(^|[^0-9])\d{2}:\d{2}(?:  (?:Sun|Mon|Tue|Wed|Thu|Fri|Sat) \d{1,2} [A-Z][a-z]{2})?( ?(?:[│┃|] *)?)$",
    )
    .unwrap()
    .replace_all(text, "$1$2")
    .to_string()
}

fn strip_tip_indication(text: &str) -> String {
    regex::Regex::new(r" Tip: [^\n]*")
        .unwrap()
        .replace_all(text, "")
        .to_string()
}

fn replace_unique_session_name(text: &str) -> String {
    regex::Regex::new(r"Yinz \(test-\d+\)")
        .unwrap()
        .replace_all(text, "Yinz (test)")
        .to_string()
}

/// The swap layout the tab is on, which `override_layout` shows and then takes away again.
///
/// Anchored with `(?m)$` rather than a literal newline, as [`strip_status_bar_clock`] is: a bar
/// drawn on the terminal's *last* row - which is where a compact bar sits - has no newline after
/// it, and a trailing-newline anchor silently leaves the indicator in that one place it matters
/// most.
fn strip_swap_layout_indication(text: &str) -> String {
    let swap_layout_name =
        "BASE|VERTICAL|THREE-COLUMNS|HORIZONTAL|STACKED|STAGGERED|ENLARGED|SPREAD";
    let powerline_separated_or_plain = |prefix: &str| {
        regex::Regex::new(&format!(
            "(?m){} [\u{e0b0}]? ?(?:{}) ?[\u{e0b0}]?[ ]*$",
            prefix, swap_layout_name
        ))
        .unwrap()
    };
    let normal_mode = powerline_separated_or_plain("Alt <\\[\\]>");
    let tmux_mode_1 = powerline_separated_or_plain("Alt \\[\\|SPACE\\|Alt \\]");
    let tmux_mode_2 = powerline_separated_or_plain("Alt \\[\\|Alt \\]\\|SPACE");
    let tab_bar = regex::Regex::new(&format!(
        "(?m) {{2,}}[\u{e0b0}]? ?(?:{}) ?[\u{e0b0}]?[ ]*$",
        swap_layout_name
    ))
    .unwrap();
    let text = normal_mode.replace_all(text, "");
    let text = tmux_mode_1.replace_all(&text, "");
    let text = tmux_mode_2.replace_all(&text, "");
    tab_bar.replace_all(&text, "").to_string()
}

fn strip_trailing_whitespace(text: &str) -> String {
    regex::Regex::new(r"\s*\n")
        .unwrap()
        .replace_all(text, "\n")
        .to_string()
}

#[cfg(test)]
#[path = "unit/runner_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/session_ownership_tests.rs"]
mod session_ownership_tests;

#[cfg(test)]
#[path = "unit/tab_groups.rs"]
mod tab_groups;

#[cfg(test)]
#[path = "unit/tab_groups_cli.rs"]
mod tab_groups_cli;
