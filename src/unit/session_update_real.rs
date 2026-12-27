//! Real processes, supervisors, and sockets exercise the complete ownership handoff.
use super::*;
use interprocess::TryClone;
use std::{path::Path, time::Instant};
use yinz_ipc::ipc::IpcReceiverWithContext;
use yinz_types::{
    session_migration::{SessionMigrationInventory, SessionMigrationMap},
    session_update::{Command as UpdateCommand, Inventory, Request},
};
#[path = "session_update_control.rs"]
mod control;
#[path = "session_update_plugin_loads.rs"]
mod plugin_loads;
#[path = "update_previous_release.rs"]
mod previous_release;

#[path = "../../yinz-integration-tests/tests/unit/web_http.rs"]
mod web_http;

pub(super) struct Peer {
    pub(super) receiver: IpcReceiverWithContext<ServerToClientMsg>,
    pub(super) sender: IpcSenderWithContext<ClientToServerMsg>,
}
impl Peer {
    pub(super) fn connect(path: &Path) -> Self {
        // The launcher exits after daemonizing, before the child necessarily binds.
        let connected = yinz_test_support::Watched::new(None);
        let stream = std::thread::scope(|scope| {
            let connected = &connected;
            scope.spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(30);
                loop {
                    match yinz_ipc::consts::ipc_connect(path) {
                        Ok(stream) => {
                            *connected.lock() = Some(Ok(stream));
                            return;
                        },
                        Err(error) if Instant::now() >= deadline => {
                            *connected.lock() = Some(Err(error));
                            return;
                        },
                        Err(_) => std::thread::park_timeout(Duration::from_millis(10)),
                    }
                }
            });
            connected.wait_until(
                "server socket to accept connections",
                Duration::from_secs(35),
                |state| {
                    state
                        .as_ref()
                        .map(|result| result.as_ref().unwrap().try_clone().unwrap())
                },
            )
        });
        let receiver = IpcReceiverWithContext::new(stream);
        let sender = receiver.get_sender().unwrap();
        Self { receiver, sender }
    }
    fn prepare_update(&mut self, operation: &str) -> SessionMigrationInventory {
        settled_session::prepare_update(
            Instant::now() + Duration::from_secs(30),
            |command| self.request(operation, command).unwrap(),
            |_| {},
        )
    }
    /// Wait until the session has no startup, restart or layout pending. Call this before the
    /// first transfer request after creating the session or opening a pane.
    pub(super) fn settle(&mut self) {
        let operation = uuid::Uuid::new_v4().to_string();
        settled_session::settle(
            Instant::now() + Duration::from_secs(30),
            |command| self.request(&operation, command).unwrap(),
            |_| {},
        );
    }
    /// `PrepareMigration` on a settled session. The command itself never waits: it refuses while
    /// anything is pending.
    fn prepare_migration(&mut self, operation: &str) -> SessionMigrationInventory {
        self.settle();
        serde_json::from_value(
            self.request(operation, UpdateCommand::PrepareMigration)
                .unwrap(),
        )
        .unwrap()
    }
    fn request(
        &mut self,
        operation: &str,
        command: UpdateCommand,
    ) -> Result<serde_json::Value, String> {
        self.reply(operation, command).result
    }
    fn reply(
        &mut self,
        operation: &str,
        command: UpdateCommand,
    ) -> yinz_types::session_update::Reply {
        let token = uuid::Uuid::new_v4().to_string();
        self.sender
            .send_client_msg(ClientToServerMsg::SessionUpdate(Request {
                token: token.clone(),
                operation: operation.into(),
                command,
            }))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            match self.receiver.recv_server_msg_until(deadline) {
                IpcRecv::Msg(ServerToClientMsg::SessionUpdateReply(reply), _)
                    if reply.token == token =>
                {
                    return reply
                },
                IpcRecv::Msg(_, _) => {},
                IpcRecv::Eof => panic!("update server disconnected before replying"),
                IpcRecv::Idle => panic!("update server reply timed out"),
                IpcRecv::Malformed => panic!("malformed update server reply"),
            }
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.sender.send_client_msg(ClientToServerMsg::ClientExited);
    }
}

pub(super) fn setup() -> (Session, Vec<i32>) {
    setup_with_data_dir(None)
}

fn setup_with_data_dir(custom_data_dir: Option<&str>) -> (Session, Vec<i32>) {
    setup_with_options(
        "detachable_panes true\nload_plugins clear-defaults=true\n",
        false,
        custom_data_dir,
    )
}
fn setup_with_options(
    configuration: &str,
    web: bool,
    custom_data_dir: Option<&str>,
) -> (Session, Vec<i32>) {
    setup_in(Session::new(), configuration, web, custom_data_dir)
}

fn setup_in(
    session: Session,
    configuration: &str,
    web: bool,
    custom_data_dir: Option<&str>,
) -> (Session, Vec<i32>) {
    let data = session
        .0
        .path()
        .join(custom_data_dir.unwrap_or("data/yinz"));
    yinz_runtime::builtin_generation::install(&data).unwrap();
    let configuration = if web {
        yinz_web::auth::password::write(&data, &"migration password".to_owned().into()).unwrap();
        format!("{configuration}\nweb {{ enabled true; port 0; }}\n")
    } else {
        configuration.to_owned()
    };
    fs::write(session.0.path().join("config.kdl"), configuration).unwrap();
    let script = session.0.path().join("terminal");
    yinz_test_support::write_warm_script(&script,"#!/bin/sh\n[ \"$1\" = run ] || exit 0\necho $$ > \"$2\"\nprintf '\\033[?2004hMIGRATION-CONTENT\\n'\nexec /bin/cat\n");
    let layout=format!("layout {{ tab name=\"one\" {{ pane command=\"{}\" {{ args \"run\" \"{}\"; }}; }}; tab name=\"two\" {{ pane command=\"{}\" {{ args \"run\" \"{}\"; }}; }}; }}",script.display(),session.0.path().join("pid1").display(),script.display(),session.0.path().join("pid2").display());
    let mut args = Vec::new();
    if custom_data_dir.is_some() {
        args.extend(["--data-dir", data.to_str().unwrap()]);
    }
    args.extend([
        "--layout-string",
        &layout,
        "attach",
        "--create-background",
        NAME,
    ]);
    session.success(&args);
    session.wait_for_panes(false);
    let observed = yinz_test_support::Watched::new((
        [
            Err(String::from("not read yet")),
            Err(String::from("not read yet")),
        ],
        false,
    ));
    let pids = std::thread::scope(|scope| {
        let observed = &observed;
        let root = session.0.path();
        scope.spawn(move || {
            // The external shell stubs publish PID files, not in-process events.
            // Portable file notifications would add a separate watcher mechanism;
            // retain bounded polling and report each file's actual contents/error.
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let pids = ["pid1", "pid2"].map(|name| {
                    fs::read_to_string(root.join(name))
                        .map_err(|error| format!("{name}: {error}"))
                        .and_then(|contents| {
                            contents
                                .trim()
                                .parse::<i32>()
                                .map_err(|error| format!("{name}: {contents:?}: {error}"))
                                .and_then(|pid| {
                                    if pid > 0 {
                                        Ok(pid)
                                    } else {
                                        Err(format!("{name}: invalid PID {pid}"))
                                    }
                                })
                        })
                });
                let ready = pids.iter().all(Result::is_ok);
                let expired = Instant::now() >= deadline;
                *observed.lock() = (pids, expired);
                if ready || expired {
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(10));
            }
        });
        let (pids, _) = observed.wait_until_described(
            "both terminal PID files to contain valid process IDs",
            Duration::from_secs(30),
            |state| (state.0.iter().all(Result::is_ok) || state.1).then(|| state.clone()),
            |state| {
                format!(
                    "pid1: {:?}; pid2: {:?}; deadline expired: {}",
                    state.0[0], state.0[1], state.1
                )
            },
        );
        assert!(
            pids.iter().all(Result::is_ok),
            "timed out after 30s waiting for terminal PID files: {pids:?}"
        );
        pids.into_iter().map(Result::unwrap).collect()
    });
    (session, pids)
}

fn target(session: &Session, source: &Inventory, operation: &str) -> (Peer, PathBuf) {
    target_at(session, source, operation, None)
}

/// Bootstrap a private replacement, optionally at a window size other than the source's
/// startup size - the size a replacement saw when no client resize had updated it.
fn target_at(
    session: &Session,
    source: &Inventory,
    operation: &str,
    size: Option<yinz_types::pane_size::Size>,
) -> (Peer, PathBuf) {
    // The name that the coordinator gives it.
    let socket = session
        .socket()
        .with_file_name(yinz_types::session_update::replacement_name(operation));
    let mut cmd = session.command();
    assert!(cmd.arg("--server").arg(&socket).status().unwrap().success());
    let mut peer = Peer::connect(&socket);
    let mut assets = source.assets.clone();
    assets.update_target = Some(operation.into());
    assets.update_source_session = Some(source.session.clone().into());
    assets.update_configuration = Some(source.configuration.as_str().unwrap().to_owned());
    assets.update_themes = source.themes.clone();
    assets.configuration_options = None;
    assets.layout = None;
    if let Some(size) = size {
        assets.terminal_window_size = size;
    }
    peer.sender
        .send_client_msg(ClientToServerMsg::FirstClientConnected { cli_assets: assets })
        .unwrap();
    peer.request(operation, UpdateCommand::Inventory).unwrap();
    (peer, socket)
}

fn assert_alive(pids: &[i32]) {
    for pid in pids {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(*pid), None)
            .expect("terminal process identity must survive migration");
    }
}

fn assert_server_exited(pid: u32) {
    let exited = yinz_test_support::Watched::new(Ok(false));
    std::thread::scope(|scope| {
        let exited = &exited;
        scope.spawn(move || {
            // This server is not our child, so waitpid cannot observe its exit.
            // There is no portable exit notification for an arbitrary PID; poll
            // liveness within the existing deadline and publish the actual result.
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let state = yinz_process::liveness::has_exited(pid)
                    .map_err(|error| format!("server PID {}: {error}", pid));
                let done = !matches!(state, Ok(false));
                *exited.lock() = state;
                if done {
                    return;
                }
                if Instant::now() >= deadline {
                    *exited.lock() = Err(format!(
                        "timed out waiting for server PID {} to exit; last observed alive",
                        pid
                    ));
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(10));
            }
        });
        exited
            .wait_until_described(
                "retired migration server to exit",
                Duration::from_secs(30),
                |state| (!matches!(state, Ok(false))).then(|| state.clone()),
                |state| format!("server PID {}: {state:?}", pid),
            )
            .expect("retired migration server to exit");
    });
}

