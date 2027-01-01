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
