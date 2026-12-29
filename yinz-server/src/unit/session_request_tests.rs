use super::capturing_os::CapturingOs;
use super::*;
use yinz_types::session_destination::{ClientRequest, Request, UNSUPPORTED_CLIENT};

fn request(token: &str) -> Request {
    Request {
        token: token.into(),
        request: ClientRequest::Inventory("picker".into()),
    }
}

#[test]
fn session_requests_reach_only_attached_clients_that_advertise_them() {
    let state = Arc::new(RwLock::new(SessionState::new()));
    let (older, current, detached) = {
        let mut state = state.write().unwrap();
        let older = state.new_client().unwrap();
        let current = state.new_client().unwrap();
        let detached = state.new_client().unwrap();
        state.attach_interactive(older, false);
        state.attach_interactive(current, true);
        (older, current, detached)
    };
    let data = Arc::new(RwLock::new(None));
    let capture = CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());

    for (client, refusal) in [
        (older, UNSUPPORTED_CLIENT),
        (detached, "The requesting client is no longer attached"),
    ] {
        let (reply, replies) = std::sync::mpsc::channel();
        route_session_request(client, request("refused"), reply, &mut os, &state, &data);
        // Answered before returning: the plugin never waits for a reply that cannot come.
        assert_eq!(replies.try_recv().unwrap(), Err(refusal.to_owned()));
    }
    assert!(state.read().unwrap().session_requests.is_empty());

    // A previous build can answer an inventory but cannot decode management requests.
    let (reply, replies) = std::sync::mpsc::channel();
    let management = Request {
        token: "bookmarks".into(),
        request: ClientRequest::Switch(
            yinz_types::session_destination::SwitchRequest::ListBookmarks,
        ),
    };
    route_session_request(current, management, reply, &mut os, &state, &data);
    assert!(replies
        .try_recv()
        .unwrap()
        .unwrap_err()
        .contains("Reattach"));

    let (reply, replies) = std::sync::mpsc::channel();
    route_session_request(current, request("forwarded"), reply, &mut os, &state, &data);
    assert!(replies.try_recv().is_err());
    assert!(state
        .read()
        .unwrap()
        .session_requests
        .contains_key(&(current, "forwarded".to_owned())));
    let sent = capture.server_to_client_messages.lock().clone();
    assert_eq!(
        sent,
        HashMap::from([(
            current,
            vec![ServerToClientMsg::SessionRequest(request("forwarded"))]
        )])
    );
}

#[test]
fn bookmark_manager_requires_a_newer_client_than_standalone_removal() {
    use yinz_types::session_destination::SwitchRequest;
    let state = Arc::new(RwLock::new(SessionState::new()));
    let client = {
        let mut state = state.write().unwrap();
        let client = state.new_client().unwrap();
        state.attach_interactive(client, true);
        state.update_client_assets.insert(
            client,
            CliAssets {
                supports_session_management: true,
                ..Default::default()
            },
        );
        client
    };
    let data = Arc::new(RwLock::new(None));
    let capture = CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    let mut send = |token: &str, operation| {
        let (tx, rx) = std::sync::mpsc::channel();
        let request = Request {
            token: token.into(),
            request: ClientRequest::Switch(operation),
        };
        route_session_request(client, request, tx, &mut os, &state, &data);
        rx
    };
    assert!(send("list", SwitchRequest::ListBookmarks)
        .try_recv()
        .is_err());
    let manager = SwitchRequest::ManageBookmarks { refresh: true };
    assert!(send("old", manager.clone())
        .try_recv()
        .unwrap()
        .unwrap_err()
        .contains("Reattach"));
    state
        .write()
        .unwrap()
        .update_client_assets
        .get_mut(&client)
        .unwrap()
        .supports_bookmark_manager = true;
    assert!(send("new", manager).try_recv().is_err());
    let sent = capture.server_to_client_messages.lock();
    assert_eq!(sent[&client].len(), 2);
    assert!(matches!(&sent[&client][1], ServerToClientMsg::SessionRequest(r) if r.token == "new"));
}

#[test]
fn leaving_or_watching_forgets_session_request_support() {
    let mut state = SessionState::new();
    let client = state.new_client().unwrap();
    state.attach_interactive(client, true);
    assert!(state.supports_session_requests(&client));
    state.convert_client_to_watcher(client);
    assert!(!state.supports_session_requests(&client));

    let client = state.new_client().unwrap();
    state.attach_interactive(client, true);
    state.remove_client(client);
    assert!(!state.supports_session_requests(&client));
}