const PERSISTENT_BUILTINS: &str = "detachable_panes true\nplugins { project-store location=\"yinz:project-store\" { shared true; }; agent-service location=\"yinz:agent-service\" { shared true; }; }\nload_plugins clear-defaults=true { project-store; agent-service; }\n";

const OLD_ROWS: [(&str, &[&str]); 2] = [
    ("agent_latch", &["uid", "rev", "pane_id", "kind"]),
    (
        "agent_assignment",
        &["uid", "rev", "tab_id", "project_id", "project"],
    ),
];

/// These are real builtin-owned SQLite rows. An empty intermediate pane/tab
/// manifest would make agent-service prune them; checking only terminal state
/// cannot detect that loss.
struct PersistentBindings {
    host: String,
    incarnation: String,
    rows: [yinz_types::plugin_data::DataRows; 2],
}

impl PersistentBindings {
    fn context(session: &Session, name: &str) -> serde_json::Value {
        // Pane visibility can precede delivery of the manifest to agent-service.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let out = session.run(&["--session", name, "action", "context", "--pane-id", "0"]);
            if out.status.success() {
                return serde_json::from_slice(&out.stdout).unwrap();
            }
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(
                error.trim()
                    == "agent-service has not caught up with the current session; try again"
                    && Instant::now() < deadline,
                "context failed: {error}"
            );
        }
    }

    fn store(session: &Session) -> yinz_storage::plugin_data_store::PluginDataStore {
        yinz_storage::plugin_data_store::PluginDataStore::new(&session.0.path().join("data/yinz"))
    }

    fn fetch(
        session: &Session,
        entity: &str,
        columns: &[&str],
        filter: Option<yinz_types::plugin_data::Pred>,
    ) -> yinz_types::plugin_data::DataRows {
        let request = yinz_types::plugin_data::FetchRequest::entity(entity);
        let request = request.select(columns.iter().copied());
        let request = match filter {
            Some(filter) => request.filter(filter),
            None => request,
        };
        Self::store(session).fetch("shared:yinz", &request).unwrap()
    }

    /// The rows of the session itself: they say nothing of its name.
    fn rows(
        session: &Session,
        host: &str,
        incarnation: &str,
    ) -> [yinz_types::plugin_data::DataRows; 2] {
        use yinz_types::plugin_data::Pred;
        [
            ("session_agent_kind", &["uid", "pane_id", "kind"][..]),
            (
                "session_tab_project",
                &["uid", "tab_id", "project_id", "project"],
            ),
        ]
        .map(|(entity, columns)| {
            let owned = Pred::eq("host_id", host).and(Pred::eq("incarnation", incarnation));
            Self::fetch(session, entity, columns, Some(owned))
        })
    }

    fn old_rows(session: &Session) -> [yinz_types::plugin_data::DataRows; 2] {
        OLD_ROWS.map(|(entity, columns)| Self::fetch(session, entity, columns, None))
    }

    fn remember_project(session: &Session) {
        session.success(&[
            "--session",
            NAME,
            "action",
            "project-remember",
            "migration-project",
            "--root",
            session.0.path().to_str().unwrap(),
        ]);
    }

    fn seed(session: &Session) -> Self {
        let context = Self::context(session, NAME);
        let host = context["host_id"].as_str().unwrap().to_owned();
        let tab = context["tab_id"].as_u64().unwrap().to_string();
        Self::remember_project(session);
        session.success(&[
            "--session",
            NAME,
            "action",
            "project-assign",
            "migration-project",
            "--tab-id",
            &tab,
        ]);
        session.success(&["--session", NAME, "agent", "register", "0", "reviewer"]);
        let incarnation = incarnation(&mut Peer::connect(&session.socket()));
        let rows = Self::rows(session, &host, &incarnation);
        assert_eq!([rows[0].len(), rows[1].len()], [1, 1]);
        let bindings = Self {
            host,
            incarnation,
            rows,
        };
        bindings.assert_preserved(session, NAME);
        bindings
    }

    /// Store a kind and an assignment only as v0.1.3 did, by the name of the session.
    fn seed_old(session: &Session) -> [yinz_types::plugin_data::DataRows; 2] {
        use yinz_types::plugin_data::{DataValue, Mutation};
        let context = Self::context(session, NAME);
        let host = context["host_id"].as_str().unwrap();
        let tab = context["tab_id"].as_i64().unwrap();
        Self::remember_project(session);
        let projects = Self::fetch(session, "project", &["id"], None);
        let Some(DataValue::Int(project)) = projects.get(&projects.rows[0], "id") else {
            panic!("no project id: {projects:?}")
        };
        let owned = |entity: &str, uid: String| {
            Mutation::put(entity)
                .uid(uid)
                .set("host_id", host)
                .set("yinz_session_name", NAME)
        };
        let rows = [
            owned("agent_latch", format!("{host}:{NAME}:0"))
                .set("pane_id", 0_i64)
                .set("kind", "reviewer")
                .build(),
            owned("agent_assignment", format!("[\"{host}\",\"{NAME}\",{tab}]"))
                .set("tab_id", tab)
                .set("project_id", *project)
                .set("project", "migration-project")
                .build(),
        ];
        Self::store(session).apply("shared:yinz", &rows).unwrap();
        assert_eq!(
            Self::context(session, NAME)["project"],
            serde_json::Value::Null,
            "a session that is not from an old server reads no old rows"
        );
        Self::old_rows(session)
    }

    fn assert_preserved(&self, session: &Session, name: &str) {
        // The RPC runs on the actual resumed builtin worker, after its queued
        // lifecycle events, and proves its in-memory assignment was restored.
        assert_eq!(Self::context(session, name)["project"], "migration-project");
        assert_eq!(
            Self::rows(session, &self.host, &self.incarnation),
            self.rows
        );
    }
}

/// The incarnation that a server hands to its replacement.
fn incarnation(server: &mut Peer) -> String {
    let operation = uuid::Uuid::new_v4().to_string();
    let inventory = server.request(&operation, UpdateCommand::Inventory);
    let inventory: Inventory = serde_json::from_value(inventory.unwrap()).unwrap();
    inventory.assets.update_incarnation.unwrap().id
}

fn assert_terminal_output(session: &Session, pane: yinz_types::pane_id::PaneId, marker: &str) {
    let observed = yinz_test_support::Watched::new(String::new());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let output = session
                    .command()
                    .args([
                        "--session",
                        NAME,
                        "action",
                        "dump-screen",
                        "--pane-id",
                        &pane.to_string(),
                        "--full",
                    ])
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let text = String::from_utf8(output.stdout).unwrap();
                let ready = text.contains(marker);
                *observed.lock() = text;
                if ready || Instant::now() >= deadline {
                    return;
                }
            }
        });
        observed.wait_until(
            "ordered terminal output after session handoff",
            Duration::from_secs(35),
            |text| text.contains(marker).then_some(()),
        );
    });
}

fn migration(rollback: bool) {
    migration_with_web(rollback, false);
}
fn migration_with_web(rollback: bool, web: bool) {
    let (session, pids) = setup_with_options(PERSISTENT_BUILTINS, web, None);
    let bindings = PersistentBindings::seed(&session);
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    let web = web.then(|| WebMigration::new(&session, inventory.server_pid));
    // This follows a normal scroll/drain cycle, then leaves the pane scrolled
    // with more output buffered when preparation begins.
    session.success(&[
        "action",
        "write-chars",
        "--pane-id",
        "terminal_0",
        &"update output\n".repeat(100),
    ]);
    session.success(&["action", "scroll-up", "--pane-id", "terminal_0"]);
    session.success(&["action", "scroll-to-bottom", "--pane-id", "terminal_0"]);
    session.success(&["action", "scroll-up", "--pane-id", "terminal_0"]);
    session.success(&[
        "action",
        "write-chars",
        "--pane-id",
        "terminal_0",
        "ordered-update-tail\n",
    ]);
    let before = source.prepare_update(&operation);
    assert_eq!(before.tabs.len(), 2);
    if web.is_some() {
        assert!(before.paneless_plugins.iter().any(|p| p.get_run_plugin().is_some_and(|run| matches!(run.location, yinz_types::input::layout::RunPluginLocation::Yinz(tag) if tag.to_string() == "web"))), "healthy web publisher missing from migration inventory: {:?}", before.paneless_plugins);
    }
    let snapshot = session.0.path().join("snapshot.json");
    source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    assert_alive(&pids);
    // The last tab has left, but the source must stay alive for rollback and client replacement.
    assert_eq!(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap()["server_pid"],
        inventory.server_pid
    );
    let (mut destination, socket) = target(&session, &inventory, &operation);
    let mapping: SessionMigrationMap = serde_json::from_value(
        destination
            .request(
                &operation,
                UpdateCommand::AdoptMigration {
                    snapshot: snapshot.clone(),
                },
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mapping.tabs.len(), 2);
    assert_eq!(mapping.panes.len(), 2);
    assert_alive(&pids);
    if rollback {
        destination
            .request(&operation, UpdateCommand::AbortMigration)
            .unwrap();
        let restored_mapping: SessionMigrationMap = serde_json::from_value(
            source
                .request(&operation, UpdateCommand::AdoptMigration { snapshot })
                .unwrap(),
        )
        .unwrap();
        source
            .request(&operation, UpdateCommand::FinishMigration)
            .unwrap();
        if let Some(web) = &web {
            web.verify_after(&session, inventory.server_pid);
        }
        bindings.assert_preserved(&session, NAME);
        assert_alive(&pids);
        let pane = restored_mapping.panes[0].1;
        assert_terminal_output(&session, pane, "ordered-update-tail");
        session.success(&[
            "--session",
            NAME,
            "action",
            "write-chars",
            "--pane-id",
            &pane.to_string(),
            "usable-after-rollback\n",
        ]);
        assert_terminal_output(&session, pane, "usable-after-rollback");
        let restored: SessionMigrationInventory = source.prepare_migration(&operation);
        assert_eq!(restored.tabs.len(), 2);
        let destination_pid = destination
            .request(&operation, UpdateCommand::Inventory)
            .unwrap()["server_pid"]
            .as_u64()
            .unwrap() as u32;
        destination
            .sender
            .send_client_msg(ClientToServerMsg::KillSession)
            .unwrap();
        assert_server_exited(destination_pid);
        bindings.assert_preserved(&session, NAME);
        drop(destination);
        let _ = socket;
    } else {
        source
            .request(
                &operation,
                UpdateCommand::RenameSession {
                    name: "retired-update".into(),
                },
            )
            .unwrap();
        destination
            .request(
                &operation,
                UpdateCommand::RenameSession { name: NAME.into() },
            )
            .unwrap();
        destination
            .request(&operation, UpdateCommand::FinishMigration)
            .unwrap();
        if let Some(web) = &web {
            let pid = destination
                .request(&operation, UpdateCommand::Inventory)
                .unwrap()["server_pid"]
                .as_u64()
                .unwrap() as u32;
            web.verify_after(&session, pid);
        }
        bindings.assert_preserved(&session, NAME);
        assert_alive(&pids);
        assert_terminal_output(&session, mapping.panes[0].1, "ordered-update-tail");
        let after: SessionMigrationInventory = destination.prepare_migration(&operation);
        assert_eq!(
            after
                .tabs
                .iter()
                .map(|t| t.title.as_str())
                .collect::<Vec<_>>(),
            vec!["one", "two"]
        );
        source
            .sender
            .send_client_msg(ClientToServerMsg::KillSession)
            .unwrap();
        assert_server_exited(inventory.server_pid);
        bindings.assert_preserved(&session, NAME);
        drop(destination);
    }
}

#[test]
fn live_session_update_preserves_terminal_processes_and_session_name() {
    migration(false);
}

#[test]
fn live_session_update_rolls_back_after_destination_adoption() {
    migration(true);
}

/// Update the session with this name, or roll the update back once the replacement has its panes,
/// and wait for the exit of the server that no longer runs it.
fn transfer(session: &Session, name: &str, rollback: bool, edit: impl FnOnce(&mut Inventory)) {
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket().with_file_name(name));
    let inventory = source.request(&operation, UpdateCommand::Inventory);
    let mut inventory: Inventory = serde_json::from_value(inventory.unwrap()).unwrap();
    assert_eq!(inventory.session, name);
    edit(&mut inventory);
    let snapshot = release(session, &mut source, &operation);
    let (mut destination, _) = target(session, &inventory, &operation);
    let adopt = UpdateCommand::AdoptMigration { snapshot };
    destination.request(&operation, adopt.clone()).unwrap();
    let mut ended = if rollback {
        destination
            .request(&operation, UpdateCommand::AbortMigration)
            .unwrap();
        source.request(&operation, adopt).unwrap();
        source
            .request(&operation, UpdateCommand::FinishMigration)
            .unwrap();
        destination
    } else {
        for (server, name) in [
            (&mut source, format!(".retired-{operation}")),
            (&mut destination, name.to_owned()),
        ] {
            server
                .request(&operation, UpdateCommand::RenameSession { name })
                .unwrap();
        }
        destination
            .request(&operation, UpdateCommand::FinishMigration)
            .unwrap();
        source
    };
    let ended_inventory = ended.request(&operation, UpdateCommand::Inventory).unwrap();
    ended
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(ended_inventory["server_pid"].as_u64().unwrap() as u32);
}

