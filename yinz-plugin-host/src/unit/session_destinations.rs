use super::*;
use crate::response::DecodedResponse;
use serde_json::json;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::{PermissionType, PluginCommand, SessionInfo, SessionListSnapshot};

#[test]
fn inventory_deduplicates_only_the_current_machine_and_keeps_saved_sessions_on_it() {
    for current_machine in [
        Destination::Local,
        Destination::Remote("host-a".into()),
        Destination::CurrentServer,
    ] {
        let entry = |destination| Entry {
            destination,
            name: Some("same".into()),
            status: "Running".into(),
            current: false,
            saved: false,
        };
        let current = SessionInfo {
            name: "same".into(),
            is_current_session: true,
            ..Default::default()
        };
        let inventory = merge(
            SessionListSnapshot {
                live_sessions: vec![current],
                resurrectable_sessions: vec![
                    ("same".into(), Default::default()),
                    ("saved".into(), Default::default()),
                ],
            },
            Inventory {
                current_machine: current_machine.clone(),
                entries: vec![
                    entry(Destination::Local),
                    entry(Destination::Remote("host-a".into())),
                    entry(Destination::Remote("host-b".into())),
                ],
                bookmarks: Vec::new(),
                current_server_only: false,
                supports_remote_session_listing: false,
                supports_reserved_local_bookmark: false,
            },
        );
        assert_eq!(
            inventory.entries.len(),
            if current_machine == Destination::CurrentServer {
                5
            } else {
                4
            }
        );
        assert_eq!(
            inventory
                .entries
                .iter()
                .filter(|entry| entry.current)
                .count(),
            1
        );
        assert!(inventory
            .entries
            .iter()
            .filter(|entry| entry.destination != Destination::CurrentServer)
            .all(|entry| entry.destination != current_machine));
        let saved = inventory
            .entries
            .iter()
            .filter(|entry| entry.saved)
            .collect::<Vec<_>>();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].destination, Destination::CurrentServer);
    }
}

#[test]
fn switch_forwards_tagged_inventory() {
    let (server, requests) = channels::unbounded();
    let mut env = crate::test_env::test_env();
    env.generation = Some(42);
    env.senders.to_server = Some(SenderWithContext::new(server));
    *env.permissions.lock().unwrap() = Some([PermissionType::ChangeApplicationState].into());

    std::thread::scope(|scope| {
        let responder = scope.spawn(move || {
            answer_session_requests(
                requests,
                [2, 3].map(|client| {
                    (
                        client,
                        ClientRequest::Switch(SwitchRequest::Status("1:42:picker".into())),
                        Ok(ClientReply::Inventory(Inventory {
                            current_machine: Destination::Remote(format!("client-{client}")),
                            entries: vec![],
                            bookmarks: vec![Bookmark {
                                destination: Destination::Local,
                                name: "work".into(),
                                slot: 1,
                            }],
                            current_server_only: false,
                            supports_remote_session_listing: true,
                            supports_reserved_local_bookmark: true,
                        })),
                    )
                }),
            );
        });
        for client in [2, 3] {
            env.client_id = ClientId::new(client);
            env.builtin_sdk = client == 3;
            assert_ne!(env.client_id, env.owner_client_id);
            let reply = crate::yinz_exports::run_plugin_command(
                &mut env,
                PluginCommand::SwitchSessionDestination(SwitchRequest::Status("picker".into())),
            )
            .unwrap();
            let mut expected = json!({
                "Inventory": {
                    "current_machine": {"Remote": format!("client-{client}")},
                    "entries": [],
                    "current_server_only": false
                }
            });
            if env.builtin_sdk {
                expected["Inventory"]["supports_remote_session_listing"] = json!(true);
                expected["Inventory"]["supports_reserved_local_bookmark"] = json!(true);
                expected["Inventory"]["bookmarks"] =
                    json!([{"destination":"Local","name":"work","slot":1}]);
            }
            assert_eq!(reply, DecodedResponse::Json(expected));
        }
        responder.join().unwrap();
    });
}

