use super::*;
use interprocess::local_socket::traits::Listener;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcRecv, ServerToClientMsg};
use yinz_types::session_migration::{
    MigrationOwnership, MigrationPhase, MigrationPreparation, PreparationWork,
    SessionMigrationInventory, SessionMigrationMap, SessionMigrationSnapshot,
    SESSION_MIGRATION_FORMAT,
};
use yinz_types::{internal_ids::TerminalId, pane_id::PaneId};

pub(super) struct Server {
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
    commands: yinz_test_support::Watched<Vec<Command>>,
    fail_recheck: Arc<AtomicBool>,
    pub(super) killed: yinz_test_support::Watched<bool>,
}

/// How the session answers the read-only check and each request to pause for the transfer.
#[derive(Clone, Copy)]
pub(super) struct Terminals {
    preflight: fn() -> Result<SessionMigrationInventory, String>,
    /// Given how many times the session was asked, including this one. `None` withholds the
    /// reply.
    prepare: fn(usize) -> Option<MigrationPreparation>,
    /// The plugins it names while it waits for some. Older servers name none.
    loading_plugins: &'static [&'static str],
    /// What a replacement server does when it is given the session to run.
    start: fn(),
    /// Whether the server takes the terminals it is offered.
    adopt: fn(&Path) -> Result<SessionMigrationMap, String>,
    /// Whether the connection breaks instead of carrying the answer to an adoption.
    drops_adoption: bool,
    /// What the server does when it is told to give the terminals back, and once it has.
    abort: fn(),
    gave_back: fn(),
    /// What the server does when it is told to take another name.
    rename: fn(),
}

/// Clients that are still attached but no longer read their connection, like one on a machine that
/// sleeps. The server answers for them once it gives up.
type Silent = Arc<std::sync::Mutex<Vec<ClientId>>>;
const CLIENT_TIMED_OUT: &str =
    "client update request timed out; inspect its journal before retrying";

fn unfinished_work() -> MigrationPreparation {
    MigrationPreparation::Waiting(vec![
        PreparationWork::PaneTransfer,
        PreparationWork::HostReply,
    ])
}

/// Work in the session never finishes, so neither request can succeed.
pub(super) const UNSETTLED: Terminals = Terminals {
    preflight: || Err("a pane transfer is already active".into()),
    prepare: |_| Some(unfinished_work()),
    loading_plugins: &[],
    start: || panic!("an attached session was started again"),
    adopt: |_| panic!("terminals were offered before any were released"),
    drops_adoption: false,
    abort: || {},
    gave_back: || {},
    rename: || {},
};

/// Such a session, which could nevertheless be updated once that work is done.
pub(super) const UPDATABLE: Terminals = Terminals {
    preflight: || Ok(transferable()),
    ..UNSETTLED
};

fn transferable() -> SessionMigrationInventory {
    SessionMigrationInventory {
        format: SESSION_MIGRATION_FORMAT,
        session_name: "session".into(),
        instance_id: "source".into(),
        tabs: vec![],
        clients: vec![],
        remote_hosts: vec![],
        global_last_active_tab: yinz_types::internal_ids::TabId::new(0),
        tab_group_preferences: vec![],
        paneless_plugins: vec![],
        display_size: None,
    }
}

impl Server {
    pub(super) fn new(socket: PathBuf, inventory: Inventory, terminals: Terminals) -> Self {
        Self::with_clients(
            socket,
            move || inventory.clone(),
            terminals,
            Silent::default(),
            |_, request| panic!("unexpected client request: {request:?}"),
        )
    }

    fn with_clients(
        socket: PathBuf,
        inventory: impl Fn() -> Inventory + Send + Sync + 'static,
        terminals: Terminals,
        silent: Silent,
        client_reply: impl Fn(ClientId, ClientRequest) -> Result<ClientReply, String>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let commands = yinz_test_support::Watched::new(Vec::new());
        let received = commands.clone();
        let fail_recheck = Arc::new(AtomicBool::new(false));
        let unavailable = fail_recheck.clone();
        let killed = yinz_test_support::Watched::new(false);
        let ended = killed.clone();
        let started = Arc::new(AtomicBool::new(false));
        let name = Arc::new(std::sync::Mutex::new(None));
        let renamed = name.clone();
        let detached = Arc::new(std::sync::Mutex::new(Vec::new()));
        let gone = detached.clone();
        let inventory = move || {
            let mut current = inventory();
            if let Some(name) = &*name.lock().unwrap() {
                current.session = String::clone(name);
            }
            let gone = gone.lock().unwrap();
            current.clients.retain(|client| !gone.contains(&client.id));
            current
        };
        let worker = std::thread::spawn(move || {
            std::thread::scope(|scope| loop {
                let stream = listener.accept().unwrap();
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                let inventory = &inventory;
                let received = &received;
                let unavailable = &unavailable;
                let client_reply = &client_reply;
                let terminals = &terminals;
                let silent = &silent;
                let detached = &detached;
                let ended = &ended;
                let started = &started;
                let renamed = &renamed;
                scope.spawn(move || {
                    let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(stream);
                    receiver
                        .set_recv_timeout(Some(yinz_test_support::default_timeout()))
                        .unwrap();
                    let mut sender = receiver.get_sender::<ServerToClientMsg>().unwrap();
                    let mut preparations = 0;
                    let mut pending: Option<(ClientId, String)> = None;
                    let mut failed = false;
                    loop {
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
                                        update_protocol:
                                            yinz_types::session_update::PROTOCOL_VERSION,
                                        server_version: String::new(),
                                        server_host: String::new(),
                                    })
                                    .unwrap();
                            },
                            IpcRecv::Msg(ClientToServerMsg::SessionUpdate(request), _) => {
                                received.lock().push(request.command.clone());
                                let mut loading_plugins = vec![];
                                let gives_back = matches!(request.command, Command::AbortMigration);
                                let result = match request.command {
                                    Command::PrepareMigration => (terminals.preflight)()
                                        .map(|ready| serde_json::to_value(ready).unwrap()),
                                    Command::PrepareUpdate => {
                                        preparations += 1;
                                        let Some(progress) = (terminals.prepare)(preparations)
                                        else {
                                            continue;
                                        };
                                        loading_plugins = terminals
                                            .loading_plugins
                                            .iter()
                                            .map(|plugin| plugin.to_string())
                                            .collect();
                                        Ok(serde_json::to_value(progress).unwrap())
                                    },
                                    Command::Identity => {
                                        let inventory = inventory();
                                        let mut identity =
                                            serde_json::to_value(server_identity(&inventory))
                                                .unwrap();
                                        identity["initialized"] =
                                            started.load(Ordering::Acquire).into();
                                        identity["update_operation"] =
                                            inventory.assets.update_target.into();
                                        Ok(identity)
                                    },
                                    Command::ReleaseMigration { snapshot, .. } => {
                                        journal::atomic_json(
                                            &snapshot,
                                            &SessionMigrationSnapshot {
                                                terminals: vec![],
                                                format: SESSION_MIGRATION_FORMAT,
                                                operation: request.operation.clone(),
                                                inventory: transferable(),
                                                phase: MigrationPhase::Released,
                                                tabs: vec![],
                                                mapping: Default::default(),
                                                errors: vec![],
                                                ownership: vec![(
                                                    PaneId::Terminal(TerminalId::new(1)),
                                                    MigrationOwnership::Released,
                                                )],
                                            },
                                        )
                                        .unwrap();
                                        Ok(serde_json::json!({
                                            "agent_reports": false,
                                            "inventory": transferable(),
                                        }))
                                    },
                                    Command::AdoptMigration { snapshot } => {
                                        let adopted = (terminals.adopt)(&snapshot);
                                        if terminals.drops_adoption {
                                            break;
                                        }
                                        adopted
                                            .map(|mapping| serde_json::to_value(mapping).unwrap())
                                    },
                                    Command::AbortMigration => {
                                        (terminals.abort)();
                                        Ok(serde_json::Value::Null)
                                    },
                                    Command::RenameSession { name } => {
                                        (terminals.rename)();
                                        *renamed.lock().unwrap() = Some(name);
                                        Ok(serde_json::Value::Null)
                                    },
                                    Command::Inventory
                                        if failed && unavailable.load(Ordering::Acquire) =>
                                    {
                                        Err("inventory unavailable".into())
                                    },
                                    Command::Inventory => {
                                        Ok(serde_json::to_value(inventory()).unwrap())
                                    },
                                    Command::Client { client, request } => {
                                        let attached =
                                            inventory().clients.iter().any(|c| c.id == client);
                                        match request.request {
                                            _ if attached
                                                && silent.lock().unwrap().contains(&client) =>
                                            {
                                                Err(CLIENT_TIMED_OUT.into())
                                            },
                                            ClientRequest::Poll { .. } if !attached => {
                                                Err(yinz_types::update_client::DISCONNECTED_CLIENT
                                                    .into())
                                            },
                                            // A liveness probe polls a token this client never saw.
                                            ClientRequest::Poll { ref token }
                                                if !pending.as_ref().is_some_and(
                                                    |(id, job)| *id == client && job == token,
                                                ) =>
                                            {
                                                Err("unknown update request token".into())
                                            },
                                            message => client_reply(client, message).map(|reply| {
                                                if matches!(reply, ClientReply::Pending) {
                                                    pending = Some((client, request.token));
                                                }
                                                serde_json::to_value(reply).unwrap()
                                            }),
                                        }
                                    },
                                    Command::DisconnectUpdateClient { client } => {
                                        if inventory().clients.iter().any(|c| c.id == client) {
                                            detached.lock().unwrap().push(client);
                                            Ok(serde_json::Value::Null)
                                        } else {
                                            Err("update participant has disconnected".into())
                                        }
                                    },
                                    Command::Notify { .. }
                                    | Command::RestoreClients { .. }
                                    | Command::FinishMigration => Ok(serde_json::Value::Null),
                                    command => panic!(
                                        "unexpected preparation/recovery command: {command:?}"
                                    ),
                                };
                                failed = result.is_err();
                                sender
                                    .send_server_msg(ServerToClientMsg::SessionUpdateReply(
                                        yinz_types::session_update::Reply {
                                            token: request.token,
                                            operation: request.operation,
                                            result,
                                            loading_plugins,
                                        },
                                    ))
                                    .unwrap();
                                if gives_back {
                                    (terminals.gave_back)();
                                }
                            },
                            IpcRecv::Msg(ClientToServerMsg::FirstClientConnected { .. }, _) => {
                                (terminals.start)();
                                started.store(true, Ordering::Release);
                            },
                            IpcRecv::Msg(ClientToServerMsg::KillSession, _) => {
                                *ended.lock() = true;
                                break;
                            },
                            IpcRecv::Msg(ClientToServerMsg::ClientExited, _) | IpcRecv::Eof => {
                                break
                            },
                            _ => panic!("unexpected coordinator message or transport failure"),
                        }
                    }
                });
            })
        });
        Self {
            socket,
            stop,
            worker: Some(worker),
            commands,
            fail_recheck,
            killed,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = yinz_ipc::consts::ipc_connect(&self.socket);
        self.worker.take().unwrap().join().unwrap();
    }
}

pub(super) fn source_inventory(executable: PathBuf) -> Inventory {
    Inventory {
        session: "session".into(),
        server_pid: std::process::id(),
        server_instance: "source".into(),
        executable,
        running_version: "1.0.0".into(),
        running_binary_sha256: None,
        assets: Default::default(),
        configuration: serde_json::json!(""),
        themes: None,
        clients: vec![],
    }
}

