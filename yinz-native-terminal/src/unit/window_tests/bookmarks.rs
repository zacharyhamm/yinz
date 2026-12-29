use super::*;
use std::fs;
use yinz_types::session_destination::{Bookmark, Inventory};

fn local(slot: u8, name: &str) -> Bookmark {
    Bookmark {
        slot,
        destination: Destination::Local,
        name: name.into(),
    }
}

fn request(source: &mut Source, operation: SwitchRequest) -> Answer {
    ask(source, ClientRequest::Switch(operation))
}

fn assign(source: &mut Source, bookmark: Bookmark, expected: Option<Bookmark>) {
    assert_eq!(
        request(source, SwitchRequest::AssignBookmark { bookmark, expected }),
        Ok(ClientReply::Complete)
    );
}

fn manager(source: &mut Source, refresh: bool) -> Inventory {
    let ClientReply::Inventory(inventory) =
        request(source, SwitchRequest::ManageBookmarks { refresh }).unwrap()
    else {
        panic!("expected the manager inventory")
    };
    inventory
}

fn finish_checks(source: &mut Source) {
    source.pump("bookmark checks", |app| !app.bookmark_checks.checking());
}

fn list(source: &Source) -> Vec<Bookmark> {
    let mut list = bookmarks::load(source.app.paths.data_dir()).unwrap();
    list.sort_by_key(|b| b.slot);
    list
}

#[test]
fn cancelling_during_local_discovery_leaves_legacy_bookmarks_untouched() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let mut source = Source::on_host(
        thread.name().unwrap(),
        Mode::Relay,
        &Replacements::default(),
    );
    seed(&source, &[remote(1, "one"), local(2, "work")]);
    let file = source.app.paths.data_dir().join("session-bookmarks.json");
    let original = fs::read(&file).unwrap();
    fs::create_dir_all(source.app.paths.socket_dir()).unwrap();
    let listener =
        std::os::unix::net::UnixListener::bind(source.app.paths.socket_dir().join("work")).unwrap();
    bookmark_key(&mut source, "1");
    let mut probe = RemotePeer::new(listener.accept().unwrap().0);
    assert_eq!(probe.recv(), ClientToServerMsg::ConnStatus);
    source.escape();
    probe.send(advertisement(None));
    // The cancelled reader finishes opening, then releases the unused attachment.
    let mut peer = RemotePeer::new(listener.accept().unwrap().0);
    assert!(matches!(
        peer.recv(),
        ClientToServerMsg::AttachClient { .. }
    ));
    while peer.recv() != ClientToServerMsg::ClientExited {}
    source.assert_unswitched();
    assert_eq!(fs::read(file).unwrap(), original);
    source.finish();
}

#[test]
fn a_failed_first_local_attachment_preserves_the_editable_bookmark() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let mut source = Source::on_host(
        thread.name().unwrap(),
        Mode::Relay,
        &Replacements::default(),
    );
    let local_session = LocalSession::start(&source, "work");
    let old = [local(2, "work"), remote(3, "other")];
    seed(&source, &old);
    bookmark_key(&mut source, "1");
    let (mut peer, _) = local_session.open(&mut source);
    negotiate_local(&mut source, &mut peer);
    assert_eq!(list(&source), old);
    peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error("rejected".into()),
    });
    source.pump("failed first attachment", |app| {
        app.pending_switch.is_none()
    });
    source.assert_unswitched();
    assert_eq!(list(&source), old);
    source.finish();
}

#[test]
fn a_competing_window_can_reserve_one_while_discovery_attaches() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let mut source = Source::on_host(
        thread.name().unwrap(),
        Mode::Relay,
        &Replacements::default(),
    );
    let local_session = LocalSession::start(&source, "work");
    seed(&source, &[local(2, "work")]);
    bookmark_key(&mut source, "1");
    let (mut peer, _) = local_session.open(&mut source);
    negotiate_local(&mut source, &mut peer);
    let mut other = Source::local();
    other.app.paths = source.app.paths.clone();
    other.app.initialize_local_bookmark();
    peer.send(destination_frame());
    source.pump("the selected local session", |app| {
        app.session_label() == "work"
    });
    assert_eq!(list(&source), [local(1, "source"), local(2, "work")]);
    source.follow(peer);
    other.finish();
    source.finish();
}

#[test]
fn startup_reserves_one_and_preserves_an_existing_local_choice() {
    let mut source = local_source();
    let home = local(1, "source");
    assert_eq!(list(&source), std::slice::from_ref(&home));
    bookmark_key(&mut source, "1");
    assert!(source.app.pending_switch.is_none());
    let other = local(2, "other");
    assign(&mut source, other.clone(), None);
    for edit in [
        SwitchRequest::RemoveBookmark(home.clone()),
        SwitchRequest::AssignBookmark {
            bookmark: local(2, "source"),
            expected: Some(other.clone()),
        },
        SwitchRequest::AssignBookmark {
            bookmark: local(1, "new"),
            expected: Some(home.clone()),
        },
        SwitchRequest::MoveBookmark {
            bookmark: home.clone(),
            slot: 3,
            expected: None,
        },
        SwitchRequest::MoveBookmark {
            bookmark: other.clone(),
            slot: 1,
            expected: Some(home.clone()),
        },
    ] {
        assert!(request(&mut source, edit).unwrap_err().contains("reserved"));
    }
    let mut second = Source::local();
    second.app.paths = source.app.paths.clone();
    second.app.args.session_name = Some("other".into());
    second.app.initialize_local_bookmark();
    second.app.bookmark_tick(Instant::now());
    finish_checks(&mut second);
    tick(&mut second);
    assert_eq!(list(&second), [home, other]);
    assert!(second.app.bookmark_checks.notice.is_none());
    second.finish();
    source.finish();
}

#[test]
fn legacy_slots_shift_once_through_the_first_gap_and_reuse_the_current_local_session() {
    let source = Source::local_with_bookmarks(&[
        remote(2, "two"),
        remote(1, "one"),
        local(7, "source"),
        remote(4, "four"),
    ]);
    let expected = [
        local(1, "source"),
        remote(2, "one"),
        remote(3, "two"),
        remote(4, "four"),
    ];
    assert_eq!(list(&source), expected);
    let file = source.app.paths.data_dir().join("session-bookmarks.json");
    let migrated = fs::read(&file).unwrap();
    let mut second = Source::local();
    second.app.paths = source.app.paths.clone();
    second.app.initialize_local_bookmark();
    second.app.bookmark_tick(Instant::now());
    assert_eq!(list(&second), expected);
    assert_eq!(fs::read(file).unwrap(), migrated);
    assert!(request(&mut second, SwitchRequest::RemoveBookmark(remote(2, "two"))).is_err());
    second.finish();
    source.finish();
}

fn nine_remote_bookmarks() -> Vec<Bookmark> {
    (1..=9)
        .map(|slot| remote(slot, &format!("remote-{slot}")))
        .collect()
}

#[test]
fn full_legacy_list_reuses_the_selected_local_slot_before_shifting() {
    let mut old = nine_remote_bookmarks();
    old[3] = local(4, "source");
    let source = Source::local_with_bookmarks(&old);
    old[3].slot = 1;
    for bookmark in &mut old[..3] {
        bookmark.slot += 1;
    }
    old.sort_by_key(|b| b.slot);
    assert_eq!(list(&source), old);
    source.finish();
}

