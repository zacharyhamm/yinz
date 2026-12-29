//! How each client reached the session, from its opening message to its own `ModeInfo`.
use super::*;
use crate::native_update_tests::{Endpoints, Peer};
use std::fs;
use yinz_bus::thread_bus::native_update_test_observer::{observe, Sent};
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_test_support::Watched;
use yinz_types::{
    data::{Event, LayoutInfo},
    pane_size::Size,
    session_update::Command,
};

const WAIT: Duration = Duration::from_secs(45);
const SIZE: Size = Size { cols: 80, rows: 24 };

fn identify(peer: &mut Peer, owners: &envs::SessionState) -> ClientId {
    let operation = uuid::Uuid::new_v4().to_string();
    let identity = peer.request(&operation, Command::Identity);
    let id = identity["requesting_client"].as_u64().unwrap();
    owners
        .resolve_client(ClientId::new(u32::try_from(id).unwrap()))
        .unwrap()
}

/// Whether a client is over SSH, and whether through a QUIC tunnel.
type Connection = (Option<bool>, Option<bool>);

/// What the threads were sent about each client.
#[derive(Default)]
struct SentToThreads {
    /// Its connection, and `None` for its attachment, in the order Screen gets them.
    screen: Vec<(ClientId, Option<Connection>)>,
    /// The connection in the last `ModeInfo` that a plugin got for it.
    plugins: BTreeMap<ClientId, Connection>,
}

#[test]
fn over_ssh_of_each_client_is_recorded_before_it_attaches() {
    // A server syncs every checkpoint of its session.
    let root = yinz_test_support::SyncedFixture::with_prefix("y1141-").unwrap();
    let root = root.path().canonicalize().unwrap();
    let paths =
        Arc::new(RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(&root)).unwrap());
    for path in [
        paths.socket_dir(),
        paths.data_dir(),
        root.join("home").as_path(),
        root.join("tmp").as_path(),
    ] {
        yinz_runtime::shared::ensure_secure_dir(path).unwrap();
    }
    yinz_runtime::builtin_generation::install(paths.data_dir()).unwrap();
    let config = root.join("config.kdl");
    fs::write(
        &config,
        "load_plugins clear-defaults=true\ndetachable_panes false\nshow_startup_tips false\n",
    )
    .unwrap();
    let endpoint = paths.socket_dir().join("main");
    let (tap, view) = channels::bounded(1);
    let server = {
        let (paths, endpoint) = (paths.clone(), endpoint.clone());
        thread::spawn(move || {
            let os = yinz_server_os::get_server_os_input().unwrap();
            run_server(paths, None, Box::new(os), endpoint, false, None, Some(tap))
        })
    };
    let cleanup = Endpoints(vec![endpoint.clone()]);
    let view = view.recv_timeout(WAIT).unwrap();

    let mut first = Peer::wait_for_listener(&endpoint);
    first.send(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            config_file_path: Some(config),
            data_dir: Some(paths.data_dir().to_owned()),
            cwd: Some(root.clone()),
            terminal_window_size: SIZE,
            // The bar makes itself unselectable on load. Keep a selectable terminal so
            // settling the tab cannot end the session while Inventory is in flight.
            layout: Some(LayoutInfo::Stringified(
                r#"layout {
                    tab name="ssh-fixture" {
                        pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                        pane command="/bin/cat"
                    }
                }"#
                .into(),
            )),
            over_ssh: Some(true),
            over_quic: Some(true),
            ..Default::default()
        },
    });
    let first_client = identify(&mut first, &view.owners);
    let mut expected = BTreeMap::from([(first_client, (Some(true), Some(true)))]);
    // The server answers only once the session is published.
    first.request(&uuid::Uuid::new_v4().to_string(), Command::Inventory);

    let senders = view
        .session
        .read()
        .unwrap()
        .as_ref()
        .unwrap()
        .senders
        .clone();
    let sent = Watched::new(SentToThreads::default());
    let _observer = {
        let sent = sent.clone();
        observe(&senders, move |instruction| match instruction {
            Sent::Screen(ScreenInstruction::SetClientConnection {
                client_id,
                over_ssh,
                over_quic,
            }) => {
                let connection = (*over_ssh, *over_quic);
                sent.lock().screen.push((*client_id, Some(connection)));
            },
            Sent::Screen(ScreenInstruction::AddClient(client, ..)) => {
                sent.lock().screen.push((*client, None));
            },
            Sent::Plugin(PluginInstruction::Update(updates)) => {
                for (_, client, event) in updates {
                    if let (Some(client), Event::ModeUpdate(mode_info)) = (client, event) {
                        let connection = (mode_info.over_ssh, mode_info.over_quic);
                        sent.lock().plugins.insert(*client, connection);
                    }
                }
            },
            _ => {},
        })
        .unwrap()
    };
    // Clients that are local, that are over SSH, and that are too old to say so.
    let mut attached = vec![];
    let connections = [
        (Some(false), None),
        (Some(true), Some(false)),
        (Some(true), Some(true)),
        (None, None),
    ];
    for connection in connections {
        let (over_ssh, over_quic) = connection;
        let mut peer = Peer::wait_for_listener(&endpoint);
        let client = identify(&mut peer, &view.owners);
        peer.send(ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: SIZE,
                over_ssh,
                over_quic,
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        });
        let order = sent.wait_until("the client to be added", WAIT, |sent| {
            let of_client = sent.screen.iter().filter(|(id, _)| *id == client);
            let order: Vec<_> = of_client.map(|(_, connection)| *connection).collect();
            order.contains(&None).then_some(order)
        });
        assert_eq!(order, [Some(connection), None]);
        attached.push(peer);
        expected.insert(client, connection);
        sent.wait_until("each client's own value in the plugins", WAIT, |sent| {
            (sent.plugins == expected).then_some(())
        });
    }

    // Mode updates alone can arrive before the builtin runner starts.
    attached[0].wait_for_render("ssh-fixture");
    drop((first, attached));
    drop(cleanup);
    server.join().unwrap();
}

/// A replacement server is opened with the assets that its source was started with. The clients
/// that come back attach by themselves, as in the test above.
#[test]
fn over_ssh_of_saved_startup_assets_is_ignored_by_an_update_target() {
    for over_ssh in [Some(true), Some(false), None] {
        let mut assets = CliAssets {
            over_ssh,
            over_quic: over_ssh,
            ..Default::default()
        };
        assert_eq!(opening_client_connection(&assets), (over_ssh, over_ssh));
        assets.update_target = Some(uuid::Uuid::new_v4().to_string());
        assert_eq!(opening_client_connection(&assets), (None, None));
    }
}
