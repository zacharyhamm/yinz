use super::*;
use std::os::unix::net::UnixListener;

#[test]
fn session_age_falls_back_to_mtime_without_a_birth_time() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(500);
    let old = now - Duration::from_secs(100);
    let recent = now - Duration::from_secs(5);
    assert_eq!(
        session_age(Some(old), Some(recent), now),
        Duration::from_secs(100)
    );
    assert_eq!(session_age(None, Some(recent), now), Duration::from_secs(5));
    assert_eq!(session_age(None, None, now), Duration::ZERO);
    assert_eq!(
        session_age(None, Some(now + Duration::from_secs(5)), now),
        Duration::ZERO
    );
}

#[test]
fn saved_session_discovery_defers_parsing_until_restore() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path())).unwrap();
    let name = SessionName::new("unreadable-layout");
    let folder = paths.session_info_folder(&name);
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("session-layout.kdl");
    for contents in [b"layout {".as_slice(), &[0xff]] {
        fs::write(&file, contents).unwrap();
        assert_eq!(
            get_resurrectable_session_names(&paths),
            std::slice::from_ref(&name)
        );
        assert!(is_resurrectable(&paths, &name));
        assert!(resurrection_layout(&paths, &name).is_err());
    }
}

#[test]
fn a_directory_in_place_of_a_saved_layout_is_not_a_session() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path())).unwrap();
    let name = SessionName::new("wrong-file-kind");
    let folder = paths.session_info_folder(&name);
    fs::create_dir_all(folder.join("session-layout.kdl")).unwrap();
    assert!(!is_resurrectable(&paths, &name));
    assert!(get_resurrectable_session_names(&paths).is_empty());
    assert!(resurrection_layout(&paths, &name).is_err());
}

#[test]
fn quality_pass_session_candidates_ignore_non_utf8_names() {
    use std::os::unix::ffi::OsStringExt;

    let sockets = tempfile::tempdir().unwrap();
    let _session = UnixListener::bind(sockets.path().join("valid-session")).unwrap();
    let invalid_file = std::ffi::OsString::from_vec(b"unrelated-\xff".to_vec());
    fs::write(sockets.path().join(invalid_file), "unrelated").unwrap();
    let invalid_socket = std::ffi::OsString::from_vec(b"socket-\xfe".to_vec());
    let _invalid = UnixListener::bind(sockets.path().join(invalid_socket)).unwrap();

    let candidates = session_socket_candidates_in(sockets.path()).unwrap();

    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].0.as_str(), "valid-session");
}

#[test]
fn session_candidates_exclude_auxiliary_endpoints_and_non_sockets() {
    let sock_dir = tempfile::tempdir().unwrap();
    let broker_name = yinz_ipc::consts::pty_broker_socket_name(8);
    let _broker = UnixListener::bind(sock_dir.path().join(&broker_name)).unwrap();
    let _session = UnixListener::bind(sock_dir.path().join("live-session")).unwrap();
    fs::write(sock_dir.path().join("file"), "").unwrap();
    std::os::unix::fs::symlink("live-session", sock_dir.path().join("symlink")).unwrap();

    let names: Vec<_> = session_socket_candidates_in(sock_dir.path())
        .unwrap()
        .into_iter()
        .map(|(name, _)| name.as_str().to_owned())
        .collect();

    assert_eq!(names, vec!["live-session"]);
}

#[test]
fn session_candidates_distinguish_missing_directory_and_directory_errors() {
    let dir = tempfile::tempdir().unwrap();
    assert!(session_socket_candidates_in(&dir.path().join("missing"))
        .unwrap()
        .is_empty());
    let file = dir.path().join("file");
    fs::write(&file, "").unwrap();
    assert!(matches!(
        session_socket_candidates_in(&file),
        Err(io::ErrorKind::NotADirectory)
    ));
}