#[test]
#[serial_test::serial(plugin_tests)]
fn get_session_inventory_returns_bare_merged_and_fallback() {
    use yinz_bus::{
        background_jobs::{background_jobs_main, session_scan_state, BackgroundJob},
        thread_bus::Bus,
    };

    let root = tempfile::tempdir().unwrap();
    let mut env = crate::test_env::test_env();
    env.paths = std::sync::Arc::new(
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap(),
    );
    std::fs::create_dir_all(env.paths.socket_dir()).unwrap();
    let (server, requests) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(server));
    env.generation = Some(42);
    *env.permissions.lock().unwrap() = Some([PermissionType::ReadApplicationState].into());

    if session_scan_state().is_none() {
        let (tx, rx) = channels::unbounded();
        SenderWithContext::new(tx)
            .send(BackgroundJob::Exit)
            .unwrap();
        background_jobs_main(
            Bus::new(vec![rx], None, None, None, None, None, None, None).or_sink(),
            None,
            true,
        )
        .unwrap();
    }
    let scan = session_scan_state().unwrap();
    let old_name = std::mem::replace(
        &mut *scan.current_session_name.lock().unwrap(),
        "live".into(),
    );
    let old_info = std::mem::replace(
        &mut *scan.current_session_info.lock().unwrap(),
        SessionInfo {
            name: "live".into(),
            ..Default::default()
        },
    );
    let (replies, responder) = std::thread::scope(|scope| {
        let responder = scope.spawn(move || {
            let inventory = Inventory {
                current_machine: Destination::Local,
                entries: vec![
                    Entry {
                        destination: Destination::Local,
                        name: Some("live".into()),
                        status: "Stale".into(),
                        current: false,
                        saved: false,
                    },
                    Entry {
                        destination: Destination::Remote("dev-box".into()),
                        name: Some("remote".into()),
                        status: "Running".into(),
                        current: false,
                        saved: false,
                    },
                ],
                bookmarks: vec![Bookmark {
                    destination: Destination::Local,
                    name: "live".into(),
                    slot: 1,
                }],
                current_server_only: false,
                supports_remote_session_listing: true,
                supports_reserved_local_bookmark: true,
            };
            answer_session_requests(
                requests,
                [
                    (
                        2,
                        ClientRequest::Inventory("1:42:picker".into()),
                        Ok(ClientReply::Inventory(inventory.clone())),
                    ),
                    (
                        4,
                        ClientRequest::Inventory("1:42:picker".into()),
                        Ok(ClientReply::Inventory(inventory)),
                    ),
                    (
                        3,
                        ClientRequest::Inventory("1:42:picker".into()),
                        Err(UNSUPPORTED_CLIENT.into()),
                    ),
                ],
            );
        });
        let replies = [2, 4, 3].map(|client| {
            env.builtin_sdk = client != 2;
            env.client_id = ClientId::new(client);
            crate::yinz_exports::run_plugin_command(
                &mut env,
                PluginCommand::GetSessionInventory("picker".into()),
            )
        });
        (replies, responder.join())
    });
    *scan.current_session_name.lock().unwrap() = old_name;
    *scan.current_session_info.lock().unwrap() = old_info;
    responder.unwrap();

    let [merged, builtin, fallback] = replies;
    let DecodedResponse::Json(builtin) = builtin.unwrap() else {
        panic!("expected inventory")
    };
    assert_eq!(builtin["supports_remote_session_listing"], json!(true));
    assert_eq!(builtin["supports_reserved_local_bookmark"], json!(true));
    assert_eq!(builtin["entries"][1]["destination"], json!("CurrentServer"));
    assert_eq!(
        merged.unwrap(),
        DecodedResponse::Json(json!({
            "current_machine": "Local", "current_server_only": false,
            "entries": [
                {"destination": {"Remote": "dev-box"}, "name": "remote",
                 "status": "Running", "current": false, "saved": false},
                {"destination": "CurrentServer", "name": "live",
                 "status": "Current session", "current": true, "saved": false}
            ]
        }))
    );
    assert_eq!(
        fallback.unwrap(),
        DecodedResponse::Json(json!({
            "current_machine": "CurrentServer", "current_server_only": true,
            "entries": [
                {"destination": "CurrentServer", "name": "live",
                 "status": "Current session", "current": true, "saved": false}
            ]
        }))
    );
}

fn answer_session_requests<const N: usize>(
    requests: channels::Receiver<(ServerInstruction, yinz_types::diagnostics::ErrorContext)>,
    cases: [(u32, ClientRequest, Result<ClientReply, String>); N],
) {
    let mut tokens = std::collections::HashSet::new();
    for (expected_client, expected_request, result) in cases {
        let ServerInstruction::SessionRequest {
            client,
            request,
            reply,
        } = requests
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .0
        else {
            panic!("expected client-scoped session request");
        };
        assert_eq!(client, ClientId::new(expected_client));
        assert_eq!(request.request, expected_request);
        assert!(!request.token.is_empty());
        assert!(tokens.insert(request.token));
        reply.send(result).unwrap();
    }
}

