//! Disposable process-level regressions for deletion and same-name resurrection.
use interprocess::local_socket::traits::Listener;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::Duration,
};
use yinz_ipc::ipc::{
    ClientToServerMsg, ExitReason, IpcRecv, IpcSenderWithContext, ServerToClientMsg,
};
use yinz_runtime::session_checkpoint::{write_checkpoint, SessionCheckpoint};

const NAME: &str = "recreation";
const MARKER: &str = "floating-plugin-marker";

// A session can span several process launches. Cargo can replace the build
// artifact between them, even during test discovery with different features.
fn session_binary() -> PathBuf {
    std::env::var_os("YINZ_TEST_WORKER_GENERATION")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_yinz")))
}

#[path = "agent_launch_transaction.rs"]
mod agent_launch_transaction;

#[path = "restored_agent_adoption.rs"]
mod restored_agent_adoption;

#[path = "composer_live.rs"]
mod composer_live;
#[path = "local_attach.rs"]
mod local_attach;
#[path = "project_assignments.rs"]
mod project_assignments;
#[path = "remote_relay_process.rs"]
mod remote_relay_process;
#[path = "remote_startup.rs"]
mod remote_startup;
#[path = "remote_tunnel_attach.rs"]
mod remote_tunnel_attach;
#[path = "session_update_real.rs"]
mod session_update_real;
#[path = "stub_ssh_host.rs"]
mod stub_ssh_host;

#[path = "missed_server.rs"]
mod missed_server;
#[path = "real_fixture.rs"]
mod real_fixture;

#[cfg(target_os = "linux")]
#[path = "stalled_checkpoint.rs"]
mod stalled_checkpoint;

#[path = "settled_session.rs"]
mod settled_session;

fn has_terminal(panes: &[serde_json::Value]) -> bool {
    panes.iter().any(|pane| pane["is_plugin"] == false)
}

/// The CLI has no notification for a change to this listing. Poll the server
/// until one reply satisfies the entire predicate, keeping that exact reply.
fn wait_for_listing(
    what: &str,
    mut list: impl FnMut() -> Option<serde_json::Value>,
    ready: impl Fn(&[serde_json::Value]) -> bool,
) -> Vec<serde_json::Value> {
    let timeout = yinz_test_support::default_timeout();
    let deadline = std::time::Instant::now() + timeout;
    let mut last = None;
    loop {
        if let Some(reply) = list() {
            match reply {
                serde_json::Value::Array(panes) if ready(&panes) => return panes,
                other => last = Some(other),
            }
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(
            !left.is_zero(),
            "timed out after {timeout:?} waiting for {what}. Last reply: {last:#?}"
        );
        std::thread::park_timeout(left.min(Duration::from_millis(50)));
    }
}

#[test]
fn a_session_can_answer_before_it_has_a_terminal() {
    use serde_json::json;
    let mut replies = [
        None,
        Some(json!([])),
        Some(json!([{"is_plugin": true}])),
        Some(json!([{"is_plugin": false}])),
    ]
    .into_iter();
    let panes = wait_for_listing("a terminal", || replies.next().unwrap(), has_terminal);
    assert_eq!(panes, [json!({"is_plugin": false})]);
}

/// Shell markers and process logs have no in-process notification. The file can
/// exist before its writer has finished the first line.
fn wait_for_file_text(path: &std::path::Path, what: &str, ready: impl Fn(&str) -> bool) -> String {
    let timeout = yinz_test_support::default_timeout();
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match fs::read_to_string(path) {
            Ok(value) if ready(&value) => return value,
            Ok(_) => {},
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
                ) => {},
            Err(error) => panic!("read {} while waiting for {what}: {error}", path.display()),
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(
            !left.is_zero(),
            "timed out after {timeout:?} waiting for {what} in {}",
            path.display()
        );
        std::thread::park_timeout(left.min(Duration::from_millis(10)));
    }
}

struct Session(real_fixture::RealFixture);
impl Session {
    fn new() -> Self {
        Self::in_fixture(real_fixture::RealFixture::new("ysr-"))
    }
    /// For tests with a product deadline that startup's disk syncs could use up.
    fn in_memory() -> Self {
        Self::in_fixture(real_fixture::RealFixture::in_memory("ysr-"))
    }
    fn in_fixture(root: real_fixture::RealFixture) -> Self {
        for dir in ["home", "config", "data", "cache", "tmp", "runtime"] {
            fs::create_dir(root.path().join(dir)).unwrap();
        }
        let session = Self(root);
        fs::create_dir_all(session.socket().parent().unwrap()).unwrap();
        fs::write(
            session.0.path().join("config.kdl"),
            "detachable_panes false\nload_plugins clear-defaults=true\n",
        )
        .unwrap();
        session
    }
    fn command(&self) -> Command {
        self.command_for(&session_binary())
    }
    fn command_for(&self, binary: &std::path::Path) -> Command {
        self.configure(Command::new(binary))
    }
    fn configure(&self, mut cmd: Command) -> Command {
        self.0.inherit(&mut cmd);
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default());
        for (key, dir) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("TMPDIR", "tmp"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            cmd.env(key, self.0.path().join(dir));
        }
        cmd.current_dir(self.0.path().join("home"))
            .arg("--config-dir")
            .arg(self.0.path().join("config"));
        cmd.env("YINZ_SOCKET_DIR", self.0.socket_dir())
            .env("SHELL", "/bin/sh")
            .env("TERM", "xterm-256color")
            .arg("--config")
            .arg(self.0.path().join("config.kdl"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = self.command();
        cmd.args(args);
        eprintln!("argv/environment: {cmd:?}");
        let output = cmd.output().unwrap();
        eprintln!(
            "status={} stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }
    fn success(&self, args: &[&str]) -> Output {
        let out = self.run(args);
        assert!(out.status.success());
        out
    }
    fn wait_for_panes(&self, floating_plugin: bool) {
        let panes = self.wait_for_pane_list("all layout panes to finish loading", |panes| {
            let floating = panes.iter().find(|pane| {
                pane["is_plugin"] == true
                    && pane["is_floating"] == true
                    && pane.to_string().contains(MARKER)
            });
            has_terminal(panes)
                && if floating_plugin {
                    floating.is_some_and(|pane| self.plugin_running(&pane["id"]))
                } else {
                    floating.is_none()
                }
        });
        eprintln!("ready panes: {panes:?}");
    }
    /// Poll `list-panes` until its panes satisfy `ready`, and return them. The session answers
    /// before the panes of its layout exist, so a single read can come too early.
    fn wait_for_pane_list(
        &self,
        what: &str,
        ready: impl Fn(&[serde_json::Value]) -> bool,
    ) -> Vec<serde_json::Value> {
        self.wait_for_pane_list_in(NAME, what, ready)
    }
    fn wait_for_pane_list_in(
        &self,
        name: &str,
        what: &str,
        ready: impl Fn(&[serde_json::Value]) -> bool,
    ) -> Vec<serde_json::Value> {
        wait_for_listing(what, || self.list_panes_in(name), ready)
    }
    /// Poll the server's log until `ready` accepts it. For events that nothing outside the server
    /// can observe otherwise.
    fn wait_for_log(&self, what: &str, ready: impl Fn(&str) -> bool) {
        let path = self.0.path().join(format!(
            "tmp/yinz-{}/yinz-log/yinz.log",
            nix::unistd::Uid::current()
        ));
        wait_for_file_text(&path, what, ready);
    }
    fn plugin_running(&self, id: &serde_json::Value) -> bool {
        let out = self
            .command()
            .args(["--session", NAME, "plugins", "list", "--running", "--json"])
            .output()
            .unwrap();
        let Ok(list) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
            return false;
        };
        list["plugins"].as_array().is_some_and(|plugins| {
            plugins
                .iter()
                .any(|plugin| plugin["state"] == "running" && plugin["id"] == *id)
        })
    }
    /// `list-panes --json` for NAME, or `None` while the session cannot answer. Quiet, so a
    /// poll does not log every attempt.
    fn list_panes(&self) -> Option<serde_json::Value> {
        self.list_panes_in(NAME)
    }
    fn list_panes_in(&self, name: &str) -> Option<serde_json::Value> {
        let out = self
            .command()
            .args(["--session", name, "action", "list-panes", "--json"])
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).ok()
    }
    fn socket(&self) -> PathBuf {
        self.0
            .socket_dir()
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
            .join(NAME)
    }
    fn folder(&self) -> PathBuf {
        self.0
            .path()
            .join(if cfg!(target_os = "macos") {
                "home/Library/Caches/org.Yinz-Contributors.Yinz"
            } else {
                "cache/yinz"
            })
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
            .join("session_info")
            .join(NAME)
    }
    fn checkpoint(&self) -> String {
        let folder = self.folder();
        let checkpoint = SessionCheckpoint::read(&folder).unwrap();
        let layout = fs::read_to_string(checkpoint.layout_path()).unwrap();
        eprintln!(
            "current={:?}\nmetadata={}\nlayout={layout}",
            fs::read_link(folder.join("current")),
            fs::read_to_string(checkpoint.metadata_path()).unwrap()
        );
        layout
    }
}

#[test]
fn empty_session_lists_keep_diagnostics_out_of_the_pipeline() {
    let session = Session::new();
    for args in [&["list-sessions"][..], &["list-sessions", "--short"]] {
        let output = session.run(args);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, b"No active yinz sessions found.\n");
    }
}