#[test]
fn session_index_order_uses_precise_mtime_then_name_and_only_ranks_responders() {
    use SessionProbe::{Absent, Alive, Denied, Unresponsive};
    let rows = [
        ("unknown-z", None, 200, Alive),
        ("young", Some(900), 300, Alive),
        ("first-alphabetically", Some(500), 20, Alive),
        ("unresponsive", Some(1), 600, Unresponsive),
        ("old-z", Some(100), 20, Alive),
        ("absent", Some(1), 70, Absent),
        ("old-a", Some(100), 20, Alive),
        ("denied", Some(1), 40, Denied),
        ("unknown-a", None, 1, Alive),
    ];
    let candidates: Vec<_> = rows
        .into_iter()
        .map(|(name, nanos, seconds, status)| {
            (
                SessionName::new(name),
                SocketTimes {
                    modified: nanos.map(|ns| SystemTime::UNIX_EPOCH + Duration::from_nanos(ns)),
                    age: Duration::from_secs(seconds),
                },
                status,
            )
        })
        .collect();
    let ordered = session_index_order(candidates.clone());
    assert_eq!(
        ordered,
        session_index_order(candidates.into_iter().rev().collect())
    );
    assert_eq!(
        ordered
            .iter()
            .map(|(name, _, _)| name.as_str())
            .collect::<Vec<_>>(),
        [
            "absent",
            "denied",
            "unresponsive",
            "old-a",
            "old-z",
            "first-alphabetically",
            "young",
            "unknown-a",
            "unknown-z"
        ]
    );
    assert_eq!(
        responding_sessions(ordered)
            .iter()
            .map(|(name, age)| (name.as_str(), age.as_secs()))
            .collect::<Vec<_>>(),
        [
            ("old-a", 20),
            ("old-z", 20),
            ("first-alphabetically", 20),
            ("young", 300),
            ("unknown-a", 1),
            ("unknown-z", 200)
        ]
    );
}

#[test]
fn generated_names_skip_occupied_paths_and_saved_sessions() {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path())).unwrap();
    fs::create_dir_all(paths.socket_dir()).unwrap();
    let _busy = UnixListener::bind(paths.socket_dir().join("busy")).unwrap();
    std::os::unix::fs::symlink("missing", paths.socket_dir().join("reserved")).unwrap();
    yinz_runtime::session_checkpoint::write_checkpoint(
        &paths.session_info_folder(&SessionName::new("saved")),
        "metadata",
        &("layout {}".into(), Default::default()),
    )
    .unwrap();

    let long = "x".repeat(paths.max_session_name_bytes() + 1);
    let names = ["busy", "reserved", "saved", long.as_str(), "free"];
    assert_eq!(
        first_unused_name(&paths, names.into_iter().map(String::from)).unwrap(),
        Some(SessionName::new("free"))
    );
    // A generator can repeat a name while every session is taken.
    let exhausted = std::iter::repeat_n("busy", 1000).chain(["free"]);
    assert_eq!(
        first_unused_name(&paths, exhausted.map(String::from)).unwrap(),
        None
    );
}

#[test]
fn session_names_must_identify_a_single_socket() {
    for name in ["", "  ", "\u{3000}", ".", "..", "../project", "a/b", "x\0y"] {
        assert!(validate_session_name(name).is_err(), "{name:?}");
    }
    for name in ["東京", "draft two", "project.2"] {
        assert!(validate_session_name(name).is_ok(), "{name:?}");
    }
}

#[test]
fn the_pty_broker_socket_name_is_reserved() {
    let error = validate_session_name("pty-broker-v8.sock").unwrap_err();
    assert!(error.contains("pty broker"), "{error}");
    assert!(validate_session_name("pty-broker-v8").is_ok());
    assert!(validate_session_name("my-session").is_ok());
    assert!(validate_session_name(yinz_ipc::consts::SESSION_OWNERSHIP_DIR).is_err());
    assert!(validate_session_name(yinz_ipc::consts::SESSION_CREATION_LOCK_DIR).is_err());
    assert!(validate_session_name(yinz_runtime::session_socket::APP_SOCKET_DIR).is_err());
}

#[test]
fn metadata_is_discovered_only_for_sessions_with_live_local_sockets() {
    use yinz_runtime::session_checkpoint::write_checkpoint;
    let sockets = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let session = SessionInfo {
        name: "controller".into(),
        connected_clients: 2,
        ..Default::default()
    };
    let metadata = crate::metadata::session_info::to_string(&session).unwrap();
    write_checkpoint(
        &cache.path().join(&session.name),
        &metadata,
        &("layout { pane; }".into(), Default::default()),
    )
    .unwrap();
    assert!(read_live_session_states(&"current".into(), sockets.path(), cache.path()).is_empty());
    let socket_path = sockets.path().join(&session.name);
    let socket = UnixListener::bind(&socket_path).unwrap();
    let live = read_live_session_states(&"current".into(), sockets.path(), cache.path());
    assert_eq!(live[&session.name].name, session.name);
    assert_eq!(live[&session.name].connected_clients, 2);
    drop(socket);
    assert!(read_live_session_states(&"current".into(), sockets.path(), cache.path()).is_empty());
    assert!(socket_path.exists());
}