#[test]
fn live_session_update_keeps_the_bindings_of_a_renamed_session_each_time() {
    // A busy disk can keep the first checkpoint past the CLI rename's three-second deadline.
    let (session, pids) = setup_in(Session::in_memory(), PERSISTENT_BUILTINS, false, None);
    let bindings = PersistentBindings::seed(&session);
    session.success(&["--session", NAME, "action", "rename-session", "renamed"]);
    bindings.assert_preserved(&session, "renamed");
    for rollback in [true, false, false] {
        transfer(&session, "renamed", rollback, |_| {});
        bindings.assert_preserved(&session, "renamed");
        assert_alive(&pids);
    }
}

/// Update a session whose server knows no incarnations and stored its rows by its name.
fn update_from_an_old_server(rollback: bool) {
    let (session, pids) = setup_with_options(PERSISTENT_BUILTINS, false, None);
    let old = PersistentBindings::seed_old(&session);
    transfer(&session, NAME, rollback, |inventory| {
        assert!(inventory.assets.update_incarnation.take().is_some());
    });
    assert_alive(&pids);
    let context = PersistentBindings::context(&session, NAME);
    let host = context["host_id"].as_str().unwrap();
    let incarnation = incarnation(&mut Peer::connect(&session.socket()));
    let markers = || {
        let markers = PersistentBindings::fetch(&session, "import_marker", &["what"], None);
        let of_rows = |row: &&Vec<_>| format!("{row:?}").contains("session-rows:");
        markers.rows.iter().filter(of_rows).count()
    };
    if rollback {
        assert_eq!(markers(), 0);
        for entity in ["session_agent_kind", "session_tab_project"] {
            let rows = PersistentBindings::fetch(&session, entity, &["uid"], None);
            assert!(rows.is_empty(), "{rows:?}");
        }
    } else {
        let bindings = PersistentBindings {
            host: host.to_owned(),
            rows: PersistentBindings::rows(&session, host, &incarnation),
            incarnation,
        };
        let [kinds, projects] = &bindings.rows;
        assert_eq!([kinds.len(), projects.len(), markers()], [1, 1, 1]);
        assert_eq!(
            kinds.get(&kinds.rows[0], "kind"),
            Some(&yinz_types::plugin_data::DataValue::Text("reviewer".into()))
        );
        bindings.assert_preserved(&session, NAME);
        // The next update carries the incarnation, and what it imported.
        transfer(&session, NAME, false, |_| {});
        bindings.assert_preserved(&session, NAME);
        assert_eq!(markers(), 1);
    }
    assert_eq!(PersistentBindings::old_rows(&session), old);
}

#[test]
fn live_session_update_from_an_old_server_takes_its_bindings_over() {
    update_from_an_old_server(false);
}

#[test]
fn live_session_update_from_an_old_server_leaves_no_rows_after_a_rollback() {
    update_from_an_old_server(true);
}

#[test]
fn live_update_retries_partial_source_readoption_after_transient_supervisor_failure() {
    let (session, pids) = setup();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    source.settle();
    let path = session.0.path().join("snapshot.json");
    source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: path.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    let snapshot: yinz_types::session_migration::SessionMigrationSnapshot =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let socket = &snapshot.tabs[1].payload.tiled_panes[0].control_socket;
    let hidden = socket.with_extension("temporarily-unreachable");
    fs::rename(socket, &hidden).unwrap();
    let failed = source.request(
        &operation,
        UpdateCommand::AdoptMigration {
            snapshot: path.clone(),
        },
    );
    fs::rename(&hidden, socket).unwrap();
    assert!(
        failed.is_err(),
        "the second supervisor must be unavailable for the first attempt"
    );
    assert_alive(&pids);
    source
        .request(&operation, UpdateCommand::AdoptMigration { snapshot: path })
        .unwrap();
    source
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    assert_alive(&pids);
    let restored: SessionMigrationInventory = source.prepare_migration(&operation);
    assert_eq!(restored.tabs.len(), 2);
}

/// Starts an update's transfer, after which the update can rename the session.
fn release(session: &Session, source: &mut Peer, operation: &str) -> PathBuf {
    source.prepare_update(operation);
    let snapshot = session.0.path().join(format!("snapshot-{operation}.json"));
    source
        .request(
            operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    snapshot
}

/// Waits until a rename has outlasted its own limit since `before` was counted.
#[cfg(target_os = "linux")]
fn wait_for_refused_rename(root: &Path, before: usize) {
    use super::stalled_checkpoint::{refused_renames, wait_for};
    wait_for("a rename to give up on the checkpoint", || {
        refused_renames(root) > before
    });
}

#[cfg(target_os = "linux")]
#[test]
fn renames_of_an_update_and_its_rollback_outlast_a_slow_checkpoint() {
    use super::stalled_checkpoint::{refused_renames, StalledCheckpoint};
    let (session, pids) = setup();
    let root = session.0.path();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let snapshot = release(&session, &mut source, &operation);
    let rename = |source: &mut Peer, from: &str, to: &str| {
        let checkpoint = StalledCheckpoint::hold(&session.folder().with_file_name(from));
        let before = refused_renames(root);
        std::thread::scope(|scope| {
            let renamed = scope.spawn(|| {
                source.request(&operation, UpdateCommand::RenameSession { name: to.into() })
            });
            wait_for_refused_rename(root, before);
            drop(checkpoint);
            renamed.join().unwrap().unwrap();
        });
        let inventory = source.request(&operation, UpdateCommand::Inventory);
        assert_eq!(inventory.unwrap()["session"], to);
        assert!(session.folder().with_file_name(to).exists());
    };
    rename(&mut source, NAME, "retired-update");
    // A rollback takes the terminals back and then the name.
    source
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    rename(&mut source, "retired-update", NAME);
    assert_alive(&pids);
}

/// An update that waits for a checkpoint must not keep the session's socket until it gives up.
#[cfg(target_os = "linux")]
#[test]
fn session_with_a_stuck_checkpoint_ends_while_its_update_renames_it() {
    use super::stalled_checkpoint::{refused_renames, StalledCheckpoint};
    let (session, _) = setup();
    let root = session.0.path();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory = source.request(&operation, UpdateCommand::Inventory);
    let server_pid = inventory.unwrap()["server_pid"].as_u64().unwrap() as u32;
    release(&session, &mut source, &operation);
    let _stuck = StalledCheckpoint::hold(&session.folder());
    let before = refused_renames(root);
    // The server ends before it can answer this.
    source
        .sender
        .send_client_msg(ClientToServerMsg::SessionUpdate(Request {
            token: uuid::Uuid::new_v4().to_string(),
            operation,
            command: UpdateCommand::RenameSession {
                name: "retired-update".into(),
            },
        }))
        .unwrap();
    wait_for_refused_rename(root, before);
    Peer::connect(&session.socket())
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(server_pid);
}

#[test]
fn live_update_preserves_sparse_terminal_identities_and_next_allocation() {
    let (session, pids) = setup();
    session.success(&[
        "--session",
        NAME,
        "action",
        "close-pane",
        "--pane-id",
        "terminal_0",
    ]);
    session.success(&["--session", NAME, "run", "--", "/bin/cat"]);
    session.success(&[
        "--session",
        NAME,
        "action",
        "close-pane",
        "--pane-id",
        "terminal_2",
    ]);
    session.success(&["--session", NAME, "run", "--", "/bin/cat"]);
    session.wait_for_panes(false);
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    let before: SessionMigrationInventory = source.prepare_migration(&operation);
    let panes: Vec<_> = before
        .tabs
        .iter()
        .flat_map(|tab| tab.panes.iter().copied())
        .collect();
    assert!(panes.contains(&yinz_types::pane_id::PaneId::Terminal(
        yinz_types::internal_ids::TerminalId::new(1)
    )));
    assert!(panes.contains(&yinz_types::pane_id::PaneId::Terminal(
        yinz_types::internal_ids::TerminalId::new(3)
    )));
    let snapshot = session.0.path().join("sparse.json");
    source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    let (mut destination, _) = target(&session, &inventory, &operation);
    let mapping: SessionMigrationMap = serde_json::from_value(
        destination
            .request(&operation, UpdateCommand::AdoptMigration { snapshot })
            .unwrap(),
    )
    .unwrap();
    assert!(
        mapping
            .panes
            .iter()
            .all(|(source, destination)| source == destination),
        "inherited pane IDs and durable agent bindings must stay valid: {mapping:?}"
    );
    assert!(
        mapping
            .tabs
            .iter()
            .all(|(source, destination)| source == destination),
        "durable tab assignments must retain their identities: {mapping:?}"
    );
    source
        .request(
            &operation,
            UpdateCommand::RenameSession {
                name: "retired-sparse".into(),
            },
        )
        .unwrap();
    destination
        .request(
            &operation,
            UpdateCommand::RenameSession { name: NAME.into() },
        )
        .unwrap();
    destination
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    assert_alive(&pids[1..]);
    session.success(&["--session", NAME, "run", "--", "/bin/cat"]);
    let after: SessionMigrationInventory = destination.prepare_migration(&operation);
    assert!(after
        .tabs
        .iter()
        .flat_map(|tab| &tab.panes)
        .any(|pane| *pane
            == yinz_types::pane_id::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
                4
            ))));
    source
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(inventory.server_pid);
}

