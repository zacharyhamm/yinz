use super::*;

#[path = "client_update_real.rs"]
mod client_update_real;
#[path = "live_update_discard.rs"]
mod discard_tests;
#[path = "live_update_journal.rs"]
mod journal_tests;

fn reply_to_session_probe(stream: interprocess::local_socket::Stream, protocol: u32) {
    use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcRecv, ServerToClientMsg};
    let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(stream);
    receiver
        .set_recv_timeout(Some(yinz_test_support::default_timeout()))
        .unwrap();
    assert!(matches!(
        receiver.recv_client_msg(),
        IpcRecv::Msg(ClientToServerMsg::ConnStatus, _)
    ));
    receiver
        .get_sender::<ServerToClientMsg>()
        .unwrap()
        .send_server_msg(ServerToClientMsg::Connected {
            native_render_revision: None,
            warp_companions: false,
            warp_held_terminals: false,
            warp_agent_tracking: false,
            warp_pane_metadata: false,
            warp_terminal_state: 0,
            signal_quit: false,
            window_visibility: false,
            update_protocol: protocol,
            server_version: String::new(),
            server_host: String::new(),
        })
        .unwrap();
}

#[test]
fn session_preflight_ignores_pty_broker_and_checks_session_capabilities() {
    use interprocess::local_socket::traits::Listener;
    use std::os::unix::net::UnixListener;
    for protocol in [yinz_types::session_update::PROTOCOL_VERSION, 0] {
        let directory = tempfile::tempdir().unwrap();
        let broker = UnixListener::bind(
            directory
                .path()
                .join(yinz_ipc::consts::pty_broker_socket_name(1)),
        )
        .unwrap();
        broker.set_nonblocking(true).unwrap();
        let session = yinz_ipc::consts::ipc_bind(&directory.path().join("session")).unwrap();
        let probed = yinz_test_support::Watched::new(false);
        std::thread::scope(|scope| {
            let probed = &probed;
            scope.spawn(move || {
                let stream = session.accept().unwrap();
                reply_to_session_probe(stream, protocol);
                *probed.lock() = true;
            });
            let result = transport::preflight_sessions_in(directory.path());
            if protocol == 0 {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("session session uses an older server"));
            } else {
                result.unwrap();
            }
            probed.wait_until_described(
                "session capability probe",
                yinz_test_support::default_timeout(),
                |seen| seen.then_some(()),
                |seen| format!("probed={seen}"),
            );
        });
        assert_eq!(
            broker.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn occupied_private_update_endpoint_refuses_before_starting_an_executable() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("occupied.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let marker = directory.path().join("started");
    let executable = directory.path().join("yinz");
    yinz_test_support::write_warm_script(
        &executable,
        &format!(
            "#!/bin/sh\n[ \"$1\" != --server ] || : > '{}'\nexit 0\n",
            marker.display()
        ),
    );
    let error = coordinator::start_server_at(&executable, &socket)
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("already occupied"));
    assert!(
        !marker.exists(),
        "the existing owner must be checked before exec"
    );
    let (mut connection, _) = listener.accept().unwrap();
    let mut bytes = Vec::new();
    connection.read_to_end(&mut bytes).unwrap();
    assert!(
        bytes.is_empty(),
        "an unrelated listener must receive no initialization or protocol commands"
    );
    assert!(socket.exists());
}

#[test]
fn manual_client_commit_requires_exact_installation_and_current_running_image() {
    let expected = Installation {
        host: "host".into(),
        executable: "/installed/yinz".into(),
        data_dir: "/installed/data".into(),
        running_version: "1.0.0".into(),
        installed_version: "2.0.0".into(),
        target: "x86_64-unknown-linux-gnu".into(),
        capabilities: capabilities(),
    };
    let target = update::Release {
        channel: Default::default(),
        tag_name: "2.0.0".into(),
        assets: vec![],
        source: None,
    };
    assert!(coordinator::manual_commit_matches(&target, &expected, &expected, false).is_err());
    let mut current = expected.clone();
    current.running_version = "2.0.0".into();
    assert!(coordinator::manual_commit_matches(&target, &expected, &current, false).unwrap());
    current.host = "different-host".into();
    assert!(!coordinator::manual_commit_matches(&target, &expected, &current, false).unwrap());
    current.host = expected.host.clone();
    current.data_dir = "/another/data".into();
    assert!(!coordinator::manual_commit_matches(&target, &expected, &current, false).unwrap());
    current.data_dir = expected.data_dir.clone();
    current.installed_version = "1.0.0".into();
    assert!(coordinator::manual_commit_matches(&target, &expected, &current, false).is_err());
}

#[test]
fn staged_update_refuses_an_old_executable_without_capabilities() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("yinz");
    yinz_test_support::write_warm_script(&executable, "#!/bin/sh\nexit 1\n");
    assert!(validate_capabilities(&executable)
        .unwrap_err()
        .to_string()
        .contains("does not support"));
}