#[test]
fn requests_use_the_acting_client_and_unique_reply_tokens() {
    use yinz_runtime::channels::{self, SenderWithContext};
    let (server, requests) = channels::unbounded();
    let worker = std::thread::spawn(move || {
        let mut tokens = std::collections::HashSet::new();
        for expected in [2, 3] {
            let (instruction, _) = requests
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let ServerInstruction::SessionRequest {
                client,
                request,
                reply,
            } = instruction
            else {
                panic!("expected client-scoped session request");
            };
            assert_eq!(client, crate::ClientId::new(expected));
            assert!(tokens.insert(request.token));
            reply
                .send(Ok(ClientReply::Inventory(Inventory {
                    current_machine: Destination::Remote(format!("host-{expected}")),
                    entries: vec![],
                    bookmarks: Vec::new(),
                    current_server_only: false,
                    supports_remote_session_listing: false,
                    supports_reserved_local_bookmark: false,
                })))
                .unwrap();
        }
    });
    let mut env = crate::test_env::test_env();
    env.senders.to_server = Some(SenderWithContext::new(server));
    for client in [2, 3] {
        env.client_id = crate::ClientId::new(client);
        assert_ne!(env.client_id, env.owner_client_id);
        let id = scoped_id(&env, "picker").unwrap();
        let reply = request(&mut env, ClientRequest::Inventory(id)).unwrap();
        assert_eq!(
            reply,
            ClientReply::Inventory(Inventory {
                current_machine: Destination::Remote(format!("host-{client}")),
                entries: vec![],
                bookmarks: Vec::new(),
                current_server_only: false,
                supports_remote_session_listing: false,
                supports_reserved_local_bookmark: false,
            })
        );
    }
    worker.join().unwrap();
    assert!(scoped_id(&env, "").is_err());
    assert!(scoped_id(&env, &"x".repeat(129)).is_err());
}

#[test]
fn only_bundled_plugins_can_manage_client_sessions_and_bookmarks() {
    let mut env = crate::test_env::test_env();
    env.builtin_sdk = false;
    for operation in [
        SwitchRequest::ListRemote {
            id: "id".into(),
            host: "box".into(),
        },
        SwitchRequest::ListBookmarks,
        SwitchRequest::ManageBookmarks { refresh: true },
        SwitchRequest::AssignBookmark {
            bookmark: Bookmark {
                destination: Destination::Local,
                name: "work".into(),
                slot: 1,
            },
            expected: None,
        },
        SwitchRequest::MoveBookmark {
            bookmark: Bookmark {
                destination: Destination::Local,
                name: "work".into(),
                slot: 1,
            },
            slot: 2,
            expected: None,
        },
        SwitchRequest::RemoveBookmark(Bookmark {
            destination: Destination::Local,
            name: "work".into(),
            slot: 1,
        }),
        SwitchRequest::NewRemote {
            id: "id".into(),
            host: "box".into(),
            name: None,
        },
    ] {
        assert!(switch(&mut env, operation)
            .unwrap_err()
            .to_string()
            .contains("Only bundled plugins"));
    }
}

#[test]
fn preparation_ownership_requires_a_confirmed_rejection_or_completion() {
    use yinz_runtime::channels::{self, SenderWithContext};
    let (server, requests) =
        channels::unbounded::<(ServerInstruction, yinz_types::diagnostics::ErrorContext)>();
    let worker = std::thread::spawn(move || {
        for result in [
            Ok(ClientReply::Pending),
            Err("already pending".into()),
            Err("already pending".into()),
            Err("cancel failed".into()),
            Ok(ClientReply::Pending),
            Ok(ClientReply::Complete),
            Ok(ClientReply::Pending),
            Ok(ClientReply::Complete),
        ] {
            let ServerInstruction::SessionRequest { reply, .. } = requests
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .0
            else {
                panic!("expected session request")
            };
            reply.send(result).unwrap();
        }
    });
    let mut env = crate::test_env::test_env();
    env.senders.to_server = Some(SenderWithContext::new(server));
    let prepare = |id: &str| SwitchRequest::Prepare {
        id: id.into(),
        target: SwitchTarget {
            destination: Destination::Local,
            name: "target".into(),
            saved: false,
        },
    };
    for (operation, succeeds, owned) in [
        (
            SwitchRequest::NewRemote {
                id: "pending".into(),
                host: "box".into(),
                name: None,
            },
            true,
            true,
        ),
        (prepare("pending"), false, true),
        (prepare("rejected"), false, true),
        (SwitchRequest::Cancel("pending".into()), false, true),
        (SwitchRequest::Commit("pending".into()), true, true),
        (SwitchRequest::Cancel("pending".into()), true, false),
        (prepare("pending"), true, true),
        (SwitchRequest::Commit("pending".into()), true, false),
    ] {
        assert_eq!(
            request(&mut env, ClientRequest::Switch(operation)).is_ok(),
            succeeds
        );
        let expected = if owned {
            [(env.client_id, "pending".into())].into()
        } else {
            Default::default()
        };
        assert_eq!(env.session_preparations, expected);
    }
    worker.join().unwrap();
}