#[test]
fn retired_source_duplicate_update_returns_the_original_active_operation() {
    let (session, pids) = setup();
    let operation = uuid::Uuid::new_v4().to_string();
    let data = session.0.path().join("data/yinz");
    let directory = data.join("updates").join(&operation);
    fs::create_dir_all(&directory).unwrap();
    let active = yinz_runtime::session_update::record(&data, &session.socket()).unwrap();
    fs::write(&active, serde_json::to_vec(&operation).unwrap()).unwrap();
    fs::write(
        directory.join("journal.json"),
        serde_json::to_vec(&serde_json::json!({"operation": operation, "phase": "Transfer", "channel":"Prerelease", "release":{"tag_name":"v0.1.2-alpha.1"}}))
            .unwrap(),
    )
    .unwrap();
    // Model the independent coordinator's claim while this source moves to its
    // private endpoint. A duplicate Start must return this operation, not spawn
    // another updater keyed by the temporary session name.
    let coordinator = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(active.with_extension("lock"))
        .unwrap();
    coordinator.lock().unwrap();
    let mut source = Peer::connect(&session.socket());
    source.settle();
    let snapshot = directory.join("snapshot.json");
    source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    let mut watcher = Peer::connect(&session.socket());
    watcher
        .sender
        .send_client_msg(ClientToServerMsg::AttachWatcherClient {
            terminal_size: yinz_types::pane_size::Size { rows: 24, cols: 80 },
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match watcher.receiver.recv_server_msg_until(deadline) {
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                assert!(
                    exit_reason.to_string().contains("transferring terminals"),
                    "{exit_reason:?}"
                );
                break;
            },
            // The router may release its input barrier before the main thread
            // answers the attach. This is not an attachment acknowledgement.
            IpcRecv::Msg(ServerToClientMsg::UnblockInputThread, _) => {},
            IpcRecv::Msg(other, _) => {
                panic!("watcher received {other:?} instead of transfer refusal")
            },
            IpcRecv::Eof => panic!("watcher closed without transfer refusal"),
            IpcRecv::Idle => panic!("watcher transfer refusal timed out"),
            IpcRecv::Malformed => panic!("watcher received malformed refusal"),
        }
    }
    source
        .request(
            &operation,
            UpdateCommand::RenameSession {
                name: format!(".retired-{operation}"),
            },
        )
        .unwrap();
    for command in [
        UpdateCommand::Start,
        UpdateCommand::StartPrerelease,
        UpdateCommand::StartSource,
    ] {
        let result = source.request(&uuid::Uuid::new_v4().to_string(), command.clone());
        if command != UpdateCommand::StartPrerelease {
            assert!(result
                .unwrap_err()
                .contains("update is already in progress; cancel it first"));
            continue;
        }
        let status = result.unwrap();
        assert_eq!(status["operation"], operation);
        assert_eq!(status["phase"], "Transfer");
        assert_eq!(status["channel"], "Prerelease");
        assert_eq!(status["release"]["tag_name"], "v0.1.2-alpha.1");
    }
    source
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    source
        .request(
            &operation,
            UpdateCommand::RenameSession { name: NAME.into() },
        )
        .unwrap();
    source
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    assert_alive(&pids);
}

/// Tiled terminal rectangles `(x, y, columns, rows)` of one tab, ordered by position.
///
/// `tab` is the tab's position. The name it is listed with is not fixed: a tab with one pane
/// takes the name of the running command once the session has polled for it.
fn tab_rectangles(panes: &serde_json::Value, tab: u64) -> Vec<(u64, u64, u64, u64)> {
    let mut rectangles: Vec<_> = panes
        .as_array()
        .unwrap()
        .iter()
        .filter(|pane| {
            pane["tab_position"] == tab
                && pane["is_plugin"] == false
                && pane["is_floating"] == false
        })
        .map(|pane| {
            let field = |name: &str| pane[name].as_u64().unwrap();
            (
                field("pane_x"),
                field("pane_y"),
                field("pane_columns"),
                field("pane_rows"),
            )
        })
        .collect();
    rectangles.sort();
    rectangles
}

/// Poll `list-panes` until the tab's rectangles satisfy `done`, describing the last read.
fn wait_for_rectangles(
    session: &Session,
    tab: u64,
    what: &str,
    done: impl Fn(&[(u64, u64, u64, u64)]) -> bool + Sync,
) -> Vec<(u64, u64, u64, u64)> {
    let observed = yinz_test_support::Watched::new((Vec::new(), false));
    std::thread::scope(|scope| {
        let observed = &observed;
        let done = &done;
        // list-panes is a CLI round trip, not an in-process event; poll it with a deadline.
        scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let expired = Instant::now() >= deadline;
                // A failed read (the session renaming or busy) is retried, not fatal.
                if let Some(panes) = session.list_panes() {
                    let current = tab_rectangles(&panes, tab);
                    let finished = done(&current);
                    *observed.lock() = (current, finished);
                    if finished {
                        return;
                    }
                }
                if expired {
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(50));
            }
        });
        observed.wait_until_described(
            what,
            Duration::from_secs(35),
            |(current, finished)| finished.then(|| current.clone()),
            |(current, _)| format!("last rectangles: {current:?}"),
        )
    })
}