#[tokio::test]
async fn subscribe_exits_after_head() {
    let session = Session::in_memory();
    session.success(&[
        "--layout-string",
        r#"layout { pane command="/bin/sh" { args "-c" "i=0; while :; do echo tick-$i; i=$((i+1)); sleep 0.1; done"; }; }"#,
        "attach",
        "--create-background",
        NAME,
    ]);
    let panes = session.wait_for_pane_list("the printing terminal", has_terminal);
    let id = panes
        .iter()
        .find(|pane| pane["is_plugin"] == false)
        .unwrap()["id"]
        .as_u64()
        .unwrap();

    let (reader, writer) = std::io::pipe().unwrap();
    let subscribe = tokio::process::Command::from(session.command())
        .args(["--session", NAME, "subscribe", "--pane-id", &id.to_string()])
        .stdout(writer)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let head = tokio::process::Command::new("head")
        .arg("-1")
        .stdin(reader)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (head, subscribe) = tokio::time::timeout(yinz_test_support::default_timeout(), async {
        tokio::try_join!(head.wait_with_output(), subscribe.wait_with_output())
    })
    .await
    .expect("subscribe | head -1 did not exit")
    .unwrap();
    assert!(head.status.success(), "{head:?}");
    assert!(head.stdout.ends_with(b"\n"), "{head:?}");
    assert!(subscribe.status.success(), "{subscribe:?}");
    let panes = session.list_panes().unwrap();
    assert!(
        panes.as_array().unwrap().iter().any(|pane| {
            pane["is_plugin"] == false && pane["id"] == id && pane["exited"] == false
        }),
        "{panes}"
    );
}