fn checkpointed_sockets(
    sockets: &Path,
    live_name: &SessionName,
) -> (yinz_test_support::SyncedFixture, UnixListener) {
    use yinz_runtime::session_checkpoint::write_checkpoint;

    // Each checkpoint syncs several files, which can outlast the test limit on a busy disk.
    let cache = yinz_test_support::SyncedFixture::new().unwrap();
    let mut live_listener = None;
    for name in (0..10)
        .map(|index| SessionName::new(format!("stale-{index}")))
        .chain(std::iter::once(live_name.clone()))
    {
        let session = SessionInfo {
            name: name.clone(),
            ..Default::default()
        };
        write_checkpoint(
            &cache.path().join(&name),
            &crate::metadata::session_info::to_string(&session).unwrap(),
            &("layout { pane; }".into(), Default::default()),
        )
        .unwrap();
        let listener = UnixListener::bind(sockets.join(&name)).unwrap();
        if &name == live_name {
            live_listener = Some(listener);
        }
    }
    (cache, live_listener.unwrap())
}

#[test]
fn stale_socket_probes_do_not_delay_each_other() {
    let sockets = tempfile::tempdir().unwrap();
    let live_name = SessionName::new("live-session");
    let (cache, live_listener) = checkpointed_sockets(sockets.path(), &live_name);

    let started = Instant::now();
    let sessions = read_live_session_states(&"current".into(), sockets.path(), cache.path());
    let elapsed = started.elapsed();
    assert_eq!(sessions.keys().collect::<Vec<_>>(), vec![&live_name]);
    // BSD retries take 500 ms per stale socket: serial probes would take five seconds.
    assert!(
        elapsed < Duration::from_millis(2500),
        "scan took {elapsed:?}"
    );
    for index in 0..10 {
        assert!(sockets.path().join(format!("stale-{index}")).exists());
    }
    drop(live_listener);
}

#[test]
fn force_delete_waits_for_shutdown_before_removing_checkpoint() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("session");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("layout"), "floating-plugin-marker").unwrap();
    let (started, received) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let target = folder.clone();
    let socket = root.path().join("socket");
    let deletion = std::thread::spawn(move || {
        delete_session_after_shutdown(&target, &socket, Ok(SessionProbe::Alive), || {
            started.send(()).unwrap();
            released.recv().unwrap();
            fs::write(target.join("layout"), "final checkpoint")?;
            Ok(())
        })
    });
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        fs::read_to_string(folder.join("layout")).unwrap(),
        "floating-plugin-marker"
    );
    assert!(!deletion.is_finished());
    release.send(()).unwrap();
    deletion.join().unwrap().unwrap();
    assert!(!folder.exists());
}

#[test]
fn force_delete_preserves_checkpoint_on_shutdown_failure() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("session");
    let socket = root.path().join("socket");
    fs::create_dir(&folder).unwrap();
    let layout = folder.join("layout");
    fs::write(&layout, "floating-plugin-marker").unwrap();
    for status in [Ok(SessionProbe::Alive), Ok(SessionProbe::Unresponsive)] {
        for kind in [
            io::ErrorKind::Other,
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::TimedOut,
            io::ErrorKind::NotFound,
        ] {
            assert!(
                delete_session_after_shutdown(&folder, &socket, status, || Err(kind.into()))
                    .is_err()
            );
            assert_eq!(
                fs::read_to_string(&layout).unwrap(),
                "floating-plugin-marker"
            );
        }
    }
    for status in [
        Ok(SessionProbe::Denied),
        Err(io::ErrorKind::PermissionDenied),
    ] {
        assert_eq!(
            delete_session_after_shutdown(&folder, &socket, status, || panic!(
                "denied probe attempted shutdown"
            ))
            .unwrap_err()
            .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            fs::read_to_string(&layout).unwrap(),
            "floating-plugin-marker"
        );
    }
    delete_session_after_shutdown(&folder, &socket, Ok(SessionProbe::Absent), || {
        panic!("absent server needs no shutdown")
    })
    .unwrap();
    assert!(!folder.exists());
    assert_eq!(
        delete_session_after_shutdown(
            &folder,
            &socket,
            Ok(SessionProbe::Absent),
            || unreachable!()
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::NotFound
    );
    fs::write(&folder, "not a directory").unwrap();
    assert!(delete_session_after_shutdown(
        &folder,
        &socket,
        Ok(SessionProbe::Absent),
        || unreachable!()
    )
    .is_err());
    assert_eq!(fs::read_to_string(folder).unwrap(), "not a directory");
}

