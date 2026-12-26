//! Exercise a real attached client's terminal teardown and exec, without release-network fixtures.
use crate::update::transaction::Transaction;
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use yinz_ipc::ipc::{
    ClientToServerMsg, IpcReceiverWithContext, IpcRecv, IpcSenderWithContext, ServerToClientMsg,
};
use yinz_test_support::Watched;
use yinz_types::{
    data::{ClientId, PaneInfo, SessionConnection},
    internal_ids::TabNumber,
    session_update::{
        Command as SessionCommand, Installation, Inventory, Request as SessionRequest,
    },
    update_client::{ClientReply, ClientRequest, ParticipantRequest, Request},
};

const SESSION: &str = "client-update";
const TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "source_build_real.rs"]
mod source_build_real;

#[path = "participant_recovery.rs"]
mod participant_recovery;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "client_update_builtin_generation.rs"]
mod builtin_generation;

#[path = "client_update_cold.rs"]
mod cold;

#[path = "client_update_retry.rs"]
mod retry;

#[path = "client_update_native.rs"]
mod native;

#[path = "client_update_staging.rs"]
mod staging;

#[path = "native_restart.rs"]
mod native_restart;

#[path = "native_switch.rs"]
mod native_switch;

#[cfg(target_os = "linux")]
#[path = "native_terminal/restart_desktop.rs"]
mod restart_desktop;

#[path = "client_update_plugin_recovery.rs"]
mod plugin_recovery;

#[path = "real_fixture.rs"]
mod real_fixture;

#[cfg(target_os = "linux")]
#[path = "stalled_checkpoint.rs"]
mod stalled_checkpoint;

#[path = "settled_session.rs"]
mod settled_session;

#[path = "stub_ssh_host.rs"]
mod stub_ssh_host;

#[cfg(target_os = "linux")]
#[path = "sequential_update_ssh.rs"]
mod sequential_ssh;

struct Fixture {
    root: real_fixture::RealFixture,
    binary: PathBuf,
    data: PathBuf,
}
impl Fixture {
    /// Executables are installed, staged and backed up in the fixture's disk-backed storage
    /// tree. Several copies of the debug executable per fixture exhausted a shared tmpfs.
    fn new() -> Self {
        Self::with_root(real_fixture::RealFixture::with_storage("ycu-"), None)
    }
    #[cfg(target_os = "linux")]
    fn new_in(temporary: &Path, installation: Option<&Path>) -> Self {
        Self::with_root(
            real_fixture::RealFixture::new_in("ycu-", temporary),
            installation,
        )
    }
    fn with_root(root: real_fixture::RealFixture, installation: Option<&Path>) -> Self {
        let built = Self::built_binary();
        assert!(
            built.is_file(),
            "build the worktree binary before running this test"
        );
        let binary = installation
            .or(root.storage())
            .unwrap_or(root.path())
            .join("yinz");
        // A copy, never a link: tests replace, append to and compare identities of these
        // files. Within one copy-on-write filesystem the kernel may share the extents.
        fs::copy(built, &binary).unwrap();
        let data = installation
            .map(|directory| directory.join("data/yinz"))
            .unwrap_or_else(|| root.path().join("data"));
        let fixture = Self::with_installed(root, binary, data);
        yinz_runtime::builtin_generation::install(&fixture.data).unwrap();
        fixture
    }
    /// The configuration turns the screensaver off, and so does every other one here whose test
    /// types into an attached client: on a busy machine a client can sit idle for the minute that
    /// starts it, and the input that ends it never reaches the pane.
    fn with_installed(root: real_fixture::RealFixture, binary: PathBuf, data: PathBuf) -> Self {
        for name in ["home", "config", "data", "cache", "tmp", "runtime"] {
            fs::create_dir(root.path().join(name)).unwrap();
        }
        fs::write(
            root.path().join("config.kdl"),
            "detachable_panes false\nload_plugins clear-defaults=true\ndefault_mode \"locked\"\nscreensaver false\n",
        )
        .unwrap();
        Self { root, binary, data }
    }
    fn built_binary() -> PathBuf {
        std::env::var_os("YINZ_TEST_WORKER_BINARY")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/yinz"))
    }
    /// Where large executable copies belong: beside the installed executable, so the
    /// fixture's storage tree when it has one.
    fn executables(&self) -> &Path {
        self.binary
            .parent()
            .expect("installed executable has a parent")
    }
    fn release(&self) -> PathBuf {
        self.executables().join("release")
    }
    fn command(&self) -> Command {
        self.command_for(&self.binary, &self.data)
    }
    fn isolated_command(&self, binary: &Path) -> Command {
        let mut command = Command::new(binary);
        self.root.inherit(&mut command);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default());
        for (key, directory) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("TMPDIR", "tmp"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            command.env(key, self.root.path().join(directory));
        }
        command
            .env("YINZ_SOCKET_DIR", self.root.socket_dir())
            .env("SHELL", "/bin/sh")
            .env("TERM", "xterm-256color")
            .current_dir(self.root.path().join("home"));
        command
    }
    fn command_for(&self, binary: &Path, data: &Path) -> Command {
        let mut command = self.isolated_command(binary);
        command
            .arg("--config")
            .arg(self.root.path().join("config.kdl"))
            .arg("--config-dir")
            .arg(self.root.path().join("config"))
            .arg("--data-dir")
            .arg(data)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
    fn success(&self, args: &[&str]) -> Vec<u8> {
        let output = self.command().args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        output.stdout
    }
    fn socket(&self) -> PathBuf {
        self.root
            .socket_dir()
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
            .join(SESSION)
    }
    fn prepare(&self, operation: &str) {
        let release = self.release();
        fs::create_dir(&release).unwrap();
        fs::copy(&self.binary, release.join("yinz")).unwrap();
        yinz_runtime::builtin_generation::install(&release).unwrap();
        // Drop process locks while retaining the durable prepared installation.
        drop(Transaction::prepare(&release, &self.binary, &self.data, operation).unwrap());
    }
    fn start(&self) {
        let script = self.root.path().join("pane");
        yinz_test_support::write_warm_script(&script, "#!/bin/sh\n[ \"$1\" = run ] || exit 0\nshift\nprintf '%s\\n' \"$$\" > \"$2.pid\"\nprintf 'READY-%s\\n' \"$1\"\nwhile IFS= read -r line; do printf '%s\\n' \"$line\" >> \"$2\"; printf 'ECHO-%s:%s\\n' \"$1\" \"$line\"; done\n");
        let layout = format!("layout {{ tab name=\"first\" {{ pane name=\"first\" command=\"{}\" {{ args \"run\" \"first\" \"{}\"; }}; }}; tab name=\"second\" {{ pane name=\"second\" command=\"{}\" {{ args \"run\" \"second\" \"{}\"; }}; }}; }}", script.display(), self.root.path().join("first-input").display(), script.display(), self.root.path().join("second-input").display());
        self.success(&[
            "--layout-string",
            &layout,
            "attach",
            "--create-background",
            SESSION,
        ]);
        // The background command returns after sending startup assets, before
        // the server has finished initializing. An immediate interactive attach
        // can exhaust its short session probe and exit without ever attaching.
        // Wait for the actual main-loop reply, then verify initialized inventory.
        let mut source =
            crate::live_update::transport::Connection::connect(&self.socket()).unwrap();
        source
            .request(&uuid::Uuid::new_v4().to_string(), SessionCommand::Inventory)
            .unwrap();
    }
}

