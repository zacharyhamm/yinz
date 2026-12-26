use super::*;
use std::os::unix::net::UnixListener;
use tempfile::tempdir;
use yinz_types::data::SessionInfo;

#[test]
fn checkpoint_rename_redirects_queued_saves_and_metadata() {
    let root = tempdir().unwrap();
    let writer = Arc::new(SessionCheckpointWriter {
        cache_dir: Some(root.path().to_owned()),
        name: Mutex::new(None),
        closed: AtomicBool::new(false),
        progress: Mutex::default(),
        #[cfg(test)]
        before_write: None,
        #[cfg(test)]
        after_abort: None,
    });
    let old = SessionName::new("old");
    let renamed = SessionName::new("renamed");
    let snapshot = SessionInfo::new(old.clone());
    let periodic_writer = writer.clone();
    let explicit_writer = writer.clone();
    writer
        .write(
            old.clone(),
            snapshot.clone(),
            &("original".into(), BTreeMap::new()),
        )
        .unwrap();
    writer.rename(&old, &renamed, || Ok(())).unwrap();

    for (queued_writer, contents) in [(periodic_writer, "periodic"), (explicit_writer, "explicit")]
    {
        queued_writer
            .write(
                old.clone(),
                snapshot.clone(),
                &(contents.into(), BTreeMap::new()),
            )
            .unwrap();
        assert!(
            !root.path().join(&old).exists(),
            "a stale snapshot recreated the old session"
        );
        let checkpoint =
            yinz_runtime::session_checkpoint::SessionCheckpoint::read(&root.path().join(&renamed))
                .unwrap();
        let metadata = fs::read_to_string(checkpoint.metadata_path()).unwrap();
        assert_eq!(
            yinz_session::metadata::session_info::from_string(&metadata, &renamed)
                .unwrap()
                .name,
            renamed
        );
        assert_eq!(
            fs::read_to_string(checkpoint.layout_path()).unwrap(),
            contents
        );
    }
}

#[test]
fn checkpoint_rename_before_first_save_and_failed_rename_keep_the_right_owner() {
    let root = tempdir().unwrap();
    let writer = SessionCheckpointWriter {
        cache_dir: Some(root.path().to_owned()),
        name: Mutex::new(None),
        closed: AtomicBool::new(false),
        progress: Mutex::default(),
        #[cfg(test)]
        before_write: None,
        #[cfg(test)]
        after_abort: None,
    };
    let old = SessionName::new("old");
    let renamed = SessionName::new("renamed");
    let blocked = SessionName::new("blocked");
    let layout = ("layout {}".into(), BTreeMap::new());
    writer.rename(&old, &renamed, || Ok(())).unwrap();
    writer
        .write(old.clone(), SessionInfo::new(old.clone()), &layout)
        .unwrap();
    assert!(!root.path().join(&old).exists());

    fs::write(root.path().join(&blocked), "existing data").unwrap();
    assert!(writer.rename(&renamed, &blocked, || Ok(())).is_err());
    assert_eq!(*writer.name.lock().unwrap(), Some(renamed.clone()));
    writer
        .write(old.clone(), SessionInfo::new(old.clone()), &layout)
        .unwrap();
    assert!(!root.path().join(&old).exists());
    assert!(root.path().join(&renamed).is_dir());
    assert_eq!(
        fs::read_to_string(root.path().join(&blocked)).unwrap(),
        "existing data"
    );
}