#[test]
fn attachment_generation_pending_requests_finish_on_owner_loss_and_refusal() {
    let state = Arc::new(RwLock::new(SessionState::new()));
    let data = Arc::new(RwLock::new(None));
    let attach = |number| {
        let mut state = state.write().unwrap();
        state.next_client_id = Some(number);
        let id = state.new_client().unwrap();
        state.attach_interactive(id, true);
        id
    };
    let mut os: Box<dyn ServerOsApi> = Box::new(CapturingOs::default());
    let route = |owner, os: &mut Box<dyn ServerOsApi>| {
        let (sender, receiver) = std::sync::mpsc::channel();
        route_session_request(owner, request("same-token"), sender, os, &state, &data);
        receiver
    };
    let old = attach(1);
    let old_reply = route(old, &mut os);
    let new = attach(1);
    assert!(old_reply.try_recv().unwrap().is_err());
    let new_reply = route(new, &mut os);
    state.write().unwrap().remove_client(old);
    assert!(matches!(
        new_reply.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    state.write().unwrap().remove_client(new);
    assert!(new_reply.try_recv().unwrap().is_err());

    let sealed = attach(2);
    let capture = CapturingOs::default();
    *capture.refused.lock() = Some((sealed, 1, std::time::Instant::now()));
    os = Box::new(capture);
    assert!(route(sealed, &mut os).try_recv().unwrap().is_err());
    assert!(state.read().unwrap().session_requests.is_empty());
}

#[test]
fn a_url_opens_only_on_the_named_client_and_only_if_it_advertised_support() {
    let state = Arc::new(RwLock::new(SessionState::new()));
    let (older, current, sibling) = {
        let mut state = state.write().unwrap();
        let clients = [false, true, true].map(|supported| {
            let client = state.new_client().unwrap();
            state.attach_interactive(client, true);
            state.set_open_url_support(client, supported);
            client
        });
        clients.into()
    };
    let data = Arc::new(RwLock::new(None));
    let capture = CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    let url = "https://example.com/a";
    let mut open = |client| {
        publish_screen_output(
            ServerInstruction::OpenUrl(client, url.into()),
            &mut os,
            &state,
            &data,
            &mut HashMap::new(),
        )
        .unwrap()
    };
    open(older);
    open(current);
    state.write().unwrap().convert_client_to_watcher(sibling);
    open(sibling);
    assert_eq!(
        *capture.server_to_client_messages.lock(),
        HashMap::from([(
            current,
            vec![ServerToClientMsg::OpenUrl { url: url.into() }]
        )])
    );
}

use std::sync::mpsc::{channel, Receiver, TryRecvError};
use yinz_types::{session_update, update_client as uc};

type UpdateReceiver = Receiver<Result<uc::ClientReply, String>>;

fn participant(state: &mut SessionState, number: u32) -> ClientId {
    state.next_client_id = Some(number);
    let id = state.new_client().unwrap();
    state.attach_interactive(id, true);
    state.update_client_assets.insert(
        id,
        CliAssets {
            native_participant: Some(uc::NATIVE_PARTICIPANT_REVISION),
            retains_source_on_switch: true,
            ..Default::default()
        },
    );
    id
}

fn route_update(
    state: &Arc<RwLock<SessionState>>,
    client: ClientId,
    token: &str,
) -> UpdateReceiver {
    let (reply, rx) = channel();
    let mut os: Box<dyn ServerOsApi> = Box::new(CapturingOs::default());
    update::route_client_request(
        client,
        uc::Request {
            token: token.into(),
            request: uc::ClientRequest::Participant(uc::ParticipantRequest::Inventory),
        },
        reply,
        &mut os,
        state,
        &Arc::new(RwLock::new(None)),
    );
    rx
}

/// `--resume-client` restarts an attached client in the place of an original. If another client
/// had confirmed for that original before it left, the original's state is given out once more.
#[test]
fn restarting_a_client_as_a_confirmed_original_restores_that_original_again() {
    let operation = uuid::Uuid::new_v4().to_string();
    let originals = [7, 8].map(|id| (operation.clone(), ClientId::new(id)));
    let state = Arc::new(RwLock::new(SessionState::new()));
    let current = {
        let mut state = state.write().unwrap();
        let departed = participant(&mut state, 1);
        for original in &originals {
            state
                .pending_update_clients
                .insert(original.clone(), (Config::default(), InputMode::Locked));
            state.observe_resumed(departed, original.clone());
            assert!(state.take_update_restore(original, false).is_none());
        }
        state.remove_client(departed);
        participant(&mut state, 2)
    };
    let (reply, _rx) = channel();
    update::route_client_request(
        current,
        uc::Request {
            token: "restart".into(),
            request: uc::ClientRequest::Restart {
                operation,
                source_client: originals[0].1,
                executable: "/usr/bin/true".into(),
                target: Default::default(),
                native: None,
            },
        },
        reply,
        &mut (Box::new(CapturingOs::default()) as Box<dyn ServerOsApi>),
        &state,
        &Arc::new(RwLock::new(None)),
    );
    let mut state = state.write().unwrap();
    assert!(state.take_update_restore(&originals[0], false).is_some());
    assert!(state.take_update_restore(&originals[1], false).is_none());
}

#[test]
fn parked_update_restart_settles_on_source_exit() {
    let state = Arc::new(RwLock::new(SessionState::new()));
    let data = Arc::new(RwLock::new(None));
    let id = participant(&mut state.write().unwrap(), 1);
    let capture = CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    let request = uc::Request {
        token: "restart".into(),
        request: uc::ClientRequest::Restart {
            operation: uuid::Uuid::new_v4().to_string(),
            source_client: id,
            executable: "/usr/bin/true".into(),
            target: yinz_types::data::SessionConnection {
                name: Some("source".into()),
                ..Default::default()
            },
            native: Some(uc::NativeRestart { record: None }),
        },
    };
    let (reply, rx) = channel();
    update::route_client_request(id, request.clone(), reply, &mut os, &state, &data);
    assert_eq!(
        capture.server_to_client_messages.lock()[&id],
        [ServerToClientMsg::UpdateRequest(request)]
    );
    let other = route_update(&state, id, "inventory");
    handoff_session_switch(
        id,
        yinz_types::data::SessionConnection {
            name: Some("next".into()),
            ..Default::default()
        },
        &mut os,
        &state,
        &data,
    )
    .unwrap();
    assert!(state.read().unwrap().is_interactive(&id));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
    remove_client_and_flush_forwards(id, &mut os, &state, &data).unwrap();
    assert!(!state.read().unwrap().is_interactive(&id));
    for receiver in [rx, other] {
        assert_eq!(
            receiver.try_recv().unwrap(),
            Err(uc::DISCONNECTED_CLIENT.into())
        );
        assert_eq!(receiver.try_recv(), Err(TryRecvError::Disconnected));
    }
    let new = participant(&mut state.write().unwrap(), 1);
    let current = route_update(&state, new, "restart");
    let answer = uc::Reply {
        token: "restart".into(),
        result: Ok(uc::ClientReply::Pending),
    };
    let mut state = state.write().unwrap();
    state.update_requests.answer(id, answer.clone());
    state.remove_client(id);
    assert_eq!(current.try_recv(), Err(TryRecvError::Empty));
    state.update_requests.answer(new, answer.clone());
    assert_eq!(current.try_recv().unwrap(), answer.result);
}

#[test]
fn parked_update_supersession_watcher_and_shutdown_settle_exact_owner() {
    let state = Arc::new(RwLock::new(SessionState::new()));
    let old = participant(&mut state.write().unwrap(), 1);
    let first = route_update(&state, old, "one");
    let new = participant(&mut state.write().unwrap(), 1);
    assert_eq!(
        first.try_recv().unwrap(),
        Err(uc::DISCONNECTED_CLIENT.into())
    );
    let second = route_update(&state, new, "one");
    assert!(route_update(&state, new, "one")
        .try_recv()
        .unwrap()
        .unwrap_err()
        .contains("already pending"));
    state.write().unwrap().attach_interactive(new, false);
    assert_eq!(second.try_recv(), Err(TryRecvError::Empty));
    state.write().unwrap().convert_client_to_watcher(new);
    assert_eq!(
        second.try_recv().unwrap(),
        Err(uc::DISCONNECTED_CLIENT.into())
    );
    let last = participant(&mut state.write().unwrap(), 2);
    let final_reply = route_update(&state, last, "one");
    state.write().unwrap().update_requests.shutdown();
    assert!(final_reply
        .try_recv()
        .unwrap()
        .unwrap_err()
        .contains("shutting down"));
}

#[test]
fn parked_update_delivery_failure_invalidates_inventory_before_notifying() {
    let mut session = SessionState::new();
    session.update_startup_assets = Some(Default::default());
    let failed = participant(&mut session, 1);
    let survivor = participant(&mut session, 2);
    let state = Arc::new(RwLock::new(session));
    let data = Arc::new(RwLock::new(Some(session_shutdown_tests::empty_session())));
    let ids = {
        let state = state.clone();
        let data = data.clone();
        move || {
            let value = update::handle(
                session_update::Request {
                    token: "list".into(),
                    operation: uuid::Uuid::new_v4().to_string(),
                    command: session_update::Command::Inventory,
                },
                survivor,
                &state,
                &data,
            )
            .result
            .unwrap();
            value["clients"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["id"].as_u64().unwrap())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(ids(), [u64::from(failed.get()), u64::from(survivor.get())]);
    let other = route_update(&state, failed, "other");
    let (reply, rx) = channel();
    let rx = Arc::new(std::sync::Mutex::new(rx));
    let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observer = {
        let (rx, seen, state, ids) = (rx.clone(), seen.clone(), state.clone(), ids.clone());
        move |id| {
            assert_eq!(id, failed);
            assert_eq!(rx.lock().unwrap().try_recv(), Err(TryRecvError::Empty));
            assert!(state.read().unwrap().interactive_clients.contains(&id));
            assert_eq!(ids(), [u64::from(survivor.get())]);
            seen.store(true, std::sync::atomic::Ordering::Release);
        }
    };
    let mut os: Box<dyn ServerOsApi> = Box::new(CapturingOs {
        fail_client: Some(failed),
        on_remove: Some(Arc::new(observer)),
        ..Default::default()
    });
    update::route_client_request(
        failed,
        uc::Request {
            token: "failed".into(),
            request: uc::ClientRequest::Participant(uc::ParticipantRequest::Inventory),
        },
        reply,
        &mut os,
        &state,
        &data,
    );
    assert!(seen.load(std::sync::atomic::Ordering::Acquire));
    assert!(!state.read().unwrap().interactive_clients.contains(&failed));
    assert_eq!(ids(), [u64::from(survivor.get())]);
    assert!(rx
        .lock()
        .unwrap()
        .try_recv()
        .unwrap()
        .unwrap_err()
        .contains("deliver client update request"));
    assert_eq!(
        other.try_recv().unwrap(),
        Err(uc::DISCONNECTED_CLIENT.into())
    );
}

#[test]
fn remote_listing_requires_the_acting_clients_opt_in_and_matches_the_entire_reply() {
    use yinz_types::session_destination::{
        ClientReply, Destination, Entry, Inventory, Reply, SwitchRequest,
    };
    let state = Arc::new(RwLock::new(SessionState::new()));
    let [older, capable] = [false, true].map(|enabled| {
        let mut state = state.write().unwrap();
        let client = state.new_client().unwrap();
        state.attach_interactive(client, true);
        state.update_client_assets.insert(
            client,
            CliAssets {
                supports_session_requests: true,
                supports_session_management: !enabled,
                supports_bookmark_manager: !enabled,
                supports_remote_session_listing: enabled,
                supports_reserved_local_bookmark: !enabled,
                ..Default::default()
            },
        );
        client
    });
    let data = Arc::new(RwLock::new(None));
    let capture = CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    let mut route = |client, request| {
        let (tx, rx) = std::sync::mpsc::channel();
        route_session_request(client, request, tx, &mut os, &state, &data);
        rx
    };
    let answer = |client, token: &str, response| {
        state.write().unwrap().complete_session_request(
            client,
            Reply {
                token: token.into(),
                result: Ok(response),
            },
        );
    };
    let listing = Request {
        token: "token".into(),
        request: ClientRequest::Switch(SwitchRequest::ListRemote {
            id: "picker".into(),
            host: "box".into(),
        }),
    };
    assert!(route(older, listing.clone()).try_recv().unwrap().is_err());
    assert!(state.read().unwrap().session_requests.is_empty());
    let rx = route(capable, listing.clone());
    assert_eq!(
        *capture.server_to_client_messages.lock(),
        HashMap::from([(
            capable,
            vec![ServerToClientMsg::SessionRequest(listing.clone())]
        )])
    );
    let result = |id: &str, host: &str, destination: &str| ClientReply::RemoteSessions {
        id: id.into(),
        host: host.into(),
        entries: vec![Entry {
            destination: Destination::Remote(destination.into()),
            name: Some("work".into()),
            status: "Running".into(),
            current: false,
            saved: false,
        }],
    };
    let valid = result("picker", "box", "box");
    answer(older, "token", valid.clone());
    answer(capable, "wrong", valid.clone());
    assert!(matches!(
        rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    answer(capable, "token", valid.clone());
    assert_eq!(rx.try_recv().unwrap(), Ok(valid));
    for invalid in [
        result("other", "box", "box"),
        result("picker", "other", "other"),
        result("picker", "box", "other"),
        ClientReply::Complete,
    ] {
        let rx = route(capable, listing.clone());
        answer(capable, "token", invalid);
        assert!(rx.try_recv().unwrap().is_err());
    }
    for (client, enabled) in [(older, false), (capable, true)] {
        let rx = route(client, request("inventory"));
        answer(
            client,
            "inventory",
            ClientReply::Inventory(Inventory {
                current_machine: Destination::Local,
                entries: vec![],
                bookmarks: vec![],
                current_server_only: false,
                supports_remote_session_listing: !enabled,
                supports_reserved_local_bookmark: enabled,
            }),
        );
        let ClientReply::Inventory(inventory) = rx.try_recv().unwrap().unwrap() else {
            panic!("expected inventory")
        };
        assert_eq!(inventory.supports_remote_session_listing, enabled);
        assert_eq!(inventory.supports_reserved_local_bookmark, !enabled);
    }
}