struct Peer {
    receiver: IpcReceiverWithContext<ServerToClientMsg>,
    sender: IpcSenderWithContext<ClientToServerMsg>,
}
impl Peer {
    fn connect(path: &Path) -> Self {
        let receiver = IpcReceiverWithContext::new(yinz_ipc::consts::ipc_connect(path).unwrap());
        let sender = receiver.get_sender().unwrap();
        Self { receiver, sender }
    }
    fn request(
        &mut self,
        operation: &str,
        command: SessionCommand,
    ) -> Result<serde_json::Value, String> {
        let token = uuid::Uuid::new_v4().to_string();
        self.sender
            .send_client_msg(ClientToServerMsg::SessionUpdate(SessionRequest {
                token: token.clone(),
                operation: operation.into(),
                command,
            }))
            .unwrap();
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.receiver.recv_server_msg_until(deadline) {
                IpcRecv::Msg(ServerToClientMsg::SessionUpdateReply(reply), _)
                    if reply.token == token =>
                {
                    return reply.result
                },
                IpcRecv::Msg(ServerToClientMsg::UpdateRequest(request), _) => panic!(
                    "legacy/command peer received an unsupported update request: {request:?}"
                ),
                IpcRecv::Msg(_, _) => {},
                _ => panic!("session update reply did not arrive"),
            }
        }
    }
    fn inventory(&mut self, operation: &str) -> Inventory {
        serde_json::from_value(self.request(operation, SessionCommand::Inventory).unwrap()).unwrap()
    }
    fn client(&mut self, operation: &str, client: ClientId, request: ClientRequest) -> ClientReply {
        serde_json::from_value(
            self.request(
                operation,
                SessionCommand::Client {
                    client,
                    request: Request {
                        token: uuid::Uuid::new_v4().to_string(),
                        request,
                    },
                },
            )
            .unwrap(),
        )
        .unwrap()
    }
    fn participant(
        &mut self,
        operation: &str,
        client: ClientId,
        request: ParticipantRequest,
    ) -> serde_json::Value {
        let token = uuid::Uuid::new_v4().to_string();
        let mut request = Request {
            token: token.clone(),
            request: ClientRequest::Participant(request),
        };
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let response: ClientReply = serde_json::from_value(
                self.request(operation, SessionCommand::Client { client, request })
                    .unwrap(),
            )
            .unwrap();
            match response {
                ClientReply::Participant(value) => return value,
                ClientReply::Pending => {},
                other => panic!("unexpected participant reply: {other:?}"),
            }
            assert!(Instant::now() < deadline, "participant did not finish");
            request = Request {
                token: uuid::Uuid::new_v4().to_string(),
                request: ClientRequest::Poll {
                    token: token.clone(),
                },
            };
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.sender.send_client_msg(ClientToServerMsg::ClientExited);
    }
}

struct Attached {
    child: Child,
    master: File,
    slave: Option<File>,
    screen: Watched<Vec<u8>>,
    capture: Option<std::thread::JoinHandle<()>>,
    original: nix::sys::termios::Termios,
}
impl Attached {
    fn start(fixture: &Fixture) -> Self {
        let mut command = fixture.command();
        command.args(["attach", SESSION]);
        Self::start_command(command)
    }
    fn start_command(mut command: Command) -> Self {
        use nix::fcntl::{fcntl, FcntlArg, FdFlag};
        let pty = nix::pty::openpty(
            Some(&nix::pty::Winsize {
                ws_row: 24,
                ws_col: 90,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .unwrap();
        for fd in [&pty.master, &pty.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        }
        let slave = File::from(pty.slave);
        let original = nix::sys::termios::tcgetattr(&slave).unwrap();
        let master = File::from(pty.master);
        let mut reader = master.try_clone().unwrap();
        let screen = Watched::new(Vec::new());
        let captured = screen.clone();
        let capture = std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                captured.lock().extend_from_slice(&buffer[..count]);
            }
        });
        command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        // SAFETY: setsid is async-signal-safe and touches no allocation or shared state.
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid()
                    .map(|_| ())
                    .map_err(std::io::Error::from)
            });
        }
        let child = command.spawn().unwrap();
        Self {
            child,
            master,
            slave: Some(slave),
            screen,
            capture: Some(capture),
            original,
        }
    }
    fn wait_for(&self, expected: &str) {
        self.screen.wait_until(expected, TIMEOUT, |screen| {
            String::from_utf8_lossy(screen)
                .contains(expected)
                .then_some(())
        });
    }
}
impl Drop for Attached {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.slave.take();
        if let Some(capture) = self.capture.take() {
            let _ = capture.join();
        }
        if std::thread::panicking() {
            let screen = self.screen.lock();
            let tail = &screen[screen.len().saturating_sub(16 * 1024)..];
            eprintln!(
                "terminal tail ({} total bytes): {}",
                screen.len(),
                String::from_utf8_lossy(tail)
            );
        }
    }
}

#[test]
fn publication_skips_disconnected_shared_client_but_acknowledges_connected_client() {
    use crate::live_update::{
        coordinator,
        journal::{Participant, Route, Store},
        transport::Connection,
    };
    let fixture = Fixture::new();
    fixture.start();
    let disconnected = Attached::start(&fixture);
    disconnected.wait_for("READY-first");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut peer = Peer::connect(&fixture.socket());
    let before = peer.inventory(&operation);
    let departed = before
        .clients
        .iter()
        .find(|client| client.supports_update)
        .unwrap()
        .id;
    let installation: Installation = serde_json::from_value(peer.participant(
        &operation,
        departed,
        ParticipantRequest::Inventory,
    ))
    .unwrap();
    let connected = Attached::start(&fixture);
    connected.wait_for("READY-first");
    let attached = peer.inventory(&operation);
    let remaining = attached
        .clients
        .iter()
        .find(|client| client.supports_update && client.id != departed)
        .unwrap()
        .id;
    fixture.prepare(&operation);
    drop(disconnected);
    let frozen = Watched::new(None);
    std::thread::scope(|scope| {
        let frozen = &frozen;
        let peer = &mut peer;
        let operation = &operation;
        scope.spawn(move || {
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                let inventory = peer.inventory(operation);
                let done = !inventory.clients.iter().any(|client| client.id == departed);
                *frozen.lock() = Some(inventory);
                if done {
                    return;
                }
            }
        });
        frozen.wait_until_described(
            "disconnected client absent from frozen inventory",
            TIMEOUT,
            |inventory| {
                inventory
                    .as_ref()
                    .filter(|inventory| {
                        !inventory.clients.iter().any(|client| client.id == departed)
                    })
                    .cloned()
            },
            |inventory| format!("inventory: {inventory:?}"),
        );
    });
    let mut store = Store::open(&fixture.socket(), &fixture.data, &operation).unwrap();
    store.journal.disconnected_clients.push(departed);
    store.journal.participants = [
        Route::Server,
        Route::Client(departed),
        Route::Client(remaining),
    ]
    .into_iter()
    .map(|route| Participant {
        installation: installation.clone(),
        route,
        state: "prepared".into(),
    })
    .collect();
    let mut source = Connection::connect(&fixture.socket()).unwrap();
    coordinator::publish_participants(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &mut store,
        &mut source,
    )
    .unwrap();
    assert!(store
        .journal
        .participants
        .iter()
        .all(|participant| participant.state == "published"));
    // This validation runs after the client's publication check. It proves the
    // surviving client acknowledged Publish even though its installation was shared.
    let error = peer
        .request(
            &operation,
            SessionCommand::Client {
                client: remaining,
                request: Request {
                    token: uuid::Uuid::new_v4().to_string(),
                    request: ClientRequest::Restart {
                        native: None,
                        operation: operation.clone(),
                        source_client: remaining,
                        executable: installation.executable.clone(),
                        target: SessionConnection::default(),
                    },
                },
            },
        )
        .unwrap_err();
    assert!(error.contains("restart target must name"), "{error}");

    // A disconnected client with its own installation leaves the update unchanged there.
    // Continuing without it must never label that installation published.
    let mut separate = installation;
    separate.data_dir = fixture.root.path().join("separate-data");
    store.journal.participants.push(Participant {
        installation: separate.clone(),
        route: Route::Client(departed),
        state: "prepared".into(),
    });
    coordinator::publish_participants(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &mut store,
        &mut source,
    )
    .unwrap();
    assert!(!store
        .journal
        .participants
        .iter()
        .any(|participant| participant.installation == separate));
    assert_eq!(store.journal.left_behind.len(), 1);
    assert_eq!(store.journal.left_behind[0].installation, separate);
    assert_eq!(store.journal.left_behind[0].state, "prepared");

    // One that was asked to publish and then left may have done so. Only that installation can
    // tell, so the update must not go on, or end, as if nothing had happened there.
    let mut asked = store.journal.left_behind.remove(0);
    asked.state = "publishing".into();
    store.journal.participants.push(asked);
    assert!(coordinator::publish_participants(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &mut store,
        &mut source
    )
    .is_err());
    assert!(store.journal.left_behind.is_empty());
    assert_eq!(
        store.journal.participants.last().unwrap().state,
        "publishing"
    );
}