#[test]
fn nine_remote_bookmarks_keep_original_shortcuts_until_an_offline_clear() {
    let mut old = nine_remote_bookmarks();
    let original = serde_json::to_vec(&old).unwrap();
    let mut source = Source::local_with_bookmarks(&old);
    let file = source.app.paths.data_dir().join("session-bookmarks.json");
    let notice = source.app.switch_notice.clone().unwrap();
    assert!(notice.contains("Cannot reserve bookmark 1"));
    assert!(notice.contains("Ctrl+Shift+Alt+2–9"));
    source.assert_notice(&notice);
    assert_eq!(list(&source), old[1..]);

    let attempts = Replacements::default();
    route::answer_with(attempts.reattach());
    bookmark_key(&mut source, "9");
    source.pump("offline bookmark", |app| app.switch_notice.is_some());
    assert_eq!(*attempts.names.lock().unwrap(), ["remote-9"]);
    assert_eq!(fs::read(&file).unwrap(), original);

    let clear = keyboard::Press::new(
        Key::Character("9".into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::ALT,
    );
    source.app.key_pressed(&clear, false).unwrap();
    old.pop();
    for bookmark in &mut old {
        bookmark.slot += 1;
    }
    assert_eq!(fs::read(file).unwrap(), serde_json::to_vec(&old).unwrap());
    assert_eq!(list(&source), old);
    bookmark_key(&mut source, "1");
    old.insert(0, local(1, "source"));
    assert_eq!(list(&source), old);
    source.finish();
}

#[test]
fn full_legacy_list_follows_a_hidden_rename_before_clearing_a_slot() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let mut source = Source::on_host(
        thread.name().unwrap(),
        Mode::Relay,
        &Replacements::default(),
    );
    let remote_id = source.app.connection_id;
    let mut saved = nine_remote_bookmarks();
    saved[0] = Bookmark {
        destination: Destination::Remote("host".into()),
        ..remote(1, "old")
    };
    seed(&source, &saved);
    source
        .peer
        .send(ServerToClientMsg::RenamedSession { name: "new".into() });
    source.pump("remote rename", |app| app.session_label() == "new");
    saved[0].name = "new".into();
    let file = source.app.paths.data_dir().join("session-bookmarks.json");
    let persisted = || serde_json::from_slice::<Vec<Bookmark>>(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(persisted(), saved);
    assert_eq!(manager(&mut source, false).bookmarks, saved[1..]);

    let clear = keyboard::Press::new(
        Key::Character("4".into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::ALT,
    );
    source.app.key_pressed(&clear, false).unwrap();
    saved.remove(3);
    for bookmark in &mut saved[..3] {
        bookmark.slot += 1;
    }
    assert_eq!(persisted(), saved);
    let remote = move_to_next(&mut source);
    assert_eq!(source.app.session_label(), "next");
    bookmark_key(&mut source, "2");
    assert_eq!(source.app.connection_id, remote_id);
    assert_eq!(source.app.session_label(), "new");
    source.follow(remote);
    source.finish();
}

#[test]
fn full_legacy_list_does_not_queue_a_rename_to_a_hidden_target() {
    let mut source = Source::local();
    let saved = nine_remote_bookmarks();
    seed(&source, &saved);
    // The locked writer cannot reject the collision until retry. The window
    // must keep shortcut 2 pointing at its original name in the meantime.
    let lock = hold_lock(&source);
    let machine = &saved[0].destination;
    source
        .app
        .bookmark_renames
        .follow(&source.app.paths, machine, "remote-2", "remote-1");
    assert!(source.app.bookmarked(machine, "remote-2"));
    assert!(!source.app.bookmarked(machine, "remote-1"));
    drop(lock);
    source.finish();
}

#[test]
fn full_legacy_list_checks_the_palette_target_before_shifting_into_its_slot() {
    let mut old = nine_remote_bookmarks();
    old[6] = local(7, "other");
    let mut source = Source::local_with_bookmarks(&old);
    let file = source.app.paths.data_dir().join("session-bookmarks.json");
    let ClientReply::Inventory(inventory) =
        request(&mut source, SwitchRequest::ListBookmarks).unwrap()
    else {
        panic!("expected the bookmark list")
    };
    assert_eq!(inventory.bookmarks, old[1..]);
    let displayed = manager(&mut source, true).bookmarks;
    assert_eq!(displayed, old[1..]);
    let remove = SwitchRequest::RemoveBookmark(displayed[2].clone());
    let lock = hold_lock(&source);
    assert!(request(&mut source, remove.clone())
        .unwrap_err()
        .contains("lock"));
    drop(lock);
    assert!(request(
        &mut source,
        SwitchRequest::RemoveBookmark(remote(4, "remote-3"))
    )
    .unwrap_err()
    .contains("changed"));
    assert!(request(&mut source, SwitchRequest::RemoveBookmark(old[0].clone())).is_err());
    assert_eq!(fs::read(&file).unwrap(), serde_json::to_vec(&old).unwrap());

    assert_eq!(
        request(&mut source, remove.clone()),
        Ok(ClientReply::Complete)
    );
    old.remove(3);
    for bookmark in &mut old[..3] {
        bookmark.slot += 1;
    }
    assert!(request(&mut source, remove)
        .unwrap_err()
        .contains("changed"));
    assert_eq!(list(&source), old);
    assert_eq!(fs::read(file).unwrap(), serde_json::to_vec(&old).unwrap());
    source.finish();
}

#[test]
fn legacy_list_with_a_gap_removes_the_projected_target() {
    let mut source = Source::local();
    seed(&source, &[remote(1, "one"), remote(2, "two")]);
    let displayed = manager(&mut source, false).bookmarks;
    assert_eq!(displayed, [remote(2, "one"), remote(3, "two")]);
    assert_eq!(
        request(
            &mut source,
            SwitchRequest::RemoveBookmark(displayed[0].clone())
        ),
        Ok(ClientReply::Complete)
    );
    assert_eq!(list(&source), [remote(3, "two")]);
    source.finish();
}

#[test]
fn full_list_swaps_atomically_and_stale_windows_cannot_overwrite_either_end() {
    let mut first = Source::local();
    let mut second = Source::local();
    second.app.paths = first.app.paths.clone();
    let two = local(2, "original");
    assign(&mut first, two.clone(), None);
    let stale = manager(&mut second, false).bookmarks.remove(1);
    let move_to = |slot, expected| SwitchRequest::MoveBookmark {
        bookmark: stale.clone(),
        slot,
        expected,
    };
    let replaced = local(2, "replacement");
    assign(&mut first, replaced.clone(), Some(two.clone()));
    assert!(request(&mut second, move_to(5, None))
        .unwrap_err()
        .contains("changed"));
    assert!(request(
        &mut second,
        SwitchRequest::AssignBookmark {
            bookmark: local(2, "mine"),
            expected: Some(two.clone())
        }
    )
    .is_err());
    assert_eq!(
        request(
            &mut first,
            SwitchRequest::MoveBookmark {
                bookmark: replaced,
                slot: 5,
                expected: None
            }
        ),
        Ok(ClientReply::Complete)
    );
    assert_eq!(list(&first), [local(1, "source"), local(5, "replacement")]);
    assign(&mut first, two.clone(), None);
    for slot in (3..=9).filter(|slot| *slot != 5) {
        assign(&mut first, local(slot, &format!("session-{slot}")), None);
    }
    let mut all = list(&first);
    assert_eq!(all.len(), 9);
    assert!(request(&mut second, move_to(9, None)).is_err());
    assert!(request(&mut second, move_to(9, Some(local(9, "wrong")))).is_err());
    assert!(request(
        &mut second,
        SwitchRequest::AssignBookmark {
            bookmark: local(3, "original"),
            expected: Some(all[2].clone())
        }
    )
    .is_err());
    assert_eq!(list(&first), all);
    assert_eq!(
        request(&mut first, move_to(9, Some(all[8].clone()))),
        Ok(ClientReply::Complete)
    );
    all.swap(1, 8);
    all[1].slot = 2;
    all[8].slot = 9;
    let mut reopened = Source::local();
    reopened.app.paths = first.app.paths.clone();
    assert_eq!(list(&reopened), all);
    let inventory = poll_picker(&mut reopened);
    assert_eq!(
        inventory
            .bookmarks
            .iter()
            .find(|b| b.name == "original")
            .unwrap()
            .slot,
        9
    );
    reopened.finish();
    second.finish();
    first.finish();
}

#[test]
fn moving_and_renaming_a_parked_bookmark_keeps_its_reader_until_replacement() {
    let (mut source, mut old) = parked_editable();
    let id = source.app.parked[0].pending.id;
    let stored = list(&source).remove(1);
    assert_eq!(
        request(
            &mut source,
            SwitchRequest::MoveBookmark {
                bookmark: stored,
                slot: 6,
                expected: None
            }
        ),
        Ok(ClientReply::Complete)
    );
    assert_eq!(source.app.parked[0].pending.id, id);
    old.send(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    source.pump("parked rename", |app| app.parked_match("renamed"));
    let renamed = local(6, "renamed");
    assert_eq!(list(&source), [local(1, "home"), renamed.clone()]);
    let next = local(6, "next");
    assign(&mut source, next, Some(renamed));
    assert!(source.app.parked.is_empty());
    assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
    source
        .peer
        .send(ServerToClientMsg::RenamedSession { name: "new".into() });
    source.pump("active rename", |app| app.session_label() == "new");
    assert_eq!(list(&source), [local(1, "home"), local(6, "new")]);
    assign(&mut source, local(7, "taken"), None);
    source.peer.send(ServerToClientMsg::RenamedSession {
        name: "taken".into(),
    });
    source.pump("ambiguous rename", |app| app.session_label() == "taken");
    assert_eq!(
        list(&source),
        [local(1, "home"), local(6, "new"), local(7, "taken")]
    );
    source.finish();
}

fn hold_lock(source: &Source) -> fs::File {
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(source.app.paths.data_dir().join(".session-bookmarks.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    lock
}

#[test]
fn active_and_parked_renames_survive_a_busy_lock_and_an_unrelated_edit() {
    let mut source = local_source();
    seed(&source, &[local(1, "home")]);
    bookmark_key(&mut source, "b");
    let mut old = move_to_next(&mut source);
    bookmark_key(&mut source, "b");
    let lock = hold_lock(&source);
    source.peer.send(ServerToClientMsg::RenamedSession {
        name: "visible".into(),
    });
    old.send(ServerToClientMsg::RenamedSession {
        name: "intermediate".into(),
    });
    old.send(ServerToClientMsg::RenamedSession {
        name: "background".into(),
    });
    source.pump("both renames", |app| {
        app.session_label() == "visible" && app.parked_match("background")
    });
    source.assert_live();
    manager(&mut source, true);
    finish_checks(&mut source);
    tick(&mut source);
    assert_eq!(
        list(&source),
        [local(1, "home"), local(2, "source"), local(3, "next")]
    );
    assert!(source.app.parked_match("background"));
    drop(lock);
    assign(&mut source, local(4, "extra"), None);
    assert_eq!(
        request(
            &mut source,
            SwitchRequest::MoveBookmark {
                bookmark: local(2, "source"),
                slot: 5,
                expected: None,
            }
        ),
        Ok(ClientReply::Complete)
    );
    assert!(source.app.parked_match("background"));
    tick(&mut source);
    assert_eq!(
        list(&source),
        [
            local(1, "home"),
            local(3, "visible"),
            local(4, "extra"),
            local(5, "background")
        ]
    );
    assert!(source.app.parked_match("background"));
    source.finish();
}

#[test]
fn toggling_before_a_rename_retry_removes_the_original_slot() {
    let mut source = with_editable_bookmark();
    let lock = hold_lock(&source);
    source
        .peer
        .send(ServerToClientMsg::RenamedSession { name: "new".into() });
    source.pump("active rename", |app| app.session_label() == "new");
    let entries = manager(&mut source, true).entries;
    assert_eq!(entries[1].status, "Current");
    drop(lock);
    bookmark_key(&mut source, "b");
    assert_eq!(list(&source), [local(1, "home")]);
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "home")]);
    source.finish();
}

#[test]
fn rename_retry_respects_replacements_and_a_newly_occupied_destination() {
    let mut source = with_editable_bookmark();
    let mut other = Source::local();
    other.app.paths = source.app.paths.clone();
    let mut old = move_to_next(&mut source);
    bookmark_key(&mut source, "b");
    let lock = hold_lock(&source);
    old.send(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    source.peer.send(ServerToClientMsg::RenamedSession {
        name: "taken".into(),
    });
    source.pump("pending renames", |app| {
        app.parked_match("renamed") && app.session_label() == "taken"
    });
    drop(lock);
    assign(&mut other, local(2, "other"), Some(local(2, "source")));
    assign(&mut other, local(4, "taken"), None);
    tick(&mut source);
    assert_eq!(
        list(&source),
        [
            local(1, "home"),
            local(2, "other"),
            local(3, "next"),
            local(4, "taken")
        ]
    );
    assert!(source.app.parked.is_empty());
    assert_eq!(old.recv(), ClientToServerMsg::ClientExited);
    source.finish();
    other.finish();
}

#[test]
fn parked_and_prepared_managers_poll_frozen_statuses_and_live_slots_without_scanning() {
    use yinz_types::session_destination::Request;
    let mut source = local_source();
    let mut other = Source::local();
    other.app.paths = source.app.paths.clone();
    let _live = LocalSession::start(&source, "live");
    bookmark_key(&mut source, "b");
    assign(&mut source, local(3, "live"), None);
    manager(&mut source, true);
    finish_checks(&mut source);
    let mut old = move_to_next(&mut source);
    let socket = source.app.paths.socket_dir().join("live");
    fs::rename(&socket, socket.with_file_name("stopped")).unwrap();
    assign(&mut other, local(8, "extra"), None);
    let id = source.app.parked[0].pending.id;
    for prepared in [false, true] {
        if prepared {
            prepare_return(&mut source);
        }
        let mut ask_hidden = |operation| {
            old.send(ServerToClientMsg::SessionRequest(Request {
                token: "poll".into(),
                request: ClientRequest::Switch(operation),
            }));
            while source.wakes.recv_timeout(default_timeout()).unwrap() != id {}
            deliver_wake(&mut source.app, id);
            let ClientToServerMsg::SessionReply(reply) = old.recv() else {
                panic!("missing background reply")
            };
            reply.result
        };
        let Ok(ClientReply::Inventory(inventory)) =
            ask_hidden(SwitchRequest::ManageBookmarks { refresh: prepared })
        else {
            panic!("hidden manager failed")
        };
        assert_eq!(
            inventory.bookmarks,
            [local(1, "source"), local(3, "live"), local(8, "extra")]
        );
        assert_eq!(inventory.entries[0].status, "Current");
        assert_eq!(inventory.entries[1].status, "Running");
        assert_eq!(inventory.entries[2].status, "Offline");
        assert!(ask_hidden(SwitchRequest::RemoveBookmark(local(8, "extra"))).is_err());
        assert!(!source.app.bookmark_checks.checking());
        assert!(source.app.requests.is_idle());
    }
    assert_eq!(commit(&mut source, "back"), Ok(ClientReply::Complete));
    assert_eq!(source.app.session_label(), "source");
    source.finish();
    other.finish();
}

fn seed(source: &Source, entries: &[Bookmark]) {
    let dir = source.app.paths.data_dir();
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("session-bookmarks.json"),
        serde_json::to_vec(entries).unwrap(),
    )
    .unwrap();
}

fn local_source() -> Source {
    let source = Source::local();
    fs::create_dir_all(source.app.paths.socket_dir()).unwrap();
    fs::create_dir_all(source.app.paths.session_info_dir()).unwrap();
    source
}

fn tick(source: &mut Source) {
    source
        .app
        .bookmark_tick(source.app.bookmark_wake().unwrap());
    finish_checks(source);
}

#[test]
fn disconnect_rechecks_the_departed_session_and_shows_its_error_before_cleanup() {
    let mut source = local_source();
    let next = LocalSession::start(&source, "next");
    bookmark_key(&mut source, "1");
    assign(&mut source, local(2, "next"), None);
    manager(&mut source, true);
    finish_checks(&mut source);
    let mut original = move_to_session(&mut source, &next);
    fs::remove_file(source.app.paths.socket_dir().join("next")).unwrap();
    source.app.bookmark_checks.notice = Some((
        "Earlier cleanup".into(),
        Instant::now() + Duration::from_secs(5),
    ));
    source.peer.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error("worker stopped".into()),
    });
    source.pump("automatic return", |app| app.session_label() == "source");
    assert_eq!(
        original.recv(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    source.follow(original);
    source.escape();
    present_fallback(&mut source);
    assert_eq!(manager(&mut source, false).entries[1].status, "Checking…");
    let notice = source.app.switch_notice.clone().unwrap();
    assert!(notice.contains("worker stopped"));
    source.assert_notice(&notice);
    source.escape();
    assert!(source.overlay().is_none());
    source.app.bookmark_tick(Instant::now());
    finish_checks(&mut source);
    assert_eq!(manager(&mut source, false).entries[1].status, "Offline");
    source.finish();
}

#[test]
fn visible_manager_rechecks_a_parked_session_after_exit() {
    for saved in [true, false] {
        let mut source = local_source();
        let next = LocalSession::start(&source, "next");
        bookmark_key(&mut source, "1");
        assign(&mut source, local(2, "next"), None);
        manager(&mut source, true);
        finish_checks(&mut source);
        let mut original = move_to_session(&mut source, &next);
        bookmark_key(&mut source, "1");
        assert_eq!(
            original.recv(),
            ClientToServerMsg::HostTerminalFocusChanged { focused: true }
        );
        let mut parked = source.follow(original);
        assert_eq!(parked.recv(), ClientToServerMsg::HostTerminalParked);
        assert_eq!(manager(&mut source, true).entries[1].status, "Running");
        finish_checks(&mut source);

        let paths = &source.app.paths;
        fs::remove_file(paths.socket_dir().join("next")).unwrap();
        if saved {
            yinz_runtime::session_checkpoint::write_checkpoint(
                &paths.session_info_folder(&"next".into()),
                "",
                &("layout {}".into(), Default::default()),
            )
            .unwrap();
        }
        parked.send(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        source.pump("parked reader exit", |app| app.parked.is_empty());
        assert_eq!(manager(&mut source, false).entries[1].status, "Checking…");
        source.app.bookmark_tick(Instant::now());
        finish_checks(&mut source);
        let inventory = manager(&mut source, false);
        assert_eq!(
            inventory.entries[1].status,
            if saved { "Saved" } else { "Offline" }
        );
        assert_eq!(inventory.bookmarks[1], local(2, "next"));
        if !saved {
            tick(&mut source);
            assert_eq!(list(&source), [local(1, "source")]);
        }
        source.finish();
    }
}

#[test]
fn parked_exit_rechecks_a_bookmark_assigned_or_renamed_after_the_scan() {
    for rename in [false, true] {
        let mut source = local_source();
        seed(&source, &[local(1, "home")]);
        let next = LocalSession::start(&source, "next");
        assign(&mut source, local(3, "next"), None);
        if rename {
            bookmark_key(&mut source, "b");
        }
        manager(&mut source, true);
        finish_checks(&mut source);
        if !rename {
            bookmark_key(&mut source, "b");
        }
        let mut parked = move_to_session(&mut source, &next);
        if rename {
            parked.send(ServerToClientMsg::RenamedSession {
                name: "renamed".into(),
            });
            source.pump("parked rename", |app| app.parked_match("renamed"));
        }
        let name = if rename { "renamed" } else { "source" };
        parked.send(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        source.pump("parked reader exit", |app| app.parked.is_empty());
        // Polling the manager here would itself notice the edit and request a check.
        assert!(source.app.bookmark_wake().unwrap() <= Instant::now());
        tick(&mut source);
        assert_eq!(
            list(&source),
            [local(1, "home"), local(2, name), local(3, "next")]
        );
        tick(&mut source);
        assert_eq!(list(&source), [local(1, "home"), local(3, "next")]);
        source.finish();
    }
}

#[test]
fn parked_exit_during_a_rename_retry_checks_the_new_name_once_saved() {
    let mut source = local_source();
    seed(&source, &[local(1, "home")]);
    bookmark_key(&mut source, "b");
    manager(&mut source, true);
    let mut parked = move_to_next(&mut source);
    let lock = hold_lock(&source);
    parked.send(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    parked.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    source.pump("parked reader exit", |app| app.parked.is_empty());
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "home"), local(2, "source")]);
    assert_eq!(manager(&mut source, false).entries[1].status, "Checking…");
    drop(lock);
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "home"), local(2, "renamed")]);
    assert!(source.app.bookmark_wake().unwrap() < Instant::now() + Duration::from_secs(10));
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "home")]);
    source.finish();
}