#[test]
fn stalled_update_preparation_reports_pending_work_and_runs_failure_cleanup() {
    // Withhold a later reply to check that RPC time also counts against the preparation deadline.
    let stalled = Terminals {
        prepare: |asked| (asked == 1).then(unfinished_work),
        ..UNSETTLED
    };
    let loading = Terminals {
        prepare: |_| {
            Some(MigrationPreparation::Waiting(vec![
                PreparationWork::Layout,
                PreparationWork::PluginLoad,
            ]))
        },
        ..UNSETTLED
    };
    let named = Terminals {
        loading_plugins: &["plugin_7 (git://issues)", "plugin_9 (yinz:link)"],
        ..loading
    };
    let unfinished = "pane transfers, terminal host replies";
    for (terminals, waiting_for) in [
        (UNSETTLED, unfinished),
        (stalled, unfinished),
        (loading, "layout application, plugin loading"),
        (
            named,
            "layout application, plugin loading of plugin_7 (git://issues), plugin_9 (yinz:link)",
        ),
    ] {
        let root = yinz_test_support::SyncedFixture::new().unwrap();
        let socket = root.path().join("session");
        let mut store =
            Store::open(&socket, root.path(), &uuid::Uuid::new_v4().to_string()).unwrap();
        let inventory = source_inventory(root.path().join("yinz"));
        let server = Server::new(socket.clone(), inventory.clone(), terminals);
        let mut source = Connection::connect(&socket).unwrap();
        let old_timeout = PREPARATION_TIMEOUT.replace(Duration::from_secs(1));
        let started = Instant::now();
        let result = execute_release(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &mut store,
            &mut source,
            inventory,
            update::Release {
                channel: ReleaseChannel::Stable,
                tag_name: "2.0.0".into(),
                assets: vec![],
                source: None,
            },
        );
        PREPARATION_TIMEOUT.set(old_timeout);
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("preparation timed out"), "{error}");
        assert!(
            error.contains(&format!("waiting for {waiting_for}: ")),
            "{error}"
        );
        assert!(started.elapsed() < yinz_test_support::default_timeout());
        assert_eq!(store.journal.phase, Phase::Failed);
        assert!(store.journal.source_restored);
        assert!(store
            .journal
            .errors
            .iter()
            .any(|error| error.contains("preparation timed out")));
        let commands = server.commands.lock();
        assert!(commands.iter().any(|command| matches!(command, Command::Notify { text } if text.contains(&format!("waiting for {waiting_for}…")))));
        assert!(commands
            .iter()
            .any(|command| matches!(command, Command::AbortMigration)));
        assert!(!commands
            .iter()
            .any(|command| matches!(command, Command::ReleaseMigration { .. })));
    }
}

/// The rows of the toast that the session shows for `text`.
fn toast(text: &str) -> String {
    use yinz_panes::ui::notification::{notification_lines, notification_width};
    let rows = notification_lines(text, notification_width(text, 200).unwrap());
    // Drop where rows break: a directory is wider than a row and is cut anywhere.
    rows.concat().replace(' ', "")
}

/// Names of loading plugins must not push out of the toast what else the update waits for, why it
/// stopped or where to look next. The names are as the screen shortens them.
#[test]
fn named_plugins_leave_room_in_the_update_toasts() {
    let one = &["plugin_7 (github.com/acme/issues)"][..];
    let three = &[
        "plugin_7 (…hub.com/acme/issues)",
        "plugin_8 (…ub.com/acme/reviews)",
        "plugin_9 (…ub.com/acme/deploys)",
    ][..];
    let many = &[
        "plugin_17 (…acme/issues)",
        "plugin_18 (…cme/reviews)",
        "plugin_19 (…cme/deploys)",
        "plugin_20 (…cme/metrics)",
        "plugin_21 (….com/a/notes)",
        "12 more",
    ][..];
    let directory =
        Path::new("/home/somebody/.local/share/yinz/updates/0b7e5f0a-3a52-4a44-9d1e-5b1f0c9c2f11");
    let shown = |toast: &str, text: &str| toast.contains(&text.replace(' ', ""));
    for plugins in [one, three, many] {
        let plugins: Vec<_> = plugins.iter().map(|plugin| plugin.to_string()).collect();
        let pending = describe_pending(
            &[
                PreparationWork::PluginLoad,
                PreparationWork::TerminalPlacement,
            ],
            &plugins,
        );
        let waiting = toast(&waiting_notice(&pending));
        assert!(
            shown(&waiting, "terminal startup and placement"),
            "{waiting}"
        );
        for plugin in &plugins {
            assert!(shown(&waiting, plugin), "{plugin}: {waiting}");
        }

        let timed_out = anyhow!("preparation deadline reached").context(format!(
            "session update preparation timed out while waiting for {pending}"
        ));
        let refused = anyhow!(
            "{}: {}",
            yinz_types::session_migration::PLUGINS_STILL_LOADING,
            plugins.join(", ")
        );
        for (error, reason) in [
            (
                timed_out,
                "timed out while waiting for terminal startup and placement",
            ),
            (refused, "retry after that finishes"),
        ] {
            let stopped = toast(&stopped_notice(&error, directory));
            assert!(shown(&stopped, "Yinz update stopped"), "{stopped}");
            assert!(shown(&stopped, directory.to_str().unwrap()), "{stopped}");
            assert!(shown(&stopped, reason), "{stopped}");
            let first = plugins[0].split(' ').next().unwrap();
            assert!(shown(&stopped, first), "{stopped}");
        }
    }
}

/// Paths under `root`, so staging probes no session of the account running the tests.
pub(super) fn isolated_paths(root: &Path) -> yinz_runtime::RuntimePaths {
    yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root)).unwrap()
}

/// An installation the update can stage without a download: its release is already prepared.
pub(super) struct StagedInstallation {
    pub(super) executable: PathBuf,
    pub(super) data_dir: PathBuf,
    release: update::Release,
}

impl StagedInstallation {
    pub(super) fn new(root: &Path, operation: &str) -> Self {
        Self::with_binary(root, operation, |binary| {
            std::fs::write(binary, b"new binary").unwrap()
        })
    }

    /// `write_binary` creates the staged release's executable.
    fn with_binary(root: &Path, operation: &str, write_binary: impl FnOnce(&Path)) -> Self {
        use sha2::{Digest, Sha256};
        let source = root.join("release");
        std::fs::create_dir_all(source.join("plugins/builtins")).unwrap();
        write_binary(&source.join("yinz"));
        std::fs::write(source.join("plugins/builtins/main.scm"), b"new plugin").unwrap();
        let executable = root.join("yinz");
        yinz_test_support::write_warm_script(&executable, "#!/bin/sh\necho 'yinz 1.0.0'\n");
        let executable = executable.canonicalize().unwrap();
        let data_dir = root.join("installed");
        std::fs::create_dir_all(data_dir.join("plugins/builtins")).unwrap();
        drop(
            update::transaction::Transaction::prepare(&source, &executable, &data_dir, operation)
                .unwrap(),
        );
        let release = update::Release {
            channel: ReleaseChannel::Stable,
            tag_name: "2.0.0".into(),
            assets: vec![],
            source: None,
        };
        let receipts = data_dir
            .join("updates")
            .join(operation)
            .join("participants");
        std::fs::create_dir_all(&receipts).unwrap();
        let key = update::hex(&Sha256::digest(executable.as_os_str().as_encoded_bytes()));
        std::fs::write(
            receipts.join(format!("{key}.json")),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();
        Self {
            executable,
            data_dir,
            release,
        }
    }

    pub(super) fn inventory(&self) -> Inventory {
        let mut inventory = source_inventory(self.executable.clone());
        inventory.assets.data_dir = Some(self.data_dir.clone());
        inventory
    }

    pub(super) fn status(&self, operation: &str) -> Option<update::transaction::Status> {
        update::transaction::Transaction::lookup(&self.executable, &self.data_dir, operation)
            .unwrap()
            .map(|transaction| transaction.status())
    }
}

fn update_client(id: ClientId) -> yinz_types::session_update::Client {
    yinz_types::session_update::Client {
        native_update: false,
        native_remote: false,
        id,
        supports_update: true,
        supports_source_update: false,
        resumed: None,
        configuration: String::new(),
        themes: None,
        mode: Default::default(),
    }
}

/// Runs an update whose session never settles for the transfer, with one separately installed
/// client attached and another joining while the first is staged. Returns what the session was
/// asked, in order.
fn stage_two_clients(terminals: Terminals) -> Vec<Command> {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let operation = uuid::Uuid::new_v4().to_string();
    let installation = StagedInstallation::new(root.path(), &operation);
    let mut store = Store::open(&socket, root.path(), &operation).unwrap();
    let mut inventory = installation.inventory();
    inventory.clients.push(update_client(ClientId::new(1)));
    let late = Arc::new(AtomicBool::new(false));
    let joined = late.clone();
    let attached = inventory.clone();
    let server = Server::with_clients(
        socket.clone(),
        move || {
            let mut current = attached.clone();
            if joined.load(Ordering::Acquire) {
                current.clients.push(update_client(ClientId::new(2)));
            }
            current
        },
        terminals,
        Silent::default(),
        move |client, request| {
            let ClientRequest::Participant(request) = request else {
                panic!("unexpected client request: {request:?}");
            };
            Ok(ClientReply::Participant(match request {
                ParticipantRequest::Inventory => serde_json::to_value(Installation {
                    host: format!("host-{client}"),
                    executable: "/client/yinz".into(),
                    data_dir: "/client/data".into(),
                    running_version: "1.0.0".into(),
                    installed_version: "1.0.0".into(),
                    target: "target".into(),
                    capabilities: capabilities(),
                })
                .unwrap(),
                ParticipantRequest::Prepare { .. } => {
                    late.store(true, Ordering::Release);
                    serde_json::json!("prepared")
                },
                ParticipantRequest::Rollback { .. } => serde_json::json!("rolled_back"),
                request => panic!("unexpected participant request: {request:?}"),
            }))
        },
    );
    let mut source = Connection::connect(&socket).unwrap();
    let old_timeout = PREPARATION_TIMEOUT.replace(Duration::from_secs(1));
    let error = execute_release(
        &isolated_paths(root.path()),
        &mut store,
        &mut source,
        inventory,
        installation.release.clone(),
    )
    .unwrap_err();
    PREPARATION_TIMEOUT.set(old_timeout);
    assert!(
        format!("{error:#}").contains("preparation timed out"),
        "{error:#}"
    );
    assert_eq!(store.journal.phase, Phase::Failed);
    server.commands.lock().clone()
}

fn is_prepare(command: &Command, id: u32) -> bool {
    matches!(command, Command::Client { client, request: Request {
        request: ClientRequest::Participant(ParticipantRequest::Prepare { .. }), ..
    } } if *client == ClientId::new(id))
}

#[test]
fn session_is_paused_only_after_every_participant_is_staged() {
    let commands = stage_two_clients(Terminals {
        preflight: || Ok(transferable()),
        ..UNSETTLED
    });
    let paused = commands
        .iter()
        .position(|command| matches!(command, Command::PrepareUpdate))
        .expect("the session is prepared for the transfer");
    for client in [1, 2] {
        let staged = commands
            .iter()
            .position(|command| is_prepare(command, client))
            .expect("the client is staged");
        assert!(
            staged < paused,
            "client {client} was staged with the session paused: {commands:?}"
        );
    }
}

#[test]
fn session_that_must_settle_first_is_reopened_before_staging() {
    let commands = stage_two_clients(Terminals {
        // Watchers and open overlays refuse the read-only check, and preparation removes them.
        preflight: || Err("disconnect read-only watchers and retry the session update".into()),
        prepare: |asked| {
            Some(match asked {
                2 => MigrationPreparation::Ready(transferable()),
                _ => unfinished_work(),
            })
        },
        ..UNSETTLED
    });
    let mut paused = false;
    let mut staged = 0;
    for command in &commands {
        match command {
            Command::PrepareUpdate => paused = true,
            Command::AbortMigration => paused = false,
            command if is_prepare(command, 1) || is_prepare(command, 2) => {
                assert!(!paused, "staged with the session paused: {commands:?}");
                staged += 1;
            },
            _ => {},
        }
    }
    assert_eq!(staged, 2, "{commands:?}");
}

#[test]
fn failed_staging_leaves_the_name_of_a_session_renamed_meanwhile() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let mut store = Store::open(&socket, root.path(), &uuid::Uuid::new_v4().to_string()).unwrap();
    let mut inventory = source_inventory(root.path().join("yinz"));
    store.journal.source = Some(inventory.clone());
    store.phase(Phase::Prepare).unwrap();
    inventory.session = "renamed".into();
    let server = Server::new(socket.clone(), inventory, UNSETTLED);
    let mut source = Connection::connect(&socket).unwrap();
    // The source refuses to be renamed by an update that never took its terminals.
    recover(&isolated_paths(root.path()), &mut store, &mut source, None).unwrap();
    assert_eq!(store.journal.phase, Phase::Failed);
    assert!(store.journal.source_restored);
    assert!(!server
        .commands
        .lock()
        .iter()
        .any(|command| matches!(command, Command::RenameSession { .. })));
}