#[test]
fn pane_shell_inherits_the_launching_clients_umask_through_daemonization() {
    let session = Session::new();
    // Set the mask in the child only. The pane reports its actual mask so
    // default ACLs on the test directory cannot influence the observation.
    let mut shell = Command::new("/bin/sh");
    shell
        .args(["-c", r#"umask 027; exec "$@""#, "launch"])
        .arg(session_binary());
    let launch_dir = session.0.path().join("project");
    fs::create_dir(&launch_dir).unwrap();
    let output = session.configure(shell).current_dir(&launch_dir).args([
        "--layout-string",
        r#"layout { pane command="/bin/sh" { args "-c" "pwd -P > \"$HOME/cwd\"; umask > \"$HOME/mask\"; exec /bin/sh"; }; }"#,
        "attach", "--create-background", NAME,
    ]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let path = session.0.path().join("home/mask");
    session.wait_for_pane_list("pane shell to report its umask", |_| {
        fs::read_to_string(&path).is_ok_and(|s| s.ends_with('\n'))
    });
    let mask = fs::read_to_string(path).unwrap();
    assert_eq!(u32::from_str_radix(mask.trim(), 8), Ok(0o027));

    let pane_cwd = fs::read_to_string(session.0.path().join("home/cwd")).unwrap();
    assert_eq!(
        PathBuf::from(pane_cwd.trim_end_matches('\n')),
        launch_dir.canonicalize().unwrap()
    );
}

#[test]
fn startup_traces_identify_processes_and_stages_without_config_values() {
    let session = Session::new();
    fs::write(
        session.0.path().join("config.kdl"),
        "detachable_panes false\nmouse_mod false\nload_plugins clear-defaults=true\nenv { STARTUP_PRIVATE \"startup-config-secret\"; }\n",
    )
    .unwrap();
    session.success(&[
        "--layout-string",
        "layout { pane; } // startup-argument-secret",
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(false);
    let log = fs::read_to_string(session.0.path().join(format!(
        "tmp/yinz-{}/yinz-log/yinz.log",
        nix::unistd::Uid::current()
    )))
    .unwrap();
    for stage in [
        "cli.create_directories",
        "cli.setup",
        "cli.config",
        "cli.layout",
        "cli.themes",
        "client.server_spawn",
        "client.server_wait",
        "client.send_first_message",
        "server.session_ownership",
        "server.bind_socket",
        "server.config_and_layout",
        "server.host_identity",
        "server.init_session",
    ] {
        assert!(
            log.contains(&format!("stage={stage} event=begin")),
            "{stage}: {log}"
        );
        assert!(
            log.contains(&format!("stage={stage} event=end elapsed_us=")),
            "{stage}: {log}"
        );
    }
    for marker in [
        "process kind=attach ppid=",
        "process kind=server ppid=",
        "exe=Some(",
        "pre_logger_us=",
        "logger_us=",
        "kind=new detached=true",
        "IPC FirstClientConnected write finished",
        "first client dispatch complete",
    ] {
        assert!(log.contains(marker), "missing {marker}: {log}");
    }
    fn pid(line: &str) -> u32 {
        let (_, pid) = line.split_once("[pid=").expect("log line has a PID");
        pid.split_once(']').unwrap().0.parse().unwrap()
    }
    for line in log.lines().filter(|line| line.contains("startup trace:")) {
        assert!(pid(line) > 0);
    }
    // The server and pane queries load independently. Count only the attaching client.
    let attach = pid(log
        .lines()
        .find(|line| line.contains("process kind=attach "))
        .unwrap());
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("unknown top-level settings") && pid(line) == attach)
            .count(),
        1,
        "{log}"
    );
    assert!(
        !log.contains("startup-config-secret"),
        "config leaked: {log}"
    );
    assert!(
        !log.contains("startup-argument-secret"),
        "arguments leaked: {log}"
    );
}

#[cfg(target_os = "linux")]
fn server_pid(session: &Session) -> Option<i32> {
    use nix::libc;
    use std::os::fd::AsRawFd;
    let socket = std::os::unix::net::UnixStream::connect(session.socket()).unwrap();
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = std::mem::size_of_val(&credentials) as libc::socklen_t;
    // Both pointers refer to initialized, correctly sized values for SO_PEERCRED.
    assert_eq!(
        unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut size,
            )
        },
        0
    );
    Some(credentials.pid)
}
#[cfg(not(target_os = "linux"))]
fn server_pid(_session: &Session) -> Option<i32> {
    None
}

fn floating_plugin(session: &Session) -> PathBuf {
    let path = yinz_test_support::stage_sdk_peer(session.0.path(), MARKER, "").join("plugin.kdl");
    fs::write(
        &path,
        format!("runner \"exec\"\ncommand \"./peer\" \"declared\" \"{MARKER}\"\npane\n"),
    )
    .unwrap();
    path
}

fn recreation(delete: bool, kill_first: bool) {
    let session = Session::new();
    let plugin = floating_plugin(&session);
    let layout = session.0.path().join("layout.kdl");
    fs::write(&layout, format!("layout {{\n pane\n floating_panes {{\n pane name=\"{MARKER}\" {{ plugin location=\"file:{}\"; }}\n }}\n}}\n", plugin.display())).unwrap();
    session.success(&[
        "--layout",
        layout.to_str().unwrap(),
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(true);
    let old_pid = server_pid(&session);
    eprintln!(
        "old server pid={old_pid:?}, socket={:?}",
        fs::metadata(session.socket()).unwrap()
    );
    session.success(&["--session", NAME, "action", "save-session"]);
    assert!(session.checkpoint().contains(MARKER));
    if kill_first {
        // The save completed against this live server; this kill must use completion.
        assert!(session.socket().exists());
        session.success(&["kill-session", NAME]);
        assert!(session.checkpoint().contains(MARKER));
    }
    if delete {
        session.success(&["delete-session", "--force", NAME]);
        assert!(
            !session.folder().exists(),
            "successful deletion left persistence"
        );
    }
    fs::write(&layout, "layout { pane; }\n").unwrap();
    session.success(&[
        "--layout",
        layout.to_str().unwrap(),
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(!delete);
    let new_pid = server_pid(&session);
    eprintln!(
        "new server pid={new_pid:?}, socket={:?}",
        fs::metadata(session.socket()).unwrap()
    );
    if old_pid.is_some() {
        assert_ne!(old_pid, new_pid);
    }
    let panes = session.success(&["--session", NAME, "action", "list-panes", "--json"]);
    assert_eq!(
        String::from_utf8_lossy(&panes.stdout).contains(MARKER),
        !delete
    );
    session.success(&["--session", NAME, "action", "save-session"]);
    assert_eq!(session.checkpoint().contains(MARKER), !delete);
    session.success(&["kill-session", NAME]);
}
#[test]
fn kill_delete_recreate_does_not_restore_floating_plugin() {
    recreation(true, true);
}
#[test]
fn force_delete_recreate_does_not_restore_floating_plugin() {
    recreation(true, false);
}
#[test]
fn kill_without_delete_resurrects_floating_plugin() {
    recreation(false, true);
}

/// The session opens its tabs after it starts to answer clients, so a second process can ask for
/// the plugins before the layout has any. Its first answer must already contain them.
#[test]
fn plugin_requests_during_startup_see_the_plugins_of_the_initial_layout() {
    use interprocess::local_socket::traits::Stream;
    use yinz_types::cli::{PluginOperation, PluginRequest};
    let timeout = yinz_test_support::default_timeout();
    // How far startup has got when the request is answered varies, so ask several sessions.
    for _ in 0..4 {
        let session = Session::in_memory();
        let mut creator = session
            .command()
            .args([
                "--layout-string",
                "layout { pane size=1 borderless=true { plugin location=\"yinz:tab-bar\"; }; pane; }",
                "attach",
                "--create-background",
                NAME,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Not through the CLI: starting another process takes longer than the startup under test.
        let stream = yinz_client::os_input_output::connect_with_deadline(
            &session.socket(),
            timeout,
            Duration::from_millis(1),
        )
        .unwrap();
        stream.set_recv_timeout(Some(timeout)).unwrap();
        let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
        let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
        sender
            .send_client_msg(ClientToServerMsg::PluginRequest {
                request_id: "early".into(),
                request: PluginRequest {
                    operation: PluginOperation::List,
                    target: None,
                    configuration: None,
                    fallback: None,
                    candidates: vec![],
                    caller: None,
                },
            })
            .unwrap();
        let reply = receiver.recv_server_msg();
        let IpcRecv::Msg(ServerToClientMsg::PluginResponse { result, .. }, _) = reply else {
            panic!("expected the plugin list");
        };
        let plugins = result.unwrap().plugins;
        assert!(
            plugins
                .iter()
                .any(|plugin| plugin.location == "yinz:tab-bar"),
            "{plugins:?}"
        );
        assert!(creator.wait().unwrap().success());
        session.success(&["kill-session", NAME]);
    }
}

/// Startup rejects this layout after `--create-background` has been told that the session runs, so
/// the creator usually leaves first and the session then goes on without tabs.
#[test]
fn a_background_session_whose_layout_was_rejected_still_accepts_plugin_requests() {
    // Every tab inherits the template's metadata: 10 * 8 * 56 KiB is over the 4 MiB limit.
    let pane = format!(
        "   pane metadata=r#\"{{\"x\":\"{}\"}}\"#\n",
        "a".repeat(56 * 1024)
    );
    let layout = format!(
        "layout {{\n new_tab_template {{\n  pane\n  floating_panes {{\n{}  }}\n }}\n{}}}\n",
        pane.repeat(8),
        " tab\n".repeat(10)
    );
    let list = ["--session", NAME, "plugins", "list", "--running", "--json"];
    for _ in 0..20 {
        let session = Session::in_memory();
        let path = session.0.path().join("layout.kdl");
        fs::write(&path, &layout).unwrap();
        session.success(&[
            "--layout",
            path.to_str().unwrap(),
            "attach",
            "--create-background",
            NAME,
        ]);
        let listed = session.run(&list);
        let Some(panes) = session.list_panes() else {
            // The rejection reached the server before the creator had left and ended the session.
            continue;
        };
        assert_eq!(panes, serde_json::json!([]), "the layout was not rejected");
        assert!(listed.status.success());
        session.success(&["--session", NAME, "action", "new-tab"]);
        session.success(&list);
        session.success(&["kill-session", NAME]);
        return;
    }
    panic!("no session outlived its rejected layout");
}

/// `--create-background` exits once the server accepts the session, however far its plugins have
/// got. One that leaves only after they are running must not take them with it.
#[test]
fn a_detached_creator_leaving_late_keeps_its_plugins_running() {
    let session = Session::new();
    let plugin = floating_plugin(&session);
    let layout = format!("layout {{\n pane\n floating_panes {{\n pane name=\"{MARKER}\" {{ plugin location=\"file:{}\"; }}\n }}\n}}\n", plugin.display());
    let socket = session.socket();
    session.success(&["--server", socket.to_str().unwrap()]);
    let timeout = yinz_test_support::default_timeout();
    let stream = yinz_client::os_input_output::connect_with_deadline(
        &socket,
        timeout,
        Duration::from_millis(5),
    )
    .unwrap();
    let mut creator = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    creator
        .send_client_msg(ClientToServerMsg::FirstClientConnected {
            cli_assets: yinz_types::input::cli_assets::CliAssets {
                layout: Some(yinz_types::data::LayoutInfo::Stringified(layout)),
                config_file_path: Some(session.0.path().join("config.kdl")),
                config_dir: Some(session.0.path().join("config")),
                terminal_window_size: yinz_types::pane_size::Size { rows: 50, cols: 50 },
                creates_detached: true,
                ..Default::default()
            },
        })
        .unwrap();
    session.wait_for_panes(true);
    let running = |session: &Session| {
        let panes = session.list_panes().unwrap();
        let panes = panes.as_array().unwrap();
        let pane = panes
            .iter()
            .find(|pane| pane["is_plugin"] == true && pane.to_string().contains(MARKER))
            .expect("the plugin's pane");
        session.plugin_running(&pane["id"])
    };
    assert!(running(&session));

    drop(creator);
    session.wait_for_log("the creator's departure to be handled", |log| {
        log.contains("client 1 closed its connection")
    });
    // Each query passes through the server after the creator's removal.
    for _ in 0..3 {
        assert!(running(&session), "the plugin left with its creator");
    }
    session.success(&["kill-session", NAME]);
}

/// A serialized session names a floating plugin that has since dropped its pane declaration.
/// Resurrection restores the rest of the session but not that pane: the plugin's slot is
/// removed, the plugin is not left running, and the next save no longer records it.
#[test]
fn resurrecting_an_undeclared_floating_plugin_removes_its_pane() {
    const TERMINAL_NAME: &str = "resurrected-terminal";
    let session = Session::new();
    let plugin = floating_plugin(&session);
    let layout = session.0.path().join("layout.kdl");
    fs::write(&layout, format!("layout {{\n pane name=\"{TERMINAL_NAME}\"\n floating_panes {{\n pane name=\"{MARKER}\" {{ plugin location=\"file:{}\"; }}\n }}\n}}\n", plugin.display())).unwrap();
    session.success(&[
        "--layout",
        layout.to_str().unwrap(),
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(true);
    session.success(&["--session", NAME, "action", "save-session"]);
    let saved = session.checkpoint();
    assert!(saved.contains(MARKER) && saved.contains(TERMINAL_NAME));
    session.success(&["kill-session", NAME]);
    assert!(session.checkpoint().contains(MARKER));

    // The plugin no longer declares a pane; the session comes back from its checkpoint.
    fs::write(
        &plugin,
        "runner \"exec\"\ncommand \"./peer\" \"recipient\" \"headless\"\n",
    )
    .unwrap();
    fs::write(&layout, "layout { pane; }\n").unwrap();
    session.success(&[
        "--layout",
        layout.to_str().unwrap(),
        "attach",
        "--create-background",
        NAME,
    ]);
    // The named terminal shows the checkpoint, not the fresh layout, was restored.
    let state = yinz_test_support::Watched::new(serde_json::Value::Null);
    let timeout = Duration::from_secs(30);
    let restored_without_plugin = |panes: &serde_json::Value| {
        panes.as_array().is_some_and(|panes| {
            panes
                .iter()
                .any(|pane| pane["is_plugin"] == false && pane.to_string().contains(TERMINAL_NAME))
                && !panes.iter().any(|pane| pane.to_string().contains(MARKER))
        })
    };
    std::thread::scope(|scope| {
        let state = &state;
        let restored_without_plugin = &restored_without_plugin;
        let session = &session;
        scope.spawn(move || {
            let deadline = std::time::Instant::now() + timeout;
            while std::time::Instant::now() < deadline {
                let out = session
                    .command()
                    .args(["--session", NAME, "action", "list-panes", "--json"])
                    .output()
                    .unwrap();
                if let Ok(panes) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                    let done = restored_without_plugin(&panes);
                    *state.lock() = panes;
                    if done {
                        return;
                    }
                }
            }
        });
        state.wait_until(
            "the checkpoint to be restored without the undeclared plugin's pane",
            timeout,
            |panes| restored_without_plugin(panes).then_some(()),
        );
    });
    let panes = session.success(&["--session", NAME, "action", "list-panes", "--json"]);
    let panes: serde_json::Value = serde_json::from_slice(&panes.stdout).unwrap();
    assert!(
        panes
            .as_array()
            .unwrap()
            .iter()
            .all(|pane| pane["is_plugin"] == false),
        "{panes}"
    );
    let plugins = session.success(&["--session", NAME, "plugins", "list", "--running", "--json"]);
    assert!(
        !String::from_utf8_lossy(&plugins.stdout).contains(MARKER),
        "the aborted plugin must not be running"
    );
    session.success(&["--session", NAME, "action", "save-session"]);
    let saved = session.checkpoint();
    // The tabs record live panes. `new_tab_template` is the layout new tabs are made from, kept
    // from the session's first layout; a tab made from it drops the slot the same way.
    let tabs = saved.split("new_tab_template").next().unwrap();
    assert!(
        tabs.contains(TERMINAL_NAME) && !tabs.contains(MARKER),
        "{saved}"
    );
    session.success(&["kill-session", NAME]);
}

#[test]
fn delete_session_reports_removal_failure_and_missing_persistence() {
    let session = Session::new();
    let folder = session.folder();
    fs::create_dir_all(folder.parent().unwrap()).unwrap();
    fs::write(&folder, "invalid directory").unwrap();
    let out = session.run(&["delete-session", "--force", NAME]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Failed to remove session"));
    assert_eq!(fs::read_to_string(&folder).unwrap(), "invalid directory");
    fs::remove_file(&folder).unwrap();
    assert_eq!(
        session
            .run(&["delete-session", "--force", NAME])
            .status
            .code(),
        Some(2)
    );
    write_checkpoint(&folder, "metadata", &(MARKER.into(), Default::default())).unwrap();
    session.success(&["delete-session", "--force", NAME]);
    assert!(!folder.exists());
}

#[test]
fn force_delete_waits_for_completion_and_preserves_checkpoint_on_failure() {
    for (reply, timeout) in [
        (
            Some(ServerToClientMsg::KillSessionComplete { error: None }),
            false,
        ),
        (
            Some(ServerToClientMsg::KillSessionComplete {
                error: Some("cleanup failed".into()),
            }),
            false,
        ),
        (
            Some(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            }),
            false,
        ),
        (None, false),
        (None, true),
    ] {
        let session = Session::new();
        let folder = session.folder();
        write_checkpoint(&folder, "metadata", &(MARKER.into(), Default::default())).unwrap();
        let before = session.checkpoint();
        let listener = yinz_ipc::consts::ipc_bind(&session.socket()).unwrap();
        let (started, received) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let success = matches!(
            reply,
            Some(ServerToClientMsg::KillSessionComplete { error: None })
        );
        let peer = std::thread::spawn(move || loop {
            let mut sender =
                IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            match receiver.recv_client_msg() {
                IpcRecv::Msg(ClientToServerMsg::ConnStatus, _) => {
                    sender
                        .send_server_msg(ServerToClientMsg::Connected {
                            native_render_revision: None,
                            warp_companions: false,
                            warp_held_terminals: false,
                            warp_agent_tracking: false,
                            warp_pane_metadata: false,
                            warp_terminal_state: 0,
                            signal_quit: false,
                            window_visibility: false,
                            update_protocol: 0,
                            server_version: String::new(),
                            server_host: String::new(),
                        })
                        .unwrap();
                },
                IpcRecv::Msg(
                    ClientToServerMsg::KillSessionWithCompletion {
                        report_progress: true,
                    },
                    _,
                ) => {
                    started.send(()).unwrap();
                    released.recv().unwrap();
                    // Completion must not race the client checking that the listener is closed.
                    drop(listener);
                    if let Some(reply) = reply {
                        if success {
                            write_checkpoint(
                                &folder,
                                "final",
                                &(MARKER.into(), Default::default()),
                            )
                            .unwrap();
                        }
                        sender.send_server_msg(reply).unwrap();
                    }
                    break;
                },
                _ => panic!("unexpected request"),
            }
        });
        let mut child = session
            .command()
            .args(["delete-session", "--force", NAME])
            .spawn()
            .unwrap();
        received.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(session.checkpoint(), before);
        let output = if timeout {
            let output = child.wait_with_output().unwrap();
            release.send(()).unwrap();
            output
        } else {
            release.send(()).unwrap();
            child.wait_with_output().unwrap()
        };
        peer.join().unwrap();
        eprintln!("delete result: {output:?}");
        assert_eq!(output.status.success(), success);
        if success {
            assert!(!session.folder().exists());
        } else {
            assert_eq!(session.checkpoint(), before);
        }
    }
}

impl Session {
    fn remote_bootstrap(&self, create: bool) -> Command {
        let mut command = self.remote_bootstrap_without_name();
        if create {
            command.arg("--create");
        }
        command.arg(NAME);
        command
    }
    fn remote_bootstrap_without_name(&self) -> Command {
        let mut command = self.command();
        command.env("YINZ_CONFIG_FILE", self.0.path().join("config.kdl"));
        command.env("YINZ_CONFIG_DIR", self.0.path().join("config"));
        command.args([
            "remote-session",
            "--client-version",
            yinz_runtime::consts::VERSION,
            "--contract-version",
            &yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION.to_string(),
            "--bootstrap-version",
            &yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION.to_string(),
        ]);
        command
    }
    /// Runs a bootstrap that finds a running session until that session answers its probe.
    fn answered_bootstrap(&self, bootstrap: impl Fn() -> Command) -> Output {
        let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
        missed_server::with_every_server_responding(deadline, || {
            let out = bootstrap().output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() && missed_server::missed_server(&stderr) {
                return Err(stderr.into_owned());
            }
            Ok(out)
        })
    }
    fn remote_endpoint(&self, create: bool) -> serde_json::Value {
        let out = self.answered_bootstrap(|| self.remote_bootstrap(create));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let endpoint: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(endpoint["session_name"], NAME);
        assert_eq!(
            PathBuf::from(endpoint["socket"].as_str().unwrap()),
            self.socket().canonicalize().unwrap()
        );
        endpoint
    }
    fn remote_layout(&self) {
        let layout = self.0.path().join("remote.kdl");
        fs::write(
            &layout,
            format!(
                "layout {{ pane cwd=\"{}\"; }}",
                self.0.path().join("home").display()
            ),
        )
        .unwrap();
        fs::write(
            self.0.path().join("config.kdl"),
            format!(
                "detachable_panes false\nload_plugins clear-defaults=true\ndefault_layout \"{}\"\n",
                layout.display()
            ),
        )
        .unwrap();
    }
}

#[test]
fn remote_bootstrap_missing_existing_create_and_resurrection() {
    use std::os::unix::fs::PermissionsExt;

    let session = Session::new();
    session.remote_layout();
    let missing = session.remote_bootstrap(false).output().unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("does not exist"));
    session.remote_endpoint(true);
    session.wait_for_panes(false);
    let panes = session.success(&["--session", NAME, "action", "list-panes", "--json"]);
    assert!(String::from_utf8_lossy(&panes.stdout)
        .contains(session.0.path().join("home").to_str().unwrap()));
    let panes: serde_json::Value = serde_json::from_slice(&panes.stdout).unwrap();
    let pane = panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["is_plugin"] == false)
        .unwrap();
    assert_eq!(pane["pane_rows"], 24);
    assert_eq!(pane["pane_columns"], 80);
    // The live socket is private and marked sticky for runtime-directory cleanup.
    let permissions = fs::metadata(session.socket()).unwrap().permissions();
    assert_eq!(permissions.mode() & 0o7777, 0o1700);
    let pid = server_pid(&session);
    if let Some(pid) = pid {
        let args = fs::read(format!("/proc/{pid}/cmdline")).unwrap();
        assert!(!args.split(|byte| *byte == 0).any(|arg| arg == b"--debug"));
    }
    session.remote_endpoint(false);
    session.remote_endpoint(true);
    assert_eq!(pid, server_pid(&session));
    session.success(&["--session", NAME, "action", "save-session"]);
    session.success(&["kill-session", NAME]);
    assert!(!session
        .remote_bootstrap(false)
        .output()
        .unwrap()
        .status
        .success());
    session.remote_endpoint(true);
    session.wait_for_panes(false);
    assert!(session.checkpoint().contains("pane"));
    for _ in 0..2 {
        session.success(&["--session", NAME, "action", "new-pane"]);
    }
    let panes = session.success(&["--session", NAME, "action", "list-panes", "--json"]);
    let panes: serde_json::Value = serde_json::from_slice(&panes.stdout).unwrap();
    assert_eq!(
        panes
            .as_array()
            .unwrap()
            .iter()
            .filter(|pane| pane["is_plugin"] == false)
            .count(),
        3,
        "{panes}"
    );
    let log_dir = session
        .0
        .path()
        .join(format!("tmp/yinz-{}/yinz-log", nix::unistd::Uid::current()));
    assert!(!fs::read_dir(log_dir).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("yinz-")
    }));
}

#[test]
fn remote_bootstrap_new_names_a_session_and_refuses_taken_names() {
    let session = Session::new();
    session.remote_layout();
    let new = |name: Option<&str>| {
        session.answered_bootstrap(|| {
            let mut command = session.remote_bootstrap_without_name();
            command.arg("--new");
            if let Some(name) = name {
                command.args(["--", name]);
            }
            command
        })
    };
    let refused = |out: Output| {
        assert!(!out.status.success(), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("YINZ_REMOTE_ERROR \"session_exists\"")
                && stderr.contains(&format!("remote session {NAME:?} already exists")),
            "{stderr}"
        );
    };

    let out = new(Some(NAME));
    assert!(out.status.success(), "{out:?}");
    let endpoint: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(endpoint["session_name"], NAME);
    session.wait_for_panes(false);
    let pid = server_pid(&session);
    refused(new(Some(NAME)));
    assert_eq!(pid, server_pid(&session));

    let out = new(None);
    assert!(out.status.success(), "{out:?}");
    let endpoint: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let generated = endpoint["session_name"].as_str().unwrap().to_owned();
    // Only NAME is cleaned up on drop, so stop the generated session before asserting.
    session.success(&["kill-session", &generated]);
    assert_ne!(generated, NAME);
    assert!(yinz_client::remote_sessions::validate_name(&generated).is_ok());

    // A resurrectable session's name is taken too.
    session.success(&["--session", NAME, "action", "save-session"]);
    session.success(&["kill-session", NAME]);
    refused(new(Some(NAME)));
    assert!(!session.socket().exists());
}

#[test]
fn remote_bootstrap_resurrects_without_loading_the_default_layout() {
    for invalid in [false, true] {
        let session = Session::new();
        session.remote_layout();
        let layout = session.0.path().join("remote.kdl");
        if invalid {
            fs::write(&layout, "layout { invalid").unwrap();
        } else {
            fs::remove_file(&layout).unwrap();
        }
        let out = session.remote_bootstrap(true).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("load remote configuration and layout"),
            "{out:?}"
        );
        assert!(!session.socket().exists());

        session.success(&[
            "--layout-string",
            "layout { pane name=\"saved checkpoint\"; }",
            "attach",
            "--create-background",
            NAME,
        ]);
        session.wait_for_panes(false);
        session.success(&["--session", NAME, "action", "save-session"]);
        session.success(&["kill-session", NAME]);
        session.remote_endpoint(true);
        session.wait_for_panes(false);
        let panes = session.success(&["--session", NAME, "action", "list-panes", "--json"]);
        assert!(String::from_utf8_lossy(&panes.stdout).contains("saved checkpoint"));
        session.success(&["kill-session", NAME]);

        write_checkpoint(
            &session.folder(),
            "metadata",
            &("layout { invalid".into(), Default::default()),
        )
        .unwrap();
        let out = session.remote_bootstrap(true).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("read remote session checkpoint"),
            "{out:?}"
        );
        assert!(!session.socket().exists());
    }
}

#[test]
fn local_bootstrap_preserves_selected_paths_options_and_checkpoint_layout() {
    let session = Session::new();
    let config = session.0.path().join("selected config.kdl");
    let config_dir = session.0.path().join("selected config directory");
    let data_dir = session.0.path().join("selected data directory");
    yinz_runtime::builtin_generation::install(&data_dir).unwrap();
    fs::create_dir_all(config_dir.join("layouts")).unwrap();
    fs::write(
        &config,
        "detachable_panes false\nload_plugins clear-defaults=true\ndefault_layout \"selected\"\nscroll_buffer_size 1000\n",
    )
    .unwrap();
    let layout = config_dir.join("layouts/selected.kdl");
    fs::write(&layout, "layout { pane name=\"selected configuration\"; }").unwrap();
    for resurrect in [false, true] {
        let out = session
            .command()
            .arg("--config")
            .arg(&config)
            .arg("--config-dir")
            .arg(&config_dir)
            .arg("--data-dir")
            .arg(&data_dir)
            .args([
                "remote-session",
                "--create",
                "--client-version",
                yinz_runtime::consts::VERSION,
                "--contract-version",
                &yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION.to_string(),
                "--bootstrap-version",
                &yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION.to_string(),
                "--configuration-options",
                &serde_json::to_string(&yinz_types::input::options::Options {
                    scroll_buffer_size: Some(32),
                    ..Default::default()
                })
                .unwrap(),
                "--",
                NAME,
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        session.wait_for_panes(false);
        let panes = session.success(&["--session", NAME, "action", "list-panes", "--json"]);
        let panes = String::from_utf8(panes.stdout).unwrap();
        assert!(
            panes.contains("selected configuration"),
            "resurrect={resurrect}: {panes}"
        );
        let panes: serde_json::Value = serde_json::from_str(&panes).unwrap();
        let pane_id = panes
            .as_array()
            .unwrap()
            .iter()
            .find(|pane| pane["is_plugin"] == false)
            .unwrap()["id"]
            .as_u64()
            .unwrap()
            .to_string();
        session.success(&["--session", NAME, "data", "catalog"]);
        assert!(data_dir.join("plugin-data.db").is_file());
        assert!(data_dir.join("host-id").is_file());
        let marker = format!("buffer-complete-{resurrect}");
        session.success(&[
            "--session", NAME, "action", "write-chars", "--pane-id", &pane_id,
            &format!("i=0; while [ \"$i\" -lt 200 ]; do printf 'buffer-line-%03d\\n' \"$i\"; i=$((i+1)); done; printf '{marker}\\n'\n"),
        ]);
        let screen = yinz_test_support::Watched::new(String::new());
        let timeout = Duration::from_secs(30);
        let complete = |text: &str| text.lines().any(|line| line.trim() == marker);
        let dump = std::thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = std::time::Instant::now() + timeout;
                while std::time::Instant::now() < deadline {
                    let out = session
                        .command()
                        .args([
                            "--session",
                            NAME,
                            "action",
                            "dump-screen",
                            "--full",
                            "--pane-id",
                            &pane_id,
                        ])
                        .output()
                        .unwrap();
                    assert!(out.status.success(), "{out:?}");
                    let text = String::from_utf8(out.stdout).unwrap();
                    let done = complete(&text);
                    *screen.lock() = text;
                    if done {
                        return;
                    }
                }
            });
            screen.wait_until("scrollback output", timeout, |text| {
                complete(text).then(|| text.clone())
            })
        });
        assert!(dump.contains("buffer-line-199"), "{dump}");
        // The process-wide scrollback limit is fixed at server initialization.
        assert!(
            !dump.contains("buffer-line-000"),
            "resurrect={resurrect}: {dump}"
        );
        session.success(&["--session", NAME, "action", "save-session"]);
        session.success(&["kill-session", NAME]);
        fs::write(&layout, "layout { pane name=\"changed default\"; }").unwrap();
    }
}