#[test]
fn only_the_assigning_socket_and_session_info_roots_can_confirm_local_deletion() {
    let mut owner = local_source();
    let mut other = local_source();
    let paths = owner.app.paths.clone();
    let other_paths = other.app.paths.clone();
    assign(&mut owner, local(3, "gone"), None);
    // Change each root independently while sharing the shortcut file.
    for foreign in [
        (*other_paths)
            .clone()
            .with_data_dir(paths.data_dir().to_owned())
            .with_session_info_dir(paths.session_info_dir().to_owned()),
        (*paths)
            .clone()
            .with_session_info_dir(other_paths.session_info_dir().to_owned()),
    ] {
        other.app.paths = Arc::new(foreign);
        manager(&mut other, true);
        finish_checks(&mut other);
        assert!(other.app.bookmark_wake().unwrap() > Instant::now() + Duration::from_secs(800));
        tick(&mut other);
        assert_eq!(list(&other), [local(1, "source"), local(3, "gone")]);
    }

    // A move from another namespace preserves the original authority.
    assert_eq!(
        request(
            &mut other,
            SwitchRequest::MoveBookmark {
                bookmark: local(3, "gone"),
                slot: 2,
                expected: None,
            }
        ),
        Ok(ClientReply::Complete)
    );
    let alias = paths.data_dir().join("info-alias");
    std::os::unix::fs::symlink(paths.session_info_dir(), &alias).unwrap();
    owner.app.paths = Arc::new((*paths).clone().with_session_info_dir(alias));
    manager(&mut owner, true);
    finish_checks(&mut owner);
    assert_eq!(list(&owner), [local(1, "source"), local(2, "gone")]);
    tick(&mut owner);
    assert_eq!(list(&owner), [local(1, "source")]);
    owner.finish();
    other.finish();
}