#[test]
fn timed_out_preparation_is_still_cancelled_on_its_original_client() {
    use yinz_runtime::channels::{self, SenderWithContext};
    let (server, requests) =
        channels::unbounded::<(ServerInstruction, yinz_types::diagnostics::ErrorContext)>();
    let worker = std::thread::spawn(move || {
        let ServerInstruction::SessionRequest {
            client,
            request,
            reply,
        } = requests
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .0
        else {
            panic!("expected preparation")
        };
        let ClientRequest::Switch(SwitchRequest::Prepare { id, .. }) = request.request else {
            panic!("expected preparation")
        };
        let ServerInstruction::SessionRequest {
            client: cancelled_client,
            request,
            ..
        } = requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
            .0
        else {
            panic!("expected cancellation")
        };
        assert_eq!(cancelled_client, client);
        assert_eq!(
            request.request,
            ClientRequest::Switch(SwitchRequest::Cancel(id))
        );
        assert!(reply.send(Ok(ClientReply::Pending)).is_err());
    });
    let mut env = crate::test_env::test_env();
    env.generation = Some(42);
    env.client_id = ClientId::new(2);
    env.senders.to_server = Some(SenderWithContext::new(server));
    let id = scoped_id(&env, "pending").unwrap();
    let result = request(
        &mut env,
        ClientRequest::Switch(SwitchRequest::Prepare {
            id,
            target: SwitchTarget {
                destination: Destination::Local,
                name: "target".into(),
                saved: false,
            },
        }),
    );
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("client did not answer"));
    assert_eq!(env.session_preparations.len(), 1);
    env.client_id = ClientId::new(3);
    cancel_preparations(&mut env);
    assert!(env.session_preparations.is_empty());
    worker.join().unwrap();
}

#[test]
fn unsupported_client_falls_back_to_current_server_sessions() {
    use yinz_runtime::channels::{self, SenderWithContext};
    let (server, requests) =
        channels::unbounded::<(ServerInstruction, yinz_types::diagnostics::ErrorContext)>();
    let worker = std::thread::spawn(move || {
        for _ in 0..3 {
            let ServerInstruction::SessionRequest { reply, .. } = requests
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .0
            else {
                panic!("expected session request")
            };
            reply.send(Err(UNSUPPORTED_CLIENT.into())).unwrap();
        }
    });
    let mut env = crate::test_env::test_env();
    env.senders.to_server = Some(SenderWithContext::new(server));
    let id = scoped_id(&env, "picker").unwrap();
    assert_eq!(
        client_inventory(&mut env, id).unwrap(),
        Inventory {
            current_machine: Destination::CurrentServer,
            entries: vec![],
            bookmarks: Vec::new(),
            current_server_only: true,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
        }
    );
    // There is nothing to cancel on a client that cannot prepare a switch.
    assert_eq!(
        crate::response::granted(
            &yinz_types::data::CommandType::SwitchSessionDestination,
            switch(&mut env, SwitchRequest::Cancel("picker".into())).unwrap()
        )
        .unwrap()
        .expect_json(),
        serde_json::json!("Complete")
    );
    let reply = switch(
        &mut env,
        SwitchRequest::Prepare {
            id: "picker".into(),
            target: SwitchTarget {
                destination: Destination::CurrentServer,
                name: "target".into(),
                saved: false,
            },
        },
    )
    .unwrap_err();
    assert_eq!(reply.to_string(), UNSUPPORTED_CLIENT);
    assert!(env.session_preparations.is_empty());
    worker.join().unwrap();
}

#[test]
fn listing_scopes_the_request_and_returns_the_original_id_without_preparing() {
    let (server, requests) = channels::unbounded();
    let mut env = crate::test_env::test_env();
    env.senders.to_server = Some(SenderWithContext::new(server));
    env.client_id = ClientId::new(2);
    env.generation = Some(42);
    env.builtin_sdk = true;
    let listing = |id: &str| SwitchRequest::ListRemote {
        id: id.into(),
        host: "box".into(),
    };
    let response = |id: &str| ClientReply::RemoteSessions {
        id: id.into(),
        host: "box".into(),
        entries: vec![],
    };
    std::thread::scope(|scope| {
        scope.spawn(move || {
            answer_session_requests(
                requests,
                [(
                    2,
                    ClientRequest::Switch(listing("1:42:picker")),
                    Ok(response("1:42:picker")),
                )],
            )
        });
        let TypedReply::SessionSwitch(reply) = switch(&mut env, listing("picker")).unwrap() else {
            panic!("expected tagged listing")
        };
        assert_eq!(reply, response("picker"));
        assert!(env.session_preparations.is_empty());
    });
}