#[test]
fn bootstrap_rejects_malformed_configuration_options_before_startup() {
    let options = [
        ("--configuration-options", "decode configuration options"),
        ("--command-line-options", "decode command-line options"),
    ];
    let malformed = ["{", r#"{"scroll_buffer_size":"invalid"}"#, "null"];
    for ((flag, message), json) in options
        .into_iter()
        .flat_map(|option| malformed.map(|json| (option, json)))
    {
        let session = Session::new();
        fs::remove_dir(session.socket().parent().unwrap()).unwrap();
        let out = session
            .remote_bootstrap(true)
            .args([flag, json])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(message),
            "{out:?}"
        );
        assert!(!session.socket().parent().unwrap().exists());
        assert!(!session.folder().exists());
    }
}

#[test]
fn bootstrap_rejects_malformed_terminal_settings_before_startup() {
    for json in ["{", "{}", "42", r#"{"iflag":"invalid"}"#] {
        let session = Session::new();
        fs::remove_dir(session.socket().parent().unwrap()).unwrap();
        let out = session
            .remote_bootstrap(true)
            .args(["--client-termios", json])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("decode client terminal settings"),
            "{out:?}"
        );
        assert!(!session.socket().parent().unwrap().exists());
        assert!(!session.folder().exists());
    }
}