#[test]
fn attached_client_update_reexecs_published_inode_preserving_input_focus_and_terminal() {
    let fixture = Fixture::new();
    fixture.start();
    let mut attached = Attached::start(&fixture);
    attached.wait_for("READY-first");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut peer = Peer::connect(&fixture.socket());
    let before = peer.inventory(&operation);
    let client = before
        .clients
        .iter()
        .find(|client| client.supports_update)
        .unwrap()
        .id;
    let panes: Vec<PaneInfo> = serde_json::from_slice(&fixture.success(&[
        "--session",
        SESSION,
        "action",
        "list-panes",
        "--json",
    ]))
    .unwrap();
    let pane = panes.iter().find(|pane| pane.title == "second").unwrap().id;
    let installation: Installation =
        serde_json::from_value(peer.participant(&operation, client, ParticipantRequest::Inventory))
            .unwrap();
    assert_eq!(installation.data_dir, fixture.data.canonicalize().unwrap());
    assert_eq!(
        installation.executable,
        fixture.binary.canonicalize().unwrap()
    );
    assert_eq!(installation.running_version, yinz_runtime::consts::VERSION);
    let old_inode = fs::metadata(&fixture.binary).unwrap().ino();
    fixture.prepare(&operation);
    assert_eq!(
        peer.participant(
            &operation,
            client,
            ParticipantRequest::Publish {
                operation: operation.clone()
            }
        ),
        serde_json::json!("published")
    );
    let new_inode = fs::metadata(&fixture.binary).unwrap().ino();
    assert_ne!(old_inode, new_inode);
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::metadata(format!("/proc/{}/exe", attached.child.id()))
            .unwrap()
            .ino(),
        old_inode
    );
    // Reattachment must use the captured effective configuration even when its
    // original file is no longer readable by the replacement client.
    fs::remove_file(fixture.root.path().join("config.kdl")).unwrap();
    assert_eq!(
        peer.client(
            &operation,
            client,
            ClientRequest::Restart {
                native: None,
                operation: operation.clone(),
                source_client: client,
                executable: installation.executable,
                target: SessionConnection {
                    name: Some(SESSION.into()),
                    tab_position: Some(TabNumber::new(2)),
                    pane_id: Some(pane),
                    ..Default::default()
                },
            }
        ),
        ClientReply::Restarting
    );
    attached.wait_for("READY-second");
    let reattached = peer
        .inventory(&operation)
        .clients
        .into_iter()
        .find(|client| client.supports_update)
        .unwrap()
        .id;
    // This test keeps the server and its panes in place. Supply the ordered
    // post-restore barrier that the migration path emits after its final render.
    assert_eq!(
        peer.client(
            &operation,
            reattached,
            ClientRequest::Ready {
                operation: operation.clone(),
                source_client: client,
            }
        ),
        ClientReply::Resumed {
            operation: operation.clone(),
            source_client: client
        }
    );
    let observed = Watched::new(None);
    std::thread::scope(|scope| {
        let observed = &observed;
        let operation = &operation;
        let peer = &mut peer;
        scope.spawn(move || {
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                let inventory = peer.inventory(operation);
                if let Some(resumed) = inventory
                    .clients
                    .iter()
                    .find(|entry| entry.resumed == Some((operation.clone(), client)))
                {
                    *observed.lock() = Some(resumed.id);
                    return;
                }
            }
        });
        observed.wait_until(
            "replacement client first-render acknowledgment",
            TIMEOUT,
            |client| client.map(|_| ()),
        );
    });
    let resumed = observed.lock().unwrap();
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::metadata(format!("/proc/{}/exe", attached.child.id()))
            .unwrap()
            .ino(),
        new_inode
    );
    attached.wait_for("READY-second");
    attached.master.write_all(b"after-reexec\n").unwrap();
    attached.wait_for("ECHO-second:after-reexec");
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("second-input")).unwrap(),
        "after-reexec\n"
    );
    assert!(!fixture.root.path().join("first-input").exists());
    peer.sender
        .send_client_msg(ClientToServerMsg::DetachSession {
            client_ids: vec![resumed],
        })
        .unwrap();
    let exited = Watched::new(false);
    std::thread::scope(|scope| {
        let exited = &exited;
        let child = &mut attached.child;
        scope.spawn(move || {
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(status.success());
                    *exited.lock() = true;
                    return;
                }
                std::thread::yield_now();
            }
        });
        exited.wait_until("updated client to detach cleanly", TIMEOUT, |done| {
            done.then_some(())
        });
    });
    assert_eq!(
        nix::sys::termios::tcgetattr(attached.slave.as_ref().unwrap()).unwrap(),
        attached.original
    );
    Transaction::open(&fixture.binary, &fixture.data, &operation)
        .unwrap()
        .commit()
        .unwrap();
}

#[cfg(feature = "native-terminal")]
fn native_reopen_cli(record: &str, mode: &str) {
    let output = Command::new("python3")
        .args(["-I", "src/unit/check_native_resume_cli.py"])
        .arg(Fixture::built_binary())
        .arg(record)
        .arg(yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR.as_str())
        .arg(mode)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg(feature = "native-terminal")]
fn native_reopen_entry_refuses_missing_session_without_creation() {
    native_reopen_cli("src/unit/fixtures/client-resume-native-v3.json", "missing");
    native_reopen_cli(
        "src/unit/fixtures/client-resume-native-v2.json",
        "historical",
    );
}

#[test]
#[cfg(feature = "native-terminal")]
fn native_reopen_refuses_dead_session_without_resurrection() {
    native_reopen_cli("src/unit/fixtures/client-resume-native-v3.json", "dead");
}

/// A private runtime for running a copy of the built binary through the native input entry.
#[cfg(feature = "native-terminal")]
struct NativeEntryRuntime {
    root: tempfile::TempDir,
    binary: PathBuf,
    /// Holds `binary` on disk, not in the shared tmpfs; removed after the entry exits.
    _executables: tempfile::TempDir,
}