/// Input stays available while an update is staged, so the session can be quit meanwhile. That
/// must not leave the installation claimed by an update nobody can finish.
#[test]
fn quitting_a_session_while_its_update_is_staged_releases_the_installation() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let operation = uuid::Uuid::new_v4().to_string();
    let staged = StagedInstallation::new(root.path(), &operation);
    let mut store = Store::open(&socket, root.path(), &operation).unwrap();
    let mut source = staged.inventory();
    let mut exited = Process::new("/usr/bin/true").spawn().unwrap();
    source.server_pid = exited.id();
    assert!(exited.wait().unwrap().success());
    store.journal.source = Some(source);
    let installation = Installation {
        host: "host".into(),
        executable: staged.executable.clone(),
        data_dir: staged.data_dir.clone(),
        running_version: "1.0.0".into(),
        installed_version: "1.0.0".into(),
        target: "target".into(),
        capabilities: capabilities(),
    };
    store.journal.participants = vec![
        Participant {
            installation: installation.clone(),
            route: Route::Server,
            state: ParticipantState::Prepared,
        },
        // Its connection went through the session, so nothing can reach it any more.
        Participant {
            installation: Installation {
                host: "client-host".into(),
                ..installation
            },
            route: Route::Client(ClientId::new(1)),
            state: ParticipantState::Preparing,
        },
    ];
    store.phase(Phase::Prepare).unwrap();
    assert_eq!(
        staged.status(&operation),
        Some(update::transaction::Status::Prepared)
    );
    let journal = run_store(&isolated_paths(root.path()), store).unwrap();
    assert_eq!(journal.phase, Phase::Failed);
    assert_ne!(
        staged.status(&operation),
        Some(update::transaction::Status::Prepared)
    );
    assert!(
        journal
            .errors
            .iter()
            .any(|error| error.contains("/yinz on client-host")),
        "{:?}",
        journal.errors
    );
    let reason = journal.failed_update_reason().unwrap();
    assert!(reason.contains("session exited"), "{reason}");
}

/// Quitting is possible from the first check on, before any installation is known.
#[test]
fn quitting_a_session_before_any_installation_is_known_ends_its_update() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let mut store = Store::open(&socket, root.path(), &uuid::Uuid::new_v4().to_string()).unwrap();
    let mut source = source_inventory(root.path().join("yinz"));
    let mut exited = Process::new("/usr/bin/true").spawn().unwrap();
    source.server_pid = exited.id();
    assert!(exited.wait().unwrap().success());
    store.journal.source = Some(source);
    store.phase(Phase::Prepare).unwrap();
    let journal = run_store(&isolated_paths(root.path()), store).unwrap();
    assert_eq!(journal.phase, Phase::Failed);
    let reason = journal.failed_update_reason().unwrap();
    assert!(reason.contains("session exited"), "{reason}");
}

/// The journal learns a new name only when the session is paused. A rename before that, also
/// during a source build, must not hide the server, and no other server may stand in for it.
#[test]
fn renamed_source_is_found_by_its_process_before_the_journal_knows_its_name() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let mut store = Store::open(
        &root.path().join("started"),
        root.path(),
        &uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    let source = source_inventory(root.path().join("yinz"));
    let mut other = source.clone();
    other.server_instance = "another server".into();
    store.journal.source = Some(source.clone());
    let _started = Server::new(root.path().join("started"), other.clone(), UNSETTLED);
    let _other = Server::new(root.path().join("other"), other, UNSETTLED);
    for phase in [Phase::Discover, Phase::Prepare] {
        store.phase(phase).unwrap();
        assert!(locate_server(&store, false).unwrap().is_none());
    }
    let _renamed = Server::new(root.path().join("renamed"), source.clone(), UNSETTLED);
    for phase in [Phase::Discover, Phase::Prepare] {
        store.phase(phase).unwrap();
        let mut found = locate_server(&store, false).unwrap().unwrap();
        assert_eq!(
            query_identity(&mut found, &store.journal.operation).unwrap(),
            server_identity(&source)
        );
    }
}

const CLIENT_BUSY: &str = "Participant for operation 1 is busy. Wait for preparation to finish.";

/// Clients of one separate installation that attach and detach while it is staged.
struct Separate {
    /// How many of the clients, numbered from 1, have attached and how many have left.
    attached: Arc<std::sync::atomic::AtomicU32>,
    left: Arc<std::sync::atomic::AtomicU32>,
    silent: Silent,
}

impl Separate {
    fn new() -> Self {
        Self {
            attached: Arc::new(1.into()),
            left: Arc::new(0.into()),
            silent: Silent::default(),
        }
    }

    fn inventory(&self, base: Inventory) -> impl Fn() -> Inventory + Send + Sync + 'static {
        let (attached, left) = (self.attached.clone(), self.left.clone());
        move || {
            let mut current = base.clone();
            let present = left.load(Ordering::Acquire) + 1..=attached.load(Ordering::Acquire);
            current
                .clients
                .extend(present.map(|id| update_client(ClientId::new(id))));
            current
        }
    }

    fn installation() -> Installation {
        Installation {
            host: "client-host".into(),
            executable: "/client/yinz".into(),
            data_dir: "/client/data".into(),
            running_version: "1.0.0".into(),
            installed_version: "1.0.0".into(),
            target: "target".into(),
            capabilities: capabilities(),
        }
    }
}

/// Runs an update of a session that cannot be paused, so it stops right after staging. Returns
/// its journal and what the session was asked.
fn stage_separate(
    separate: &Separate,
    prepare: impl Fn(ClientId) -> Result<ClientReply, String> + Send + Sync + 'static,
    earlier: impl FnOnce(&Path),
) -> (Journal, Vec<Command>) {
    stage_with(separate, |current| current, prepare, earlier)
}

/// As [`stage_separate`], for a session that reports `listed` of its inventory.
fn stage_with(
    separate: &Separate,
    listed: impl Fn(Inventory) -> Inventory + Send + Sync + 'static,
    prepare: impl Fn(ClientId) -> Result<ClientReply, String> + Send + Sync + 'static,
    earlier: impl FnOnce(&Path),
) -> (Journal, Vec<Command>) {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    earlier(root.path());
    let socket = root.path().join("session");
    let operation = uuid::Uuid::new_v4().to_string();
    let installation = StagedInstallation::new(root.path(), &operation);
    let mut store = Store::open(&socket, root.path(), &operation).unwrap();
    let current = separate.inventory(installation.inventory());
    let inventory = current();
    let (attached, left) = (separate.attached.clone(), separate.left.clone());
    let server = Server::with_clients(
        socket.clone(),
        move || listed(current()),
        Terminals {
            preflight: || Ok(transferable()),
            ..UNSETTLED
        },
        separate.silent.clone(),
        move |client, request| {
            let present = |id: u32| {
                id > left.load(Ordering::Acquire) && id <= attached.load(Ordering::Acquire)
            };
            let ClientRequest::Participant(request) = request else {
                panic!("unexpected client request: {request:?}");
            };
            if !present(client.get()) {
                return Err(yinz_types::update_client::DISCONNECTED_CLIENT.into());
            }
            match request {
                ParticipantRequest::Inventory => Ok(ClientReply::Participant(
                    serde_json::to_value(Separate::installation()).unwrap(),
                )),
                ParticipantRequest::Prepare { .. } => prepare(client),
                ParticipantRequest::Commit { .. } => {
                    Ok(ClientReply::Participant(serde_json::json!("committed")))
                },
                ParticipantRequest::Rollback { .. } => {
                    Ok(ClientReply::Participant(serde_json::json!("rolled_back")))
                },
                request => panic!("unexpected participant request: {request:?}"),
            }
        },
    );
    let mut source = Connection::connect(&socket).unwrap();
    let old_timeout = PREPARATION_TIMEOUT.replace(Duration::from_secs(1));
    let error = execute_release(
        &isolated_paths(root.path()),
        &mut store,
        &mut source,
        inventory,
        installation.release.clone(),
    )
    .unwrap_err();
    PREPARATION_TIMEOUT.set(old_timeout);
    assert!(
        format!("{error:#}").contains("preparation timed out"),
        "staging did not finish: {error:#}"
    );
    let commands = server.commands.lock().clone();
    (store.journal.clone(), commands)
}