/// A replacement places every adopted pane from the migrated layout at its own screen size,
/// then restores each pane's terminal state. Restoring the source's pane rectangles over that
/// placement left panes overflowing the replacement's screen and the layout solver refusing
/// every later resize, which corrupted every tab after a real update.
#[test]
fn live_update_lays_out_adopted_tabs_for_the_replacement_screen() {
    let session = Session::new();
    yinz_runtime::builtin_generation::install(&session.0.path().join("data/yinz")).unwrap();
    fs::write(
        session.0.path().join("config.kdl"),
        "detachable_panes true\nload_plugins clear-defaults=true\n",
    )
    .unwrap();
    session.success(&[
        "--layout-string",
        r#"
        layout {
            default_tab_template {
                pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                children
                pane size=1 borderless=true { plugin location="yinz:status-bar"; }
            }
            tab name="split" {
                pane split_direction="vertical" {
                    pane command="/bin/cat";
                    pane command="/bin/cat";
                    pane command="/bin/cat";
                }
            }
        }
    "#,
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(false);
    let before = wait_for_rectangles(&session, 0, "all three split panes", |panes| {
        panes.len() == 3
    });

    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    // As the coordinator does: preparation reports progress until the session drains, including
    // the tab-bar and status-bar plugins still loading after the terminals appear.
    source.prepare_update(&operation);
    let snapshot = session.0.path().join("geometry-snapshot.json");
    let released = source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    let frozen: SessionMigrationInventory =
        serde_json::from_value(released["inventory"].clone()).unwrap();
    let source_size = frozen
        .display_size
        .expect("the frozen inventory records the session's screen size");
    // Smaller than the source in both directions, so a pane keeping its source rectangle
    // cannot fit the replacement's screen.
    let smaller = yinz_types::pane_size::Size {
        rows: source_size.rows - 6,
        cols: source_size.cols - 20,
    };
    let (mut destination, _socket) = target_at(&session, &inventory, &operation, Some(smaller));
    destination
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    source
        .request(
            &operation,
            UpdateCommand::RenameSession {
                name: "retired-update".into(),
            },
        )
        .unwrap();
    destination
        .request(
            &operation,
            UpdateCommand::RenameSession { name: NAME.into() },
        )
        .unwrap();
    destination
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();

    let adopted = tab_rectangles(
        &session
            .list_panes()
            .expect("the adopted session lists its panes"),
        0,
    );
    assert_eq!(adopted.len(), 3, "{adopted:?}");
    for (index, &(x, y, cols, rows)) in adopted.iter().enumerate() {
        assert!(
            x + cols <= smaller.cols as u64 && y + rows <= smaller.rows as u64,
            "pane {index} overflows the {smaller:?} replacement screen: {adopted:?}"
        );
        for &(other_x, other_y, other_cols, other_rows) in &adopted[index + 1..] {
            let disjoint = x + cols <= other_x
                || other_x + other_cols <= x
                || y + rows <= other_y
                || other_y + other_rows <= y;
            assert!(disjoint, "adopted panes overlap: {adopted:?}");
        }
    }
    let width: u64 = adopted.iter().map(|(_, _, cols, _)| cols).sum();
    assert_eq!(
        width, smaller.cols as u64,
        "the split must span the replacement screen: {adopted:?}"
    );

    // The adopted layout follows ordinary resizes: back at the source's size, it is the
    // layout the source had.
    destination
        .sender
        .send_client_msg(ClientToServerMsg::TerminalResize {
            new_size: source_size,
        })
        .unwrap();
    wait_for_rectangles(
        &session,
        0,
        &format!("adopted panes to resize to the source layout {before:?}"),
        |current| current == before.as_slice(),
    );

    source
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(inventory.server_pid);
}

#[test]
fn live_update_preserves_layout_defaults_for_new_tabs() {
    let session = Session::new();
    yinz_runtime::builtin_generation::install(&session.0.path().join("data/yinz")).unwrap();
    fs::write(
        session.0.path().join("config.kdl"),
        "detachable_panes true\nload_plugins clear-defaults=true\n",
    )
    .unwrap();
    session.success(&[
        "--layout-string",
        r#"
        layout {
            default_tab_template { pane name="custom-default" command="/bin/cat"; children; }
            tab name="existing" { pane command="/bin/cat"; }
            swap_tiled_layout name="custom tiled" {
                tab max_panes=4 { pane split_direction="vertical" { pane; pane; }; }
            }
            swap_floating_layout name="custom floating" {
                floating_panes max_panes=2 { pane x=1 y=2 width=30 height=10; }
            }
        }
    "#,
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(false);
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    source.prepare_migration(&operation);
    let snapshot = session.0.path().join("layout-snapshot.json");
    source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    let (mut destination, _socket) = target(&session, &inventory, &operation);
    let restored: Inventory = serde_json::from_value(
        destination
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        restored.assets.update_layout,
        inventory.assets.update_layout
    );
    destination
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    source
        .request(
            &operation,
            UpdateCommand::RenameSession {
                name: "retired-update".into(),
            },
        )
        .unwrap();
    destination
        .request(
            &operation,
            UpdateCommand::RenameSession { name: NAME.into() },
        )
        .unwrap();
    destination
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    session.success(&[
        "--session",
        NAME,
        "action",
        "new-tab",
        "--name",
        "after-update",
    ]);
    session.wait_for_pane_list("the new tab to use the carried default layout", |panes| {
        panes
            .iter()
            .any(|pane| pane["title"] == "custom-default" && pane["tab_name"] == "after-update")
    });
    source
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(inventory.server_pid);
}

/// The configuration KDL a source hands its replacement omits theme-directory themes. The source
/// sends the ones it holds alongside, so the replacement keeps them even after the file is gone.
#[test]
fn live_update_carries_theme_directory_themes_to_the_replacement() {
    let session = Session::new();
    yinz_runtime::builtin_generation::install(&session.0.path().join("data/yinz")).unwrap();
    fs::write(
        session.0.path().join("config.kdl"),
        "detachable_panes true\nload_plugins clear-defaults=true\n",
    )
    .unwrap();
    let themes = session.0.path().join("config/themes");
    fs::create_dir_all(&themes).unwrap();
    let theme_file = themes.join("carried.kdl");
    fs::write(
        &theme_file,
        "themes { carried-across-update { fg 1; bg 2; red 3; green 4; blue 5; yellow 6; \
         magenta 7; orange 8; cyan 9; black 10; white 11; }; }\n",
    )
    .unwrap();
    session.success(&[
        "--layout-string",
        r#"layout { tab name="existing" { pane command="/bin/cat"; }; }"#,
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(false);
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    let carried = inventory
        .themes
        .clone()
        .expect("the source carries its file themes");
    assert!(carried.contains("carried-across-update"), "{carried}");
    assert!(
        !inventory
            .configuration
            .as_str()
            .unwrap()
            .contains("carried-across-update"),
        "the configuration KDL itself omits file themes"
    );
    fs::remove_file(&theme_file).unwrap();

    source.prepare_migration(&operation);
    let snapshot = session.0.path().join("theme-snapshot.json");
    source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    let (mut destination, _socket) = target(&session, &inventory, &operation);
    let restored: Inventory = serde_json::from_value(
        destination
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(restored.themes.as_deref(), Some(carried.as_str()));
    destination
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    source
        .request(
            &operation,
            UpdateCommand::RenameSession {
                name: "retired-update".into(),
            },
        )
        .unwrap();
    destination
        .request(
            &operation,
            UpdateCommand::RenameSession { name: NAME.into() },
        )
        .unwrap();
    destination
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    source
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(inventory.server_pid);
    destination
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(restored.server_pid);
}

#[test]
fn preparation_disconnects_real_watcher_without_closing_terminals() {
    let (session, pids) = setup();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut watcher = Peer::connect(&session.socket());
    watcher
        .sender
        .send_client_msg(ClientToServerMsg::AttachWatcherClient {
            terminal_size: yinz_types::pane_size::Size { rows: 24, cols: 80 },
        })
        .unwrap();
    loop {
        match watcher
            .receiver
            .recv_server_msg_until(Instant::now() + Duration::from_secs(30))
        {
            IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => break,
            IpcRecv::Msg(_, _) => {},
            _ => panic!("watcher did not attach"),
        }
    }
    let mut source = Peer::connect(&session.socket());
    source.prepare_update(&operation);
    loop {
        match watcher
            .receiver
            .recv_server_msg_until(Instant::now() + Duration::from_secs(30))
        {
            IpcRecv::Eof | IpcRecv::Msg(ServerToClientMsg::Exit { .. }, _) => break,
            IpcRecv::Msg(_, _) => {},
            IpcRecv::Idle => panic!("watcher did not disconnect before the deadline"),
            IpcRecv::Malformed => panic!("malformed reply during watcher disconnection"),
        }
    }
    source
        .request(&operation, UpdateCommand::AbortMigration)
        .unwrap();
    assert_alive(&pids);
    session.success(&[
        "action",
        "write-chars",
        "--pane-id",
        "terminal_0",
        "usable-after-prepare\n",
    ]);
    assert_terminal_output(
        &session,
        yinz_types::pane_id::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0)),
        "usable-after-prepare",
    );
}

#[test]
fn fixture_unwind_stops_retired_source_private_destination_and_adopted_panes() {
    let (session, pids) = setup();
    let root = session.0.path().to_owned();
    let sockets = session.0.socket_dir().to_owned();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    source.prepare_update(&operation);
    let snapshot = root.join("snapshot.json");
    source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    let (mut destination, _) = target(&session, &inventory, &operation);
    destination
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    let destination_pid = destination
        .request(&operation, UpdateCommand::Inventory)
        .unwrap()["server_pid"]
        .as_u64()
        .unwrap() as u32;
    source
        .request(
            &operation,
            UpdateCommand::RenameSession {
                name: "retired-update".into(),
            },
        )
        .unwrap();
    // Leave the destination private, as a failed handoff can. Neither peer sends KillSession.
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _session = session;
        let _source = source;
        let _destination = destination;
        panic!("failed test body after adoption and source rename");
    }));
    assert!(panic.is_err());
    assert!(!root.exists());
    assert!(!sockets.exists());
    assert_server_exited(inventory.server_pid);
    assert_server_exited(destination_pid);
    for pid in pids {
        assert!(
            yinz_process::liveness::has_exited(pid as u32).unwrap(),
            "pane {pid} survived fixture unwind"
        );
    }
}

struct WebMigration {
    token: String,
    push: Vec<u8>,
}
impl WebMigration {
    fn address(session: &Session, pid: u32) -> std::net::SocketAddr {
        let observed = yinz_test_support::Watched::new(None);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(30);
                loop {
                    let record =
                        yinz_web::listener_file::inspect(&session.0.path().join("data/yinz"))
                            .unwrap()
                            .into_iter()
                            .find(|observed| {
                                observed.is_current()
                                    && observed.record.pid == pid
                                    && observed.record.session == NAME
                                    && observed
                                        .record
                                        .application
                                        .as_ref()
                                        .is_some_and(|status| status.ready())
                            })
                            .map(|observed| observed.record);
                    if let Some(record) = record {
                        *observed.lock() = Some(record.address);
                        return;
                    }
                    if Instant::now() >= deadline {
                        return;
                    }
                    std::thread::park_timeout(Duration::from_millis(20));
                }
            });
            observed.wait_until(
                "current migration server's ready web publication",
                Duration::from_secs(35),
                |addr| *addr,
            )
        })
    }
    fn new(session: &Session, pid: u32) -> Self {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let addr = Self::address(session, pid);
        web_http::assert_builtin_site(addr);
        let login = web_http::call(
            addr,
            "POST",
            "/api/login",
            None,
            r#"{"password":"migration password","label":"Migration phone"}"#,
        );
        assert_eq!(login.status, 200);
        let token = login.json()["token"].as_str().unwrap().to_owned();
        let mut key = [0; 65];
        key[0] = 4;
        let body = serde_json::json!({"endpoint":"https://fcm.googleapis.com/yinz-141", "keys":{"p256dh":URL_SAFE_NO_PAD.encode(key),"auth":URL_SAFE_NO_PAD.encode([0;16])}}).to_string();
        assert_eq!(
            web_http::call(addr, "POST", "/api/push", Some(&token), &body).status,
            200
        );
        let push = fs::read(session.0.path().join("data/yinz/web/push.json")).unwrap();
        Self { token, push }
    }
    fn verify_after(&self, session: &Session, pid: u32) {
        let addr = Self::address(session, pid);
        // Only unauthenticated pages/assets establish destination readiness. Authentication
        // assertions follow so they cannot accidentally trigger recovery.
        web_http::assert_builtin_site(addr);
        assert_eq!(
            web_http::call(addr, "GET", "/api/agents", None, "").status,
            401
        );
        assert_eq!(
            web_http::call(addr, "GET", "/api/agents", Some(&self.token), "").status,
            200
        );
        assert_eq!(
            fs::read(session.0.path().join("data/yinz/web/push.json")).unwrap(),
            self.push
        );
    }
}
#[test]
fn web_startup_live_update_restores_headless_builtin_and_browser_identity() {
    migration_with_web(false, true);
}
#[test]
fn web_startup_live_update_rollback_preserves_publication_and_browser_identity() {
    migration_with_web(true, true);
}

#[test]
fn compact_tooltip_reopens_on_a_new_attachment_after_live_adoption() {
    compact_tooltip_migration(false);
}

#[test]
fn compact_tooltip_reopens_after_source_readoption() {
    compact_tooltip_migration(true);
}