#[test]
fn bootstrap_rejects_malformed_terminal_window_size_before_startup() {
    for json in ["{", "{}", "null", r#"{"rows":"invalid","cols":120}"#] {
        let session = Session::new();
        fs::remove_dir(session.socket().parent().unwrap()).unwrap();
        let out = session
            .remote_bootstrap(true)
            .args(["--terminal-window-size", json])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("decode terminal window size"),
            "{out:?}"
        );
        assert!(!session.socket().parent().unwrap().exists());
        assert!(!session.folder().exists());
        assert!(fs::read_dir(session.0.path().join("tmp"))
            .unwrap()
            .next()
            .is_none());
    }
}

#[test]
fn simultaneous_remote_bootstraps_share_one_session() {
    let session = Session::new();
    session.remote_layout();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| session.remote_endpoint(true));
        let second = scope.spawn(|| session.remote_endpoint(true));
        assert_eq!(first.join().unwrap(), second.join().unwrap());
    });
    session.wait_for_panes(false);
}

#[test]
fn simultaneous_new_bootstraps_create_one_session() {
    let session = Session::new();
    session.remote_layout();
    let outputs = std::thread::scope(|scope| {
        let bootstraps = [(); 2].map(|_| {
            scope.spawn(|| {
                session.answered_bootstrap(|| {
                    let mut command = session.remote_bootstrap_without_name();
                    command.args(["--new", NAME]);
                    command
                })
            })
        });
        bootstraps.map(|bootstrap| bootstrap.join().unwrap())
    });
    let (created, refused): (Vec<_>, Vec<_>) = outputs.iter().partition(|out| out.status.success());
    assert_eq!((created.len(), refused.len()), (1, 1), "{outputs:?}");
    let endpoint: serde_json::Value = serde_json::from_slice(&created[0].stdout).unwrap();
    assert_eq!(endpoint["session_name"], NAME);
    let error = String::from_utf8_lossy(&refused[0].stderr);
    assert!(error.contains("already exists"), "{error}");
    session.wait_for_panes(false);
}