#[test]
fn deletion_refuses_republished_checkpoint() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("checkpoint");
    let socket = root.path().join("socket");
    let publish = |layout: &str| {
        yinz_runtime::session_checkpoint::write_checkpoint(
            &folder,
            "metadata",
            &(layout.into(), Default::default()),
        )
        .unwrap()
    };
    publish("original");
    let first = checkpoint_generation(&folder).unwrap();
    publish("replacement");
    assert!(delete_session_folder(&folder, &socket, false, Some(&first)).is_err());
    let second = checkpoint_generation(&folder).unwrap();
    assert_ne!(first, second);
    delete_session_folder(&folder, &socket, false, Some(&second)).unwrap();
    assert!(!folder.exists());
}

#[test]
fn deletion_preserves_owned_sessions_even_without_a_socket() {
    use yinz_ipc::session_ownership::SessionOwnership;
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("checkpoint");
    let socket = root.path().join("socket");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("layout"), "saved panes").unwrap();
    let owner = SessionOwnership::acquire(&socket).unwrap().unwrap();
    assert!(delete_session_folder(&folder, &socket, false, None).is_err());
    let listener = owner.bind().unwrap();
    assert!(delete_session_folder(&folder, &socket, false, None).is_err());
    owner.shutdown().unwrap();
    assert!(delete_session_folder(&folder, &socket, false, None).is_err());
    assert_eq!(
        fs::read_to_string(folder.join("layout")).unwrap(),
        "saved panes"
    );
    drop(listener);
    drop(owner);
    delete_session_folder(&folder, &socket, false, None).unwrap();
    assert!(!folder.exists());
}

#[test]
fn deletion_preserves_servers_without_claims_and_replacements_after_shutdown() {
    use yinz_ipc::session_ownership::SessionOwnership;
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("checkpoint");
    let socket = root.path().join("socket");
    fs::create_dir(&folder).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    assert!(delete_session_folder(&folder, &socket, false, None).is_err());
    drop(listener);
    fs::remove_file(&socket).unwrap();
    let mut replacement = None;
    let result = delete_session_after_shutdown(&folder, &socket, Ok(SessionProbe::Alive), || {
        let owner = SessionOwnership::acquire(&socket).unwrap().unwrap();
        let listener = owner.bind().unwrap();
        replacement = Some((owner, listener));
        Ok(())
    });
    assert!(result.is_err());
    assert!(folder.exists());
    drop(replacement);
}

#[test]
fn discovery_leaves_stale_sockets_for_the_owner_to_reclaim() {
    use yinz_ipc::session_ownership::SessionOwnership;
    std::fs::create_dir_all(
        yinz_runtime::RuntimePaths::from_process()
            .unwrap()
            .socket_dir(),
    )
    .unwrap();
    let temporary = tempfile::NamedTempFile::new_in(
        yinz_runtime::RuntimePaths::from_process()
            .unwrap()
            .socket_dir(),
    )
    .unwrap();
    let socket = temporary.path().to_owned();
    let name = SessionName::new(socket.file_name().unwrap().to_str().unwrap());
    drop(temporary);
    drop(UnixListener::bind(&socket).unwrap());
    assert_eq!(
        session_status(&yinz_runtime::RuntimePaths::from_process().unwrap(), &name).unwrap(),
        SessionProbe::Absent
    );
    assert!(socket.exists());
    let owner = SessionOwnership::acquire(&socket).unwrap().unwrap();
    let _listener = owner.bind().unwrap();
    let candidates = session_socket_candidates_in(
        yinz_runtime::RuntimePaths::from_process()
            .unwrap()
            .socket_dir(),
    )
    .unwrap();
    assert!(candidates.iter().any(|(candidate, _)| candidate == &name));
    assert!(!candidates
        .iter()
        .any(|(candidate, _)| candidate.as_str() == ".session-locks"));
}