/// The operations rolled back through clients, with the client that was asked.
fn client_rollbacks(commands: &[Command]) -> Vec<(ClientId, String)> {
    commands
        .iter()
        .filter_map(|command| match command {
            Command::Client {
                client,
                request:
                    Request {
                        request:
                            ClientRequest::Participant(ParticipantRequest::Rollback {
                                operation, ..
                            }),
                        ..
                    },
            } => Some((*client, operation.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn client_that_detaches_while_it_is_staged_is_left_out_of_the_update() {
    let separate = Separate::new();
    let left = separate.left.clone();
    let (journal, _) = stage_separate(
        &separate,
        move |_| {
            left.store(1, Ordering::Release);
            Err(yinz_types::update_client::DISCONNECTED_CLIENT.into())
        },
        |_| {},
    );
    // The update went on to pause the session, and nothing was left for recovery to do.
    assert_eq!(journal.phase, Phase::Failed);
    assert_eq!(journal.disconnected_clients, [ClientId::new(1)]);
    assert_eq!(journal.left_behind.len(), 1);
    assert_eq!(journal.left_behind[0].state, ParticipantState::Preparing);
}

#[test]
fn unsupported_client_that_leaves_before_it_is_disconnected_does_not_fail_staging() {
    let separate = Separate::new();
    separate.attached.store(0, Ordering::Release);
    let seen = AtomicBool::new(false);
    let (journal, commands) = stage_with(
        &separate,
        move |mut current| {
            // It is listed once, and has left when the update acts on that.
            if !seen.swap(true, Ordering::AcqRel) {
                current.clients.push(yinz_types::session_update::Client {
                    supports_update: false,
                    ..update_client(ClientId::new(9))
                });
            }
            current
        },
        |client| panic!("client {client} has nothing to stage"),
        |_| {},
    );
    assert!(commands.iter().any(|command| matches!(
        command,
        Command::DisconnectUpdateClient { client } if *client == ClientId::new(9)
    )));
    assert_eq!(journal.phase, Phase::Failed);
    assert_eq!(journal.disconnected_clients, [ClientId::new(9)]);
}

#[test]
fn client_that_detaches_after_it_is_staged_does_not_keep_a_failed_update_open() {
    let separate = Separate::new();
    let left = separate.left.clone();
    let (journal, _) = stage_separate(
        &separate,
        move |_| {
            // The reply still arrives, and nobody asks this client again before the rollback.
            left.store(1, Ordering::Release);
            Ok(ClientReply::Participant(serde_json::json!("prepared")))
        },
        |_| {},
    );
    assert_eq!(journal.phase, Phase::Failed);
    assert_eq!(journal.left_behind.len(), 1);
    assert_eq!(journal.left_behind[0].state, ParticipantState::Prepared);
}

/// The server still lists a client whose machine sleeps or whose link is dead. It is found out
/// before the session is paused, and it is never taken for one that may have published.
#[test]
fn client_that_falls_silent_after_it_is_staged_is_detached_before_the_session_is_paused() {
    let separate = Separate::new();
    let silent = separate.silent.clone();
    let (journal, commands) = stage_separate(
        &separate,
        move |client| {
            // The reply still arrives, and it is the last one.
            silent.lock().unwrap().push(client);
            Ok(ClientReply::Participant(serde_json::json!("prepared")))
        },
        |_| {},
    );
    assert_eq!(journal.phase, Phase::Failed);
    assert_eq!(journal.disconnected_clients, [ClientId::new(1)]);
    assert_eq!(journal.left_behind.len(), 1);
    assert_eq!(journal.left_behind[0].state, ParticipantState::Prepared);
    let paused = commands
        .iter()
        .position(|command| matches!(command, Command::PrepareUpdate))
        .expect("the update went on to pause the session");
    assert!(
        !commands[paused..]
            .iter()
            .any(|command| matches!(command, Command::Client { .. })),
        "the paused session waited for a silent client: {commands:?}"
    );
}

#[test]
fn client_that_falls_silent_while_it_is_staged_is_left_out_of_the_update() {
    let separate = Separate::new();
    let silent = separate.silent.clone();
    let (journal, _) = stage_separate(
        &separate,
        move |client| {
            silent.lock().unwrap().push(client);
            Err(CLIENT_TIMED_OUT.into())
        },
        |_| {},
    );
    assert_eq!(journal.phase, Phase::Failed);
    assert_eq!(journal.disconnected_clients, [ClientId::new(1)]);
    assert_eq!(journal.left_behind.len(), 1);
    // Its helper can still finish what it was asked, so the next update there has to look.
    assert_eq!(journal.left_behind[0].state, ParticipantState::Preparing);
}

#[test]
fn client_that_is_silent_from_the_start_does_not_fail_staging() {
    let separate = Separate::new();
    separate.silent.lock().unwrap().push(ClientId::new(1));
    let (journal, _) = stage_separate(
        &separate,
        |client| panic!("client {client} cannot be staged"),
        |_| {},
    );
    assert_eq!(journal.phase, Phase::Failed);
    assert_eq!(journal.disconnected_clients, [ClientId::new(1)]);
    assert!(journal.left_behind.is_empty(), "{:?}", journal.left_behind);
}

/// The build waits for nobody who is away or leaves, and has to know the platforms of all others.
#[test]
fn client_that_is_lost_before_a_source_build_does_not_fail_it() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let mut store = Store::open(&socket, root.path(), &uuid::Uuid::new_v4().to_string()).unwrap();
    let executable = root.path().join("yinz");
    yinz_test_support::write_warm_script(&executable, "echo 'yinz 1.0.0'");
    let mut inventory = source_inventory(executable);
    for id in [1, 2] {
        let mut client = update_client(ClientId::new(id));
        client.supports_source_update = true;
        inventory.clients.push(client);
    }
    let current = inventory.clone();
    let left = Arc::new(AtomicBool::new(false));
    let leaving = left.clone();
    let server = Server::with_clients(
        socket.clone(),
        move || {
            let mut current = current.clone();
            if left.load(Ordering::Acquire) {
                current
                    .clients
                    .retain(|client| client.id != ClientId::new(2));
            }
            current
        },
        // The step after the clients. It stops the update before the build.
        UNSETTLED,
        Arc::new(std::sync::Mutex::new(vec![ClientId::new(1)])),
        move |client, request| {
            assert_eq!(client, ClientId::new(2));
            if !matches!(request, ClientRequest::Poll { .. }) {
                leaving.store(true, Ordering::Release);
            }
            Err("the client is leaving".into())
        },
    );
    let mut source = Connection::connect(&socket).unwrap();
    let error = build_source_release(
        &isolated_paths(root.path()),
        &mut store,
        &mut source,
        &inventory,
    )
    .err()
    .unwrap();
    assert_eq!(error.to_string(), "a pane transfer is already active");
    assert!(server.commands.lock().iter().any(|command| matches!(
        command,
        Command::DisconnectUpdateClient { client } if *client == ClientId::new(1)
    )));
}

/// A client that answers with an error is there. Its update has to fail, not go on without it.
#[test]
fn client_that_reports_a_failure_is_not_taken_for_a_silent_one() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let mut store = Store::open(&socket, root.path(), &uuid::Uuid::new_v4().to_string()).unwrap();
    let mut inventory = source_inventory(root.path().join("yinz"));
    inventory.clients.push(update_client(ClientId::new(1)));
    store.journal.participants = vec![Participant {
        installation: Separate::installation(),
        route: Route::Client(ClientId::new(1)),
        state: ParticipantState::Prepared,
    }];
    let server = Server::with_clients(
        socket.clone(),
        move || inventory.clone(),
        UNSETTLED,
        Silent::default(),
        |_, _| Err("no space left on device".into()),
    );
    let mut source = Connection::connect(&socket).unwrap();
    let error =
        publish_participants(&isolated_paths(root.path()), &mut store, &mut source).unwrap_err();
    assert_eq!(error.to_string(), "no space left on device");
    assert!(!server
        .commands
        .lock()
        .iter()
        .any(|command| matches!(command, Command::DisconnectUpdateClient { .. })));
    // It may have published before it failed, so only its rollback can settle that.
    assert_eq!(
        store.journal.participants[0].state,
        ParticipantState::Publishing
    );
}

/// Everything here runs with the session paused, whichever client owns or shares what is
/// published.
#[test]
fn silent_client_is_not_asked_to_publish() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let mut store = Store::open(&socket, root.path(), &uuid::Uuid::new_v4().to_string()).unwrap();
    let mut inventory = source_inventory(root.path().join("yinz"));
    // Clients 1 and 2 share an installation, and so do 3 and 4. Client 5 has its own.
    let hosts = ["first", "first", "second", "second", "third"];
    for (id, host) in (1..).zip(hosts) {
        inventory.clients.push(update_client(ClientId::new(id)));
        store.journal.participants.push(Participant {
            installation: Installation {
                host: host.into(),
                ..Separate::installation()
            },
            route: Route::Client(ClientId::new(id)),
            state: ParticipantState::Prepared,
        });
    }
    let silent = Silent::default();
    let lost = [1, 4, 5].map(ClientId::new);
    silent.lock().unwrap().extend(lost);
    let server = Server::with_clients(
        socket.clone(),
        move || inventory.clone(),
        UNSETTLED,
        silent,
        |_, request| match request {
            ClientRequest::Participant(ParticipantRequest::Publish { .. }) => {
                Ok(ClientReply::Participant(serde_json::json!("published")))
            },
            request => panic!("unexpected client request: {request:?}"),
        },
    );
    let mut source = Connection::connect(&socket).unwrap();
    publish_participants(&isolated_paths(root.path()), &mut store, &mut source).unwrap();
    let asked: Vec<_> = server
        .commands
        .lock()
        .iter()
        .filter_map(|command| match command {
            Command::Client { client, request } => matches!(
                request.request,
                ClientRequest::Participant(ParticipantRequest::Publish { .. })
            )
            .then_some(*client),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [2, 3].map(ClientId::new));
    let journal = &store.journal;
    assert_eq!(
        journal
            .participants
            .iter()
            .map(|participant| participant.state)
            .collect::<Vec<_>>(),
        [ParticipantState::Published; 2]
    );
    let mut disconnected = journal.disconnected_clients.clone();
    disconnected.sort();
    assert_eq!(disconnected, lost);
    // The others published what clients 1 and 4 share with them.
    assert_eq!(journal.left_behind.len(), 1);
    assert_eq!(journal.left_behind[0].installation.host, "third");
    assert_eq!(journal.left_behind[0].state, ParticipantState::Prepared);
}

/// A failed transfer rolls its installations back before it gives the terminals back.
#[test]
fn rollback_does_not_wait_for_a_silent_client() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let mut store = Store::open(&socket, root.path(), &uuid::Uuid::new_v4().to_string()).unwrap();
    let mut inventory = source_inventory(root.path().join("yinz"));
    store.journal.source = Some(inventory.clone());
    for id in [1, 2] {
        inventory.clients.push(update_client(ClientId::new(id)));
    }
    store.journal.participants = vec![Participant {
        installation: Separate::installation(),
        route: Route::Client(ClientId::new(2)),
        state: ParticipantState::Publishing,
    }];
    store.phase(Phase::Transfer).unwrap();
    let silent = Silent::default();
    silent.lock().unwrap().push(ClientId::new(1));
    let server = Server::with_clients(
        socket.clone(),
        move || inventory.clone(),
        UNSETTLED,
        silent,
        |_, request| {
            Ok(ClientReply::Participant(match request {
                ClientRequest::Participant(ParticipantRequest::Inventory) => {
                    serde_json::to_value(Separate::installation()).unwrap()
                },
                ClientRequest::Participant(ParticipantRequest::Rollback { .. }) => {
                    serde_json::json!("rolled_back")
                },
                request => panic!("unexpected client request: {request:?}"),
            }))
        },
    );
    let mut source = Connection::connect(&socket).unwrap();
    recover(&isolated_paths(root.path()), &mut store, &mut source, None).unwrap();
    assert_eq!(store.journal.phase, Phase::Failed);
    let commands = server.commands.lock();
    assert!(
        !commands.iter().any(|command| matches!(
            command,
            Command::Client { client, request }
                if *client == ClientId::new(1)
                    && matches!(request.request, ClientRequest::Participant(_))
        )),
        "{commands:?}"
    );
    // Only the client can tell what it did, so it stays for a later recovery to ask.
    assert!(!commands
        .iter()
        .any(|command| matches!(command, Command::DisconnectUpdateClient { .. })));
}

#[test]
fn client_that_comes_back_waits_for_the_helper_of_its_last_connection() {
    let separate = Separate::new();
    let (attached, left) = (separate.attached.clone(), separate.left.clone());
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let (journal, commands) = stage_separate(
        &separate,
        move |client| {
            if client == ClientId::new(1) {
                left.store(1, Ordering::Release);
                attached.store(2, Ordering::Release);
                return Err(yinz_types::update_client::DISCONNECTED_CLIENT.into());
            }
            if asked.fetch_add(1, Ordering::AcqRel) == 0 {
                return Err(CLIENT_BUSY.into());
            }
            Ok(ClientReply::Participant(serde_json::json!("prepared")))
        },
        |_| {},
    );
    assert_eq!(journal.phase, Phase::Failed);
    // The client is staged and back, so the failed update rolls it back like any other.
    assert!(journal.left_behind.is_empty(), "{:?}", journal.left_behind);
    assert_eq!(
        client_rollbacks(&commands),
        [(ClientId::new(2), journal.operation.clone())]
    );
}

/// An older client's helper cannot discard what an update of another host staged. Only a
/// rollback of that same operation frees its installation.
#[test]
fn next_update_first_rolls_back_what_an_abandoned_one_left_with_a_client() {
    let abandoned = uuid::Uuid::new_v4().to_string();
    let earlier = |root: &Path| {
        let mut store = Store::open(&root.join("quit"), root, &abandoned).unwrap();
        let mut source = source_inventory(root.join("yinz"));
        let mut exited = Process::new("/usr/bin/true").spawn().unwrap();
        source.server_pid = exited.id();
        assert!(exited.wait().unwrap().success());
        store.journal.source = Some(source);
        store.journal.participants = vec![
            Participant {
                installation: Installation {
                    host: "host".into(),
                    ..Separate::installation()
                },
                route: Route::Server,
                state: ParticipantState::Inventoried,
            },
            Participant {
                installation: Separate::installation(),
                route: Route::Client(ClientId::new(7)),
                state: ParticipantState::Prepared,
            },
        ];
        store.phase(Phase::Prepare).unwrap();
        let journal = run_store(&isolated_paths(root), store).unwrap();
        assert_eq!(journal.phase, Phase::Failed);
    };
    let (journal, commands) = stage_separate(
        &Separate::new(),
        |_| Ok(ClientReply::Participant(serde_json::json!("prepared"))),
        earlier,
    );
    assert_eq!(
        client_rollbacks(&commands),
        [
            (ClientId::new(1), abandoned.clone()),
            (ClientId::new(1), journal.operation.clone())
        ]
    );
    let first_rollback = commands
        .iter()
        .position(|command| !client_rollbacks(std::slice::from_ref(command)).is_empty());
    let staged = commands.iter().position(|command| is_prepare(command, 1));
    assert!(first_rollback < staged, "{commands:?}");
}

#[test]
fn restored_update_reports_prepare_phase_write_failure() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(&socket, root.path(), &operation).unwrap();
    let inventory = source_inventory(root.path().join("yinz"));
    store.journal.source = Some(inventory.clone());
    store.save().unwrap();

    // Make only the phase-entry write fail. The coordinator can then persist
    // the returned diagnostic with its in-memory phase before a recovery retry.
    let moved = root.path().join("moved-journal");
    std::fs::rename(&store.directory, &moved).unwrap();
    let release = update::Release {
        channel: ReleaseChannel::Stable,
        tag_name: "2.0.0".into(),
        assets: vec![],
        source: None,
    };
    let error = store.begin_preparation(&release).unwrap_err();
    std::fs::rename(moved, &store.directory).unwrap();
    let cause = format!("{error:#}");
    assert!(cause.contains("stage update journal"), "{cause}");
    assert_eq!(store.journal.phase, Phase::Prepare);
    store.journal.errors.push(cause.clone());
    store.save().unwrap();
    drop(store);

    let _server = Server::new(socket.clone(), inventory, UNSETTLED);
    let paths = yinz_runtime::RuntimePaths::from_process().unwrap();
    let store = Store::open_active(&socket, root.path()).unwrap();
    run_store(&paths, store).unwrap();
    let restored = Store::open_active(&socket, root.path()).unwrap().journal;
    assert_eq!(restored.phase, Phase::Failed);
    assert!(restored.source_restored);
    assert_eq!(restored.failed_update_reason(), Some(cause.as_str()));
}

/// An installation that another, unfinished update has already prepared, as when a remote
/// session's update publishes a client host's installation before that host's own session
/// starts updating.
struct ForeignInstallation {
    _directory: yinz_test_support::SyncedFixture,
    executable: PathBuf,
    data_dir: PathBuf,
}

impl ForeignInstallation {
    const OWNER: &str = "06f0f3ef-e66c-4b97-a1c1-6c00f74edb45";

    fn new() -> Self {
        let directory = yinz_test_support::SyncedFixture::new().unwrap();
        let release = directory.path().join("release");
        std::fs::create_dir_all(release.join("plugins/builtins")).unwrap();
        std::fs::write(release.join("yinz"), b"foreign binary").unwrap();
        std::fs::write(release.join("plugins/builtins/main.scm"), b"foreign plugin").unwrap();
        let executable = directory.path().join("yinz");
        std::fs::write(&executable, b"installed binary").unwrap();
        let data_dir = directory.path().join("data");
        std::fs::create_dir_all(data_dir.join("plugins/builtins")).unwrap();
        std::fs::write(
            data_dir.join("plugins/builtins/main.scm"),
            b"installed plugin",
        )
        .unwrap();
        let mut foreign = update::transaction::Transaction::prepare(
            &release,
            &executable,
            &data_dir,
            Self::OWNER,
        )
        .unwrap();
        foreign.publish().unwrap();
        Self {
            _directory: directory,
            executable: executable.canonicalize().unwrap(),
            data_dir,
        }
    }

    fn assert_untouched(&self) {
        assert_eq!(std::fs::read(&self.executable).unwrap(), b"foreign binary");
        assert_eq!(
            std::fs::read(self.data_dir.join("plugins/builtins/main.scm")).unwrap(),
            b"foreign plugin"
        );
        let foreign =
            update::transaction::Transaction::lookup(&self.executable, &self.data_dir, Self::OWNER)
                .unwrap()
                .expect("the other update still owns its installation");
        assert_eq!(foreign.status(), update::transaction::Status::Published);
    }
}

/// Recovers a session update whose single installation another update owns, starting from the
/// journal a failed preparation leaves behind with its participant in `state`.
fn recover_installation_owned_by_another_update(state: ParticipantState) -> (Store, Result<()>) {
    let installation = ForeignInstallation::new();
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let operation = uuid::Uuid::new_v4().to_string();
    // This is how the participant's preparation fails.
    let release = root.path().join("release");
    std::fs::create_dir_all(release.join("plugins/builtins")).unwrap();
    std::fs::write(release.join("yinz"), b"new binary").unwrap();
    let error = update::transaction::Transaction::prepare(
        &release,
        &installation.executable,
        &installation.data_dir,
        &operation,
    )
    .err()
    .expect("another unfinished update owns the installation");
    assert!(
        format!("{error:#}").contains(&format!(
            "installation belongs to unfinished update {}",
            ForeignInstallation::OWNER
        )),
        "{error:#}"
    );
    let mut store = Store::open(&socket, root.path(), &operation).unwrap();
    let inventory = source_inventory(installation.executable.clone());
    store.journal.source = Some(inventory.clone());
    store.journal.participants.push(Participant {
        installation: Installation {
            host: "host".into(),
            executable: installation.executable.clone(),
            data_dir: installation.data_dir.clone(),
            running_version: "1.0.0".into(),
            installed_version: "1.0.0".into(),
            target: "target".into(),
            capabilities: crate::live_update::capabilities(),
        },
        route: Route::Server,
        state,
    });
    store
        .journal
        .errors
        .push(format!("Preparation failed: {error:#}"));
    store.phase(Phase::Prepare).unwrap();
    let server = Server::new(socket.clone(), inventory, UNSETTLED);
    let mut source = Connection::connect(&socket).unwrap();
    let result = recover(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &mut store,
        &mut source,
        None,
    );
    installation.assert_untouched();
    if result.is_ok() {
        assert!(server
            .commands
            .lock()
            .iter()
            .any(|command| matches!(command, Command::AbortMigration)));
    }
    (store, result)
}

#[test]
fn failed_preparation_recovery_leaves_another_updates_installation_and_reopens_the_source() {
    let (store, result) = recover_installation_owned_by_another_update(ParticipantState::Preparing);
    result.unwrap();
    assert_eq!(store.journal.phase, Phase::Failed);
    assert!(store.journal.source_restored);
    assert_eq!(
        store.journal.participants[0].state,
        ParticipantState::RolledBack
    );
}

#[test]
fn confirmed_preparation_recovery_still_refuses_another_updates_installation() {
    // Only an unconfirmed preparation may conclude it staged nothing here.
    let (store, result) = recover_installation_owned_by_another_update(ParticipantState::Prepared);
    let error = format!("{:#}", result.unwrap_err());
    assert!(
        error.contains(&format!(
            "installation journal belongs to operation {}",
            ForeignInstallation::OWNER
        )),
        "{error}"
    );
    assert_eq!(store.journal.phase, Phase::RecoveryRequired);
    assert!(!store.journal.source_restored);
    assert_eq!(
        store.journal.participants[0].state,
        ParticipantState::Prepared
    );
}

#[test]
fn recovery_commit_reports_installation_failure_in_returned_and_latest_error() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(&socket, root.path(), &operation).unwrap();
    let mut replacement = source_inventory(root.path().join("server"));
    let mut source = replacement.clone();
    let mut exited = Process::new("/usr/bin/true").spawn().unwrap();
    source.server_pid = exited.id();
    assert!(exited.wait().unwrap().success());
    let client = ClientId::new(2);
    replacement.assets.update_target = Some(operation.clone());
    replacement
        .clients
        .push(yinz_types::session_update::Client {
            native_update: false,
            native_remote: false,
            id: client,
            supports_update: true,
            supports_source_update: false,
            resumed: None,
            configuration: String::new(),
            themes: None,
            mode: Default::default(),
        });
    let installation = Installation {
        host: "client\thost".into(),
        executable: "/client/yinz".into(),
        data_dir: "/client/data".into(),
        running_version: "1.0.0".into(),
        installed_version: "2.0.0".into(),
        target: "target".into(),
        capabilities: capabilities(),
    };
    store.journal.source = Some(source);
    store.journal.replacement_identity = Some(server_identity(&replacement));
    store.journal.handoff_committed = true;
    store.journal.release = Some(serde_json::json!({"tag_name":"v2.0.0", "assets":[]}));
    store.journal.participants.push(Participant {
        installation: installation.clone(),
        route: Route::Client(ClientId::new(1)),
        state: ParticipantState::Published,
    });
    store.phase(Phase::Commit).unwrap();
    let _server = Server::with_clients(
        socket.clone(),
        move || replacement.clone(),
        UNSETTLED,
        Silent::default(),
        move |id, request| {
            assert_eq!(id, client);
            assert!(matches!(
                request,
                ClientRequest::Participant(ParticipantRequest::Inventory)
            ));
            Ok(ClientReply::Participant(
                serde_json::to_value(&installation).unwrap(),
            ))
        },
    );
    let paths = yinz_runtime::RuntimePaths::from_process().unwrap();
    let failure = run_store(&paths, store).unwrap_err();
    let displayed = crate::format_update_error(&failure);
    assert!(
        displayed.contains(r"/client/yinz on client\thost"),
        "{displayed:?}"
    );
    assert!(!displayed.contains('\t'), "{displayed:?}");
    let error = format!("{failure:#}");
    for expected in [
        "replacement session is active",
        "/client/yinz on client\thost",
        "/client/data",
        "client 2",
        "still runs an older release",
        "backup is retained",
    ] {
        assert!(error.contains(expected), "{error}");
    }
    let active = yinz_runtime::session_update::read_active(root.path(), &socket)
        .unwrap()
        .unwrap();
    assert_eq!(active["phase"], "RecoveryRequired");
    assert_eq!(active["participants"][0]["state"], "published");
    assert_eq!(active["errors"].as_array().unwrap().last().unwrap(), &error);
}