/// Another client may have started the server and not opened the session yet. The bootstrap asks
/// it for its panes until it answers, and gives up at the first error.
#[test]
fn a_remote_bootstrap_waits_for_a_session_that_is_still_starting() {
    let session = Session::in_memory();
    let socket = session.socket();
    session.success(&["--server", socket.to_str().unwrap()]);
    let connect = || {
        yinz_client::os_input_output::connect_with_deadline(
            &socket,
            yinz_test_support::default_timeout(),
            Duration::from_millis(5),
        )
        .unwrap()
    };
    // The bootstrap refuses a server that does not listen yet.
    drop(connect());

    let bootstrap = std::sync::Mutex::new(session.remote_bootstrap(false).spawn().unwrap());
    let gave_up = || bootstrap.lock().unwrap().try_wait().unwrap().is_some();
    session.wait_for_log("the bootstrap to repeat its question", |log| {
        // One connection is the test's, one asks whether the server lives, and two ask whether
        // the session is ready.
        gave_up() || log.matches("server listener router spawned").count() >= 4
    });
    if !gave_up() {
        let mut creator = IpcSenderWithContext::<ClientToServerMsg>::new(connect());
        creator
            .send_client_msg(ClientToServerMsg::FirstClientConnected {
                cli_assets: yinz_types::input::cli_assets::CliAssets {
                    layout: Some(yinz_types::data::LayoutInfo::Stringified(
                        "layout { pane; }".into(),
                    )),
                    config_file_path: Some(session.0.path().join("config.kdl")),
                    config_dir: Some(session.0.path().join("config")),
                    terminal_window_size: yinz_types::pane_size::Size { rows: 50, cols: 50 },
                    creates_detached: true,
                    ..Default::default()
                },
            })
            .unwrap();
        session.wait_for_panes(false);
    }
    let output = bootstrap.into_inner().unwrap().wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let endpoint: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(endpoint["session_name"], NAME);
    session.success(&["kill-session", NAME]);
}

#[test]
fn remote_bootstrap_refuses_unresponsive_session_without_replacing_socket() {
    use std::os::unix::fs::MetadataExt;
    let session = Session::new();
    let _listener = std::os::unix::net::UnixListener::bind(session.socket()).unwrap();
    let inode = fs::metadata(session.socket()).unwrap().ino();
    let out = session.remote_bootstrap(true).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unresponsive"));
    assert_eq!(inode, fs::metadata(session.socket()).unwrap().ino());
    fs::remove_file(session.socket()).unwrap();
}