#[test]
fn legacy_local_bookmarks_need_reassignment_and_both_roots_must_remain_verifiable() {
    let mut source = local_source();
    let old = local(3, "old");
    seed(&source, std::slice::from_ref(&old));
    bookmark_key(&mut source, "b");
    manager(&mut source, true);
    finish_checks(&mut source);
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "source"), old.clone()]);
    assign(&mut source, old.clone(), Some(old.clone()));
    manager(&mut source, true);
    finish_checks(&mut source);
    let info = source.app.paths.session_info_dir();
    let hidden = info.with_file_name("hidden");
    fs::rename(info, &hidden).unwrap();
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "source"), old]);
    fs::rename(hidden, source.app.paths.session_info_dir()).unwrap();
    manager(&mut source, true);
    finish_checks(&mut source);
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "source")]);
    source.finish();
}

#[test]
fn confirmation_after_an_edit_checks_new_live_sessions_and_restarts_absence_evidence() {
    let mut source = local_source();
    let mut other = Source::local();
    other.app.paths = source.app.paths.clone();
    assign(&mut source, local(2, "gone"), None);
    manager(&mut source, true);
    finish_checks(&mut source);
    let _live = LocalSession::start(&source, "new");
    assign(&mut other, local(3, "new"), None);
    tick(&mut source);
    let inventory = manager(&mut source, false);
    assert_eq!(
        inventory.bookmarks,
        [local(1, "source"), local(2, "gone"), local(3, "new")]
    );
    assert_eq!(inventory.entries[2].status, "Running");
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "source"), local(3, "new")]);
    source.finish();
    other.finish();
}