#[test]
fn staged_update_requires_each_contract_independently() {
    for field in ["client_server", "ssh_bootstrap", "update", "migration"] {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("yinz");
        let mut peer = serde_json::to_value(capabilities()).unwrap();
        peer[field] = serde_json::json!(999);
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{}'\n", peer);
        yinz_test_support::write_warm_script(&executable, &script);
        assert!(validate_capabilities(&executable).is_err(), "{field}");
    }
}

#[test]
fn staged_update_defaults_missing_pane_metadata_support_to_false() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("yinz");
    let mut peer = serde_json::to_value(capabilities()).unwrap();
    assert_eq!(
        peer.as_object_mut().unwrap().remove("pane_metadata"),
        Some(true.into())
    );
    let script = format!("#!/bin/sh\nprintf '%s\\n' '{}'\n", peer);
    yinz_test_support::write_warm_script(&executable, &script);
    assert!(!validate_capabilities(&executable).unwrap().pane_metadata);
}

#[test]
fn source_update_refuses_to_publish_an_image_without_native_support_over_a_native_window() {
    // A staged image from before #259: it reports every other capability, including source
    // updates, but not native source participation.
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("yinz");
    let mut peer = serde_json::to_value(capabilities()).unwrap();
    assert_eq!(
        peer.as_object_mut().unwrap().remove("native_source_update"),
        Some(serde_json::Value::Bool(true))
    );
    let script = format!("#!/bin/sh\nprintf '%s\\n' '{peer}'\n");
    yinz_test_support::write_warm_script(&executable, &script);
    let older = validate_capabilities(&executable).unwrap();
    assert!(older.source_update && !older.native_source_update);
    let source = update::Release {
        channel: Default::default(),
        tag_name: "2.0.0".into(),
        assets: vec![],
        source: Some(update::SourceRelease {
            commit: "a".repeat(40),
            artifacts: vec![],
        }),
    };
    let release = update::Release {
        source: None,
        ..source.clone()
    };
    let client = |id: u32, native_update: bool| yinz_types::session_update::Client {
        native_update,
        native_remote: false,
        id: id.into(),
        supports_update: true,
        supports_source_update: true,
        resumed: None,
        configuration: String::new(),
        themes: None,
        mode: Default::default(),
    };
    let clients = [client(1, false), client(2, true)];
    let refusal = coordinator::require_native_support(&source, &older, &clients, &[]).unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "the pinned source cannot restart native window client 2: it predates native source \
         updates; no installation was published"
    );
    // Without a native window, or once that window was disconnected, the image is acceptable,
    // as it is for a release update, which never uses source identities.
    coordinator::require_native_support(&source, &older, &clients[..1], &[]).unwrap();
    coordinator::require_native_support(&source, &older, &clients, &[2.into()]).unwrap();
    coordinator::require_native_support(&release, &older, &clients, &[]).unwrap();
    // This image advertises it, and the window's successor will attest its identity.
    coordinator::require_native_support(&source, &capabilities(), &clients, &[]).unwrap();
}