#[test]
fn recovery_probe_sweep_starts_every_probe_before_waiting() {
    use std::sync::{mpsc, Arc, Mutex};
    let (started_tx, started_rx) = mpsc::channel();
    let mut releases = Vec::new();
    let mut receivers = Vec::new();
    for _ in 0..4 {
        let (tx, rx) = mpsc::channel();
        releases.push(tx);
        receivers.push(Mutex::new(rx));
    }
    let receivers = Arc::new(receivers);
    let sweep = std::thread::spawn(move || {
        probe_sockets_with(
            (0..4)
                .map(|i| (SessionName::new(i.to_string()), i))
                .collect(),
            move |name| {
                let i: usize = name.as_str().parse().unwrap();
                started_tx.send(i).unwrap();
                receivers[i]
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
                match i {
                    0 => Ok(SessionProbe::Absent),
                    1 => Ok(SessionProbe::Alive),
                    2 => Ok(SessionProbe::Unresponsive),
                    _ => Err(io::ErrorKind::PermissionDenied),
                }
            },
        )
    });
    // Every probe must enter before any is released; a serial sweep fails.
    for _ in 0..4 {
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    for release in releases {
        release.send(()).unwrap();
    }
    let results = sweep.join().unwrap().unwrap();
    assert_eq!(
        results
            .iter()
            .map(|(_, _, status)| *status)
            .collect::<Vec<_>>(),
        vec![
            SessionProbe::Absent,
            SessionProbe::Alive,
            SessionProbe::Unresponsive,
            SessionProbe::Unresponsive
        ]
    );
}

#[test]
fn probe_sweep_partial_start_joins_the_first_probe_on_failure_and_unwind() {
    use std::sync::{mpsc, Mutex};
    for unwind in [false, true] {
        let (entered, started) = mpsc::channel();
        let (failed, failing) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let sweep = std::thread::spawn(move || {
            sweep_with(
                vec![(SessionName::new("one"), ()), (SessionName::new("two"), ())],
                |_| {
                    entered.send(()).unwrap();
                    gate.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(15))
                        .unwrap();
                    Ok(SessionProbe::Alive)
                },
                |index| {
                    if index == 0 {
                        return Ok(());
                    }
                    started.recv_timeout(Duration::from_secs(10)).unwrap();
                    failed.send(()).unwrap();
                    assert!(!unwind, "injected socket startup panic");
                    Err(io::ErrorKind::ResourceBusy.into())
                },
            )
        });
        failing.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!sweep.is_finished());
        release.send(()).unwrap();
        match sweep.join() {
            Ok(result) => assert_eq!(result.unwrap_err(), io::ErrorKind::ResourceBusy),
            Err(_) => assert!(unwind),
        }
    }
}

thread_local! {
    // The spawning loop runs on the caller's thread. Each injection is consumed once.
    static FAIL_SECOND_PROBE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn before_probe_spawn(index: usize) -> io::Result<()> {
    if index == 1 && FAIL_SECOND_PROBE.replace(false) {
        return Err(io::ErrorKind::ResourceBusy.into());
    }
    Ok(())
}

#[test]
fn probe_sweep_partial_start_propagates_through_list_index_and_recovery() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let paths = RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(dir.path())).unwrap();
    fs::create_dir_all(paths.socket_dir()).unwrap();
    for name in ["one", "two"] {
        drop(UnixListener::bind(paths.socket_dir().join(name)).unwrap());
        let saved = paths.session_info_folder(&SessionName::new(name));
        fs::create_dir_all(&saved).unwrap();
        fs::write(
            saved.join(yinz_runtime::session_checkpoint::LAYOUT),
            "layout {}",
        )
        .unwrap();
    }
    FAIL_SECOND_PROBE.set(true);
    assert_eq!(
        get_sessions_with_status_in_index_order(&paths).unwrap_err(),
        io::ErrorKind::ResourceBusy
    );
    FAIL_SECOND_PROBE.set(true);
    let index = get_sessions_sorted_by_mtime(&paths).unwrap_err();
    assert_eq!(
        index.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::ResourceBusy
    );
    FAIL_SECOND_PROBE.set(true);
    let recovery = recovery_candidates(&paths).unwrap_err();
    assert_eq!(
        recovery.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::ResourceBusy
    );
}