#[test]
fn repeated_picker_polls_do_not_override_a_failed_jump_check() {
    let mut source = local_source();
    let _live = LocalSession::start(&source, "short");
    assign(&mut source, local(2, "short"), None);
    poll_picker(&mut source);
    source.pump("switcher discovery", |app| {
        app.requests
            .parked_inventory()
            .is_some_and(|(_, snapshot)| {
                matches!(snapshot.as_ref(), Ok(ClientReply::Inventory(inventory))
                if inventory.entries.iter().any(|entry| entry.name.as_deref() == Some("short")))
            })
    });
    poll_picker(&mut source);
    finish_checks(&mut source);
    assert_eq!(manager(&mut source, false).entries[1].status, "Running");
    let socket = source.app.paths.socket_dir().join("short");
    fs::rename(&socket, socket.with_file_name("departed")).unwrap();
    bookmark_key(&mut source, "2");
    source.pump("failed jump", |app| app.switch_notice.is_some());
    finish_checks(&mut source);
    let cached = poll_picker(&mut source);
    assert!(cached
        .entries
        .iter()
        .any(|entry| entry.name.as_deref() == Some("short")));
    assert_eq!(manager(&mut source, false).entries[1].status, "Offline");
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "source")]);
    source.finish();
}

#[test]
fn a_failed_jump_checks_for_deletion_and_a_new_attachment_resets_the_confirmation() {
    let mut source = local_source();
    bookmark_key(&mut source, "1");
    assign(&mut source, local(2, "next"), None);
    bookmark_key(&mut source, "2");
    source.pump("failed bookmark jump", |app| app.switch_notice.is_some());
    finish_checks(&mut source);
    let confirm = source.app.bookmark_wake().unwrap();
    source.assert_unswitched();
    let _old = move_to_next(&mut source);
    assert_eq!(source.app.session_label(), "next");
    assert!(source.app.bookmark_wake().unwrap() > confirm + Duration::from_secs(800));
    assert_eq!(list(&source), [local(1, "source"), local(2, "next")]);
    source.finish();
}

#[test]
fn opening_the_switcher_starts_checks_and_a_removal_notice_is_visible_after_a_failure() {
    let mut source = local_source();
    assign(&mut source, local(8, "gone"), None);
    assert_eq!(
        poll_picker(&mut source).bookmarks,
        [local(1, "source"), local(8, "gone")]
    );
    finish_checks(&mut source);
    source.app.switch_notice = Some("Still on the source".into());
    tick(&mut source);
    assert_eq!(list(&source), [local(1, "source")]);
    source.assert_notice("Removed deleted session bookmarks: 8 · Local / gone");
    source
        .app
        .bookmark_tick(source.app.bookmark_wake().unwrap());
    source.assert_notice("Still on the source");
    source.finish();
}

#[test]
fn escape_dismisses_the_visible_cleanup_or_newer_shortcut_result() {
    for toggle in [false, true] {
        let mut source = local_source();
        assign(&mut source, local(2, "gone"), None);
        manager(&mut source, true);
        finish_checks(&mut source);
        source.app.switch_notice = Some("Earlier failure".into());
        tick(&mut source);
        source.assert_notice("Removed deleted session bookmarks: 2 · Local / gone");
        if toggle {
            bookmark_key(&mut source, "b");
            assert_eq!(list(&source), [local(1, "source")]);
            source.assert_notice("Bookmark 1 is reserved for the local session. · Esc dismisses");
        } else {
            source.escape();
            source.assert_notice("Earlier failure");
        }
        source.escape();
        assert_eq!(source.overlay(), None);
        source.assert_live();
        source.finish();
    }
}