#[cfg(feature = "native-terminal")]
impl NativeEntryRuntime {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::Builder::new()
            .prefix("yne-")
            .tempdir_in("/tmp")
            .unwrap();
        for name in [
            "home", "tmp", "config", "data", "cache", "runtime", "records",
        ] {
            let directory = root.path().join(name);
            fs::create_dir(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let built = Fixture::built_binary();
        assert!(
            built.is_file(),
            "build the worktree binary before running this test"
        );
        let executables = real_fixture::storage_dir("yne-").unwrap();
        let binary = executables.path().join("yinz");
        yinz_test_support::copy_executable(&built, &binary);
        Self {
            root,
            binary,
            _executables: executables,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default());
        for (key, directory) in [
            ("HOME", "home"),
            ("TMPDIR", "tmp"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            command.env(key, self.root.path().join(directory));
        }
        command
            .current_dir(self.root.path().join("home"))
            .stdin(Stdio::null());
        command
    }
}

/// Entry names, inodes and bytes of a native record directory.
#[cfg(feature = "native-terminal")]
fn native_record_snapshot(record: &Path) -> Vec<(std::ffi::OsString, u64, Vec<u8>)> {
    let mut entries: Vec<_> = fs::read_dir(record.parent().unwrap())
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name(),
                entry.metadata().unwrap().ino(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    entries.sort();
    entries
}

#[test]
#[cfg(feature = "native-terminal")]
fn native_input_entry_support_probe_is_exact() {
    let runtime = NativeEntryRuntime::new();
    let output = runtime
        .command()
        .arg(yinz_types::update_client::NATIVE_INPUT_SUPPORT_ARG)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "{\"record\":4,\"unleased\":[3],\"attempt\":1,\"entry\":1}\n"
    );
    yinz_client::update::resume::PinnedExecutable::open(&runtime.binary)
        .unwrap()
        .check_support()
        .unwrap();
}

/// Lease launchers (#333) probe both images for exactly this report before release.
#[test]
#[cfg(feature = "native-terminal")]
fn native_clipboard_publisher_support_probe_is_exact() {
    let runtime = NativeEntryRuntime::new();
    let output = runtime
        .command()
        .arg(yinz_types::update_client::NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG)
        .output()
        .unwrap();
    let pinned = yinz_client::update::resume::PinnedExecutable::open(&runtime.binary).unwrap();
    if cfg!(target_os = "linux") {
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "{\"publisher_lease\":1}\n"
        );
        pinned.check_publisher_lease_support().unwrap();
    } else {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(pinned.check_publisher_lease_support().is_err());
    }
}

#[test]
#[cfg(feature = "native-terminal")]
fn native_input_entry_refuses_bound_records_without_a_valid_lease_and_never_consumes() {
    use yinz_client::update::resume::{BoundRecord, Direction, ExecutableIdentity, Executables};
    let runtime = NativeEntryRuntime::new();
    let fixture: serde_json::Value = serde_json::from_slice(
        &fs::read("src/unit/fixtures/client-resume-native-v3.json").unwrap(),
    )
    .unwrap();
    let state = &fixture["state"];
    let identity = ExecutableIdentity::of_path(&runtime.binary).unwrap();
    let mut record = BoundRecord::create_in(
        &runtime.root.path().join("records"),
        state["operation"].as_str().unwrap().parse().unwrap(),
        ClientId::new(u32::try_from(state["source_client"].as_u64().unwrap()).unwrap()),
        Executables {
            forward: identity,
            rollback: identity,
        },
        state,
    )
    .unwrap();
    let grant = yinz_types::update_client::NativeClaim {
        attempt: uuid::Uuid::from_u128(0x361),
        generation: 1,
        destination: yinz_types::session_update::ServerIdentity {
            server_pid: 1,
            server_instance: "native-entry".into(),
        },
    };
    let ticket = record.authorize(Direction::Forward, &grant).unwrap();
    let path = record.path();
    let before = native_record_snapshot(&path);
    let leased = ticket.entry_args();
    let mut wrong_revision = leased.clone();
    wrong_revision[1] = "2".into();
    let malformed = leased[..leased.len() - 1].to_vec();
    let mut stale = leased.clone();
    stale[4] = "2".into();
    for (name, args, expected, code) in [
        (
            "no expectation",
            vec![],
            "bound native records require a leased entry",
            "unsupported-record",
        ),
        (
            "wrong revision",
            wrong_revision,
            "unsupported native entry revision",
            "unsupported-entry",
        ),
        (
            "malformed",
            malformed,
            "malformed native entry arguments",
            "unsupported-entry",
        ),
        (
            "stale attempt",
            stale,
            "attempt is no longer authorized",
            "stale-attempt",
        ),
    ] {
        let output = runtime
            .command()
            .arg(yinz_types::update_client::RESUME_ARG)
            .arg(&path)
            .args(&args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{name}: {output:?}");
        assert!(stderr.contains(expected), "{name}: {stderr}");
        // The machine-readable refusal is the last stderr line.
        assert_eq!(
            stderr.lines().last(),
            Some(format!("code={code}").as_str()),
            "{name}: {stderr}"
        );
        assert_eq!(native_record_snapshot(&path), before, "{name}");
    }
    // A valid lease reaches admission (#257), which probes the recorded session and refuses
    // to create it. Nothing is consumed, so a newer attempt can still use the record.
    let output = runtime
        .command()
        .arg(yinz_types::update_client::RESUME_ARG)
        .arg(&path)
        .args(&leased)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "valid lease: {output:?}");
    assert!(
        stderr.contains("is not available; refusing to create or restore it")
            && stderr.contains("for another attempt"),
        "valid lease: {stderr}"
    );
    assert_eq!(native_record_snapshot(&path), before, "valid lease");
    assert!(record.discard().complete());
}

/// Run the built reader entry with `args` on a private socket pair, after writing
/// an optional request frame, and return its exit status and every byte it wrote.
#[cfg(all(feature = "native-terminal", target_os = "linux"))]
fn native_clipboard_reader(
    args: &[&str],
    request: Option<&serde_json::Value>,
) -> (std::process::ExitStatus, Vec<u8>) {
    use std::os::{fd::OwnedFd, unix::net::UnixStream};

    let (mut parent, child) = UnixStream::pair().unwrap();
    parent
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let child: OwnedFd = child.into();
    let mut helper = Command::new(Fixture::built_binary())
        .arg(yinz_native_terminal::CLIPBOARD_READER_ARG)
        .args(args)
        .env_clear()
        .stdin(Stdio::from(child))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    if let Some(request) = request {
        let payload = serde_json::to_vec(request).unwrap();
        parent
            .write_all(&(payload.len() as u32).to_be_bytes())
            .unwrap();
        parent.write_all(&payload).unwrap();
    }
    let mut reply = Vec::new();
    let read = (&mut parent).take(1024).read_to_end(&mut reply);
    if read.is_err() || reply.len() == 1024 {
        let _ = helper.kill();
    }
    let status = helper.wait().unwrap();
    read.unwrap();
    (status, reply)
}

#[cfg(all(feature = "native-terminal", target_os = "linux"))]
fn single_frame(reply: &[u8]) -> serde_json::Value {
    let size = u32::from_be_bytes(reply[..4].try_into().unwrap()) as usize;
    assert_eq!(size, reply.len() - 4);
    serde_json::from_slice(&reply[4..]).unwrap()
}

#[test]
#[cfg(all(feature = "native-terminal", target_os = "linux"))]
fn native_clipboard_capture_helper_replies_on_the_private_socket() {
    // The shipped two-argument entry keeps its bare reply under the reader's limits.
    let (status, reply) = native_clipboard_reader(&["regular"], None);
    assert!(status.success());
    let state = single_frame(&reply);
    assert_eq!(state, "indeterminate");
}

#[test]
#[cfg(all(feature = "native-terminal", target_os = "linux"))]
fn native_clipboard_reader_entry_v2_echoes_correlation() {
    let nonce = uuid::Uuid::new_v4().to_string();
    let request = serde_json::json!({
        "version": 2, "nonce": nonce, "mode": "regular", "desktop": "unknown",
        "seat": null, "image": null, "budget_ms": 2000,
    });
    let (status, reply) = native_clipboard_reader(&["regular", "2"], Some(&request));
    assert!(status.success());
    assert_eq!(
        single_frame(&reply),
        serde_json::json!({
            "version": 2, "nonce": nonce, "mode": "regular", "desktop": "unknown",
            "image": null, "body": {"text": "indeterminate"},
        })
    );
}

#[test]
#[cfg(all(feature = "native-terminal", target_os = "linux"))]
fn native_clipboard_reader_entry_rejects_unknown_protocol() {
    // The parent treats a failed reader as an indeterminate selection.
    let (status, reply) = native_clipboard_reader(&["regular", "3"], None);
    assert!(!status.success());
    assert!(reply.is_empty());
}

#[test]
fn native_resume_server_rejects_unissued_claims_before_attach() {
    use yinz_types::{
        input::cli_assets::CliAssets,
        pane_size::Size,
        update_client::{NativeClaim, NATIVE_RESUME_REVISION},
    };
    let fixture = Fixture::new();
    fixture.start();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut control = Peer::connect(&fixture.socket());
    let mut active = Peer::connect(&fixture.socket());
    active
        .sender
        .send_client_msg(ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: Size { rows: 29, cols: 96 },
                ..Default::default()
            },
            tab_number_to_focus: Some(TabNumber::new(1)),
            pane_to_focus: None,
        })
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match active.receiver.recv_server_msg_until(deadline) {
            IpcRecv::Msg(ServerToClientMsg::Render { .. }, _) => break,
            IpcRecv::Msg(_, _) => {},
            _ => panic!("first client did not receive its settled render"),
        }
    }
    let control_identity = control
        .request(&operation, SessionCommand::Identity)
        .unwrap();
    let active_identity = active
        .request(&operation, SessionCommand::Identity)
        .unwrap();
    let before = control.inventory(&operation);
    assert_eq!(before.clients.len(), 1);
    assert_eq!(
        active_identity["requesting_client"],
        before.clients[0].id.get()
    );
    assert_ne!(
        control_identity["requesting_client"],
        active_identity["requesting_client"]
    );
    let identity: yinz_types::session_update::ServerIdentity =
        serde_json::from_value(control_identity).unwrap();
    assert_eq!(identity, serde_json::from_value(active_identity).unwrap());
    let pane_layout = || -> Vec<PaneInfo> {
        serde_json::from_slice(&fixture.success(&[
            "--session",
            SESSION,
            "action",
            "list-panes",
            "--json",
        ]))
        .unwrap()
    };
    // The ordinary client is working on tab one, with both real terminals present.
    let panes_before = pane_layout();
    for (op, original) in [
        (uuid::Uuid::new_v4().to_string(), before.clients[0].id),
        (operation.clone(), ClientId::new(1000)),
    ] {
        let mut pending = Peer::connect(&fixture.socket());
        pending
            .sender
            .send_client_msg(ClientToServerMsg::AttachClient {
                cli_assets: CliAssets {
                    native_update: Some(NATIVE_RESUME_REVISION),
                    native_resume: Some(NativeClaim {
                        attempt: uuid::Uuid::new_v4(),
                        generation: 1,
                        destination: identity.clone(),
                    }),
                    update_resume: Some((op, original)),
                    terminal_window_size: Size { rows: 8, cols: 20 },
                    ..Default::default()
                },
                tab_number_to_focus: Some(TabNumber::new(2)),
                pane_to_focus: None,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        match pending.receiver.recv_server_msg_until(deadline) {
            IpcRecv::Msg(
                ServerToClientMsg::Exit {
                    exit_reason: yinz_ipc::ipc::ExitReason::Error(error),
                },
                _,
            ) => {
                assert!(
                    error.contains("no authorized destination attachment"),
                    "{error}"
                );
            },
            IpcRecv::Msg(message, _) => {
                panic!("unexpected native resume response: {message:?}")
            },
            _ => panic!("native resume refusal did not arrive"),
        }
        assert_eq!(control.inventory(&operation).clients, before.clients);
        let geometry = |panes: &[PaneInfo]| {
            panes
                .iter()
                .map(|pane| {
                    (
                        pane.id,
                        pane.geometry.outer.rows,
                        pane.geometry.outer.columns,
                        pane.focus.is_focused,
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(geometry(&pane_layout()), geometry(&panes_before));
    }
}

#[test]
fn session_update_refuses_legacy_client_without_sending_unknown_messages() {
    let fixture = Fixture::new();
    fixture.start();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut peer = Peer::connect(&fixture.socket());
    let before = peer.inventory(&operation);
    let mut legacy = Peer::connect(&fixture.socket());
    legacy
        .sender
        .send_client_msg(ClientToServerMsg::AttachClient {
            cli_assets: yinz_types::input::cli_assets::CliAssets {
                config_file_path: Some(fixture.root.path().join("config.kdl")),
                terminal_window_size: yinz_types::pane_size::Size { rows: 24, cols: 90 },
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        })
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match legacy.receiver.recv_server_msg_until(deadline) {
            IpcRecv::Msg(ServerToClientMsg::Render { .. }, _) => break,
            IpcRecv::Msg(_, _) => {},
            _ => panic!("legacy client did not attach"),
        }
    }
    let after = peer.inventory(&operation);
    let client = after
        .clients
        .iter()
        .find(|client| {
            !before
                .clients
                .iter()
                .any(|previous| previous.id == client.id)
        })
        .unwrap();
    assert!(!client.supports_update);
    let refusal = peer
        .request(
            &operation,
            SessionCommand::Client {
                client: client.id,
                request: Request {
                    token: uuid::Uuid::new_v4().to_string(),
                    request: ClientRequest::Participant(ParticipantRequest::Inventory),
                },
            },
        )
        .unwrap_err();
    assert!(
        refusal.contains(yinz_types::update_client::UNSUPPORTED_CLIENT),
        "{refusal}"
    );
    // A same-connection inventory reply is an ordering fence after the refused route.
    legacy.inventory(&operation);
    peer.request(
        &operation,
        SessionCommand::DisconnectUpdateClient { client: client.id },
    )
    .unwrap();
    loop {
        match legacy
            .receiver
            .recv_server_msg_until(Instant::now() + TIMEOUT)
        {
            IpcRecv::Msg(ServerToClientMsg::Exit { .. }, _) | IpcRecv::Eof => break,
            IpcRecv::Msg(ServerToClientMsg::UpdateRequest(_), _) => {
                panic!("legacy client received an unsupported update message")
            },
            IpcRecv::Msg(_, _) => {},
            IpcRecv::Idle => panic!("legacy client did not disconnect before the deadline"),
            IpcRecv::Malformed => panic!("malformed reply during legacy client disconnection"),
        }
    }
    // Exit is sent before the server removes the client. Inventory requests use
    // another router and can overtake that cleanup, so observe removal itself.
    let removed = Watched::new(None);
    std::thread::scope(|scope| {
        let removed = &removed;
        let peer = &mut peer;
        let operation = &operation;
        let client_id = client.id;
        scope.spawn(move || {
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                let inventory = peer.inventory(operation);
                let done = !inventory
                    .clients
                    .iter()
                    .any(|current| current.id == client_id);
                *removed.lock() = Some(inventory);
                if done {
                    return;
                }
            }
        });
        removed.wait_until_described(
            "legacy client removed after Exit",
            TIMEOUT,
            |inventory| {
                inventory
                    .as_ref()
                    .filter(|inventory| {
                        !inventory
                            .clients
                            .iter()
                            .any(|current| current.id == client_id)
                    })
                    .map(|_| ())
            },
            |inventory| format!("inventory: {inventory:?}"),
        );
    });
}

#[test]
fn failed_client_exec_reconnects_the_old_process_without_a_false_ready_ack() {
    let fixture = Fixture::new();
    fixture.start();
    let mut attached = Attached::start(&fixture);
    attached.wait_for("READY-first");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut peer = Peer::connect(&fixture.socket());
    let client = peer
        .inventory(&operation)
        .clients
        .into_iter()
        .find(|client| client.supports_update)
        .unwrap()
        .id;
    let panes: Vec<PaneInfo> = serde_json::from_slice(&fixture.success(&[
        "--session",
        SESSION,
        "action",
        "list-panes",
        "--json",
    ]))
    .unwrap();
    let pane = panes.iter().find(|pane| pane.title == "second").unwrap().id;
    let old_inode = fs::metadata(&fixture.binary).unwrap().ino();
    fixture.prepare(&operation);
    peer.participant(
        &operation,
        client,
        ParticipantRequest::Publish {
            operation: operation.clone(),
        },
    );
    // Metadata still validates as an executable. The missing interpreter fails
    // only at exec, after the old client has disconnected and restored its TTY.
    fs::write(
        &fixture.binary,
        b"#!/definitely-missing-yinz-test-interpreter\n",
    )
    .unwrap();
    assert_eq!(
        peer.client(
            &operation,
            client,
            ClientRequest::Restart {
                native: None,
                operation: operation.clone(),
                source_client: client,
                executable: fixture.binary.canonicalize().unwrap(),
                target: SessionConnection {
                    name: Some(SESSION.into()),
                    tab_position: Some(TabNumber::new(2)),
                    pane_id: Some(pane),
                    ..Default::default()
                },
            }
        ),
        ClientReply::Restarting
    );
    attached.wait_for("READY-second");
    assert!(attached.child.try_wait().unwrap().is_none());
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::metadata(format!("/proc/{}/exe", attached.child.id()))
            .unwrap()
            .ino(),
        old_inode
    );
    attached.master.write_all(b"after-failed-exec\n").unwrap();
    attached.wait_for("ECHO-second:after-failed-exec");
    let inventory = peer.inventory(&operation);
    assert!(inventory
        .clients
        .iter()
        .all(|client| client.resumed.is_none()));
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("second-input")).unwrap(),
        "after-failed-exec\n"
    );
    assert!(!fixture.root.path().join("first-input").exists());
    // Restore the valid installation so cleanup and later worker spawns are usable.
    Transaction::open(&fixture.binary, &fixture.data, &operation)
        .unwrap()
        .rollback()
        .unwrap();
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CoordinatorFixture {
    socket: PathBuf,
    data: PathBuf,
    operation: String,
    release: crate::update::Release,
    #[serde(default)]
    stale_clients: bool,
    /// The update is expected to end in RecoveryRequired instead of Complete (#257).
    #[serde(default)]
    expect_recovery: bool,
    /// Run `--resume-client ORIGINAL --client CURRENT` instead of the update (#257).
    #[serde(default)]
    resume: Option<(ClientId, ClientId)>,
    /// Text the recovery error must contain, when not the `--resume-client` guidance.
    #[serde(default)]
    recovery_error: Option<String>,
    /// The version the staged build reports when `release` is labelled otherwise, as a
    /// stable-labelled update of this prerelease build is (#258). The worker pins it as the
    /// coordinator's `PINNED_BUILD_VERSION`.
    #[serde(default)]
    build_version: Option<String>,
    /// Text the update's refusal must contain: the update is expected to stop before any
    /// installation is published (#259).
    #[serde(default)]
    refusal: Option<String>,
    /// Run the source update from discovery, through `run_with_channel`, so its pre-build
    /// participant gate decides; `release` only selects source mode (#259). Requires `refusal`:
    /// a passing gate would start a real workspace build.
    #[serde(default)]
    discover: bool,
    /// How long a client may take to answer, for a test that stops one.
    #[serde(default)]
    client_answer_timeout: Option<Duration>,
}

#[test]
#[ignore = "subprocess fixture with an isolated session environment"]
fn coordinator_test_worker() {
    let path =
        std::env::var_os("YINZ_TEST_UPDATE_COORDINATOR").expect("coordinator fixture request");
    let request: CoordinatorFixture = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    // The coordinator compares versions only on this thread: it spawns no threads.
    if let Some(version) = &request.build_version {
        eprintln!("coordinator stage: the staged build reports {version}");
        crate::live_update::coordinator::PINNED_BUILD_VERSION
            .set(Some(crate::update::version(version).unwrap()));
    }
    crate::live_update::coordinator::CLIENT_ANSWER_TIMEOUT.set(request.client_answer_timeout);
    if let Some((original, current)) = request.resume {
        eprintln!("coordinator stage: resume client {original} through {current}");
        let resumed = crate::live_update::coordinator::resume_client(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &request.socket,
            &request.data,
            original,
            current,
        );
        // A recovery the test expects to be refused names its reason (#428).
        if let Some(expected) = &request.recovery_error {
            let error = resumed.unwrap_err();
            eprintln!("coordinator stage: resume refused: {error:#}");
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            return;
        }
        resumed.unwrap();
        eprintln!("coordinator stage: complete");
        return;
    }
    if request.discover {
        let expected = request
            .refusal
            .as_deref()
            .expect("a discovery run must be refused before its build");
        assert!(
            request.release.source.is_some(),
            "only source updates are discovered"
        );
        eprintln!("coordinator stage: discover source update");
        let error = crate::live_update::coordinator::run_with_channel(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &request.socket,
            &request.data,
            &request.operation,
            true,
            request.release.channel,
        )
        .unwrap_err();
        eprintln!("coordinator stage: refused: {error:#}");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        return;
    }
    eprintln!("coordinator stage: open journal");
    let mut store = crate::live_update::journal::Store::open_with_channel(
        &request.socket,
        &request.data,
        &request.operation,
        request.release.source.is_some(),
        request.release.channel,
    )
    .unwrap();
    eprintln!("coordinator stage: connect source");
    let mut source = crate::live_update::transport::Connection::connect(&request.socket).unwrap();
    eprintln!("coordinator stage: inventory source");
    let mut inventory: Inventory = serde_json::from_value(
        source
            .request(&request.operation, SessionCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    // The staged candidate is this worktree's actual executable. Only the test's
    // discovery label is older, so the complete same-version handoff is exercised.
    if request.release.source.is_none() {
        inventory.running_version = "0.0.0".into();
    }
    if request.stale_clients {
        // The inventory was captured before the second client attached. Its
        // installation must be discovered and staged by the same transaction.
        inventory.clients.truncate(1);
    }
    if request.expect_recovery {
        // A window whose exec failed after Restarting is noticed only when readiness
        // never arrives; the healthy clients are ready well within this.
        crate::live_update::coordinator::CLIENT_READY_TIMEOUT.set(Duration::from_secs(10));
    }
    eprintln!("coordinator stage: execute release");
    let executed = crate::live_update::coordinator::execute_release(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &mut store,
        &mut source,
        inventory,
        request.release,
    );
    if let Some(expected) = &request.refusal {
        let error = executed.unwrap_err();
        eprintln!("coordinator stage: refused: {error:#}");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        return;
    }
    if request.expect_recovery {
        let error = executed.unwrap_err();
        eprintln!("coordinator stage: recovery required: {error:#}");
        let expected = request
            .recovery_error
            .as_deref()
            .unwrap_or("--resume-client");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        assert_eq!(
            store.journal.phase,
            crate::live_update::journal::Phase::RecoveryRequired
        );
        return;
    }
    executed.unwrap();
    eprintln!("coordinator stage: complete");
}

fn coordinator_diagnostics(fixture: &Fixture, operation: &str, log_path: &Path) -> String {
    let log = fs::read(log_path).unwrap_or_default();
    let log = String::from_utf8_lossy(&log[log.len().saturating_sub(16 * 1024)..]);
    let journal_path = fixture
        .data
        .join("updates")
        .join(operation)
        .join("journal.json");
    let journal: serde_json::Value = fs::read(journal_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let participants: Vec<_> = journal["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| serde_json::json!({"route": p["route"], "state": p["state"]}))
        .collect();
    let mut transfers = Vec::new();
    for data in [
        &fixture.data,
        &fixture.root.path().join("second-client-data"),
    ] {
        let directory = data
            .join("updates")
            .join(operation)
            .join("source-artifacts");
        for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
            let path = entry.path();
            if matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("part" | "gz")
            ) {
                transfers.push(format!(
                    "{}: {} bytes",
                    path.display(),
                    entry.metadata().map(|m| m.len()).unwrap_or_default()
                ));
            }
        }
    }
    format!("log tail: {log}\nphase: {}; participants: {participants:?}; errors: {}; source transfers: {transfers:?}", journal["phase"], journal["errors"])
}

#[test]
fn full_update_coordinator_preserves_two_clients_focus_input_and_terminal_processes() {
    check_full_update_coordinator(false, false, false);
}

#[test]
#[cfg(target_os = "linux")]
fn same_version_source_update_streams_to_client_and_preserves_processes() {
    check_full_update_coordinator(true, false, false);
}

#[test]
fn coordinator_reconciles_client_missing_from_initial_inventory() {
    check_full_update_coordinator(false, true, false);
}

#[test]
fn session_takes_input_and_a_new_name_while_its_update_is_staged() {
    check_full_update_coordinator(false, false, true);
}

/// Holds the next installation's staging open until `work` returns.
fn while_staging(fixture: &Fixture, coordinator: &mut Child, work: impl FnOnce()) {
    let probe = hold_staging(fixture, coordinator);
    work();
    super::reply_to_session_probe(probe, yinz_types::session_update::PROTOCOL_VERSION);
}

/// Before it stages, a participant asks every local session what it supports. Returns that
/// question, which holds the participant until it is answered.
fn hold_staging(fixture: &Fixture, coordinator: &mut Child) -> interprocess::local_socket::Stream {
    use interprocess::local_socket::{traits::Listener, ListenerNonblockingMode};
    let probed = fixture.socket().with_file_name("probed-by-staging");
    let listener = yinz_ipc::consts::ipc_bind(&probed).unwrap();
    listener
        .set_nonblocking(ListenerNonblockingMode::Accept)
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let probe = loop {
        match listener.accept() {
            Ok(stream) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {},
            Err(error) => panic!("accept staging probe: {error}"),
        }
        assert!(
            Instant::now() < deadline && coordinator.try_wait().unwrap().is_none(),
            "the coordinator never staged an installation"
        );
        std::thread::park_timeout(Duration::from_millis(10));
    };
    // Later participants find no session here.
    drop(listener);
    let _ = fs::remove_file(probed);
    probe
}

fn check_full_update_coordinator(from_source: bool, stale_clients: bool, use_meanwhile: bool) {
    use sha2::{Digest, Sha256};
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join("config.kdl"), "detachable_panes true\nmirror_session false\nload_plugins clear-defaults=true\ndefault_mode \"locked\"\nscreensaver false\n").unwrap();
    fixture.start();
    let mut first = Attached::start(&fixture);
    first.wait_for("READY-first");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&fixture.socket());
    let before = source.inventory(&operation);
    let first_id = before
        .clients
        .iter()
        .find(|client| client.supports_update)
        .unwrap()
        .id;
    // Source updates must stream to a separate client installation, so this
    // client cannot satisfy preparation by reading the server's staging files.
    let second_binary = if from_source || stale_clients {
        let binary = fixture.executables().join("second-client-yinz");
        fs::copy(&fixture.binary, &binary).unwrap();
        binary
    } else {
        fixture.binary.clone()
    };
    // This client syncs every chunk of the source archive four times. While other builds and tests
    // kept the disk busy, those syncs took three quarters of the transfer, which then outlasted the
    // limit below. The archive is the one large file here: executables are staged beside the
    // installed one.
    let synced = from_source.then(|| {
        tempfile::Builder::new()
            .prefix("second-client-")
            .tempdir_in(yinz_test_support::synced_fixture_parent())
            .unwrap()
    });
    let second_data = if from_source || stale_clients {
        let data = synced
            .as_ref()
            .map_or(fixture.root.path(), |directory| directory.path())
            .join("second-client-data");
        yinz_runtime::builtin_generation::install(&data).unwrap();
        data
    } else {
        fixture.data.clone()
    };
    let mut second_command = fixture.command_for(&second_binary, &second_data);
    second_command.args(["attach", SESSION]);
    let mut second = Attached::start_command(second_command);
    second.wait_for("READY-first");
    let second_id = source
        .inventory(&operation)
        .clients
        .into_iter()
        .find(|client| client.supports_update && client.id != first_id)
        .unwrap()
        .id;
    source
        .sender
        .send_client_msg(ClientToServerMsg::Action {
            action: yinz_types::input::actions::Action::GoToTab {
                index: TabNumber::new(2),
            },
            terminal_id: None,
            client_id: Some(second_id),
            is_cli_client: true,
        })
        .unwrap();
    second.wait_for("READY-second");
    let pids: Vec<i32> = ["first-input.pid", "second-input.pid"]
        .iter()
        .map(|name| {
            fs::read_to_string(fixture.root.path().join(name))
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        })
        .collect();
    let old_inode = fs::metadata(&fixture.binary).unwrap().ino();
    let release = if from_source {
        source_fixture_release(&fixture, &operation)
    } else {
        fixture.prepare(&operation);
        let release = crate::update::Release {
            channel: yinz_types::session_update::ReleaseChannel::Prerelease,
            source: None,
            tag_name: yinz_runtime::consts::VERSION.into(),
            assets: vec![],
        };
        let receipts = fixture
            .data
            .join("updates")
            .join(&operation)
            .join("participants");
        fs::create_dir_all(&receipts).unwrap();
        let executable = fixture.binary.canonicalize().unwrap();
        let key = crate::update::hex(&Sha256::digest(executable.as_os_str().as_encoded_bytes()));
        fs::write(
            receipts.join(format!("{key}.json")),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();
        if stale_clients {
            drop(
                Transaction::prepare(&fixture.release(), &second_binary, &second_data, &operation)
                    .unwrap(),
            );
            let receipts = second_data
                .join("updates")
                .join(&operation)
                .join("participants");
            fs::create_dir_all(&receipts).unwrap();
            let executable = second_binary.canonicalize().unwrap();
            let key =
                crate::update::hex(&Sha256::digest(executable.as_os_str().as_encoded_bytes()));
            fs::write(
                receipts.join(format!("{key}.json")),
                serde_json::to_vec(&release).unwrap(),
            )
            .unwrap();
        }
        release
    };
    let source_identity = release.source.clone();
    let request_path = fixture.root.path().join("coordinator.json");
    fs::write(
        &request_path,
        serde_json::to_vec(&CoordinatorFixture {
            socket: fixture.socket(),
            data: fixture.data.clone(),
            operation: operation.clone(),
            release,
            stale_clients,
            expect_recovery: false,
            resume: None,
            recovery_error: None,
            build_version: None,
            refusal: None,
            discover: false,
            client_answer_timeout: None,
        })
        .unwrap(),
    )
    .unwrap();
    let log_path = fixture.root.path().join("coordinator.log");
    let log = File::create(&log_path).unwrap();
    let environment = fixture.command();
    let mut command = Command::new(std::env::current_exe().unwrap());
    fixture.root.inherit(&mut command);
    command.env_clear();
    for (name, value) in environment.get_envs() {
        if let Some(value) = value {
            command.env(name, value);
        }
    }
    command
        .current_dir(environment.get_current_dir().unwrap())
        .env("YINZ_TEST_UPDATE_COORDINATOR", &request_path)
        .args([
            "--exact",
            "live_update::tests::client_update_real::coordinator_test_worker",
            "--ignored",
            "--nocapture",
        ])
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    let mut child = command.spawn().unwrap();
    let mut session = SESSION;
    if use_meanwhile {
        while_staging(&fixture, &mut child, || {
            first.master.write_all(b"while-staging\n").unwrap();
            first.wait_for("ECHO-first:while-staging");
            session = "renamed";
            fixture.success(&["--session", SESSION, "action", "rename-session", session]);
        });
    }
    let completed = Watched::new(None);
    // Source transfer carries the much larger debug executable through the
    // production bounded request path; this test measures correctness, not speed.
    // About 1,100 chunks take 100 ms each on a quiet machine and 130 beside a busy disk, which
    // took 490 before the client's data was in memory. Hosts without such a directory still do.
    let worker_timeout = Duration::from_secs(if from_source { 600 } else { 180 });
    let status = std::thread::scope(|scope| {
        let completed = &completed;
        let child = &mut child;
        scope.spawn(move || {
            // Child::wait has no timeout and holds the child needed for cleanup.
            // Keep bounded try_wait polling so a stuck worker can be killed and
            // reaped without leaving a scoped waiter blocked indefinitely.
            let deadline = Instant::now() + worker_timeout;
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        *completed.lock() = Some(Ok(status));
                        return;
                    },
                    Ok(None) => {},
                    Err(error) => {
                        let killed = child.kill();
                        let reaped = child.wait();
                        *completed.lock() = Some(Err(format!(
                            "failed to observe worker: {error}; kill: {killed:?}; reap: {reaped:?}"
                        )));
                        return;
                    },
                }
                if Instant::now() >= deadline {
                    let killed = child.kill();
                    let reaped = child.wait();
                    *completed.lock() = Some(Err(format!(
                        "timed out after {worker_timeout:?} waiting for full update coordinator to finish; kill: {killed:?}; reap: {reaped:?}"
                    )));
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(10));
            }
        });
        completed.wait_until_described(
            "full update coordinator to finish",
            worker_timeout + Duration::from_secs(10),
            |state| state.clone(),
            |state| format!(
                "worker outcome: {state:?}; log: {}",
                coordinator_diagnostics(&fixture, &operation, &log_path)
            ),
        )
    }).unwrap_or_else(|error| panic!(
        "{error}; log: {}",
        coordinator_diagnostics(&fixture, &operation, &log_path)
    ));
    assert!(
        status.success(),
        "coordinator: {}\njournal: {}",
        fs::read_to_string(&log_path).unwrap(),
        fs::read_to_string(
            fixture
                .data
                .join("updates")
                .join(&operation)
                .join("journal.json")
        )
        .unwrap_or_default()
    );
    drop(source);
    let mut destination = Peer::connect(&fixture.socket().with_file_name(session));
    let after = destination.inventory(&operation);
    assert_ne!(after.server_pid, before.server_pid);
    assert_eq!(after.session, session);
    let source_exited = Watched::new(Ok(false));
    std::thread::scope(|scope| {
        let source_exited = &source_exited;
        scope.spawn(move || {
            // This server is not our child, so waitpid cannot observe its exit.
            // There is no portable exit notification for an arbitrary PID; poll
            // liveness within the existing deadline and publish the actual result.
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                let state = yinz_process::liveness::has_exited(before.server_pid)
                    .map_err(|error| format!("server PID {}: {error}", before.server_pid));
                let done = !matches!(state, Ok(false));
                *source_exited.lock() = state;
                if done {
                    return;
                }
                if Instant::now() >= deadline {
                    *source_exited.lock() = Err(format!(
                        "timed out waiting for server PID {} to exit; last observed alive",
                        before.server_pid
                    ));
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(10));
            }
        });
        source_exited
            .wait_until_described(
                "retired source server to exit after completed handoff",
                Duration::from_secs(15),
                |state| (!matches!(state, Ok(false))).then(|| state.clone()),
                |state| format!("server PID {}: {state:?}", before.server_pid),
            )
            .expect("retired source server to exit after completed handoff");
    });
    for source_id in [first_id, second_id] {
        assert!(
            after
                .clients
                .iter()
                .any(|client| client.resumed == Some((operation.clone(), source_id))),
            "missing client {source_id}: {after:?}"
        );
    }
    let new_inode = fs::metadata(&fixture.binary).unwrap().ino();
    assert_ne!(new_inode, old_inode);
    #[cfg(target_os = "linux")]
    for (process, binary) in [
        (first.child.id(), &fixture.binary),
        (second.child.id(), &second_binary),
        (after.server_pid, &fixture.binary),
    ] {
        assert_eq!(
            fs::metadata(format!("/proc/{process}/exe")).unwrap().ino(),
            fs::metadata(binary).unwrap().ino()
        );
    }
    for pid in pids {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
            .expect("original terminal process survives the complete update");
    }
    first
        .master
        .write_all(b"after-full-update-first\n")
        .unwrap();
    second
        .master
        .write_all(b"after-full-update-second\n")
        .unwrap();
    first.wait_for("ECHO-first:after-full-update-first");
    second.wait_for("ECHO-second:after-full-update-second");
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("first-input")).unwrap(),
        if use_meanwhile {
            "while-staging\nafter-full-update-first\n"
        } else {
            "after-full-update-first\n"
        }
    );
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("second-input")).unwrap(),
        "after-full-update-second\n"
    );
    let journal: serde_json::Value = serde_json::from_slice(
        &fs::read(
            fixture
                .data
                .join("updates")
                .join(&operation)
                .join("journal.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(journal["phase"], "Complete");
    assert!(journal["restart_required"].as_array().unwrap().is_empty());
    if let Some(identity) = source_identity {
        assert_eq!(after.running_version, before.running_version);
        assert!(!fixture
            .data
            .join("updates")
            .join(&operation)
            .join("source-artifacts")
            .exists());
        assert_eq!(journal["release"]["source"]["commit"], identity.commit);
        for binary in [&fixture.binary, &second_binary] {
            assert_eq!(
                crate::live_update::artifacts::digest_file(binary).unwrap(),
                identity.artifacts[0].binary_sha256
            );
        }
        let received = crate::live_update::artifacts::archive_path(
            &second_data,
            &operation,
            &identity.artifacts[0].target,
        )
        .unwrap();
        assert_eq!(
            crate::live_update::artifacts::digest_file(&received).unwrap(),
            identity.artifacts[0].sha256
        );
    }
}

fn source_fixture_release(fixture: &Fixture, operation: &str) -> crate::update::Release {
    use crate::live_update::artifacts;
    let target = crate::update::target(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    let binary = fixture.executables().join("source-yinz");
    fs::copy(&fixture.binary, &binary).unwrap();
    // Release packages strip symbols. Keep all of this checkout's executable
    // code, but omit compiler/debug metadata from the transport fixture too.
    // Otherwise chunk count grows with debug info rather than the behavior this
    // correctness test covers, spending minutes launching per-chunk helpers.
    let stripped = Command::new("strip")
        .arg("--strip-all")
        .arg(&binary)
        .output()
        .expect("source update fixture requires binutils strip");
    assert!(stripped.status.success(), "strip fixture: {stripped:?}");
    // A changed executable with the same Cargo version makes a version-only
    // no-op or readiness check observable without building a second workspace.
    fs::OpenOptions::new()
        .append(true)
        .open(&binary)
        .unwrap()
        .write_all(b"\nsource-update-same-version-fixture\n")
        .unwrap();
    let archive = artifacts::archive_path(&fixture.data, operation, target).unwrap();
    fs::create_dir_all(archive.parent().unwrap()).unwrap();
    let encoder =
        flate2::write::GzEncoder::new(File::create(&archive).unwrap(), flate2::Compression::fast());
    let mut bundle = tar::Builder::new(encoder);
    bundle.append_path_with_name(&binary, "yinz").unwrap();
    bundle
        .append_dir_all("plugins/builtins", fixture.data.join("plugins/builtins"))
        .unwrap();
    bundle.into_inner().unwrap().finish().unwrap();
    let artifact = yinz_types::update_client::SourceArtifact {
        target: target.into(),
        sha256: artifacts::digest_file(&archive).unwrap(),
        size: fs::metadata(&archive).unwrap().len(),
        binary_sha256: artifacts::digest_file(&binary).unwrap(),
    };
    assert!(
        artifact.size > 2 * artifacts::CHUNK_SIZE as u64,
        "fixture must stream multiple bounded chunks"
    );
    eprintln!(
        "source fixture: executable={} bytes, archive={} bytes",
        fs::metadata(&binary).unwrap().len(),
        artifact.size
    );
    crate::update::Release {
        channel: Default::default(),
        source: Some(crate::update::SourceRelease {
            commit: "a".repeat(40),
            artifacts: vec![artifact],
        }),
        tag_name: yinz_runtime::consts::VERSION.into(),
        assets: vec![],
    }
}

/// A loaded machine can take a while to finish a pane's startup, and a transfer requested before
/// then is refused. Here a wrapper in place of the server's executable holds one supervisor back
/// until the wait has seen the pending work, so the refusal and the wait do not depend on timing.
/// Only two requests pass before the release, well inside the 5 s a supervisor has to answer.
#[test]
fn settling_waits_for_a_held_terminal_startup_that_a_direct_request_refuses() {
    use yinz_types::{
        input::actions::Action, internal_ids::TabId, session_migration::PreparationWork,
    };
    let fixture = Fixture::new();
    fs::write(
        fixture.root.path().join("config.kdl"),
        "detachable_panes true\nload_plugins clear-defaults=true\n",
    )
    .unwrap();
    fixture.start();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut peer = Peer::connect(&fixture.socket());
    settled_session::settle(
        Instant::now() + TIMEOUT,
        |command| peer.request(&operation, command).unwrap(),
        |_| {},
    );

    let release = fixture.root.path().join("release-startup");
    nix::unistd::mkfifo(
        &release,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    // Holding both ends keeps the wrapper's open and the write below from blocking.
    let mut gate = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release)
        .unwrap();
    let held = fixture.root.path().join("startup-held");
    let executable = fixture.binary.with_file_name("yinz-behind-wrapper");
    fs::rename(&fixture.binary, &executable).unwrap();
    yinz_test_support::write_warm_script(
        &fixture.binary,
        &format!(
            ": > '{}'\nIFS= read -r release < '{}'\nexec '{}' \"$@\"",
            held.display(),
            release.display(),
            executable.display()
        ),
    );
    // Routing this action may itself wait for the pane, so it has a connection of its own.
    let mut opener = Peer::connect(&fixture.socket());
    opener
        .sender
        .send_client_msg(ClientToServerMsg::Action {
            action: Action::NewTiledPane {
                direction: None,
                command: None,
                pane_name: None,
                near_current_pane: false,
                no_focus: true,
                borderless: None,
                tab_id: Some(TabId::new(0)),
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true,
        })
        .unwrap();
    let started = Instant::now();
    while !held.exists() {
        assert!(started.elapsed() < TIMEOUT, "no supervisor was started");
        // The wrapper has no other way to report; poll without spinning.
        std::thread::park_timeout(Duration::from_millis(1));
    }

    let refused = peer
        .request(&operation, SessionCommand::PrepareMigration)
        .unwrap_err();
    assert_eq!(
        refused,
        "terminal startup, restart, or tab adoption is still pending; retry once it finishes"
    );
    let mut reported = Vec::new();
    settled_session::settle(
        Instant::now() + TIMEOUT,
        |command| peer.request(&operation, command).unwrap(),
        |work| {
            if reported.is_empty() {
                gate.write_all(b"continue\n").unwrap();
            }
            reported.push(work.to_vec());
        },
    );
    assert_eq!(
        reported.first(),
        Some(&vec![PreparationWork::TerminalPlacement]),
        "{reported:?}"
    );
    let inventory: yinz_types::session_migration::SessionMigrationInventory =
        serde_json::from_value(
            peer.request(&operation, SessionCommand::PrepareMigration)
                .unwrap(),
        )
        .unwrap();
    assert_eq!(inventory.tabs[0].panes.len(), 2, "{inventory:?}");
    fs::rename(&executable, &fixture.binary).unwrap();
}

#[test]
fn fixture_drop_stops_real_server_and_panes_before_removing_installation() {
    let fixture = Fixture::new();
    fixture.start();
    let root = fixture.root.path().to_owned();
    let sockets = fixture.root.socket_dir().to_owned();
    let mut peer = Peer::connect(&fixture.socket());
    let inventory = peer.inventory(&uuid::Uuid::new_v4().to_string());
    // Inventory and terminal content prove both pane scripts started before teardown.
    let attached = Attached::start(&fixture);
    attached.wait_for("READY-first");
    fixture.success(&["--session", SESSION, "action", "go-to-tab", "2"]);
    attached.wait_for("READY-second");
    let pids: Vec<u32> = ["first-input.pid", "second-input.pid"]
        .into_iter()
        .map(|name| {
            fs::read_to_string(root.join(name))
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        })
        .collect();
    drop(attached);
    drop(peer);
    drop(fixture);
    assert!(!root.exists());
    assert!(!sockets.exists());
    for pid in std::iter::once(inventory.server_pid).chain(pids) {
        assert!(
            yinz_process::liveness::has_exited(pid).unwrap(),
            "fixture process {pid} survived cleanup"
        );
    }
}