#[test]
fn named_socket_preserves_original_connect_failure_and_occupied_entries() {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path())).unwrap();
    let name = "exact".into();
    let socket = paths.socket_dir().join(&name);
    fs::create_dir_all(paths.socket_dir()).unwrap();
    assert_eq!(
        named_socket_status(&paths, &name, None),
        Ok(SessionProbe::Absent)
    );
    fs::write(&socket, "occupied").unwrap();
    assert_eq!(
        named_socket_status(&paths, &name, None),
        Err(io::ErrorKind::AlreadyExists)
    );
    assert_eq!(session_status(&paths, &name), Ok(SessionProbe::Absent));
    fs::remove_file(&socket).unwrap();
    drop(UnixListener::bind(&socket).unwrap());
    assert_eq!(
        named_socket_status(&paths, &name, None),
        Err(io::ErrorKind::ConnectionRefused)
    );
    assert_eq!(session_status(&paths, &name), Ok(SessionProbe::Absent));
    assert!(socket.exists());
}

/// A server keeps the lock of its checkpoint while it writes to a disk that can be slow or stuck.
#[test]
fn starting_a_session_does_not_wait_for_a_checkpoint_that_is_being_written() {
    use std::sync::mpsc::{channel, RecvTimeoutError};
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path())).unwrap();
    let busy = SessionName::new("busy");
    fs::create_dir_all(paths.socket_dir()).unwrap();
    let _running = UnixListener::bind(paths.socket_dir().join(&busy)).unwrap();
    let folder = paths.session_info_folder(&busy);
    yinz_runtime::session_checkpoint::write_checkpoint(
        &folder,
        "metadata",
        &("layout {}".into(), Default::default()),
    )
    .unwrap();
    let writer = fs::File::open(folder.join(".checkpoint.lock")).unwrap();
    writer.lock().unwrap();

    // What `yinz`, `yinz attach --create NAME` and `yinz list-sessions --exited` ask about every
    // saved session, and the answers they need about this one.
    type Question = (&'static str, fn(&RuntimePaths) -> bool);
    let questions: [Question; 5] = [
        ("one name can be looked up", |paths| {
            is_resurrectable(paths, &SessionName::new("busy"))
                && !is_resurrectable(paths, &SessionName::new("other"))
        }),
        ("a name can be compared with saved sessions", |paths| {
            get_resurrectable_session_names(paths) == [SessionName::new("busy")]
        }),
        ("saved sessions can be listed", |paths| {
            let sessions = get_resurrectable_sessions(paths);
            matches!(&sessions[..], [(name, _)] if name.as_str() == "busy")
        }),
        ("a new name can be generated", |paths| {
            generate_unique_session_name(paths)
                .is_ok_and(|name| name.is_some_and(|name| name.as_str() != "busy"))
        }),
        ("interrupted sessions can be offered", |paths| {
            recovery_candidates(paths).is_ok_and(|candidates| candidates.is_empty())
        }),
    ];
    let mut waiting: Vec<_> = questions.iter().map(|(question, _)| *question).collect();
    let (answer, answers) = channel();
    let workers: Vec<_> = questions
        .into_iter()
        .map(|(question, ask)| {
            let (paths, answer) = (paths.clone(), answer.clone());
            std::thread::spawn(move || {
                let _ = answer.send((question, ask(&paths)));
            })
        })
        .collect();
    // Short enough that a failure is reported before the test runner gives up.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !waiting.is_empty() {
        match answers.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok((question, answered)) => {
                assert!(
                    answered,
                    "wrong answer while a checkpoint is written: {question}"
                );
                waiting.retain(|other| *other != question);
            },
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => unreachable!("the test holds a sender"),
        }
    }
    drop(writer);
    for worker in workers {
        worker.join().unwrap();
    }
    assert!(
        waiting.is_empty(),
        "waited for the checkpoint of another session until: {waiting:?}"
    );
}