/// Each scenario is a separate test. One takes about 16 journal syncs, and all of them in one
/// test exceeded the 60-second kill while other fixtures synced executables to the same disk.
mod session_rollback_feedback {
    use super::*;

    #[derive(Clone, Copy)]
    enum ClientState {
        Absent,
        OtherInstallation,
        DisconnectedDuringInventory(&'static str),
        DisconnectedDuringRollback(&'static str),
        TimedOutDuringInventory { departed: bool },
        InventoryBusy,
        RollbackBusy,
        RollbackBusyWithDepartedPeer,
    }
    use ClientState::*;
    const INVENTORY_BUSY: &str = "another client update request is still running";
    const ROLLBACK_BUSY: &str = "participant is busy. Wait for preparation to finish";
    const TIMEOUT: &str = "client update request timed out; inspect its journal before retrying";
    const PARTICIPANT_DISCONNECTED: &str = "update participant has disconnected";

    #[test]
    fn absent_client() {
        check(Absent);
    }

    #[test]
    fn other_installation() {
        check(OtherInstallation);
    }

    #[test]
    fn client_disconnected_during_inventory() {
        check(DisconnectedDuringInventory(
            yinz_types::update_client::DISCONNECTED_CLIENT,
        ));
    }

    #[test]
    fn participant_disconnected_during_inventory() {
        check(DisconnectedDuringInventory(PARTICIPANT_DISCONNECTED));
    }

    #[test]
    fn client_disconnected_during_rollback() {
        check(DisconnectedDuringRollback(
            yinz_types::update_client::DISCONNECTED_CLIENT,
        ));
    }

    #[test]
    fn participant_disconnected_during_rollback() {
        check(DisconnectedDuringRollback(PARTICIPANT_DISCONNECTED));
    }

    #[test]
    fn departed_client_timed_out_during_inventory() {
        check(TimedOutDuringInventory { departed: true });
    }

    #[test]
    fn present_client_timed_out_during_inventory() {
        check(TimedOutDuringInventory { departed: false });
    }

    #[test]
    fn busy_during_inventory() {
        check(InventoryBusy);
    }

    #[test]
    fn busy_during_rollback() {
        check(RollbackBusy);
    }

    #[test]
    fn busy_during_rollback_with_departed_peer() {
        check(RollbackBusyWithDepartedPeer);
    }

    fn check(state: ClientState) {
        let root = yinz_test_support::SyncedFixture::new().unwrap();
        let socket = root.path().join("session");
        let op = uuid::Uuid::new_v4().to_string();
        let mut store = Store::open(&socket, root.path(), &op).unwrap();
        let mut source = source_inventory(root.path().join("server"));
        let mut installation = Installation {
            host: "client-host".into(),
            executable: "/client/yinz".into(),
            data_dir: "/client/data".into(),
            running_version: "1.0.0".into(),
            installed_version: "1.0.0".into(),
            target: "target".into(),
            capabilities: capabilities(),
        };
        store.journal.source = Some(source.clone());
        store.journal.participants.push(Participant {
            installation: installation.clone(),
            route: Route::Client(ClientId::new(1)),
            // It was asked to publish, so only its own rollback can settle it.
            state: ParticipantState::Publishing,
        });
        store.phase(Phase::RecoveryRequired).unwrap();

        let live_client = ClientId::new(2);
        if !matches!(state, Absent) {
            source.clients.push(yinz_types::session_update::Client {
                native_update: false,
                native_remote: false,
                id: live_client,
                supports_update: true,
                supports_source_update: false,
                resumed: None,
                configuration: String::new(),
                themes: None,
                mode: Default::default(),
            });
        }
        if matches!(state, OtherInstallation) {
            installation.host = "other-host".into();
        }
        let other_client = ClientId::new(3);
        if matches!(state, RollbackBusyWithDepartedPeer) {
            source.clients.push(yinz_types::session_update::Client {
                id: other_client,
                ..source.clients[0].clone()
            });
        }
        let departed = Arc::new(AtomicBool::new(false));
        let inventory = {
            let departed = departed.clone();
            move || {
                let mut current = source.clone();
                if departed.load(Ordering::Acquire) {
                    current.clients.retain(|c| c.id != live_client);
                }
                current
            }
        };
        let server = Server::with_clients(
            socket.clone(),
            inventory,
            UNSETTLED,
            Silent::default(),
            move |client, request| {
                if client == other_client {
                    assert!(matches!(
                        request,
                        ClientRequest::Participant(ParticipantRequest::Inventory)
                    ));
                    return Err(yinz_types::update_client::DISCONNECTED_CLIENT.into());
                }
                match request {
                    ClientRequest::Participant(ParticipantRequest::Inventory)
                        if matches!(state, InventoryBusy) =>
                    {
                        Err(INVENTORY_BUSY.into())
                    },
                    ClientRequest::Participant(ParticipantRequest::Inventory) => match state {
                        DisconnectedDuringInventory(reason) => Err(reason.into()),
                        TimedOutDuringInventory { departed: left } => {
                            departed.store(left, Ordering::Release);
                            Err(TIMEOUT.into())
                        },
                        _ => Ok(ClientReply::Participant(
                            serde_json::to_value(&installation).unwrap(),
                        )),
                    },
                    ClientRequest::Participant(ParticipantRequest::Rollback { .. }) => {
                        match state {
                            DisconnectedDuringRollback(reason) => Err(reason.into()),
                            RollbackBusy | RollbackBusyWithDepartedPeer => {
                                Err(ROLLBACK_BUSY.into())
                            },
                            _ => panic!("unexpected rollback"),
                        }
                    },
                    request => panic!("unexpected client request: {request:?}"),
                }
            },
        );
        let paths = yinz_runtime::RuntimePaths::from_process().unwrap();
        let error = format!("{:#}", run_store(&paths, store).unwrap_err());
        for command in server.commands.lock().iter() {
            if let Command::Client { client, request } = command
                && !(matches!(state, RollbackBusyWithDepartedPeer) && *client == other_client)
            {
                assert_eq!(*client, live_client, "destination for {request:?}");
            }
        }
        assert!(error.contains("/client/yinz"), "{error}");
        match state {
            InventoryBusy => {
                assert!(error.contains("could not identify"), "{error}");
                assert!(
                    error.contains(&format!("client {live_client}: {INVENTORY_BUSY}")),
                    "{error}"
                );
                assert!(
                    error.contains("wait for it to finish and retry recovery"),
                    "{error}"
                );
                assert!(!error.contains("no reachable client"), "{error}");
            },
            DisconnectedDuringInventory(reason) | DisconnectedDuringRollback(reason) => {
                assert!(
                    error.contains(&format!("client {live_client}: {reason}")),
                    "{error}"
                );
                assert!(
                    error.contains("Reconnect its client and retry recovery"),
                    "{error}"
                );
                assert!(!error.contains("wait for it to finish"), "{error}");
            },
            TimedOutDuringInventory { departed } => {
                assert!(error.contains(TIMEOUT), "{error}");
                assert_eq!(
                    error.contains("wait for it to finish"),
                    !departed,
                    "{error}"
                );
            },
            RollbackBusyWithDepartedPeer => {
                assert!(
                    error.contains(&format!("client {other_client}:")),
                    "{error}"
                );
                assert!(
                    error.contains(&format!("client {live_client}: {ROLLBACK_BUSY}")),
                    "{error}"
                );
            },
            RollbackBusy => assert!(error.contains(ROLLBACK_BUSY), "{error}"),
            Absent | OtherInstallation => assert!(error.contains("no reachable client"), "{error}"),
        }
        assert_eq!(
            error.to_lowercase().contains("reconnect"),
            matches!(
                state,
                Absent
                    | OtherInstallation
                    | TimedOutDuringInventory { departed: true }
                    | DisconnectedDuringInventory(_)
                    | DisconnectedDuringRollback(_)
            ),
            "{error}"
        );
        assert!(!error.contains("is disconnected"), "{error}");
        let active = yinz_runtime::session_update::read_active(root.path(), &socket)
            .unwrap()
            .unwrap();
        assert_eq!(active["phase"], "RecoveryRequired");
        assert_eq!(active["errors"].as_array().unwrap().last().unwrap(), &error);
        assert!(server
            .commands
            .lock()
            .iter()
            .any(|command| matches!(command, Command::Notify { text } if text.contains(&error))));
    }
}

#[test]
fn parked_update_inventory_confirms_departure_on_same_source() {
    use yinz_types::update_client::DISCONNECTED_CLIENT;
    for preflight in [true, false] {
        for case in [
            "departed",
            "live",
            "refused",
            "silent",
            "timeout reply",
            "changed",
            "invalid",
            "unsupported",
            "missing capability",
            "recheck failed",
        ] {
            if !preflight && matches!(case, "unsupported" | "missing capability") {
                continue;
            }
            let root = yinz_test_support::SyncedFixture::new().unwrap();
            let socket = root.path().join("session");
            let op = uuid::Uuid::new_v4().to_string();
            let mut store = Store::open(&socket, root.path(), &op).unwrap();
            let mut original = source_inventory(root.path().join("server"));
            let hidden = ClientId::new(1);
            let survivor = ClientId::new(2);
            for id in [hidden, survivor] {
                original.clients.push(yinz_types::session_update::Client {
                    native_update: true,
                    supports_source_update: case != "unsupported",
                    ..update_client(id)
                });
            }
            let polled = Arc::new(AtomicBool::new(false));
            let recheck = {
                let initial = original.clone();
                let polled = polled.clone();
                move || {
                    let mut current = initial.clone();
                    if polled.load(Ordering::Acquire) {
                        if matches!(case, "departed" | "changed") {
                            current.clients.remove(0);
                        }
                        if case == "changed" {
                            current.server_instance.push('2');
                        }
                    }
                    current
                }
            };
            let silent = Silent::default();
            let delivered = polled.clone();
            let server = Server::with_clients(
                socket.clone(),
                recheck,
                UNSETTLED,
                silent.clone(),
                move |id, request| {
                    if id == hidden {
                        if matches!(
                            request,
                            ClientRequest::Participant(ParticipantRequest::Inventory)
                        ) {
                            return Ok(ClientReply::Pending);
                        }
                        assert!(matches!(request, ClientRequest::Poll { .. }));
                        delivered.store(true, Ordering::Release);
                        match case {
                            "invalid" => {
                                return Ok(ClientReply::Participant(serde_json::Value::Null))
                            },
                            "silent" => {
                                silent.lock().unwrap().push(hidden);
                                return Err(CLIENT_TIMED_OUT.into());
                            },
                            "timeout reply" => return Err(CLIENT_TIMED_OUT.into()),
                            "live" | "missing capability" => {},
                            _ => return Err(DISCONNECTED_CLIENT.into()),
                        }
                    }
                    let mut installation = Installation {
                        host: "local".into(),
                        executable: "/client/yinz".into(),
                        data_dir: "/client/data".into(),
                        running_version: "1.0.0".into(),
                        installed_version: "1.0.0".into(),
                        target: if id == hidden {
                            "aarch64-unknown-linux-gnu"
                        } else {
                            "x86_64-unknown-linux-gnu"
                        }
                        .into(),
                        capabilities: capabilities(),
                    };
                    installation.capabilities.source_update = case != "missing capability";
                    Ok(ClientReply::Participant(
                        serde_json::to_value(installation).unwrap(),
                    ))
                },
            );
            server
                .fail_recheck
                .store(case == "recheck failed", Ordering::Release);
            let mut source = Connection::connect(&socket).unwrap();
            let mut targets = std::collections::BTreeSet::new();
            let result = if preflight {
                source_client_targets(&mut store, &mut source, &original, &mut targets)
            } else {
                inventory_update_clients(
                    &mut store,
                    &mut source,
                    &original,
                    &update::Release {
                        tag_name: "2.0.0".into(),
                        channel: ReleaseChannel::Stable,
                        assets: vec![],
                        source: None,
                    },
                )
            };
            let commands = server.commands.lock();
            // Only a poll with the job's original token reaches the scripted client.
            assert_eq!(polled.load(Ordering::Acquire), case != "unsupported");
            if !matches!(case, "silent" | "timeout reply") {
                // Each probe reads the session name independently of a failed poll.
                let probes = commands
                    .iter()
                    .filter(|c| matches!(c, Command::Identity))
                    .count();
                let reads = commands
                    .iter()
                    .filter(|c| matches!(c, Command::Inventory))
                    .count();
                let recheck = matches!(case, "departed" | "changed" | "refused" | "recheck failed");
                assert_eq!(reads, probes + usize::from(recheck), "{case}: {commands:?}");
            }
            assert_eq!(
                commands.iter().any(
                    |c| matches!(c, Command::DisconnectUpdateClient { client } if *client == hidden)
                ),
                case == "silent"
            );
            if matches!(case, "departed" | "live" | "silent") {
                result.unwrap();
                if preflight {
                    assert!(targets.contains("x86_64-unknown-linux-gnu"));
                    assert_eq!(
                        targets.contains("aarch64-unknown-linux-gnu"),
                        case == "live"
                    );
                } else {
                    let routes = &store.journal.participants;
                    assert!(routes
                        .iter()
                        .any(|p| matches!(p.route,Route::Client(id) if id==survivor)));
                    assert_eq!(
                        routes
                            .iter()
                            .any(|p| matches!(p.route,Route::Client(id) if id==hidden)),
                        case == "live"
                    );
                }
            } else {
                let error = format!("{:#}", result.unwrap_err());
                let expected = match case {
                    "refused" => DISCONNECTED_CLIENT,
                    "timeout reply" => CLIENT_TIMED_OUT,
                    "changed" => "server changed",
                    "recheck failed" => "inventory unavailable",
                    "unsupported" => "must be upgraded",
                    "missing capability" => "does not support source artifacts",
                    "invalid" => "decode client installation",
                    _ => unreachable!(),
                };
                assert!(error.contains(expected), "{case}: {error}");
            }
            if matches!(case, "departed" | "silent") {
                drop(store);
                store = Store::open(&socket, root.path(), &op).unwrap();
                assert_eq!(store.journal.disconnected_clients, [hidden]);
            } else {
                assert!(store.journal.disconnected_clients.is_empty());
            }
        }
    }
}

/// What the staged release does once the update starts it as the session's new server.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum Replacement {
    /// It crashes as soon as it is given the session, before it owns any terminal.
    Crashes,
    /// It cannot take the terminals, and gives back what it took.
    RefusesTerminals,
    /// It cannot take the terminals either, and crashes when it is asked to give them back.
    CrashesWhileGivingBack,
    /// It cannot take the terminals either, and crashes once it has given them back.
    CrashesAfterGivingBack,
    /// It crashes while it takes a terminal, so nobody can tell what it read from it.
    CrashesWhileAdopting,
    /// It takes every terminal and crashes while it takes the session's name.
    CrashesWhileTakingTheName,
    /// Its connection breaks while it takes the terminals, but it goes on running.
    LosesItsConnection,
    TakesOver,
}

fn record_adoption(snapshot: &Path, owner: MigrationOwnership) {
    let mut document = read_recovery_snapshot(snapshot).unwrap();
    document.ownership[0].1 = owner;
    journal::atomic_json(snapshot, &document).unwrap();
}

/// A server answers for an attempt that failed: it records the terminal as free again.
fn refuse_terminals(snapshot: &Path) -> Result<SessionMigrationMap, String> {
    record_adoption(snapshot, MigrationOwnership::Adopting);
    record_adoption(snapshot, MigrationOwnership::Released);
    Err("a terminal could not be taken over".into())
}

const TRANSFERABLE: Terminals = Terminals {
    preflight: || Ok(transferable()),
    prepare: |_| Some(MigrationPreparation::Ready(transferable())),
    loading_plugins: &[],
    start: || {},
    adopt: |_| Ok(SessionMigrationMap::default()),
    drops_adoption: false,
    abort: || {},
    gave_back: || {},
    rename: || {},
};

/// The staged release's server, run in a process of its own by the executable that
/// [`update_with`] stages. It ends with the update, or after a while if that never ends it.
#[test]
#[ignore = "subprocess fixture started by the updates below"]
fn replacement_server_worker() {
    let (behavior, operation, socket): (Replacement, String, PathBuf) =
        serde_json::from_str(&std::env::var("YINZ_TEST_REPLACEMENT").unwrap()).unwrap();
    let terminals = match behavior {
        Replacement::Crashes => Terminals {
            start: || std::process::exit(101),
            ..TRANSFERABLE
        },
        Replacement::RefusesTerminals => Terminals {
            adopt: refuse_terminals,
            ..TRANSFERABLE
        },
        Replacement::CrashesWhileGivingBack => Terminals {
            adopt: refuse_terminals,
            abort: || std::process::exit(101),
            ..TRANSFERABLE
        },
        Replacement::CrashesAfterGivingBack => Terminals {
            adopt: refuse_terminals,
            gave_back: || std::process::exit(101),
            ..TRANSFERABLE
        },
        Replacement::CrashesWhileAdopting => Terminals {
            adopt: |snapshot| {
                record_adoption(snapshot, MigrationOwnership::Adopting);
                std::process::exit(101)
            },
            ..TRANSFERABLE
        },
        Replacement::CrashesWhileTakingTheName => Terminals {
            rename: || std::process::exit(101),
            ..TRANSFERABLE
        },
        Replacement::LosesItsConnection => Terminals {
            drops_adoption: true,
            ..TRANSFERABLE
        },
        Replacement::TakesOver => TRANSFERABLE,
    };
    let mut inventory = source_inventory("/replacement/yinz".into());
    inventory.session = format!(".update-{operation}");
    inventory.server_instance = "replacement".into();
    inventory.running_version = "2.0.0".into();
    inventory.assets.update_target = Some(operation);
    let server = Server::new(socket, inventory, terminals);
    server.killed.wait_until(
        "the update to end its replacement server",
        yinz_test_support::default_timeout(),
        |killed| killed.then_some(()),
    );
    // Requests that still wait on other connections must not keep this process alive.
    std::process::exit(0);
}

struct Finished {
    _root: yinz_test_support::SyncedFixture,
    store: Store,
    result: Result<()>,
    /// What the update asked the session that it started from.
    asked: Vec<Command>,
    installation: Option<update::transaction::Status>,
}

/// Runs a whole update of a session without clients, up to and including any rollback.
fn update_with(replacement: Replacement) -> Finished {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(&socket, root.path(), &operation).unwrap();
    let worker =
        serde_json::to_string(&(replacement, &operation, &store.journal.replacement_socket))
            .unwrap();
    let mut capabilities = capabilities();
    capabilities.source_binary_sha256 = None;
    let installation = StagedInstallation::with_binary(root.path(), &operation, |binary| {
        // The launcher returns at once and leaves the server running, as `yinz --server` does.
        yinz_test_support::write_warm_script(
            binary,
            &format!(
                "case \"$1\" in\n--server) YINZ_TEST_REPLACEMENT='{worker}' '{}' --exact {} --ignored --nocapture &\n;;\n{}) printf '%s' '{}'\n;;\n*) echo 'yinz 2.0.0'\n;;\nesac",
                std::env::current_exe().unwrap().display(),
                "live_update::coordinator::preparation_tests::replacement_server_worker",
                yinz_types::session_update::CAPABILITIES_ARG,
                serde_json::to_string(&capabilities).unwrap(),
            ),
        );
    });
    let inventory = installation.inventory();
    let server = Server::new(socket.clone(), inventory.clone(), TRANSFERABLE);
    let mut source = Connection::connect(&socket).unwrap();
    let result = execute_release(
        &isolated_paths(root.path()),
        &mut store,
        &mut source,
        inventory,
        installation.release.clone(),
    );
    if matches!(replacement, Replacement::TakesOver)
        && let Ok(mut replacement) = Connection::connect(&store.journal.replacement_socket)
    {
        replacement.kill().unwrap();
    }
    let asked = server.commands.lock().clone();
    Finished {
        installation: installation.status(&operation),
        _root: root,
        store,
        result,
        asked,
    }
}

/// The update is still running and knows which process it started, so it can tell that nothing
/// owns the terminals any more. The user need not find and run the recovery command.
#[test]
fn replacement_that_crashes_before_it_owns_a_terminal_is_rolled_back_by_the_same_update() {
    let update = update_with(Replacement::Crashes);
    update.result.unwrap_err();
    assert_eq!(
        update.store.journal.phase,
        Phase::Failed,
        "{:#?}",
        update.store.journal.errors
    );
    assert!(update.store.journal.source_restored);
    assert_eq!(
        update.installation,
        Some(update::transaction::Status::RolledBack)
    );
    let restored: Vec<_> = update
        .asked
        .iter()
        .filter(|command| {
            matches!(
                command,
                Command::ReleaseMigration { .. }
                    | Command::AdoptMigration { .. }
                    | Command::FinishMigration
            )
        })
        .collect();
    assert!(
        matches!(
            restored[..],
            [
                Command::ReleaseMigration { .. },
                Command::AdoptMigration { .. },
                Command::FinishMigration
            ]
        ),
        "the session should take back what it released: {restored:?}"
    );
}

/// The snapshot holds everything the session's terminals show, scrollback included. Only an
/// update that is not over can need it.
fn assert_only_the_journal_remains(replacement: Replacement, phase: Phase) {
    let update = update_with(replacement);
    assert_eq!(
        update.store.journal.phase, phase,
        "{:?}; {:#?}",
        update.result, update.store.journal.errors
    );
    assert!(update.store.directory.join("journal.json").exists());
    assert!(
        !update.store.journal.snapshot.exists(),
        "the finished update left the terminals' contents in snapshot.json"
    );
}

#[test]
fn completed_update_does_not_keep_the_terminals_contents() {
    assert_only_the_journal_remains(Replacement::TakesOver, Phase::Complete);
}

#[test]
fn rolled_back_update_does_not_keep_the_terminals_contents() {
    assert_only_the_journal_remains(Replacement::RefusesTerminals, Phase::Failed);
}

#[test]
fn replacement_that_crashes_while_it_gives_the_terminals_back_is_rolled_back() {
    assert_only_the_journal_remains(Replacement::CrashesWhileGivingBack, Phase::Failed);
}

#[test]
fn replacement_that_crashes_once_it_gave_the_terminals_back_is_rolled_back() {
    assert_only_the_journal_remains(Replacement::CrashesAfterGivingBack, Phase::Failed);
}

/// The source has given its name up by then, and gets it back after its terminals.
#[test]
fn replacement_that_crashes_while_it_takes_the_session_name_is_rolled_back() {
    let update = update_with(Replacement::CrashesWhileTakingTheName);
    update.result.unwrap_err();
    assert_eq!(
        update.store.journal.phase,
        Phase::Failed,
        "{:#?}",
        update.store.journal.errors
    );
    assert!(update.store.journal.source_restored);
    let retired = format!(".retired-{}", update.store.journal.operation);
    let restored: Vec<_> = update
        .asked
        .iter()
        .filter_map(|command| match command {
            Command::RenameSession { name } => Some(name.as_str()),
            Command::AdoptMigration { .. } => Some("adopt"),
            Command::FinishMigration => Some("finish"),
            _ => None,
        })
        .collect();
    assert_eq!(restored, [&retired, "adopt", "session", "finish"]);
}

#[test]
fn replacement_that_only_loses_its_connection_gives_the_terminals_back() {
    assert_only_the_journal_remains(Replacement::LosesItsConnection, Phase::Failed);
}

#[test]
fn replacement_that_crashes_while_it_takes_a_terminal_leaves_the_update_recoverable() {
    let update = update_with(Replacement::CrashesWhileAdopting);
    let error = update.result.unwrap_err();
    assert_eq!(update.store.journal.phase, Phase::RecoveryRequired);
    assert!(
        update
            .store
            .journal
            .errors
            .iter()
            .any(|error| error.contains("unacknowledged adoption")),
        "{error:#}; {:#?}",
        update.store.journal.errors
    );
    assert!(update.store.journal.snapshot.exists());
    assert!(!update
        .asked
        .iter()
        .any(|command| matches!(command, Command::AdoptMigration { .. })));
}

/// A session configuration whose updates reach SSH hosts through `script`, which finds the remote
/// command in `$command` and the helper's request on its standard input.
pub(super) fn stub_ssh(root: &Path, script: &str) -> serde_json::Value {
    let directory = root.join("stub-ssh");
    std::fs::create_dir_all(&directory).unwrap();
    yinz_test_support::write_warm_script(
        &directory.join("ssh"),
        &format!("#!/bin/sh\nPATH=/usr/bin:/bin\nfor command in \"$@\"; do :; done\n{script}\n"),
    );
    format!("env {{\n    PATH \"{}\"\n}}\n", directory.display()).into()
}

pub(super) const SSH_HOST: &str = "elsewhere";

pub(super) fn ssh_participant(operation: &str, state: ParticipantState) -> Participant {
    let directory = PathBuf::from(format!("/tmp/yinz-update.{operation}.1"));
    Participant {
        installation: Installation {
            host: "ssh-host".into(),
            ..Separate::installation()
        },
        route: Route::Remote {
            host: SSH_HOST.into(),
            helper: directory.join("yinz"),
            directory,
        },
        state,
    }
}

/// An update that staged this host and an SSH host, and whose session is gone unless the test
/// brings it back.
struct StagedWithSshHost {
    root: tempfile::TempDir,
    staged: StagedInstallation,
    store: Store,
}

impl StagedWithSshHost {
    fn new(script: &str, state: ParticipantState) -> Self {
        let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
        let operation = uuid::Uuid::new_v4().to_string();
        let staged = StagedInstallation::new(root.path(), &operation);
        let mut store = Store::open(&root.path().join("session"), root.path(), &operation).unwrap();
        let mut source = staged.inventory();
        source.configuration = stub_ssh(root.path(), script);
        let mut exited = Process::new("/usr/bin/true").spawn().unwrap();
        source.server_pid = exited.id();
        assert!(exited.wait().unwrap().success());
        store.journal.source = Some(source);
        let remote = ssh_participant(&operation, state);
        let Route::Remote { directory, .. } = &remote.route else {
            unreachable!()
        };
        store.journal.remote_helpers = vec![journal::RemoteHelper {
            host: SSH_HOST.into(),
            directory: directory.clone(),
            cleaned: false,
        }];
        store.journal.participants = vec![
            Participant {
                installation: Installation {
                    host: "host".into(),
                    executable: staged.executable.clone(),
                    data_dir: staged.data_dir.clone(),
                    ..Separate::installation()
                },
                route: Route::Server,
                state: ParticipantState::Prepared,
            },
            remote,
        ];
        store.phase(Phase::Prepare).unwrap();
        Self {
            root,
            staged,
            store,
        }
    }

