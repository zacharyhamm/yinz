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

/// What the threads were sent about each client.
#[derive(Default)]
struct SentToThreads {
    /// Its connection, and `None` for its attachment, in the order Screen gets them.
    screen: Vec<(ClientId, Option<Option<bool>>)>,
    /// The connection in the last `ModeInfo` that a plugin got for it.
    plugins: BTreeMap<ClientId, Option<bool>>,
}

#[test]
fn over_ssh_of_each_client_is_recorded_before_it_attaches() {
    let root = tempfile::Builder::new().prefix("y1141-").tempdir().unwrap();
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
    fs::write(&config, "load_plugins clear-defaults=true\n").unwrap();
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
            // Whether the plugin runs does not matter. Screen tells its pane about each client.
            layout: Some(LayoutInfo::Stringified(
                "layout { pane { plugin location=\"yinz:tab-bar\"; }; }".into(),
            )),
            over_ssh: Some(true),
            ..Default::default()
        },
    });
    let mut expected = BTreeMap::from([(identify(&mut first, &view.owners), Some(true))]);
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
            Sent::Screen(ScreenInstruction::SetClientOverSsh(client, over_ssh)) => {
                sent.lock().screen.push((*client, Some(*over_ssh)));
            },
            Sent::Screen(ScreenInstruction::AddClient(client, ..)) => {
                sent.lock().screen.push((*client, None));
            },
            Sent::Plugin(PluginInstruction::Update(updates)) => {
                for (_, client, event) in updates {
                    if let (Some(client), Event::ModeUpdate(mode_info)) = (client, event) {
                        sent.lock().plugins.insert(*client, mode_info.over_ssh);
                    }
                }
            },
            _ => {},
        })
        .unwrap()
    };
    // Clients that are local, that are over SSH, and that are too old to say so.
    let mut attached = vec![];
    for over_ssh in [Some(false), Some(true), None] {
        let mut peer = Peer::wait_for_listener(&endpoint);
        let client = identify(&mut peer, &view.owners);
        peer.send(ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: SIZE,
                over_ssh,
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        });
        let order = sent.wait_until("the client to be added", WAIT, |sent| {
            let of_client = sent.screen.iter().filter(|(id, _)| *id == client);
            let order: Vec<_> = of_client.map(|(_, over_ssh)| *over_ssh).collect();
            order.contains(&None).then_some(order)
        });
        assert_eq!(order, [Some(over_ssh), None]);
        attached.push(peer);
        expected.insert(client, over_ssh);
        sent.wait_until("each client's own value in the plugins", WAIT, |sent| {
            (sent.plugins == expected).then_some(())
        });
    }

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
            ..Default::default()
        };
        assert_eq!(opening_client_over_ssh(&assets), over_ssh);
        assets.update_target = Some(uuid::Uuid::new_v4().to_string());
        assert_eq!(opening_client_over_ssh(&assets), None);
    }
}