fn compact_tooltip_migration(rollback: bool) {
    let session = Session::new();
    yinz_runtime::builtin_generation::install(&session.0.path().join("data/yinz")).unwrap();
    fs::write(
        session.0.path().join("config.kdl"),
        "detachable_panes true\nload_plugins clear-defaults=true\n",
    )
    .unwrap();
    let layout = r#"layout {
        tab name="compact-migration" {
            pane command="/bin/cat"
            pane size=1 borderless=true {
                plugin location="yinz:compact-bar" { tooltip "Ctrl y"; }
            }
        }
    }"#;
    assert!(session
        .command()
        .arg("--server")
        .arg(session.socket())
        .status()
        .unwrap()
        .success());
    let operation = uuid::Uuid::new_v4().to_string();
    let attach = |first: bool| {
        let mut peer = Peer::connect(&session.socket());
        let mut cli_assets = yinz_types::input::cli_assets::CliAssets {
            terminal_window_size: yinz_types::pane_size::Size {
                rows: 40,
                cols: 240,
            },
            ..Default::default()
        };
        let message = if first {
            cli_assets.layout = Some(yinz_types::data::LayoutInfo::Stringified(layout.into()));
            cli_assets.config_file_path = Some(session.0.path().join("config.kdl"));
            cli_assets.force_run_layout_commands = true;
            ClientToServerMsg::FirstClientConnected { cli_assets }
        } else {
            ClientToServerMsg::AttachClient {
                cli_assets,
                tab_number_to_focus: None,
                pane_to_focus: None,
            }
        };
        peer.sender.send_client_msg(message).unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            match peer.receiver.recv_server_msg_until(deadline) {
                IpcRecv::Msg(ServerToClientMsg::Render { content }, _)
                    if content.contains(&format!("({NAME})")) =>
                {
                    break
                },
                IpcRecv::Msg(_, _) => {},
                _ => panic!("compact bar did not render"),
            }
        }
        let identity = peer.request(&operation, UpdateCommand::Identity).unwrap();
        (peer, identity["requesting_client"].as_u64().unwrap())
    };
    let floats = || {
        let out = session
            .command()
            .args(["--session", NAME, "action", "list-panes", "--all", "--json"])
            .output()
            .unwrap();
        let panes: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
        panes
            .into_iter()
            .filter(|p| p["is_floating"] == true)
            .collect::<Vec<_>>()
    };
    let toggle = |peer: &mut Peer, open: bool| {
        peer.sender
            .send_client_msg(ClientToServerMsg::Key {
                key: "Ctrl y".parse().unwrap(),
                raw_bytes: vec![25],
                is_kitty_keyboard_protocol: false,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            let floats = floats();
            if floats.len() == usize::from(open)
                && floats.iter().all(|p| p["is_selectable"] == false)
            {
                if open {
                    loop {
                        match peer.receiver.recv_server_msg_until(deadline) {
                            IpcRecv::Msg(ServerToClientMsg::Render { content }, _)
                                if content.contains("Quit") =>
                            {
                                break
                            },
                            IpcRecv::Msg(_, _) => {},
                            _ => panic!("owner did not receive tooltip content"),
                        }
                    }
                }
                return floats.first().map(|p| p["id"].clone());
            }
            assert!(
                Instant::now() < deadline,
                "expected open={open}, saw {floats:?}"
            );
            std::thread::park_timeout(Duration::from_millis(30));
        }
    };
    let (mut owner, old_id) = attach(true);
    toggle(&mut owner, true);
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    let frozen = source.prepare_update(&operation);
    assert_eq!(
        frozen.tabs[0].panes.len(),
        2,
        "only the bar and terminal migrate"
    );
    assert_eq!(frozen.tabs.len(), 1);
    let snapshot = session.0.path().join("compact-snapshot.json");
    source
        .request(
            &operation,
            UpdateCommand::ReleaseMigration {
                snapshot: snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    let (mut destination, _) = target(&session, &inventory, &operation);
    let bootstrap = destination
        .request(&operation, UpdateCommand::Identity)
        .unwrap();
    assert_eq!(bootstrap["requesting_client"].as_u64(), Some(old_id));
    destination
        .request(
            &operation,
            UpdateCommand::AdoptMigration {
                snapshot: snapshot.clone(),
            },
        )
        .unwrap();
    if rollback {
        destination
            .request(&operation, UpdateCommand::AbortMigration)
            .unwrap();
        source
            .request(&operation, UpdateCommand::AdoptMigration { snapshot })
            .unwrap();
        source
            .request(&operation, UpdateCommand::FinishMigration)
            .unwrap();
    } else {
        source
            .request(
                &operation,
                UpdateCommand::RenameSession {
                    name: "retired-update".into(),
                },
            )
            .unwrap();
        destination
            .request(
                &operation,
                UpdateCommand::RenameSession { name: NAME.into() },
            )
            .unwrap();
        destination
            .request(&operation, UpdateCommand::FinishMigration)
            .unwrap();
    }
    let (mut fresh, new_id) = attach(false);
    assert_ne!(old_id, new_id);
    assert!(floats().is_empty(), "stale tooltip before first key");
    let first = toggle(&mut fresh, true);
    toggle(&mut fresh, false);
    assert_ne!(first, toggle(&mut fresh, true));
    if rollback {
        return;
    }
    source
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(inventory.server_pid);
}

/// A terminal attached to the session, with what the server has drawn on it since `forget_drawn`.
struct Terminal {
    peer: Peer,
    id: yinz_types::internal_ids::ClientId,
    drawn: String,
    /// What an update has asked of it. This can arrive with any frame.
    asked: Option<yinz_types::update_client::ClientRequest>,
}

impl Terminal {
    /// Attaches and waits for the first frame.
    fn attach(
        session: &Session,
        resume: Option<(String, yinz_types::internal_ids::ClientId)>,
    ) -> Self {
        let mut peer = Peer::connect(&session.socket());
        peer.sender
            .send_client_msg(ClientToServerMsg::AttachClient {
                cli_assets: yinz_types::input::cli_assets::CliAssets {
                    config_file_path: Some(session.0.path().join("config.kdl")),
                    terminal_window_size: yinz_types::pane_size::Size { rows: 24, cols: 80 },
                    supports_in_place_update: true,
                    update_resume: resume,
                    ..Default::default()
                },
                tab_number_to_focus: None,
                pane_to_focus: None,
            })
            .unwrap();
        let mut terminal = Self {
            peer,
            id: 0.into(),
            drawn: String::new(),
            asked: None,
        };
        terminal.wait_until_drawn("MIGRATION-CONTENT");
        terminal.id = u32::try_from(terminal.identity()["requesting_client"].as_u64().unwrap())
            .unwrap()
            .into();
        terminal
    }

    /// Asks the server which client this is. By then it has routed all this terminal sent before.
    fn identity(&mut self) -> serde_json::Value {
        let token = uuid::Uuid::new_v4().to_string();
        self.peer
            .sender
            .send_client_msg(ClientToServerMsg::SessionUpdate(Request {
                token: token.clone(),
                operation: uuid::Uuid::new_v4().to_string(),
                command: UpdateCommand::Identity,
            }))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match self.receive(deadline) {
                Some(ServerToClientMsg::SessionUpdateReply(reply)) if reply.token == token => {
                    return reply.result.unwrap()
                },
                Some(_) => {},
                None => panic!("the server never told the attached terminal which client it is"),
            }
        }
    }

    /// The next message, after noting what it draws or asks.
    fn receive(&mut self, deadline: Instant) -> Option<ServerToClientMsg> {
        let IpcRecv::Msg(message, _) = self.peer.receiver.recv_server_msg_until(deadline) else {
            return None;
        };
        match &message {
            ServerToClientMsg::Render { content } => self.drawn.push_str(content),
            ServerToClientMsg::UpdateRequest(request) => self.asked = Some(request.request.clone()),
            _ => {},
        }
        Some(message)
    }

    /// Waits until the server asks for `request` and gives it `answer`.
    fn answer(
        &mut self,
        token: String,
        request: yinz_types::update_client::ClientRequest,
        answer: Result<yinz_types::update_client::ClientReply, String>,
    ) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.asked.is_none() {
            assert!(
                self.receive(deadline).is_some(),
                "client {} was never asked for {request:?}",
                self.id
            );
        }
        assert_eq!(self.asked.take(), Some(request));
        self.peer
            .sender
            .send_client_msg(ClientToServerMsg::UpdateReply(
                yinz_types::update_client::Reply {
                    token,
                    result: answer,
                },
            ))
            .unwrap();
    }

    /// Confirms, once the server asks, that this terminal resumed `source_client` of the update.
    fn acknowledge_resume(
        &mut self,
        (operation, source_client): (String, yinz_types::internal_ids::ClientId),
    ) {
        self.answer(
            operation.clone(),
            yinz_types::update_client::ClientRequest::Ready {
                operation: operation.clone(),
                source_client,
            },
            Ok(yinz_types::update_client::ClientReply::Resumed {
                operation: operation.clone(),
                source_client,
            }),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        let resumed = Some((operation.clone(), source_client));
        loop {
            let inventory: Inventory = serde_json::from_value(
                self.peer
                    .request(&operation, UpdateCommand::Inventory)
                    .unwrap(),
            )
            .unwrap();
            if inventory
                .clients
                .iter()
                .any(|client| client.id == self.id && client.resumed == resumed)
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the server never recorded the resumed client: {inventory:?}"
            );
        }
    }

    /// Forgets everything the server has drawn so far, including what is still on its way here.
    fn forget_drawn(&mut self, server: &mut Peer) {
        // The server sends this request from the loop that sends the frames, so it comes after
        // every frame that was drawn before.
        let token = uuid::Uuid::new_v4().to_string();
        let request = yinz_types::update_client::ClientRequest::Poll {
            token: token.clone(),
        };
        server
            .sender
            .send_client_msg(ClientToServerMsg::SessionUpdate(Request {
                token: token.clone(),
                operation: uuid::Uuid::new_v4().to_string(),
                command: UpdateCommand::Client {
                    client: self.id,
                    request: yinz_types::update_client::Request {
                        token: token.clone(),
                        request: request.clone(),
                    },
                },
            }))
            .unwrap();
        self.answer(token, request, Err("nothing was started".into()));
        self.drawn.clear();
    }

    /// Reads what the server draws until it includes `expected`.
    fn wait_until_drawn(&mut self, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.drawn.contains(expected) {
            assert!(
                self.receive(deadline).is_some(),
                "the server never drew {expected:?} on client {}; it drew {:?}",
                self.id,
                self.drawn
            );
        }
    }

    fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            let (key, raw_bytes) = match character {
                '\n' => ("Enter".to_owned(), vec![b'\r']),
                character => (character.to_string(), character.to_string().into_bytes()),
            };
            self.peer
                .sender
                .send_client_msg(ClientToServerMsg::Key {
                    key: key.parse().unwrap(),
                    raw_bytes,
                    is_kitty_keyboard_protocol: false,
                })
                .unwrap();
        }
    }

    fn act(&mut self, action: yinz_types::input::actions::Action) {
        self.peer
            .sender
            .send_client_msg(ClientToServerMsg::Action {
                action,
                terminal_id: None,
                client_id: Some(self.id),
                is_cli_client: false,
            })
            .unwrap();
    }

    fn go_to_tab(&mut self, number: u32) {
        self.act(yinz_types::input::actions::Action::GoToTab {
            index: yinz_types::internal_ids::TabNumber::new(number),
        });
    }
}