#[test]
fn startup_and_focused_checks_require_two_absences_and_preserve_saved_and_uncertain_sessions() {
    let mut source = local_source();
    let paths = source.app.paths.clone();
    let _live = LocalSession::start(&source, "live");
    let _unresponsive =
        std::os::unix::net::UnixListener::bind(paths.socket_dir().join("busy")).unwrap();
    fs::write(paths.socket_dir().join("blocked"), "not a socket").unwrap();
    yinz_runtime::session_checkpoint::write_checkpoint(
        &paths.session_info_folder(&"saved".into()),
        "",
        &("layout {}".into(), Default::default()),
    )
    .unwrap();
    let all = ["source", "live", "gone", "busy", "saved", "blocked"]
        .into_iter()
        .zip(1..)
        .map(|(name, slot)| local(slot, name))
        .collect::<Vec<_>>();
    bookmark_key(&mut source, "1");
    for bookmark in &all[1..] {
        assign(&mut source, bookmark.clone(), None);
    }
    let now = Instant::now();
    source.app.bookmark_tick(now);
    assert!(source.app.bookmark_checks.checking());
    source.assert_live();
    finish_checks(&mut source);
    let inventory = manager(&mut source, false);
    assert_eq!(
        inventory
            .entries
            .iter()
            .map(|e| e.status.as_str())
            .collect::<Vec<_>>(),
        [
            "Current",
            "Running",
            "Offline",
            "Could not verify",
            "Saved",
            "Could not verify"
        ]
    );
    assert_eq!(list(&source), all);
    let confirm = source.app.bookmark_wake().unwrap();
    assert!(confirm >= now + Duration::from_secs(5));
    source.app.bookmark_tick(confirm - Duration::from_millis(1));
    assert!(!source.app.bookmark_checks.checking());
    source.app.bookmark_tick(confirm);
    finish_checks(&mut source);
    let mut kept = all;
    kept.remove(2);
    assert_eq!(list(&source), kept);
    let (text, expires) = source.app.bookmark_checks.notice.as_ref().unwrap();
    assert!(text.contains("3 · Local / gone"));
    source.app.bookmark_tick(*expires);
    assert!(source.app.bookmark_checks.notice.is_none());
    assert_eq!(
        source.app.bookmark_wake(),
        Some(now + Duration::from_secs(900))
    );
    source.app.focused = false;
    assert_eq!(source.app.bookmark_wake(), None);
    source.app.bookmark_tick(now + Duration::from_secs(901));
    assert!(!source.app.bookmark_checks.checking());
    source.app.focused = true;
    source.app.bookmark_tick(now + Duration::from_secs(901));
    assert!(source.app.bookmark_checks.checking());
    finish_checks(&mut source);
    source.finish();
}

fn remote(slot: u8, name: &str) -> Bookmark {
    Bookmark {
        destination: Destination::Remote("box".into()),
        slot,
        name: name.into(),
    }
}

fn stub_checks(source: &mut Source) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    yinz_test_support::write_warm_script(
        &dir.path().join("ssh"),
        r#"
printf '%s\n' "$*" >> "$INPUT/calls"
case "$*" in
    *--check-names*) ;;
    *) exec /bin/cat "$INPUT/inventory" ;;
esac
if [ -p "$INPUT/blocked" ]; then exec /bin/cat "$INPUT/blocked"; fi
if [ -f "$INPUT/inventory" ]; then
    echo "error: unexpected argument '--check-names'" >&2
    exit 2
fi
if [ -p "$INPUT/started" ]; then
    echo $$ > "$INPUT/started"
    exec /bin/cat "$INPUT/held"
fi
[ -f "$INPUT/response" ] || exit 255
exec /bin/cat "$INPUT/response"
"#,
    );
    let path = dir.path().to_str().unwrap().to_string();
    source.app.inventory_env = Arc::new(yinz_types::envs::EnvironmentVariables::from_data(
        [("PATH".into(), path.clone()), ("INPUT".into(), path)].into(),
    ));
    yinz_runtime::remote_hosts::remember(source.app.paths.cache_dir(), "box").unwrap();
    dir
}

fn checks(results: &[(&str, &str)]) -> String {
    serde_json::json!({
        "yinz_version": "test", "contract_version": yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION,
        "bootstrap_version": yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION, "checks": results
    }).to_string()
}

fn discover_work(source: &mut Source, dir: &tempfile::TempDir, host: &str) {
    let inventory = serde_json::json!({
        "yinz_version": "test", "contract_version": yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION,
        "bootstrap_version": yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION,
        "sessions": [["work", Duration::ZERO, "Running"]]
    });
    fs::write(dir.path().join("inventory"), inventory.to_string()).unwrap();
    let machine = Destination::Remote(host.into());
    poll_picker(source);
    source.pump("running SSH session in the picker", |app| {
        app.requests.parked_inventory().is_some_and(|(_, snapshot)| {
            matches!(snapshot.as_ref(), Ok(ClientReply::Inventory(inventory))
                if inventory.entries.iter().any(|e| e.destination == machine && e.name.as_deref() == Some("work")))
        })
    });
    assert!(poll_picker(source).entries.iter().any(|e| {
        e.destination == machine && e.name.as_deref() == Some("work") && e.status == "Running"
    }));
}

#[test]
fn a_discoverable_session_with_an_unsupported_name_check_is_unverified() {
    let mut source = Source::local();
    let dir = stub_checks(&mut source);
    discover_work(&mut source, &dir, "box");
    assign(&mut source, remote(2, "work"), None);
    manager(&mut source, true);
    finish_checks(&mut source);
    let inventory = manager(&mut source, false);
    assert_eq!(inventory.entries[1].status, "Could not verify");
    assert_eq!(inventory.bookmarks, [local(1, "source"), remote(2, "work")]);
    assert!(fs::read_to_string(dir.path().join("calls"))
        .unwrap()
        .contains("--check-names"));
    source.finish();
}