    fn assert_blocks(self, expected: &str) {
        let before = self.store.journal.participants.clone();
        let paths = isolated_paths(self.root.path());
        let error = format!("{:#}", run_store(&paths, self.store).err().unwrap());
        assert!(error.contains(expected), "{error}");
        let journal = Store::open_active(&self.root.path().join("session"), self.root.path())
            .unwrap()
            .journal;
        assert!(!matches!(journal.phase, Phase::Failed), "{journal:?}");
        assert!(journal.left_behind.is_empty(), "{journal:?}");
        assert_eq!(journal.participants[1].state, before[1].state);
    }
}

const HOST_UNREACHABLE: &str = "echo unreachable >&2; exit 255";
const HELPER_GONE: &str = "case $command in *rm*) ;; *) echo 'not found' >&2; exit 127;; esac";

#[test]
fn ssh_host_that_was_only_staged_does_not_keep_the_update_of_a_quit_session_open() {
    for (script, state, phase) in [
        (HELPER_GONE, ParticipantState::Preparing, Phase::Prepare),
        (HELPER_GONE, ParticipantState::Prepared, Phase::Quiesce),
        (
            HOST_UNREACHABLE,
            ParticipantState::Preparing,
            Phase::Prepare,
        ),
        // As an earlier version left it.
        (
            HOST_UNREACHABLE,
            ParticipantState::Prepared,
            Phase::RecoveryRequired,
        ),
    ] {
        let mut update = StagedWithSshHost::new(script, state);
        update.store.phase(phase).unwrap();
        let operation = update.store.journal.operation.clone();
        let paths = isolated_paths(update.root.path());
        let journal = run_store(&paths, update.store).unwrap();
        assert_eq!(journal.phase, Phase::Failed);
        assert_ne!(
            update.staged.status(&operation),
            Some(update::transaction::Status::Prepared)
        );
        let [left] = &journal.left_behind[..] else {
            panic!("{journal:?}")
        };
        assert_eq!(left.state, state);
        assert!(matches!(&left.route, Route::Remote { host, .. } if host == SSH_HOST));
        let named = |text: &str| journal.errors.iter().any(|error| error.contains(text));
        assert!(
            named("/client/yinz on SSH host elsewhere was not changed"),
            "{:?}",
            journal.errors
        );
        // Its temporary directory is only as reachable as the host.
        let cleaned = script == HELPER_GONE;
        assert_eq!(journal.remote_helpers[0].cleaned, cleaned);
        assert_eq!(
            named(&format!(
                "/tmp/yinz-update.{operation}.1 on SSH host elsewhere"
            )),
            !cleaned,
            "{:?}",
            journal.errors
        );
        let reason = journal.failed_update_reason().unwrap();
        assert!(reason.contains("session exited"), "{reason}");
        let next = uuid::Uuid::new_v4().to_string();
        let socket = update.root.path().join("session");
        let store = Store::open_with_source(&socket, update.root.path(), &next, true).unwrap();
        assert_eq!(store.journal.operation, next);
    }
}

#[test]
fn ssh_host_that_still_answers_is_rolled_back_with_the_update_of_a_quit_session() {
    let update = StagedWithSshHost::new(
        "case $command in *rm*) ;; *) echo '{\"Ok\":\"rolled_back\"}';; esac",
        ParticipantState::Prepared,
    );
    let paths = isolated_paths(update.root.path());
    let journal = run_store(&paths, update.store).unwrap();
    assert_eq!(journal.phase, Phase::Failed);
    assert_eq!(journal.participants[1].state, ParticipantState::RolledBack);
    assert!(journal.left_behind.is_empty());
    assert!(journal.remote_helpers[0].cleaned);
}

#[test]
fn update_of_a_quit_session_stays_open_for_what_only_its_rollback_can_settle() {
    StagedWithSshHost::new(HOST_UNREACHABLE, ParticipantState::Published)
        .assert_blocks("unreachable");

    let update = StagedWithSshHost::new(HOST_UNREACHABLE, ParticipantState::Published);
    std::fs::write(
        update
            .staged
            .executable
            .with_file_name(".yinz.yinz-update.json"),
        "invalid",
    )
    .unwrap();
    update.assert_blocks("still require recovery");

    let mut update = StagedWithSshHost::new(HOST_UNREACHABLE, ParticipantState::Prepared);
    update.store.journal.source.as_mut().unwrap().server_pid = std::process::id();
    update.store.save().unwrap();
    update.assert_blocks("still present or reused");
}

#[test]
fn restored_session_does_not_wait_for_an_ssh_host_that_was_only_staged() {
    let mut update = StagedWithSshHost::new(HOST_UNREACHABLE, ParticipantState::Prepared);
    let source = update.store.journal.source.clone().unwrap();
    let socket = update.root.path().join("session");
    let _session = Server::new(socket.clone(), source, UNSETTLED);
    let mut connection = Connection::connect(&socket).unwrap();
    let paths = isolated_paths(update.root.path());
    recover(&paths, &mut update.store, &mut connection, None).unwrap();
    let journal = &update.store.journal;
    assert_eq!(journal.phase, Phase::Failed);
    assert!(journal.source_restored);
    assert_eq!(journal.left_behind.len(), 1);
}

/// What the helper of an SSH host was asked, one request for each line.
pub(super) fn asked_over_ssh(log: &Path) -> Vec<(String, ParticipantRequest)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let (command, invocation) = line.split_once(' ').unwrap();
            let invocation: ParticipantInvocation = serde_json::from_str(invocation).unwrap();
            (command.to_owned(), invocation.request)
        })
        .collect()
}