/// Where the session has `client`: its tab, pane and input mode.
type Place = (
    Option<yinz_types::internal_ids::TabId>,
    Option<yinz_types::pane_id::PaneId>,
    yinz_types::data::InputMode,
);

/// Asks a settled session. Settling it here would pause it, and a paused session drops what its
/// clients do.
fn place_of(peer: &mut Peer, client: yinz_types::internal_ids::ClientId) -> Option<Place> {
    let operation = uuid::Uuid::new_v4().to_string();
    let inventory: SessionMigrationInventory = serde_json::from_value(
        peer.request(&operation, UpdateCommand::PrepareMigration)
            .unwrap(),
    )
    .unwrap();
    inventory
        .clients
        .into_iter()
        .find(|focus| focus.client_id == client)
        .map(|focus| (focus.tab_id, focus.pane_id, focus.mode_info.mode))
}

fn wait_for_place(peer: &mut Peer, client: yinz_types::internal_ids::ClientId, expected: &Place) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let place = place_of(peer, client);
        if place.as_ref() == Some(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "client {client} should be at {expected:?} and is at {place:?}"
        );
    }
}

/// Gives the session its terminals back, as an update that failed before its handoff does.
fn restore_terminals(source: &mut Peer, operation: &str, snapshot: PathBuf) -> SessionMigrationMap {
    let mapping = source
        .request(operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap_or_else(|error| panic!("the session could not take its terminals back: {error}"));
    source
        .request(operation, UpdateCommand::FinishMigration)
        .unwrap();
    serde_json::from_value(mapping).unwrap()
}

/// Gives the session's terminals and then its name to a replacement server. Returns the
/// connection to it, its private socket and the snapshot of the terminals.
fn publish_replacement(
    session: &Session,
    source: &mut Peer,
    operation: &str,
) -> (Peer, PathBuf, PathBuf) {
    let inventory: Inventory =
        serde_json::from_value(source.request(operation, UpdateCommand::Inventory).unwrap())
            .unwrap();
    let snapshot = release(session, source, operation);
    let (mut destination, private) = target(session, &inventory, operation);
    destination
        .request(
            operation,
            UpdateCommand::RestoreClients {
                clients: inventory.clients.clone(),
            },
        )
        .unwrap();
    destination
        .request(
            operation,
            UpdateCommand::AdoptMigration {
                snapshot: snapshot.clone(),
            },
        )
        .unwrap();
    for (peer, name) in [(source, "retired-update"), (&mut destination, NAME)] {
        peer.request(
            operation,
            UpdateCommand::RenameSession { name: name.into() },
        )
        .unwrap();
    }
    (destination, private, snapshot)
}

/// Moves the session to a replacement server. Returns the replacement's connection and process.
fn hand_over(session: &Session, source: &mut Peer, operation: &str) -> (Peer, u32) {
    let (mut destination, ..) = publish_replacement(session, source, operation);
    destination
        .request(operation, UpdateCommand::FinishMigration)
        .unwrap();
    let server = server_pid(&mut destination, operation);
    (destination, server)
}

fn server_pid(peer: &mut Peer, operation: &str) -> u32 {
    peer.request(operation, UpdateCommand::Inventory).unwrap()["server_pid"]
        .as_u64()
        .unwrap()
        .try_into()
        .unwrap()
}

/// A pane's supervisor can die while no server owns it. The session keeps everything else: the
/// pane is shown as exited and the other terminals work as before.
#[cfg(target_os = "linux")]
#[test]
fn rollback_gives_up_only_the_terminal_whose_supervisor_died() {
    let (session, pids) = setup();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let snapshot = release(&session, &mut source, &operation);
    kill_supervisor_of(pids[1]);

    let mapping = restore_terminals(&mut source, &operation, snapshot);
    assert_alive(&pids[..1]);
    let survivor = mapping.panes[0].1;
    session.success(&[
        "--session",
        NAME,
        "action",
        "write-chars",
        "--pane-id",
        &survivor.to_string(),
        "still-usable\n",
    ]);
    assert_terminal_output(&session, survivor, "still-usable");
    let panes = session.wait_for_pane_list("the lost terminal to be shown as exited", |panes| {
        panes.len() == 2 && panes.iter().filter(|pane| pane["exited"] == true).count() == 1
    });
    let lost = panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["exited"] == true)
        .unwrap();
    assert_ne!(
        lost["id"].as_u64(),
        match survivor {
            yinz_types::pane_id::PaneId::Terminal(id) => Some(id.get().into()),
            yinz_types::pane_id::PaneId::Plugin(_) => None,
        },
        "the terminal that still runs must not be the one shown as exited: {panes}"
    );
    // What it last showed is still there to read.
    let lost = yinz_types::pane_id::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
        lost["id"].as_u64().unwrap().try_into().unwrap(),
    ));
    assert_terminal_output(&session, lost, "MIGRATION-CONTENT");
}

/// Kills the supervisor process that runs `child`, and waits until it is gone.
#[cfg(target_os = "linux")]
fn kill_supervisor_of(child: i32) {
    let stat = fs::read_to_string(format!("/proc/{child}/stat")).unwrap();
    let parent = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(1)
        .unwrap();
    kill_server(parent.parse().unwrap());
}

#[cfg(target_os = "linux")]
fn kill_server(pid: u32) {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid.try_into().unwrap()),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    assert_server_exited(pid);
}

/// The replacement refuses the session, and so does the source while another supervisor cannot
/// be reached. The source's next attempt still gives up only the lost terminal.
#[cfg(target_os = "linux")]
#[test]
fn lost_terminal_is_given_up_only_by_its_source_and_after_a_failed_attempt() {
    give_up_after_a_failed_attempt(1);
}

#[cfg(target_os = "linux")]
#[test]
fn lost_terminal_stays_given_up_when_a_later_terminal_fails_the_attempt() {
    give_up_after_a_failed_attempt(0);
}

#[cfg(target_os = "linux")]
fn give_up_after_a_failed_attempt(lost: usize) {
    let (session, pids) = setup();
    let kept = 1 - lost;
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    let path = release(&session, &mut source, &operation);
    kill_supervisor_of(pids[lost]);
    let (mut destination, _socket) = target(&session, &inventory, &operation);
    destination
        .request(
            &operation,
            UpdateCommand::AdoptMigration {
                snapshot: path.clone(),
            },
        )
        .unwrap_err();
    destination
        .request(&operation, UpdateCommand::AbortMigration)
        .unwrap();

    let snapshot: yinz_types::session_migration::SessionMigrationSnapshot =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(snapshot.tabs.iter().all(|tab| tab
        .payload
        .tiled_panes
        .iter()
        .all(|pane| pane.held.is_none())));
    let panes: Vec<_> = snapshot
        .tabs
        .iter()
        .flat_map(|tab| &tab.payload.tiled_panes)
        .collect();
    assert_eq!(panes.len(), 2);
    let socket = &panes[kept].control_socket;
    let hidden = socket.with_extension("temporarily-unreachable");
    fs::rename(socket, &hidden).unwrap();
    let failed = source.request(
        &operation,
        UpdateCommand::AdoptMigration {
            snapshot: path.clone(),
        },
    );
    fs::rename(&hidden, socket).unwrap();
    failed.unwrap_err();
    assert_alive(&pids[kept..=kept]);

    restore_terminals(&mut source, &operation, path);
    assert_alive(&pids[kept..=kept]);
    let panes = session.wait_for_pane_list("the lost terminal to be shown as exited", |panes| {
        panes.len() == 2 && panes.iter().filter(|pane| pane["exited"] == true).count() == 1
    });
    let lost_id = panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["exited"] == true)
        .unwrap()["id"]
        .to_string();
    let screen = session.success(&[
        "--session",
        NAME,
        "action",
        "dump-screen",
        "--pane-id",
        &lost_id,
        "--full",
    ]);
    let screen = String::from_utf8_lossy(&screen.stdout).into_owned();
    assert_eq!(
        screen
            .replace('\n', " ")
            .matches("supervisor ended")
            .count(),
        1,
        "{screen}"
    );
}

/// A replacement that refuses a terminal has answered for it. If it dies before it is asked to give
/// the terminals back, nothing is in doubt.
#[cfg(target_os = "linux")]
#[test]
fn replacement_that_refused_a_terminal_and_died_leaves_no_doubt_about_it() {
    for lost in [0, 1] {
        let (session, pids) = setup();
        let operation = uuid::Uuid::new_v4().to_string();
        let mut source = Peer::connect(&session.socket());
        let inventory: Inventory = serde_json::from_value(
            source
                .request(&operation, UpdateCommand::Inventory)
                .unwrap(),
        )
        .unwrap();
        let path = release(&session, &mut source, &operation);
        kill_supervisor_of(pids[lost]);
        let (mut destination, _socket) = target(&session, &inventory, &operation);
        destination
            .request(
                &operation,
                UpdateCommand::AdoptMigration {
                    snapshot: path.clone(),
                },
            )
            .unwrap_err();
        let replacement = server_pid(&mut destination, &operation);
        kill_server(replacement);
        let snapshot: yinz_types::session_migration::SessionMigrationSnapshot =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(
            snapshot
                .ownership
                .iter()
                .all(|(_, owner)| *owner
                    == yinz_types::session_migration::MigrationOwnership::Released),
            "{:?}",
            snapshot.ownership
        );
        restore_terminals(&mut source, &operation, path);
        assert_alive(&pids[1 - lost..=1 - lost]);
    }
}