#[test]
fn picker_discovers_a_reachable_host_while_bookmark_checks_are_blocked() {
    let mut source = Source::local();
    let dir = stub_checks(&mut source);
    nix::unistd::mkfifo(&dir.path().join("blocked"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    for (slot, host) in (2..).zip(["box", "c", "d", "e"]) {
        yinz_runtime::remote_hosts::remember(source.app.paths.cache_dir(), host).unwrap();
        assign(
            &mut source,
            Bookmark {
                destination: Destination::Remote(host.into()),
                ..remote(slot, "slow")
            },
            None,
        );
    }
    yinz_runtime::remote_hosts::remember(source.app.paths.cache_dir(), "a").unwrap();
    manager(&mut source, true);
    let admitted = || {
        fs::read_to_string(dir.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("--check-names"))
            .count()
    };
    let deadline = Instant::now() + default_timeout();
    while admitted() < 3 {
        assert!(Instant::now() < deadline, "checks did not start");
        std::thread::yield_now();
    }
    discover_work(&mut source, &dir, "a");
    assert_eq!(admitted(), 3, "the fourth check must wait for a slot");
    assert!(source.app.bookmark_checks.checking());
    source.finish();
}

#[test]
fn verification_uses_retained_ssh_settings_for_the_attached_host_only() {
    const TEST: &str = "window::tests::session_commit::bookmark_manager::verification_uses_retained_ssh_settings_for_the_attached_host_only";
    if stub_ssh() {
        return;
    }
    let mut source = Source::on_host(TEST, Mode::Relay, &Replacements::default());
    let retained = stub_checks(&mut source);
    source.app.remote_updates = Some(Arc::new(std::sync::OnceLock::from(
        source.app.remote_settings(),
    )));
    let reloaded = stub_checks(&mut source);
    fs::write(
        retained.path().join("response"),
        checks(&[("work", "Running")]),
    )
    .unwrap();
    fs::write(
        reloaded.path().join("response"),
        checks(&[("work", "Absent")]),
    )
    .unwrap();
    let same_host = Bookmark {
        destination: Destination::Remote("host".into()),
        ..remote(3, "work")
    };
    seed(&source, &[same_host.clone(), remote(2, "work")]);
    manager(&mut source, true);
    finish_checks(&mut source);
    let entries = manager(&mut source, false).entries;
    assert_eq!(entries[0].status, "Running");
    assert_eq!(entries[1].status, "Offline");
    tick(&mut source);
    assert_eq!(list(&source), [same_host]);
    source.finish();
}

// Occupy all admissions on the test thread. Only the verification worker waits.
fn with_ssh_slots_held(source: &mut Source, count: usize, action: impl FnOnce(&mut Source)) {
    if count == 0 {
        action(source);
        return;
    }
    let shutdown = source.app.requests.shutdown.clone();
    shutdown
        .run_ssh(&shutdown.checks_cancelled, || {
            with_ssh_slots_held(source, count - 1, action);
            Ok(())
        })
        .unwrap();
}

#[test]
fn cancelling_an_opening_bookmark_keeps_the_verification_result() {
    for (answer, status) in [("Absent", "Offline"), ("Unknown", "Could not verify")] {
        let mut source = Source::local();
        let dir = stub_checks(&mut source);
        let response = dir.path().join("response");
        seed(&source, &[remote(3, "work")]);
        fs::write(&response, checks(&[("work", "Absent")])).unwrap();
        manager(&mut source, true);
        finish_checks(&mut source);
        let confirm = source.app.bookmark_wake().unwrap();
        fs::write(&response, checks(&[("work", answer)])).unwrap();

        let (release, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        route::answer_with(Arc::new(move |_, _, _| {
            let _ = wait.lock().unwrap().recv_timeout(default_timeout());
            Err(anyhow!("cancelled opening"))
        }));
        with_ssh_slots_held(
            &mut source,
            yinz_client::session_discovery::MAX_CONCURRENT_HOSTS,
            |source| {
                source.app.bookmark_tick(confirm);
                bookmark_key(source, "3");
            },
        );
        finish_checks(&mut source);
        assert_eq!(manager(&mut source, false).entries[0].status, status);
        source.escape();
        drop(release);
        source.assert_unswitched();
        assert_eq!(manager(&mut source, false).entries[0].status, status);
        assert_eq!(list(&source), [remote(3, "work")]);
        assert!(source.app.bookmark_wake().unwrap() > confirm + Duration::from_secs(800));
        source.finish();
    }
}

#[test]
fn queued_verification_cannot_use_a_departed_current_or_parked_host() {
    const TEST: &str = "window::tests::session_commit::bookmark_manager::queued_verification_cannot_use_a_departed_current_or_parked_host";
    if stub_ssh() {
        return;
    }
    for parked in [false, true] {
        let mut source = Source::on_host(TEST, Mode::Relay, &Replacements::default());
        let dir = stub_checks(&mut source);
        source.app.remote_updates = Some(Arc::new(std::sync::OnceLock::from(
            source.app.remote_settings(),
        )));
        let host = |slot, name| Bookmark {
            destination: Destination::Remote("host".into()),
            ..remote(slot, name)
        };
        seed(&source, &[host(2, "work")]);
        if parked {
            bookmark_key(&mut source, "b");
        }
        let mut next = Next::prepare(&mut source, Move::SshToLocal, TEST);
        source.app.finish_remembering_host();
        fs::write(source.app.paths.cache_dir().join("remote-hosts.json"), "[]").unwrap();
        with_ssh_slots_held(
            &mut source,
            yinz_client::session_discovery::MAX_CONCURRENT_HOSTS,
            |source| {
                if !parked {
                    manager(source, true);
                }
                assert_eq!(commit(source, "a"), Ok(ClientReply::Complete));
                // The first local attachment must bind even with a queued SSH check.
                assert!(list(source).contains(&local(1, "work")));
                next.assert_confirmed(MEASURED);
                let mut old = source.follow(next.peer);
                if parked {
                    assert_eq!(old.recv(), ClientToServerMsg::HostTerminalParked);
                    manager(source, true);
                    assert_eq!(
                        request(source, SwitchRequest::RemoveBookmark(host(3, "old"))),
                        Ok(ClientReply::Complete)
                    );
                    assert!(source.app.parked.is_empty());
                }
                assert!(source.app.bookmark_checks.checking());
            },
        );
        finish_checks(&mut source);
        assert!(!dir.path().join("calls").exists());
        assert_eq!(list(&source), [local(1, "work"), host(2, "work")]);
        source.finish();
    }
}

#[test]
fn disconnect_skipping_a_dead_remote_reader_revokes_queued_verification() {
    if stub_ssh() {
        return;
    }
    let thread = std::thread::current();
    let (mut source, mut remote_peer) = parked_remote(thread.name().unwrap(), Mode::Relay);
    let dir = stub_checks(&mut source);
    assign(
        &mut source,
        Bookmark {
            destination: Destination::Remote("host".into()),
            ..remote(3, "another")
        },
        None,
    );
    source.app.finish_remembering_host();
    fs::write(source.app.paths.cache_dir().join("remote-hosts.json"), "[]").unwrap();
    bookmark_key(&mut source, "b");
    let _survivor = move_to_next(&mut source);
    // Try the remote reader first, then the still-connected local session.
    source.app.parked.swap(0, 1);
    let remote_id = source.app.parked[1].pending.id;
    with_ssh_slots_held(
        &mut source,
        yinz_client::session_discovery::MAX_CONCURRENT_HOSTS,
        |source| {
            source.app.request_bookmark_check();
            assert!(source.app.bookmark_checks.checking());
            remote_peer.send(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            });
            // Process the foreground loss before delivering the remote exit wake.
            while source.wakes.recv_timeout(default_timeout()).unwrap() != remote_id {}
            source
                .app
                .fail_with(Lost.into(), || panic!("the window exited"));
            assert_eq!(source.app.session_label(), "work");
            assert!(source.app.parked.is_empty());
        },
    );
    finish_checks(&mut source);
    assert!(!dir.path().join("calls").exists());
    source.finish();
}

#[test]
fn one_ssh_check_per_remembered_host_preserves_saved_and_forgotten_targets() {
    let mut source = Source::local();
    let dir = stub_checks(&mut source);
    let file = dir.path().join("response");
    let saved = remote(2, "saved");
    let forgotten = Bookmark {
        destination: Destination::Remote("forgotten".into()),
        ..remote(6, "unknown")
    };
    seed(
        &source,
        &[remote(3, "gone"), saved.clone(), forgotten.clone()],
    );
    fs::write(&file, checks(&[("gone", "Absent"), ("saved", "Saved")])).unwrap();
    manager(&mut source, true);
    finish_checks(&mut source);
    let inventory = manager(&mut source, false);
    assert_eq!(inventory.entries[1].status, "Saved");
    assert_eq!(inventory.entries[2].status, "Could not verify");
    fs::write(&file, checks(&[("gone", "Absent")])).unwrap();
    source
        .app
        .bookmark_tick(source.app.bookmark_wake().unwrap());
    finish_checks(&mut source);
    assert_eq!(list(&source), [saved, forgotten]);
    assert!(source
        .app
        .bookmark_checks
        .notice
        .as_ref()
        .unwrap()
        .0
        .contains("3 · box / gone"));
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 2);
    assert!(calls
        .lines()
        .all(|line| line.contains("--check-names") && !line.contains("forgotten")));
    assert!(calls.contains(r#"["gone","saved"]"#));
    source.finish();
}

#[test]
fn uncached_ssh_shortcut_still_attaches_but_cannot_be_probed_or_assigned() {
    let mut source = Source::local();
    let dir = stub_checks(&mut source);
    fs::write(source.app.paths.cache_dir().join("remote-hosts.json"), "[]").unwrap();
    let work = remote(2, "work");
    seed(&source, std::slice::from_ref(&work));
    manager(&mut source, true);
    finish_checks(&mut source);
    assert!(request(
        &mut source,
        SwitchRequest::AssignBookmark {
            bookmark: work.clone(),
            expected: Some(work.clone()),
        }
    )
    .unwrap_err()
    .contains("not remembered"));
    assert!(route::asked().is_empty());
    let attempts = Replacements::default();
    route::answer_with(attempts.reattach());
    bookmark_key(&mut source, "2");
    assert_eq!(route::asked()[0].0, "box");
    source.pump("attach refusal", |app| app.switch_notice.is_some());
    assert_eq!(*attempts.names.lock().unwrap(), ["work"]);
    finish_checks(&mut source);
    assert!(!dir.path().join("calls").exists());
    assert_eq!(list(&source), [work]);
    source.finish();
}

#[test]
fn outage_unsupported_or_recovered_host_resets_the_confirmation() {
    for reply in [
        None,
        Some("{}".into()),
        Some(checks(&[("work", "Unknown")])),
        Some(checks(&[("work", "Running")])),
        Some(checks(&[("work", "Saved")])),
    ] {
        let mut source = Source::local();
        let dir = stub_checks(&mut source);
        let response = dir.path().join("response");
        let absent = checks(&[("work", "Absent")]);
        seed(&source, &[remote(2, "work")]);
        fs::write(&response, &absent).unwrap();
        manager(&mut source, true);
        finish_checks(&mut source);
        let confirm = source.app.bookmark_wake().unwrap();
        if let Some(reply) = reply {
            fs::write(&response, reply).unwrap();
        } else {
            fs::rename(&response, dir.path().join("unavailable")).unwrap();
        }
        source.app.bookmark_tick(confirm);
        finish_checks(&mut source);
        let periodic = source.app.bookmark_wake().unwrap();
        assert!(periodic > confirm + Duration::from_secs(800));
        fs::write(&response, &absent).unwrap();
        source.app.bookmark_tick(periodic);
        finish_checks(&mut source);
        assert_eq!(list(&source), [remote(2, "work")]);
        assert!(source.app.bookmark_wake().unwrap() >= periodic + Duration::from_secs(5));
        source.finish();
    }
}

fn hold_checks(dir: &tempfile::TempDir) -> Receiver<i32> {
    let started = dir.path().join("started");
    let held = dir.path().join("held");
    for pipe in [&started, &held] {
        nix::unistd::mkfifo(pipe, nix::sys::stat::Mode::S_IRWXU).unwrap();
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let pid = fs::read_to_string(started).unwrap().trim().parse().unwrap();
        tx.send(pid).unwrap();
    });
    rx
}

#[test]
fn refresh_requests_during_an_inconclusive_confirmation_trigger_one_full_check() {
    let mut source = Source::local();
    let dir = stub_checks(&mut source);
    let response = dir.path().join("response");
    seed(&source, &[remote(1, "missing"), remote(2, "work")]);
    fs::write(
        &response,
        checks(&[("missing", "Absent"), ("work", "Running")]),
    )
    .unwrap();
    manager(&mut source, true);
    finish_checks(&mut source);
    let started = hold_checks(&dir);
    source
        .app
        .bookmark_tick(source.app.bookmark_wake().unwrap());
    started.recv_timeout(default_timeout()).unwrap();
    assert_eq!(manager(&mut source, true).entries[1].status, "Running");
    source.app.request_bookmark_check();
    fs::rename(dir.path().join("started"), dir.path().join("first")).unwrap();
    fs::write(
        &response,
        checks(&[("missing", "Unknown"), ("work", "Saved")]),
    )
    .unwrap();
    let held = dir.path().join("held");
    let release =
        std::thread::spawn(move || fs::write(held, checks(&[("missing", "Unknown")])).unwrap());
    finish_checks(&mut source);
    release.join().unwrap();
    assert_eq!(manager(&mut source, false).entries[1].status, "Saved");
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 3);
    assert!(calls.lines().nth(1).unwrap().contains(r#"["missing"]"#));
    source.finish();
}

#[test]
fn closing_the_window_cancels_and_reaps_a_blocked_ssh_check() {
    let mut source = Source::local();
    let dir = stub_checks(&mut source);
    let started = hold_checks(&dir);
    seed(&source, &[remote(4, "old")]);
    manager(&mut source, true);
    let pid = started.recv_timeout(default_timeout()).unwrap();
    assert!(
        source.app.requests.is_idle(),
        "checking bookmarks started a full inventory"
    );
    source.assert_live();
    source.finish();
    assert_eq!(
        nix::sys::wait::waitpid(
            nix::unistd::Pid::from_raw(pid),
            Some(nix::sys::wait::WaitPidFlag::WNOHANG)
        ),
        Err(nix::errno::Errno::ECHILD)
    );
}

#[test]
fn delayed_confirmation_keeps_the_palette_responsive_and_discards_an_identical_replacement() {
    check_delayed_confirmation(|other, old| {
        assert_eq!(
            request(other, SwitchRequest::RemoveBookmark(old.clone())),
            Ok(ClientReply::Complete)
        );
        assign(other, old, None);
    });
}

#[test]
fn delayed_confirmation_discards_an_identical_reassignment() {
    check_delayed_confirmation(|other, old| assign(other, old.clone(), Some(old)));
}

fn check_delayed_confirmation(replace: impl FnOnce(&mut Source, Bookmark)) {
    let mut source = Source::local();
    let mut other = Source::local();
    other.app.paths = source.app.paths.clone();
    let dir = stub_checks(&mut source);
    let absent = checks(&[("old", "Absent")]);
    let old = remote(4, "old");
    seed(&source, std::slice::from_ref(&old));
    fs::write(dir.path().join("response"), &absent).unwrap();
    manager(&mut source, true);
    finish_checks(&mut source);
    let started = hold_checks(&dir);
    source
        .app
        .bookmark_tick(source.app.bookmark_wake().unwrap());
    started.recv_timeout(default_timeout()).unwrap();
    source.assert_live();
    assert_eq!(
        manager(&mut source, false).bookmarks,
        std::slice::from_ref(&old)
    );
    replace(&mut other, old.clone());
    let held = dir.path().join("held");
    std::thread::spawn(move || fs::write(held, absent).unwrap());
    finish_checks(&mut source);
    assert_eq!(list(&source), [old]);
    assert!(source.app.bookmark_checks.notice.is_none());
    source.finish();
    other.finish();
}