/// A finished update that `owes` something to the installation of an SSH host, and a new one that
/// stages the same installation. Returns the result, what the host was asked, the earlier
/// operation, and the earlier journal afterwards.
fn stage_ssh_host_again(
    owes: impl FnOnce(&mut Journal, Participant),
    script: &str,
) -> (
    Result<()>,
    Vec<(String, ParticipantRequest)>,
    String,
    Journal,
) {
    let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
    let log = root.path().join("asked");
    let earlier = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(&root.path().join("quit"), root.path(), &earlier).unwrap();
    owes(
        &mut store.journal,
        ssh_participant(&earlier, ParticipantState::Published),
    );
    let phase = store.journal.phase;
    store.phase(phase).unwrap();
    drop(store);

    let operation = uuid::Uuid::new_v4().to_string();
    let socket = root.path().join("session");
    let mut store = Store::open(&socket, root.path(), &operation).unwrap();
    let mut source = source_inventory(root.path().join("yinz"));
    source.configuration = stub_ssh(
        root.path(),
        &format!(
            "request=$(cat)\necho \"${{command%% *}} $request\" >> '{}'\n{script}",
            log.display()
        ),
    );
    store.journal.source = Some(source.clone());
    store.journal.participants = vec![ssh_participant(&operation, ParticipantState::Inventoried)];
    let release = update::Release {
        channel: ReleaseChannel::Stable,
        tag_name: "2.0.0".into(),
        assets: vec![],
        source: None,
    };
    store.journal.release = Some(serde_json::to_value(&release).unwrap());
    let _session = Server::new(socket.clone(), source, UNSETTLED);
    let mut connection = Connection::connect(&socket).unwrap();
    let paths = isolated_paths(root.path());
    let result = stage_participant(&paths, &mut store, &mut connection, &release, 0);
    let helper = format!("'/tmp/yinz-update.{operation}.1/yinz'");
    let asked = asked_over_ssh(&log);
    for (command, _) in &asked {
        assert_eq!(
            command.trim_matches('\''),
            helper.trim_matches('\''),
            "not the new helper"
        );
    }
    let path = root
        .path()
        .join("updates")
        .join(&earlier)
        .join("journal.json");
    let journal = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    (result, asked, earlier, journal)
}

