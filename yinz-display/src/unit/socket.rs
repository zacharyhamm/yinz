use super::*;
use std::os::unix::fs::symlink;
use tempfile::TempDir;

const PANE: &str = "abcdef012345";
const OTHER: &str = "0123456789ab";

fn directory() -> (TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("apps");
    (root, path)
}

fn open(path: &Path) -> Directory {
    Directory::open(path).unwrap()
}

/// What an app leaves that was killed.
fn leave_stale(path: &Path) {
    let socket = new_socket().unwrap();
    bind(&socket, &address(path).unwrap()).unwrap();
    listen(&socket, BACKLOG).unwrap();
    drop(socket);
    // Another test in this process can start a program meanwhile, which holds the socket until
    // it runs.
    let limit = Instant::now() + yinz_test_support::default_timeout();
    while !matches!(connect(path).unwrap(), Answer::Refused) {
        assert!(Instant::now() < limit, "{} stays open", path.display());
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

#[test]
fn only_a_whole_reference_names_a_socket() {
    assert!(is_reference(PANE));
    for name in [
        "",
        "abcdef01234",
        "abcdef0123456",
        "abcdef01234g",
        "../abcdef012",
    ] {
        assert!(!is_reference(name), "{name:?}");
        let (_root, path) = directory();
        assert!(open(&path).listen(name).is_err());
        assert_eq!(path.read_dir().unwrap().count(), 0);
    }
}

#[test]
fn nobody_else_can_look_into_the_directory() {
    let (root, path) = directory();
    let mode = || path.metadata().unwrap().mode() & 0o777;
    open(&path);
    assert_eq!(mode(), 0o700);
    std::fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
    open(&path);
    assert_eq!(mode(), 0o700);

    let link = root.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(Directory::open(&link).is_err());
    let missing = root.path().join("missing/apps");
    assert!(Directory::open(&missing).is_err());
}

#[test]
fn an_app_can_be_found_until_it_ends() {
    let (_root, path) = directory();
    assert!(open(&path).connect(PANE).unwrap().is_none());
    let app = open(&path).listen(PANE).unwrap();
    assert!(app.accept().unwrap().is_none());
    let window = open(&path).connect(PANE).unwrap();
    assert!(window.is_some());
    assert!(app.accept().unwrap().is_some());
    assert!(open(&path).connect(OTHER).unwrap().is_none());
    drop(app);
    assert_eq!(path.read_dir().unwrap().count(), 0);
}

#[test]
fn only_the_sockets_of_ended_apps_are_removed() {
    let (_root, path) = directory();
    let app = open(&path).listen(PANE).unwrap();
    // It is too busy to answer.
    let mut waiting = Vec::new();
    while let Ok(Some(window)) = open(&path).connect(PANE) {
        waiting.push(window);
    }
    leave_stale(&path.join(OTHER));
    std::fs::write(path.join("notes"), "not an app").unwrap();
    open(&path).sweep().unwrap();
    assert!(path.join(PANE).exists());
    assert!(!path.join(OTHER).exists());
    assert!(path.join("notes").exists());
    assert!(open(&path).listen(PANE).is_err());
    drop(app);

    // Both a window and a new app do so for their own pane.
    leave_stale(&path.join(PANE));
    assert!(open(&path).connect(PANE).unwrap().is_none());
    assert!(!path.join(PANE).exists());
    leave_stale(&path.join(PANE));
    let _app = open(&path).listen(PANE).unwrap();
    assert!(open(&path).connect(PANE).unwrap().is_some());
}

#[test]
fn an_app_leaves_the_socket_of_the_next_one() {
    let (_root, path) = directory();
    let first = open(&path).listen(PANE).unwrap();
    std::fs::remove_file(path.join(PANE)).unwrap();
    let _second = open(&path).listen(PANE).unwrap();
    drop(first);
    assert!(open(&path).connect(PANE).unwrap().is_some());
}

/// The socket exists before it can take connections, and a window can see it then.
#[test]
fn a_window_waits_for_an_app_that_is_about_to_listen() {
    let (_root, path) = directory();
    let directory = open(&path);
    let lock = directory.lock().unwrap();
    let socket = new_socket().unwrap();
    bind(&socket, &address(&path.join(PANE)).unwrap()).unwrap();
    assert!(matches!(
        connect(&path.join(PANE)).unwrap(),
        Answer::Refused
    ));
    std::thread::scope(|scope| {
        let window = scope.spawn(|| open(&path).connect(PANE));
        listen(&socket, BACKLOG).unwrap();
        drop(lock);
        assert!(window.join().unwrap().unwrap().is_some());
    });
}

#[test]
fn a_lock_that_nobody_releases_does_not_hold_up_an_app_forever() {
    let (_root, path) = directory();
    let directory = open(&path);
    let _lock = directory.lock().unwrap();
    let error = open(&path).listen(PANE).err().unwrap();
    assert!(format!("{error:#}").starts_with("lock "), "{error:#}");
}

fn owner(host: Option<&str>) -> Owner {
    Owner {
        host: host.map(str::to_owned),
        session: "main".to_owned(),
    }
}

fn record(host: Option<&str>) -> Record {
    Record {
        app: AppId::random().unwrap(),
        program: "editor".to_owned(),
        owner: owner(host),
    }
}

fn files(path: &Path) -> Vec<String> {
    let mut files = open(path).files().unwrap();
    files.sort();
    files
}

#[test]
fn an_app_outside_any_pane_has_a_private_record() {
    let (_root, path) = directory();
    let (here, there) = (record(None), record(Some("host")));
    let (windows, listener, display) = open(&path).host(&here).unwrap();
    let other = open(&path).host(&there).unwrap();
    assert!(open(&path).connect(here.app.as_str()).unwrap().is_some());
    assert!(windows.accept().unwrap().is_some());
    assert!(std::os::unix::net::UnixStream::connect(&display).is_ok());
    assert!(listener.accept().is_ok());
    let file = path.join(here.app.record());
    assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
    let text = std::fs::read_to_string(&file).unwrap();
    let expected = format!(
        r#"{{"app":"{}","program":"editor","host":null,"session":"main"}}"#,
        here.app
    );
    assert_eq!(text, expected);

    // Each session finds only its own, also when one of them gets a new name.
    let directory = open(&path);
    assert_eq!(
        directory.records_of(&here.owner).unwrap(),
        std::slice::from_ref(&here)
    );
    let renamed = Owner {
        session: "renamed".to_owned(),
        ..there.owner.clone()
    };
    directory.hand_over(&there.owner, &renamed).unwrap();
    assert!(directory.records_of(&there.owner).unwrap().is_empty());
    assert_eq!(directory.records_of(&renamed).unwrap().len(), 1);
    assert_eq!(directory.records_of(&owner(None)).unwrap().len(), 1);

    directory.sweep().unwrap();
    assert_eq!(files(&path).len(), 6);
    drop((windows, other));
    assert_eq!(files(&path), [] as [&str; 0]);
}

/// Everything that a killed process can leave, at any point of its start and its end. The app's pane
/// can still be there, so the record stays until someone knows that it is not.
#[test]
fn only_the_record_of_an_ended_app_stays() {
    let (_root, path) = directory();
    let record = record(None);
    let others = [record.app.record(), record.app.display()];
    for left in [
        &[true, true, true][..],
        &[true, false, false],
        &[false, true, true],
        &[false, false, true],
    ] {
        let leave = || {
            open(&path);
            if left[0] {
                leave_stale(&path.join(record.app.as_str()));
            }
            for (file, _) in others.iter().zip(&left[1..]).filter(|(_, left)| **left) {
                std::fs::write(path.join(file), "{}").unwrap();
            }
            std::fs::write(path.join(UNFINISHED_RECORD), "{").unwrap();
        };
        leave();
        assert!(open(&path).connect(record.app.as_str()).unwrap().is_none());
        let kept: Vec<_> = others[..1].iter().filter(|_| left[1]).collect();
        let unfinished = UNFINISHED_RECORD.to_owned();
        let expected: Vec<_> = [&unfinished].into_iter().chain(kept.clone()).collect();
        assert_eq!(
            files(&path).iter().collect::<Vec<_>>(),
            expected,
            "{left:?}"
        );
        leave();
        open(&path).sweep().unwrap();
        assert_eq!(files(&path).iter().collect::<Vec<_>>(), kept, "{left:?}");
        open(&path).forget(&record.app).unwrap();
        assert_eq!(files(&path), [] as [&str; 0], "{left:?}");
    }
}

#[test]
fn an_app_with_a_pane_keeps_its_record() {
    let (_root, path) = directory();
    let record = record(None);
    let (windows, listener, _) = open(&path).host(&record).unwrap();
    let keeps = windows.keeps_record();
    keeps.set(true);
    assert!(open(&path).forget(&record.app).is_err(), "it runs");
    drop((windows, listener));
    assert_eq!(files(&path), [record.app.record()]);
    assert_eq!(open(&path).records_of(&record.owner).unwrap(), [record]);
}

#[test]
fn an_app_that_cannot_be_found_does_not_start() {
    let (_root, path) = directory();
    let record = record(None);
    open(&path);
    // Nothing can replace this with a record.
    let blocked = path.join(record.app.record());
    std::fs::create_dir(&blocked).unwrap();
    assert!(open(&path).host(&record).is_err());
    std::fs::remove_dir(&blocked).unwrap();
    open(&path).sweep().unwrap();
    assert_eq!(files(&path), [] as [&str; 0]);

    // A record that says nothing hides only its own app.
    let (_windows, _, _) = open(&path).host(&record).unwrap();
    let broken = AppId::random().unwrap();
    std::fs::write(path.join(broken.record()), "{").unwrap();
    std::fs::copy(
        path.join(record.app.record()),
        path.join(AppId::random().unwrap().record()),
    )
    .unwrap();
    assert_eq!(open(&path).records_of(&owner(None)).unwrap(), [record]);
}