#[test]
fn staged_update_refuses_an_image_that_cannot_restart_native_windows_of_a_renamed_session() {
    let root = tempfile::tempdir().unwrap();
    let mut journal = journal::Store::open(
        &root.path().join("started"),
        root.path(),
        &uuid::Uuid::new_v4().to_string(),
    )
    .unwrap()
    .journal;
    // The image of a release from before the capability leaves it out.
    let mut peer = serde_json::to_value(capabilities()).unwrap();
    assert_eq!(
        peer.as_object_mut()
            .unwrap()
            .remove("renamed_native_restart"),
        Some(serde_json::Value::Bool(true))
    );
    let older: Capabilities = serde_json::from_value(peer).unwrap();
    let client = |native_update: bool| {
        serde_json::json!({
            "id": 2, "supports_update": true, "native_update": native_update,
            "resumed": null, "configuration": "", "mode": "Normal",
        })
    };
    let source = |session: &str, native_update: bool| {
        serde_json::from_value(serde_json::json!({
            "session": session, "server_pid": 2, "server_instance": "source",
            "executable": "/yinz", "running_version": "1.0.0",
            "assets": yinz_types::input::cli_assets::CliAssets::default(),
            "configuration": "", "clients": [client(native_update)],
        }))
        .unwrap()
    };
    journal.source = Some(source("renamed", true));
    let refusal = coordinator::require_renamed_native_support(&journal, &older).unwrap_err();
    assert!(
        refusal.to_string().contains("native window client 2")
            && refusal
                .to_string()
                .contains("no installation was published"),
        "{refusal}"
    );
    coordinator::require_renamed_native_support(&journal, &capabilities()).unwrap();
    // Neither a session that kept its name nor one without a native window needs it.
    journal.source = Some(source("started", true));
    coordinator::require_renamed_native_support(&journal, &older).unwrap();
    journal.source = Some(source("renamed", false));
    coordinator::require_renamed_native_support(&journal, &older).unwrap();
}

#[test]
fn staged_update_refuses_to_publish_an_image_without_remote_native_support_over_a_remote_window() {
    // A staged image from before #260: it restarts local native windows on every channel, but
    // cannot admit a remote window's successor.
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("yinz");
    let mut peer = serde_json::to_value(capabilities()).unwrap();
    assert_eq!(
        peer.as_object_mut().unwrap().remove("native_remote_resume"),
        Some(serde_json::Value::Bool(true))
    );
    let script = format!("#!/bin/sh\nprintf '%s\\n' '{peer}'\n");
    yinz_test_support::write_warm_script(&executable, &script);
    let older = validate_capabilities(&executable).unwrap();
    assert!(older.native_source_update && !older.native_remote_resume);
    let release = update::Release {
        channel: Default::default(),
        tag_name: "2.0.0".into(),
        assets: vec![],
        source: None,
    };
    let source = update::Release {
        source: Some(update::SourceRelease {
            commit: "a".repeat(40),
            artifacts: vec![],
        }),
        ..release.clone()
    };
    let client =
        |id: u32, native_update: bool, native_remote: bool| yinz_types::session_update::Client {
            native_update,
            native_remote,
            id: id.into(),
            supports_update: true,
            supports_source_update: true,
            resumed: None,
            configuration: String::new(),
            themes: None,
            mode: Default::default(),
        };
    let clients = [client(1, true, false), client(2, true, true)];
    for release in [&release, &source] {
        let refusal =
            coordinator::require_native_support(release, &older, &clients, &[]).unwrap_err();
        assert_eq!(
            refusal.to_string(),
            "the staged release cannot restart remote native window client 2: it predates \
             remote native updates; no installation was published. Close or detach that \
             remote window, or update to a release or source that includes remote native \
             updates, then retry"
        );
    }
    // A local native window alone, a disconnected remote window, a remote client that is not a
    // native window, and an image with remote native resume are all accepted.
    coordinator::require_native_support(&release, &older, &clients[..1], &[]).unwrap();
    coordinator::require_native_support(&source, &older, &clients, &[2.into()]).unwrap();
    coordinator::require_native_support(&release, &older, &[client(3, false, true)], &[]).unwrap();
    coordinator::require_native_support(&source, &capabilities(), &clients, &[]).unwrap();
}