const OK: &str = "echo '{\"Ok\":null}'";

fn left_behind(state: ParticipantState) -> impl FnOnce(&mut Journal, Participant) {
    move |journal, participant| {
        journal.phase = Phase::Failed;
        journal.left_behind = vec![Participant {
            state,
            ..participant
        }];
    }
}

#[test]
fn next_update_first_rolls_back_what_an_abandoned_one_left_on_an_ssh_host() {
    for state in [
        ParticipantState::Prepared,
        ParticipantState::Published,
        ParticipantState::Publishing,
    ] {
        let (result, asked, earlier, journal) = stage_ssh_host_again(left_behind(state), OK);
        result.unwrap();
        let [(_, ParticipantRequest::Rollback { operation, .. }), (_, ParticipantRequest::Prepare { .. })] =
            &asked[..]
        else {
            panic!("{asked:?}")
        };
        assert_eq!(*operation, earlier);
        assert!(journal.left_behind.is_empty());
    }
}

#[test]
fn installation_that_can_be_staged_again_owes_nothing_to_an_earlier_update() {
    let refuses_rollback =
        "case $request in *Rollback*) echo '{\"Err\":\"no\"}';; *) echo '{\"Ok\":null}';; esac";
    let (result, asked, _, journal) =
        stage_ssh_host_again(left_behind(ParticipantState::Published), refuses_rollback);
    result.unwrap();
    assert_eq!(asked.len(), 2);
    assert!(journal.left_behind.is_empty());

    let (result, asked, _, journal) = stage_ssh_host_again(
        left_behind(ParticipantState::Published),
        "echo '{\"Err\":\"no\"}'",
    );
    result.unwrap_err();
    assert_eq!(asked.len(), 2);
    assert_eq!(journal.left_behind.len(), 1);
}

/// The client had the release of an update that ended without it.
#[test]
fn next_update_first_rolls_back_what_a_dead_transfer_published_to_a_client() {
    let abandoned = uuid::Uuid::new_v4().to_string();
    let earlier = |root: &Path| {
        let mut store = Store::open(&root.join("quit"), root, &abandoned).unwrap();
        store.journal.left_behind = vec![Participant {
            installation: Separate::installation(),
            route: Route::Client(ClientId::new(7)),
            state: ParticipantState::Published,
        }];
        store.phase(Phase::Failed).unwrap();
    };
    let (_, commands) = stage_separate(
        &Separate::new(),
        |_| Ok(ClientReply::Participant(serde_json::json!("prepared"))),
        earlier,
    );
    let rollback = commands.iter().position(|command| {
        client_rollbacks(std::slice::from_ref(command)) == [(ClientId::new(1), abandoned.clone())]
    });
    let staged = commands.iter().position(|command| is_prepare(command, 1));
    assert!(rollback.is_some() && rollback < staged, "{commands:?}");
}

/// The handoff of an earlier update was committed when nobody could ask `participant`.
fn commit_pending(journal: &mut Journal, participant: Participant) {
    journal.phase = Phase::Complete;
    journal.handoff_committed = true;
    journal.commit_pending = vec![participant];
}

#[test]
fn next_update_first_commits_what_an_ssh_host_could_not_be_asked() {
    let (result, asked, earlier, journal) = stage_ssh_host_again(commit_pending, OK);
    result.unwrap();
    let [(_, ParticipantRequest::Commit { operation }), (_, ParticipantRequest::Prepare { .. })] =
        &asked[..]
    else {
        panic!("{asked:?}")
    };
    assert_eq!(*operation, earlier);
    assert!(journal.commit_pending.is_empty());
}

#[test]
fn installation_that_can_be_staged_again_has_accepted_the_earlier_update() {
    let refuses_commit =
        "case $request in *Commit*) echo '{\"Err\":\"no\"}';; *) echo '{\"Ok\":null}';; esac";
    let (result, asked, _, journal) = stage_ssh_host_again(commit_pending, refuses_commit);
    result.unwrap();
    assert_eq!(asked.len(), 2);
    assert!(journal.commit_pending.is_empty());

    let (result, asked, _, journal) =
        stage_ssh_host_again(commit_pending, "echo '{\"Err\":\"no\"}'");
    result.unwrap_err();
    assert_eq!(asked.len(), 2);
    assert!(!asked
        .iter()
        .any(|(_, request)| matches!(request, ParticipantRequest::Rollback { .. })));
    assert_eq!(journal.commit_pending.len(), 1);
}

/// Until its handoff is decided, an update can still take its installations back.
#[test]
fn next_update_commits_nothing_for_an_update_that_was_not() {
    for phase in [Phase::Failed, Phase::RecoveryRequired] {
        let undecided = |journal: &mut Journal, participant| {
            commit_pending(journal, participant);
            journal.phase = phase;
        };
        let (result, asked, _, journal) = stage_ssh_host_again(undecided, OK);
        result.unwrap();
        assert!(
            matches!(&asked[..], [(_, ParticipantRequest::Prepare { .. })]),
            "{asked:?}"
        );
        assert_eq!(journal.commit_pending.len(), 1);
    }
}

#[test]
fn next_update_commits_what_a_retired_one_published_to_a_client() {
    let retired = uuid::Uuid::new_v4().to_string();
    let earlier = |root: &Path| {
        let mut store = Store::open(&root.join("retired"), root, &retired).unwrap();
        let client = Participant {
            installation: Separate::installation(),
            route: Route::Client(ClientId::new(7)),
            state: ParticipantState::Published,
        };
        commit_pending(&mut store.journal, client);
        store.phase(Phase::Complete).unwrap();
    };
    let (journal, commands) = stage_separate(
        &Separate::new(),
        |_| Ok(ClientReply::Participant(serde_json::json!("prepared"))),
        earlier,
    );
    // The second update fails, and only its own staging is undone.
    assert_eq!(
        client_rollbacks(&commands),
        [(ClientId::new(1), journal.operation.clone())]
    );
    let committed = commands.iter().position(|command| {
        matches!(
            command,
            Command::Client {
                client,
                request: Request {
                    request: ClientRequest::Participant(ParticipantRequest::Commit { operation }),
                    ..
                },
            } if *client == ClientId::new(1) && *operation == retired
        )
    });
    let staged = commands.iter().position(|command| is_prepare(command, 1));
    assert!(committed.is_some() && committed < staged, "{commands:?}");
}