#[test]
fn a_checkpoint_is_back_under_its_name_when_the_new_one_cannot_be_published() {
    let root = tempdir().unwrap();
    let writer = Arc::new(SessionCheckpointWriter::new(root.path().to_owned()));
    let old = SessionName::new("old");
    let renamed = SessionName::new("renamed");
    let layout = |text: &str| (text.to_owned(), BTreeMap::new());
    writer
        .write(old.clone(), SessionInfo::new(old.clone()), &layout("first"))
        .unwrap();
    let mut queued = None;
    let error = writer
        .rename(&old, &renamed, || {
            assert!(root.path().join(&renamed).is_dir());
            queued = Some(std::thread::spawn({
                let (writer, old, layout) = (writer.clone(), old.clone(), layout("queued"));
                move || writer.write(old.clone(), SessionInfo::new(old), &layout)
            }));
            while !writer.progress().contains("writer_mutex_waiters=1") {
                std::thread::yield_now();
            }
            Err(anyhow!("the socket is gone"))
        })
        .unwrap_err();
    assert!(!error.is::<CheckpointBusy>());
    queued.unwrap().join().unwrap().unwrap();
    assert!(!root.path().join(&renamed).exists());
    let checkpoint =
        yinz_runtime::session_checkpoint::SessionCheckpoint::read(&root.path().join(&old)).unwrap();
    assert_eq!(
        fs::read_to_string(checkpoint.layout_path()).unwrap(),
        "queued"
    );
}

fn make_socket(dir: &std::path::Path, name: &str) -> UnixListener {
    UnixListener::bind(dir.join(name)).expect("bind unix socket")
}

/// The legacy on-disk shape: bare files in the session folder, no `.checkpoint.lock` and no
/// `current` pointer. Only `scan_session_list_reads_the_legacy_flat_files` should use these
/// two; everything a running server writes goes through `write_checkpoint`.
fn write_flat_metadata(info_dir: &std::path::Path, session: &str, info: &SessionInfo) {
    let folder = info_dir.join(session);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("session-metadata.kdl"),
        yinz_session::metadata::session_info::to_string(info).unwrap(),
    )
    .unwrap();
}

fn write_flat_layout(info_dir: &std::path::Path, session: &str) {
    let folder = info_dir.join(session);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("session-layout.kdl"), "layout { }").unwrap();
}

/// Publishes a session the way `SessionCheckpointWriter` does: metadata and layout
/// under a `.checkpoint-*` directory behind a `current` symlink.
fn publish(info_dir: &std::path::Path, session: &str) {
    yinz_runtime::session_checkpoint::write_checkpoint(
        &info_dir.join(session),
        &yinz_session::metadata::session_info::to_string(&SessionInfo::new(
            session.to_owned().into(),
        ))
        .unwrap(),
        &("layout {}".to_owned(), BTreeMap::new()),
    )
    .unwrap();
}

fn scan(
    current: &str,
    sock_dir: &std::path::Path,
    info_dir: &std::path::Path,
) -> (
    BTreeMap<SessionName, SessionInfo>,
    BTreeMap<SessionName, Duration>,
) {
    scan_session_list(
        &SessionName::new(current),
        &[],
        &BTreeMap::new(),
        sock_dir,
        info_dir,
    )
}

#[test]
fn scan_session_list_reads_published_checkpoints() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    let _listener = make_socket(sock_dir.path(), "live");
    for name in ["live", "dead"] {
        publish(info_dir.path(), name);
    }
    let (live, resurrectable) = scan("me", sock_dir.path(), info_dir.path());
    assert_eq!(
        live.keys().map(SessionName::as_str).collect::<Vec<_>>(),
        vec!["live"]
    );
    assert_eq!(
        resurrectable
            .keys()
            .map(SessionName::as_str)
            .collect::<Vec<_>>(),
        vec!["dead"]
    );
}