/// Runs `attach` with `create` beside sessions that never answer, and returns its output once the
/// session it created has a terminal. `create` runs on a terminal when it attaches.
fn create_beside_wedged_sessions(wedged: &[&str], create: &str, attaches: bool) -> String {
    use std::{
        io::Read,
        os::unix::fs::{FileTypeExt, MetadataExt},
    };
    // The client opens the new session within a product deadline.
    let session = Session::in_memory();
    let directory = session.socket().parent().unwrap().to_owned();
    let inode = |name: &&str| fs::metadata(directory.join(name)).unwrap().ino();
    let _listeners: Vec<_> = wedged
        .iter()
        .map(|name| std::os::unix::net::UnixListener::bind(directory.join(name)).unwrap())
        .collect();
    let inodes: Vec<_> = wedged.iter().map(inode).collect();
    let created = || {
        fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().unwrap().is_socket())
            .map(|entry| entry.file_name().into_string().unwrap())
            .find(|name| !wedged.contains(&name.as_str()))
    };

    let mut command = session.command();
    command.args(["attach", create]);
    let (name, output) = if attaches {
        let size = nix::pty::Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = nix::pty::openpty(Some(&size), None).unwrap();
        // The new server must not keep the terminal open after its client.
        for fd in [&pty.master, &pty.slave] {
            use nix::fcntl::{fcntl, FcntlArg, FdFlag};
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        }
        let slave = fs::File::from(pty.slave);
        let mut master = fs::File::from(pty.master);
        command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        let mut client = command.spawn().unwrap();
        // Release the parent's copies of the terminal so that the client's exit ends the capture.
        drop(command);
        let screen = yinz_test_support::Watched::new(Vec::new());
        let captured = screen.clone();
        let capture = std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count) = master.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                captured.lock().extend_from_slice(&buffer[..count]);
            }
        });
        // The directory is the only record of the new session's name; poll it.
        let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
        let name = loop {
            if let Some(name) = created().filter(|name| {
                session
                    .list_panes_in(name)
                    .is_some_and(|panes| panes.as_array().is_some_and(|panes| has_terminal(panes)))
            }) {
                break name;
            }
            if std::time::Instant::now() >= deadline || client.try_wait().unwrap().is_some() {
                // A client left waiting for input would hold up the fixture's cleanup.
                let _ = client.kill();
                client.wait().unwrap();
                panic!(
                    "no session was created: {}",
                    String::from_utf8_lossy(&screen.lock())
                );
            }
            std::thread::park_timeout(Duration::from_millis(50));
        };
        session.success(&["kill-session", &name]);
        client.wait().unwrap();
        capture.join().unwrap();
        let output = String::from_utf8_lossy(&screen.lock()).into_owned();
        (name, output)
    } else {
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let name = created().expect("a new session");
        // The command returns once the server has its first client, before the layout is applied.
        session.wait_for_pane_list_in(&name, "the new session's terminal", has_terminal);
        session.success(&["kill-session", &name]);
        (name, String::from_utf8_lossy(&output.stderr).into_owned())
    };
    eprintln!("created {name}: {output}");
    assert_eq!(inodes, wedged.iter().map(inode).collect::<Vec<_>>());
    for name in wedged {
        fs::remove_file(directory.join(name)).unwrap();
    }
    output
}

/// A wedged server can stay for days. Neither one nor several of them may keep a person, or the
/// shell auto-start that runs `attach -c`, from getting a session.
#[test]
fn attach_create_makes_a_session_when_the_only_one_never_answers() {
    let output = create_beside_wedged_sessions(&["wedged"], "--create-background", false);
    assert!(
        output.contains("Session \"wedged\" exists but its server is not responding"),
        "{output}"
    );
    assert!(
        output.contains("Creating a new session instead."),
        "{output}"
    );
}

#[test]
fn attach_create_on_a_terminal_makes_a_session_when_none_of_several_answers() {
    let output = create_beside_wedged_sessions(&["wedged", "stalled"], "-c", true);
    for name in ["wedged", "stalled"] {
        assert!(
            output.contains(&format!(
                "Session {name:?} exists but its server is not responding"
            )),
            "{output}"
        );
    }
    assert!(
        !output.contains("UNRESPONSIVE"),
        "a picker opened: {output}"
    );
}