#[test]
fn staged_update_contracts_allow_different_release_labels() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("yinz");
    let mut peer = capabilities();
    peer.build_version = "a-different-release".into();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' '{}'\n",
        serde_json::to_string(&peer).unwrap()
    );
    yinz_test_support::write_warm_script(&executable, &script);
    validate_capabilities(&executable).unwrap();
}

#[test]
fn manual_source_commit_requires_pinned_digest_and_source_identity_capability() {
    let mut attached = Installation {
        host: "host".into(),
        executable: "/installed/yinz".into(),
        data_dir: "/installed/data".into(),
        running_version: "2.0.0".into(),
        installed_version: "2.0.0".into(),
        target: "x86_64-unknown-linux-gnu".into(),
        capabilities: capabilities(),
    };
    let expected = attached.clone();
    let release = update::Release {
        channel: Default::default(),
        tag_name: "2.0.0".into(),
        assets: vec![],
        source: Some(update::SourceRelease {
            commit: "a".repeat(40),
            artifacts: vec![yinz_types::update_client::SourceArtifact {
                target: attached.target.clone(),
                size: 1,
                sha256: "b".repeat(64),
                binary_sha256: "c".repeat(64),
            }],
        }),
    };
    attached.capabilities.source_update = true;
    for digest in [None, Some("d".repeat(64)), Some("b".repeat(64))] {
        attached.capabilities.source_binary_sha256 = digest;
        assert!(
            coordinator::manual_commit_matches(&release, &expected, &attached, true)
                .unwrap_err()
                .to_string()
                .contains("pinned source executable")
        );
    }
    attached.capabilities.source_binary_sha256 = Some("c".repeat(64));
    assert!(coordinator::manual_commit_matches(&release, &expected, &attached, true).unwrap());
    assert!(coordinator::manual_commit_matches(&release, &expected, &attached, false).is_err());
    attached.capabilities.source_update = false;
    assert!(coordinator::manual_commit_matches(&release, &expected, &attached, true).is_err());
    attached.capabilities.source_update = true;
    attached.target = "aarch64-unknown-linux-gnu".into();
    assert!(
        coordinator::manual_commit_matches(&release, &expected, &attached, true)
            .unwrap_err()
            .to_string()
            .contains("no pinned source artifact")
    );
    attached.target = expected.target.clone();
    let client = |id: u32| yinz_types::session_update::Client {
        native_update: false,
        native_remote: false,
        id: id.into(),
        supports_update: true,
        supports_source_update: true,
        resumed: None,
        configuration: String::new(),
        themes: None,
        mode: Default::default(),
    };
    for clients in [[client(1), client(2)], [client(2), client(1)]] {
        for bad_digest in [None, Some("d".repeat(64))] {
            let candidates =
                coordinator::manual_commit_candidates(&release, &expected, &clients, |id| {
                    let mut identity = attached.clone();
                    if id == 2.into() {
                        identity.capabilities.source_binary_sha256 = bad_digest.clone();
                    }
                    Ok(identity)
                });
            assert!(
                candidates.is_err(),
                "a valid peer must never hide an old executable"
            );
        }
        assert_eq!(
            coordinator::manual_commit_candidates(&release, &expected, &clients, |_| Ok(
                attached.clone()
            ))
            .unwrap(),
            clients.iter().map(|client| client.id).collect::<Vec<_>>()
        );
    }
    attached.host = "unrelated".into();
    assert!(!coordinator::manual_commit_matches(&release, &expected, &attached, false).unwrap());
}

/// The coordinator reads only the environment from the configuration, so a layout that was
/// removed since the source read it does not stop the update.
#[test]
fn an_update_configuration_may_name_a_removed_layout() {
    let text = r#"env { MODE "kept"; }
keybinds { normal { bind "Alt d" { NewTab { layout "gone"; }; }; }; }"#;
    let config = decode_configuration(&yinz_runtime::ConfigSearch::empty(), &text.into()).unwrap();
    assert_eq!(config.env.inner()["MODE"], "kept");
    assert_eq!(config.unresolved_layouts().len(), 1);
}