/// The palette, plugins and `delete-all-sessions` scan every session, so one whose checkpoint is
/// stuck must not hide the others.
#[test]
fn scan_session_list_does_not_wait_for_checkpoints_that_are_being_written() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
    let _listener = make_socket(sock_dir.path(), "live");
    let writers: Vec<_> = ["live", "dead"]
        .into_iter()
        .map(|name| {
            publish(info_dir.path(), name);
            let lock = fs::File::open(info_dir.path().join(name).join(".checkpoint.lock")).unwrap();
            lock.lock().unwrap();
            lock
        })
        .collect();
    let (scanned, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn({
        let (sockets, saved) = (sock_dir.path().to_owned(), info_dir.path().to_owned());
        move || scanned.send(scan("me", &sockets, &saved))
    });
    // Short enough that a failure is reported before the test runner gives up.
    let result = result.recv_timeout(Duration::from_secs(30));
    drop(writers);
    let _ = worker.join().unwrap();
    let (live, resurrectable) = result.expect("the scan waited for a checkpoint");
    assert!(live.keys().map(SessionName::as_str).eq(["live"]));
    assert!(resurrectable.keys().map(SessionName::as_str).eq(["dead"]));
}

#[test]
fn scan_session_list_returns_empty_when_no_peers() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    let (live, resurrectable) = scan("me", sock_dir.path(), info_dir.path());
    assert!(live.is_empty());
    assert!(resurrectable.is_empty());
}

#[test]
fn scan_session_list_finds_peer_from_socket_and_metadata() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    let peer = "peer-alpha";
    let _listener = make_socket(sock_dir.path(), peer);
    publish(info_dir.path(), peer);

    let (live, resurrectable) = scan("me", sock_dir.path(), info_dir.path());
    assert_eq!(live.len(), 1);
    assert!(live.contains_key(peer));
    assert!(resurrectable.is_empty());
}

/// Only the current session's entry is enriched with the plugin list and the layouts this
/// server knows about; a peer's entry is left as its metadata describes it.
#[test]
fn scan_session_list_enriches_only_the_current_session() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    let _listeners: Vec<UnixListener> = ["me", "other"]
        .into_iter()
        .map(|name| {
            publish(info_dir.path(), name);
            make_socket(sock_dir.path(), name)
        })
        .collect();
    let layouts = vec![LayoutInfo::BuiltIn("compact".to_owned())];
    let plugin = RunPlugin {
        location: yinz_types::input::layout::RunPluginLocation::File(PathBuf::from(
            "/plugins/status.scm",
        )),
        ..Default::default()
    };
    let plugins = BTreeMap::from([(PluginId::new(7), plugin.clone())]);

    let (live, _) = scan_session_list(
        &SessionName::new("me"),
        &layouts,
        &plugins,
        sock_dir.path(),
        info_dir.path(),
    );

    let me = &live[&SessionName::new("me")];
    assert_eq!(me.available_layouts, layouts);
    assert_eq!(
        me.plugins,
        BTreeMap::from([(PluginId::new(7), yinz_types::data::PluginInfo::from(plugin))])
    );
    let other = &live[&SessionName::new("other")];
    assert!(other.available_layouts.is_empty(), "{other:?}");
    assert!(other.plugins.is_empty(), "{other:?}");
}

/// A dead session is resurrectable when its layout is on disk; nothing else about it is
/// consulted. The reported age is how long ago that layout was written.
#[test]
fn scan_session_list_finds_resurrectable_from_orphan_layout() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    publish(info_dir.path(), "dead-beta");

    let (live, resurrectable) = scan("me", sock_dir.path(), info_dir.path());
    assert!(live.is_empty());
    assert_eq!(
        resurrectable
            .keys()
            .map(SessionName::as_str)
            .collect::<Vec<_>>(),
        vec!["dead-beta"]
    );
    let dead_for = resurrectable[&SessionName::new("dead-beta")];
    assert!(
        dead_for < Duration::from_secs(60),
        "the layout was just written, so the session died {dead_for:?} ago at most"
    );
}

/// Metadata alone is not enough to bring a session back, so a folder with no layout is left
/// off the list rather than offered as resurrectable.
#[test]
fn scan_session_list_drops_a_folder_with_metadata_but_no_layout() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    write_flat_metadata(
        info_dir.path(),
        "no-layout",
        &SessionInfo::new("no-layout".to_owned().into()),
    );

    let (live, resurrectable) = scan("me", sock_dir.path(), info_dir.path());
    assert!(live.is_empty());
    assert!(resurrectable.is_empty(), "{resurrectable:?}");
}