/// The clients stay attached while an update moves the terminals away and back. The session must
/// go on drawing for them and taking their input, at the place they had.
#[test]
fn rollback_returns_attached_clients_to_their_tab_and_mode() {
    let (session, pids) = setup();
    let mut source = Peer::connect(&session.socket());
    let tabs = source
        .prepare_migration(&uuid::Uuid::new_v4().to_string())
        .tabs;
    let mut terminal = Terminal::attach(&session, None);
    terminal.go_to_tab(2);
    terminal.act(yinz_types::input::actions::Action::SwitchToMode {
        input_mode: yinz_types::data::InputMode::Locked,
    });
    let place = (
        Some(tabs[1].tab_id),
        Some(tabs[1].panes[0]),
        yinz_types::data::InputMode::Locked,
    );
    wait_for_place(&mut source, terminal.id, &place);

    let operation = uuid::Uuid::new_v4().to_string();
    let snapshot = release(&session, &mut source, &operation);
    terminal.forget_drawn(&mut source);
    let mapping = restore_terminals(&mut source, &operation, snapshot);
    assert_alive(&pids);
    let restored = |id| {
        mapping
            .panes
            .iter()
            .find(|(from, _)| *from == id)
            .unwrap()
            .1
    };
    assert_eq!(
        place_of(&mut source, terminal.id),
        Some((place.0, place.1.map(restored), place.2)),
        "the attached client lost its place"
    );
    // The session draws for it again without being asked to.
    terminal.wait_until_drawn("MIGRATION-CONTENT");
    terminal.type_text("typed-after-rollback\n");
    assert_terminal_output(&session, restored(tabs[1].panes[0]), "typed-after-rollback");
    terminal.wait_until_drawn("rollback");
}

/// A client reports a new size once. A report that arrives while the session has no terminals must
/// not be lost, or the session is drawn at the old size until the next one.
#[test]
fn rollback_fits_the_session_to_a_client_resized_meanwhile() {
    let (session, _) = setup();
    let mut source = Peer::connect(&session.socket());
    let mut terminal = Terminal::attach(&session, None);
    let wait_for_size = |columns, rows| {
        wait_for_rectangles(
            &session,
            0,
            &format!("the pane to fill a terminal of {columns} by {rows}"),
            |panes| panes == [(0, 0, columns, rows)],
        )
    };
    wait_for_size(80, 24);

    let operation = uuid::Uuid::new_v4().to_string();
    let snapshot = release(&session, &mut source, &operation);
    terminal
        .peer
        .sender
        .send_client_msg(ClientToServerMsg::TerminalResize {
            new_size: yinz_types::pane_size::Size {
                rows: 40,
                cols: 120,
            },
        })
        .unwrap();
    terminal.identity();
    restore_terminals(&mut source, &operation, snapshot);
    wait_for_size(120, 40);
}

/// An update restores where its clients were once. A remote client that loses its link later
/// reconnects with the same identity, and returns to where the session is now.
#[test]
fn reconnecting_after_a_resumed_update_keeps_the_current_tab_and_mode() {
    let (session, _) = setup();
    let mut source = Peer::connect(&session.socket());
    let tabs = source
        .prepare_migration(&uuid::Uuid::new_v4().to_string())
        .tabs;
    let mut original = Terminal::attach(&session, None);
    original.act(yinz_types::input::actions::Action::SwitchToMode {
        input_mode: yinz_types::data::InputMode::Locked,
    });
    let captured = (
        Some(tabs[0].tab_id),
        Some(tabs[0].panes[0]),
        yinz_types::data::InputMode::Locked,
    );
    wait_for_place(&mut source, original.id, &captured);
    let operation = uuid::Uuid::new_v4().to_string();
    let (coordinator, _) = hand_over(&session, &mut source, &operation);
    // The update leaves the session once it is done. A client that arrives would otherwise be
    // placed beside it.
    drop(coordinator);
    let mut destination = Peer::connect(&session.socket());
    let identity = (operation.clone(), original.id);
    drop(original);

    // The first attachment gets back everything the update captured.
    let mut resumed = Terminal::attach(&session, Some(identity.clone()));
    resumed.acknowledge_resume(identity.clone());
    wait_for_place(&mut destination, resumed.id, &captured);
    resumed.act(yinz_types::input::actions::Action::SwitchToMode {
        input_mode: yinz_types::data::InputMode::Normal,
    });
    resumed.go_to_tab(2);
    let current = (
        Some(tabs[1].tab_id),
        Some(tabs[1].panes[0]),
        yinz_types::data::InputMode::Normal,
    );
    wait_for_place(&mut destination, resumed.id, &current);
    drop(resumed);

    let reconnected = Terminal::attach(&session, Some(identity));
    assert_eq!(
        place_of(&mut destination, reconnected.id),
        Some(current),
        "reconnecting undid what the client did since the update"
    );
}

/// Updates a session, ends its new server and returns the sessions then offered for recovery.
#[cfg(target_os = "linux")]
fn offered_after_update(interrupt: bool) -> Vec<String> {
    let (session, _) = setup();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let retired = server_pid(&mut source, &operation);
    let (destination, server) = hand_over(&session, &mut source, &operation);
    source
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(retired);
    let offered = offered_once_ended(&session, server, interrupt);
    drop(destination);
    offered
}

/// Ends the server that owns the session and returns the sessions then offered for recovery.
#[cfg(target_os = "linux")]
fn offered_once_ended(session: &Session, server: u32, interrupt: bool) -> Vec<String> {
    session.success(&["--session", NAME, "action", "save-session"]);
    if interrupt {
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(server as i32),
            nix::sys::signal::Signal::SIGKILL,
        )
        .unwrap();
    } else {
        session.success(&["kill-session", NAME]);
    }
    assert_server_exited(server);
    session
        .recovery_request(None)
        .into_iter()
        .map(|candidate| candidate.name)
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn updated_session_is_offered_for_recovery_after_an_interruption() {
    assert_eq!(offered_after_update(true), [NAME]);
}

#[cfg(target_os = "linux")]
#[test]
fn updated_session_that_was_ended_is_not_offered_for_recovery() {
    assert_eq!(offered_after_update(false), Vec::<String>::new());
}

/// An update can fail after its replacement has taken the session's name and before the handoff
/// is recorded. The replacement must give the name back, or no rollback can end.
#[cfg(target_os = "linux")]
#[test]
fn replacement_that_took_the_session_name_gives_it_back_to_its_source() {
    let (session, pids) = setup();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let server = server_pid(&mut source, &operation);
    let (mut destination, private, snapshot) =
        publish_replacement(&session, &mut source, &operation);
    let replacement = server_pid(&mut destination, &operation);

    // As the rollback of an update does.
    let private = private.file_name().unwrap().to_str().unwrap();
    destination
        .request(
            &operation,
            UpdateCommand::RenameSession {
                name: private.into(),
            },
        )
        .unwrap_or_else(|error| panic!("the replacement kept the session's name: {error}"));
    destination
        .request(&operation, UpdateCommand::AbortMigration)
        .unwrap();
    let mapping: SessionMigrationMap = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::AdoptMigration { snapshot })
            .unwrap(),
    )
    .unwrap();
    source
        .request(
            &operation,
            UpdateCommand::RenameSession { name: NAME.into() },
        )
        .unwrap();
    source
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    destination
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(replacement);

    assert_alive(&pids);
    let pane = mapping.panes[0].1;
    session.success(&[
        "--session",
        NAME,
        "action",
        "write-chars",
        "--pane-id",
        &pane.to_string(),
        "usable-after-rollback\n",
    ]);
    assert_terminal_output(&session, pane, "usable-after-rollback");
    // The replacement ended on purpose, which says nothing about the session it gave back.
    assert_eq!(offered_once_ended(&session, server, true), [NAME]);
}

/// Hands the session's terminals and its name to a replacement that then crashes. Returns the
/// snapshot as the rollback of an update leaves it once it knows that the process is gone.
#[cfg(target_os = "linux")]
fn crash_with_the_name(session: &Session, source: &mut Peer, operation: &str) -> PathBuf {
    use yinz_types::session_migration::{
        MigrationOwnership, MigrationPhase, SessionMigrationSnapshot,
    };
    let (mut destination, _, path) = publish_replacement(session, source, operation);
    kill_server(server_pid(&mut destination, operation));
    let mut snapshot: SessionMigrationSnapshot =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    snapshot.phase = MigrationPhase::Released;
    snapshot.mapping = Default::default();
    for (_, owner) in &mut snapshot.ownership {
        *owner = MigrationOwnership::Released;
    }
    yinz_bus::migration::save_snapshot(&path, &snapshot).unwrap();
    path
}

#[cfg(target_os = "linux")]
fn take_name_back(source: &mut Peer, operation: &str) -> Result<serde_json::Value, String> {
    source.request(
        operation,
        UpdateCommand::RenameSession { name: NAME.into() },
    )
}

/// A replacement that crashed cannot give the session's name back, and what it saved under that
/// name must not keep the source from taking it.
#[cfg(target_os = "linux")]
#[test]
fn source_takes_its_name_back_from_a_replacement_that_died_with_it() {
    let (session, pids) = setup();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let server = server_pid(&mut source, &operation);
    let snapshot = crash_with_the_name(&session, &mut source, &operation);
    assert!(session.folder().exists());

    source
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    take_name_back(&mut source, &operation)
        .unwrap_or_else(|error| panic!("the source could not take its name back: {error}"));
    source
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    assert_alive(&pids);
    assert_eq!(offered_once_ended(&session, server, true), [NAME]);
}

/// While a failed update waits for its recovery, the user can start another session under the
/// name. What that one saved can be resurrected, so only the user may delete it.
#[cfg(target_os = "linux")]
#[test]
fn source_does_not_take_its_name_from_a_session_started_since() {
    let (session, pids) = setup();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let snapshot = crash_with_the_name(&session, &mut source, &operation);
    session.success(&["attach", "--create-background", NAME]);
    kill_server(server_pid(
        &mut Peer::connect(&session.socket()),
        &operation,
    ));

    source
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    let error = take_name_back(&mut source, &operation).unwrap_err();
    assert!(error.contains("resurrectable session"), "{error}");
    assert!(session.folder().exists());

    session.success(&["delete-session", NAME]);
    take_name_back(&mut source, &operation).unwrap();
    source
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    assert_alive(&pids);
}