#[test]
fn bootstrap_from_a_client_without_bootstrap_versioning_cannot_create_a_session() {
    let session = Session::new();
    let mut command = session.command();
    command.env("YINZ_CONFIG_FILE", session.0.path().join("config.kdl"));
    command.env("YINZ_CONFIG_DIR", session.0.path().join("config"));
    // The command line an older client sends: matching versions, no bootstrap version.
    let out = command
        .args([
            "remote-session",
            "--client-version",
            yinz_runtime::consts::VERSION,
            "--contract-version",
            &yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION.to_string(),
            "--create",
            NAME,
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("Yinz compatibility mismatch")
            && error.contains("no remote bootstrap version"),
        "{error}"
    );
    assert!(!session.socket().exists());
}

#[test]
fn remote_bootstrap_accepts_different_application_versions_with_matching_contracts() {
    let session = Session::new();
    let out = session
        .remote_bootstrap(true)
        .args(["--client-version", "different-release"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(session.socket().exists());
    session.wait_for_panes(false);
}

#[test]
fn remote_bootstrap_contract_mismatch_cannot_create_a_session() {
    for option in ["--contract-version", "--bootstrap-version"] {
        let session = Session::new();
        let out = session
            .remote_bootstrap(true)
            .args([option, "999999"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{option}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains("compatibility mismatch") && error.contains("999999"),
            "{option}: {error}"
        );
        assert!(!session.socket().exists(), "{option} created a session");
    }
}

#[test]
fn live_kill_session_confirms_a_sweep_longer_than_ten_seconds() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use yinz_process::pty_host::protocol::{self, HostStatus, HostToServerMsg, ServerToHostMsg};

    let session = Session::new();
    session.success(&[
        "--layout-string",
        "layout { pane; }",
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(false);
    let dir = session.socket().parent().unwrap().join("pty");
    fs::create_dir_all(&dir).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut supervisors = tokio::task::JoinSet::new();
            for i in 0..129 {
                let path = dir.join(format!("delayed-{i}.sock"));
                let listener = tokio::net::UnixListener::bind(&path).unwrap();
                supervisors.spawn(async move {
                    for terminate in [false, true] {
                        let (mut stream, _) = listener.accept().await.unwrap();
                        let len = stream.read_u32_le().await.unwrap();
                        assert!(len < 4096, "unexpectedly large supervisor request");
                        let mut body = vec![0; len as usize];
                        stream.read_exact(&mut body).await.unwrap();
                        let request: ServerToHostMsg = serde_json::from_slice(&body).unwrap();
                        let reply = if terminate {
                            assert!(matches!(request, ServerToHostMsg::TerminateDetached { expected_session } if expected_session.as_str() == NAME));
                            // Five batches at the 32-operation limit must exceed ten seconds.
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            HostToServerMsg::TerminationComplete { terminated: true, error: None }
                        } else {
                            assert!(matches!(request, ServerToHostMsg::Query));
                            let status: HostStatus = serde_json::from_value(serde_json::json!({
                                "host_id": format!("delayed-{i}"), "session_name": NAME,
                                "terminal_id": 0, "command": "sleep", "cwd": null,
                                "child_pid": null, "host_pid": 1, "started_at_unix": 0,
                                "attached": false, "child_exit_status": null, "buffered_bytes": 0
                            })).unwrap();
                            HostToServerMsg::Status(status)
                        };
                        let mut bytes = Vec::new();
                        protocol::write_msg(&mut bytes, &reply).unwrap();
                        stream.write_all(&bytes).await.unwrap();
                    }
                    i
                });
            }
            let start = std::time::Instant::now();
            let output = tokio::time::timeout(
                Duration::from_secs(60),
                tokio::process::Command::from(session.command()).args(["kill-session", NAME]).output(),
            ).await.unwrap().unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(start.elapsed() > Duration::from_secs(10));
            let mut terminated = std::collections::BTreeSet::new();
            while let Some(result) = supervisors.join_next().await {
                assert!(terminated.insert(result.unwrap()), "duplicate termination request");
            }
            assert_eq!(terminated.len(), 129);
            // A live kill succeeds only on completion; fallback orphan cleanup cannot return success.
            assert!(std::os::unix::net::UnixStream::connect(session.socket()).is_err());
        });
}

impl Session {
    fn recovery_request(
        &self,
        dismiss: Option<&str>,
    ) -> Vec<yinz_runtime::session_recovery::Candidate> {
        let mut command = self.command();
        command.args([
            "remote-sessions",
            "--recovery",
            "--client-version",
            yinz_runtime::consts::VERSION,
            "--contract-version",
            &yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION.to_string(),
            "--bootstrap-version",
            &yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION.to_string(),
        ]);
        if let Some(dismiss) = dismiss {
            command.args(["--dismiss-recovery", dismiss]);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if dismiss.is_some() {
            Vec::new()
        } else {
            serde_json::from_slice(&output.stdout).unwrap()
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn interrupted_session_recovery_survives_signals_and_remote_dismissal() {
    use nix::{
        sys::signal::{kill, Signal},
        unistd::Pid,
    };
    for signal in [Signal::SIGTERM, Signal::SIGKILL] {
        let session = Session::new();
        session.remote_layout();
        session.remote_endpoint(true);
        session.wait_for_panes(false);
        session.success(&["--session", NAME, "action", "save-session"]);
        assert!(
            session.recovery_request(None).is_empty(),
            "live sessions are excluded"
        );
        kill(Pid::from_raw(server_pid(&session).unwrap()), signal).unwrap();
        let observed = yinz_test_support::Watched::new(Vec::new());
        std::thread::scope(|scope| {
            let observed = &observed;
            let session = &session;
            scope.spawn(move || {
                let deadline = std::time::Instant::now() + Duration::from_secs(30);
                while std::time::Instant::now() < deadline {
                    let candidates = session.recovery_request(None);
                    let ready = !candidates.is_empty();
                    *observed.lock() = candidates;
                    if ready {
                        return;
                    }
                }
            });
            observed.wait_until(
                "interrupted session recovery",
                Duration::from_secs(30),
                |c| (!c.is_empty()).then_some(()),
            );
        });
        let candidates = session.recovery_request(None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].name, NAME);
        session.recovery_request(Some(&serde_json::to_string(&candidates).unwrap()));
        assert!(session.recovery_request(None).is_empty());
        assert!(SessionCheckpoint::read(&session.folder())
            .unwrap()
            .layout_path()
            .exists());
        session.remote_endpoint(true);
        session.wait_for_panes(false);
        session.success(&["kill-session", NAME]);
        assert!(
            session.recovery_request(None).is_empty(),
            "intentional kill is excluded"
        );
    }
}

#[test]
fn watcher_signal_quit_preserves_the_live_session_and_recovery_state() {
    use interprocess::local_socket::traits::Stream;
    let session = Session::new();
    session.remote_layout();
    session.remote_endpoint(true);
    session.wait_for_panes(false);
    // A late attachment can already see a title in place of "Pane #1".
    // Force that case even when the shell discovery poll has not run yet.
    session.success(&[
        "--session",
        NAME,
        "action",
        "rename-pane",
        "--pane-id",
        "terminal_0",
        "watcher-ready",
    ]);
    const PANE_FRAME: &str = "[0] ";
    // Watchers mirror an attached client's screen; keep one attached throughout.
    let active_stream = yinz_ipc::consts::ipc_connect(&session.socket()).unwrap();
    active_stream
        .set_recv_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut active = IpcSenderWithContext::<ClientToServerMsg>::new(active_stream);
    let mut active_receiver = active.get_receiver::<ServerToClientMsg>().unwrap();
    active
        .send_client_msg(ClientToServerMsg::AttachClient {
            cli_assets: yinz_types::input::cli_assets::CliAssets {
                config_file_path: Some(session.0.path().join("config.kdl")),
                terminal_window_size: yinz_types::pane_size::Size { rows: 24, cols: 80 },
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        })
        .unwrap();
    loop {
        match active_receiver.recv_server_msg() {
            IpcRecv::Msg(ServerToClientMsg::Render { content }, _)
                if content.contains(PANE_FRAME) =>
            {
                break
            },
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                panic!("active client rejected: {exit_reason}")
            },
            IpcRecv::Msg(_, _) => {},
            _ => panic!("active client did not render the pane"),
        }
    }
    let stream = yinz_ipc::consts::ipc_connect(&session.socket()).unwrap();
    stream
        .set_recv_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    sender
        .send_client_msg(ClientToServerMsg::AttachWatcherClient {
            terminal_size: yinz_types::pane_size::Size { rows: 24, cols: 80 },
        })
        .unwrap();
    let mut signal_quit = false;
    // Broadcasts may precede Connected. Rendering proves watcher registration finished.
    loop {
        match receiver.recv_server_msg() {
            IpcRecv::Msg(
                ServerToClientMsg::Connected {
                    signal_quit: supported,
                    ..
                },
                _,
            ) => signal_quit = supported,
            IpcRecv::Msg(ServerToClientMsg::Render { content }, _)
                if content.contains(PANE_FRAME) =>
            {
                break
            },
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                panic!("watcher attachment rejected: {exit_reason}")
            },
            IpcRecv::Msg(_, _) => {},
            _ => panic!("watcher attachment ended before rendering"),
        }
    }
    assert!(signal_quit, "watcher attachment must advertise signal quit");
    sender
        .send_client_msg(ClientToServerMsg::SignalQuit)
        .unwrap();
    loop {
        match receiver.recv_server_msg() {
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                assert_eq!(exit_reason, ExitReason::Normal);
                break;
            },
            IpcRecv::Msg(_, _) => {},
            _ => panic!("watcher disconnected without a normal exit"),
        }
    }
    session.wait_for_panes(false);
    assert!(session.recovery_request(None).is_empty());
    session.success(&["kill-session", NAME]);
}

#[test]
#[ignore = "subprocess fixture for abrupt test termination"]
fn killed_fixture_owner() {
    use std::io::{Read, Write};
    let (session, _) = session_update_real::setup();
    println!("FIXTURE_READY {}", session.0.path().display());
    std::io::stdout().flush().unwrap();
    // The outer regression kills this process after opening the guard's ownership lease.
    let _ = std::io::stdin().read(&mut [0]);
}

#[test]
fn killed_test_owner_is_reclaimed_by_its_guard() {
    use std::io::BufRead;
    let managed = tempfile::Builder::new()
        .prefix("fixture-storage-with-a-deliberately-long-path-")
        .tempdir()
        .unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .env(
            yinz_runtime::owned_dir::TEST_CACHE_ROOT_ENV,
            managed.path().join("run"),
        )
        .args([
            "--exact",
            "killed_fixture_owner",
            "--ignored",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let (send, receive) = mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if let Some(root) = line.strip_prefix("FIXTURE_READY ") {
                let _ = send.send(PathBuf::from(root));
            }
        }
    });
    let ready = receive.recv_timeout(Duration::from_secs(40));
    if ready.is_err() {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let root = ready.unwrap();
    assert!(root.starts_with(managed.path().canonicalize().unwrap()));
    let guard = fs::File::open(root.join(".guard")).unwrap();
    let sockets = root.join("sockets").canonicalize().unwrap();
    let pids: Vec<u32> = ["pid1", "pid2"]
        .into_iter()
        .map(|name| {
            fs::read_to_string(root.join(name))
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        })
        .collect();
    child.kill().unwrap();
    child.wait().unwrap();
    let stopped = yinz_test_support::Watched::new(false);
    let done = stopped.clone();
    std::thread::spawn(move || {
        guard.lock().unwrap();
        *done.lock() = true;
    });
    stopped.wait_until(
        "interrupted fixture guard to finish cleanup",
        Duration::from_secs(35),
        |done| done.then_some(()),
    );
    assert!(!root.exists(), "interrupted fixture retained: {root:?}");
    assert!(!sockets.exists());
    for pid in pids {
        assert!(
            yinz_process::liveness::has_exited(pid).unwrap(),
            "pane {pid} survived killed test"
        );
    }
}