/// The pre-checkpoint layout: bare `session-metadata.kdl` / `session-layout.kdl` in the
/// session folder, which `SessionCheckpoint::read` still accepts for sessions written by
/// an older server.
#[test]
fn scan_session_list_reads_the_legacy_flat_files() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    let _listener = make_socket(sock_dir.path(), "live");
    write_flat_metadata(
        info_dir.path(),
        "live",
        &SessionInfo::new("live".to_owned().into()),
    );
    write_flat_layout(info_dir.path(), "dead");

    let (live, resurrectable) = scan("me", sock_dir.path(), info_dir.path());
    assert_eq!(
        live.keys().map(SessionName::as_str).collect::<Vec<_>>(),
        vec!["live"]
    );
    assert_eq!(
        resurrectable
            .keys()
            .map(SessionName::as_str)
            .collect::<Vec<_>>(),
        vec!["dead"]
    );
}

/// Stale sockets stay on disk but their checkpoints are offered for resurrection.
#[test]
fn scan_session_list_separates_live_from_resurrectable() {
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    let _listeners: Vec<UnixListener> = ["live-a", "live-b", "live-c"]
        .into_iter()
        .map(|name| {
            publish(info_dir.path(), name);
            make_socket(sock_dir.path(), name)
        })
        .collect();
    for name in ["dead-a", "dead-b"] {
        publish(info_dir.path(), name);
    }
    drop(make_socket(sock_dir.path(), "dead-b"));

    let (live, resurrectable) = scan("me", sock_dir.path(), info_dir.path());
    assert_eq!(
        live.keys().map(SessionName::as_str).collect::<Vec<_>>(),
        vec!["live-a", "live-b", "live-c"]
    );
    assert_eq!(
        resurrectable
            .keys()
            .map(SessionName::as_str)
            .collect::<Vec<_>>(),
        vec!["dead-a", "dead-b"]
    );
    assert!(sock_dir.path().join("dead-b").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn scan_session_list_keeps_a_full_backlog_live() {
    use std::os::fd::AsRawFd;
    let sock_dir = tempdir().unwrap();
    let info_dir = tempdir().unwrap();
    publish(info_dir.path(), "busy");
    let listener = make_socket(sock_dir.path(), "busy");
    // Safety: the listener owns this socket; only its backlog limit changes.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
    let path = sock_dir.path().join("busy");
    let _first = yinz_ipc::consts::ipc_connect(&path).unwrap();
    let _second = yinz_ipc::consts::ipc_connect(&path).unwrap();
    let (live, resurrectable) = scan("me", sock_dir.path(), info_dir.path());
    assert!(live.contains_key(&SessionName::new("busy")));
    assert!(resurrectable.is_empty());
    assert!(path.exists());
}

#[test]
fn recovery_acknowledgement_follows_checkpoint_rename_in_both_orders() {
    for rename_first in [false, true] {
        let root = tempdir().unwrap();
        let writer = SessionCheckpointWriter {
            cache_dir: Some(root.path().to_owned()),
            ..Default::default()
        };
        let old = SessionName::new("old");
        let renamed = SessionName::new("renamed");
        // No checkpoint yet: the recovery record is the only session data.
        let run = yinz_runtime::session_recovery::begin(&root.path().join(&old)).unwrap();
        if rename_first {
            writer.rename(&old, &renamed, || Ok(())).unwrap();
        }
        // Deliberately supply a name read before the rename.
        writer.acknowledge_recovery(old.clone(), &run).unwrap();
        if !rename_first {
            writer.rename(&old, &renamed, || Ok(())).unwrap();
        }
        assert!(!root.path().join(&old).exists());
        assert_eq!(
            yinz_runtime::session_recovery::pending(&root.path().join(&renamed)).unwrap(),
            None
        );
        assert!(root
            .path()
            .join(&renamed)
            .join(format!("recovery-ack-{run}"))
            .exists());
    }
}

/// A session whose panes moved away must not be restorable by a save that was already under way.
#[test]
fn a_discarded_checkpoint_stays_away() {
    let root = tempdir().unwrap();
    let writer = SessionCheckpointWriter::new(root.path().to_owned());
    let (old, name) = (SessionName::new("old"), SessionName::new("renamed"));
    let info = SessionInfo::new(name.clone());
    let layout = ("layout {}".to_owned(), BTreeMap::new());
    writer.write(old.clone(), info.clone(), &layout).unwrap();
    writer.rename(&old, &name, || Ok(())).unwrap();
    fs::create_dir(root.path().join("other")).unwrap();

    // Deliberately supply a name read before the rename.
    writer.discard(old.clone()).unwrap();
    assert!(!root.path().join(&name).exists());
    assert!(writer.write(old.clone(), info.clone(), &layout).is_err());
    assert!(writer.write_last(old.clone(), info, &layout).is_err());
    assert!(!root.path().join(&name).exists());
    assert!(root.path().join("other").exists());
    writer
        .discard(old)
        .expect("a session that never saved has nothing to discard");
}

/// The checkpoint task copies the last reported layout and then waits for the writer. The last
/// save can hold the writer meanwhile, and the copy is older than what it writes.
#[test]
fn a_checkpoint_waiting_for_the_last_save_does_not_replace_it() {
    let root = tempdir().unwrap();
    let writer = Arc::new(SessionCheckpointWriter::new(root.path().to_owned()));
    let name = SessionName::new("ending");
    let info = SessionInfo::new(name.clone());
    let layout = |contents: &str| (contents.to_owned(), BTreeMap::new());

    // A failed last save leaves the writer open, so the checkpoint task can still save.
    fs::write(root.path().join(&name), "in the way").unwrap();
    assert!(writer
        .write_last(name.clone(), info.clone(), &layout("failed"))
        .is_err());
    assert!(!writer.is_closed());
    fs::remove_file(root.path().join(&name)).unwrap();
    writer
        .write(name.clone(), info.clone(), &layout("earlier"))
        .unwrap();

    let held = writer.name.lock().unwrap();
    let queued = std::thread::spawn({
        let (writer, name, info) = (writer.clone(), name.clone(), info.clone());
        move || writer.write(name, info, &("earlier".to_owned(), BTreeMap::new()))
    });
    // The write is past everything it does before waiting for the lock.
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while writer.progress.lock().unwrap().waiting == 0 {
        assert!(Instant::now() < deadline, "the write never waited");
        std::thread::yield_now();
    }
    // What the last save does while it holds the lock.
    let session_dir = root.path().join(&name);
    yinz_runtime::session_checkpoint::write_checkpoint(
        &session_dir,
        &yinz_session::metadata::session_info::to_string(&info).unwrap(),
        &layout("last"),
    )
    .unwrap();
    writer.close();
    drop(held);
    assert!(queued.join().unwrap().is_err());

    let saved = yinz_runtime::session_checkpoint::SessionCheckpoint::read(&session_dir).unwrap();
    assert_eq!(fs::read_to_string(saved.layout_path()).unwrap(), "last");
}

#[test]
fn the_last_save_is_not_followed_by_another() {
    let root = tempdir().unwrap();
    let writer = SessionCheckpointWriter::new(root.path().to_owned());
    let name = SessionName::new("ending");
    let info = SessionInfo::new(name.clone());
    writer
        .write_last(
            name.clone(),
            info.clone(),
            &("last".into(), BTreeMap::new()),
        )
        .unwrap();
    // As `delete-session --force` does once the session has confirmed that it ended.
    fs::remove_dir_all(root.path().join(&name)).unwrap();
    assert!(writer
        .write(name.clone(), info, &("late".into(), BTreeMap::new()))
        .is_err());
    assert!(!root.path().join(&name).exists());
}
