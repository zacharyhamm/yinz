use super::*;
use std::io::{BufRead, Read};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn private_parent() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

struct Owner(Child);

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_owner(parent: &Path) -> (Owner, mpsc::Receiver<PathBuf>) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "owned_dir::tests::subprocess_owner",
            "--nocapture",
        ])
        .env("YINZ_OWNED_DIR_TEST_PARENT", parent)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for line in io::BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if let Some(path) = line.strip_prefix("READY ") {
                send.send(PathBuf::from(path)).unwrap();
            }
        }
    });
    (Owner(child), receive)
}

#[test]
fn subprocess_owner() {
    let Some(parent) = std::env::var_os("YINZ_OWNED_DIR_TEST_PARENT") else {
        return;
    };
    let root = OwnedDir::new(Path::new(&parent)).unwrap();
    fs::write(root.path().join("data"), "in use").unwrap();
    println!("READY {}", root.path().display());
    let _ = io::stdin().read(&mut [0]);
}

#[test]
fn concurrent_creation_preserves_live_roots_and_reclaims_killed_owners() {
    let parent = private_parent();
    let children: Vec<_> = (0..4).map(|_| spawn_owner(parent.path())).collect();
    let roots: Vec<_> = children
        .iter()
        .map(|(_, ready)| ready.recv_timeout(Duration::from_secs(30)).unwrap())
        .collect();
    for _ in 0..10 {
        let root = OwnedDir::new(parent.path()).unwrap();
        for path in &roots {
            assert_eq!(fs::read_to_string(path.join("data")).unwrap(), "in use");
        }
        drop(root);
    }
    drop(children); // SIGKILL each owner, then reap it: no destructor could run.
    let root = OwnedDir::new(parent.path()).unwrap();
    for path in roots {
        assert!(!path.exists(), "abandoned root: {path:?}");
    }
    drop(root);
    assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1); // permanent registry lock
}

#[test]
fn last_user_removes_child_then_host_even_during_unwinding() {
    let parent = private_parent();
    let root = OwnedDir::new(parent.path()).unwrap();
    let root_path = root.path().to_path_buf();
    let one = root.child().unwrap();
    let one_path = one.path().to_path_buf();
    let two = root.child().unwrap();
    let user = one.clone();
    drop(one);
    assert!(one_path.exists());
    drop(user);
    assert!(!one_path.exists());
    assert!(two.path().exists());
    drop(root);
    assert!(root_path.exists());
    let _ = std::panic::catch_unwind(|| {
        let _two = two;
        panic!("host error");
    });
    assert!(!root_path.exists());
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Model a killed owner: release its lease without running directory cleanup.
fn abandon(root: Arc<OwnedDir>) -> PathBuf {
    let mut root = std::mem::ManuallyDrop::new(Arc::try_unwrap(root).unwrap());
    drop(root.lease.take());
    root.path.clone()
}

/// Directories the owner closed to itself, at the root and at every level below it.
fn close_directories(root: &Path) {
    let unreadable = root.join("config.d/unreadable");
    let nested = unreadable.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("file"), "data").unwrap();
    set_mode(&nested, 0o500);
    set_mode(&unreadable, 0);
    set_mode(&root.join("config.d"), 0o555);
    set_mode(root, 0o500);
}

#[test]
fn read_only_directories_are_reclaimed_and_dropped() {
    let parent = private_parent();
    let root = OwnedDir::new(parent.path()).unwrap();
    close_directories(root.path());
    let abandoned = abandon(root);

    let root = OwnedDir::new(parent.path()).unwrap();
    assert!(!abandoned.exists());
    let child = root.child().unwrap();
    let child_path = child.path().to_path_buf();
    close_directories(child.path());
    drop(child);
    assert!(!child_path.exists());
    close_directories(root.path());
    drop(root);
    assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1); // permanent registry lock
}

#[test]
fn a_leftover_that_cannot_be_removed_stops_neither_creation_nor_reclamation() {
    let parent = private_parent();
    let roots: Vec<_> = (0..9)
        .map(|_| OwnedDir::new(parent.path()).unwrap())
        .collect();
    let mut abandoned: Vec<_> = roots.into_iter().map(abandon).collect();
    // Removing a directory fails on a file for every user, root included.
    let stuck = abandoned.remove(4);
    fs::remove_dir(&stuck).unwrap();
    fs::write(&stuck, "not a directory").unwrap();

    let root = OwnedDir::new(parent.path()).unwrap();
    assert!(root.path().is_dir());
    for path in &abandoned {
        assert!(!path.exists(), "abandoned root: {path:?}");
        assert!(!path.with_extension("lease").exists());
    }
    assert!(stuck.exists());
    assert!(stuck.with_extension("lease").exists());

    // The kept lease lets a later start finish the cleanup.
    fs::remove_file(&stuck).unwrap();
    fs::create_dir(&stuck).unwrap();
    drop(root);
    drop(OwnedDir::new(parent.path()).unwrap());
    assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1);
}

#[test]
fn restoring_access_does_not_follow_symlinks_out_of_the_root() {
    use std::os::unix::fs::symlink;
    let parent = private_parent();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("read-only");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "persistent").unwrap();
    set_mode(&target, 0o500);

    let link_to_target = |root: &Path| {
        let locked = root.join("locked");
        fs::create_dir(&locked).unwrap();
        symlink(&target, locked.join("outside")).unwrap();
        symlink(&target, root.join("outside")).unwrap();
        set_mode(&locked, 0o500);
    };
    let root = OwnedDir::new(parent.path()).unwrap();
    link_to_target(root.path());
    let abandoned = abandon(root);
    let root = OwnedDir::new(parent.path()).unwrap();
    assert!(!abandoned.exists());
    link_to_target(root.path());
    drop(root);
    assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1);

    let mode = fs::metadata(&target).unwrap().mode() & 0o7777;
    let kept = fs::read_to_string(target.join("keep")).unwrap();
    set_mode(&target, 0o700); // Let the fixture remove itself.
    assert_eq!(mode, 0o500);
    assert_eq!(kept, "persistent");
}

#[test]
fn inherited_lease_protects_children_after_runner_disappears() {
    let parent = private_parent();
    let root = OwnedDir::new(parent.path()).unwrap();
    root.inherit_lock().unwrap();
    let path = root.path().to_path_buf();
    let mut child = Owner(
        Command::new("sh")
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    abandon(root);
    drop(OwnedDir::new(parent.path()).unwrap());
    assert!(
        path.exists(),
        "a live child still holds the inherited lease"
    );
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    drop(OwnedDir::new(parent.path()).unwrap());
    assert!(!path.exists());
}

#[test]
fn reclamation_does_not_follow_symlinks_or_sweep_unmarked_directories() {
    use std::os::unix::fs::symlink;
    let parent = private_parent();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("keep"), "persistent").unwrap();
    let unmarked = parent.path().join("eaa93fef-8f25-40eb-81b1-1c4e03321070");
    fs::create_dir(&unmarked).unwrap();
    symlink(outside.path(), parent.path().join("rsymlink")).unwrap();
    File::create(parent.path().join("rsymlink.lease")).unwrap();
    symlink(
        outside.path().join("keep"),
        parent.path().join("rfile.lease"),
    )
    .unwrap();
    let root = OwnedDir::new(parent.path()).unwrap();
    symlink(outside.path(), root.path().join("nested")).unwrap();
    drop(root);
    assert_eq!(
        fs::read_to_string(outside.path().join("keep")).unwrap(),
        "persistent"
    );
    assert!(unmarked.exists());
    assert!(parent.path().join("rfile.lease").is_symlink());
}

#[test]
fn externally_removed_directories_are_already_clean() {
    let parent = private_parent();
    let root = OwnedDir::new(parent.path()).unwrap();
    fs::remove_dir_all(root.path()).unwrap();
    drop(root);
    assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1);
}

#[test]
fn registry_symlinks_and_writable_shared_parents_are_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let parent = private_parent();
    fs::set_permissions(parent.path(), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(OwnedDir::new(parent.path()).is_err());
    fs::set_permissions(parent.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    fs::write(outside.path(), "persistent").unwrap();
    symlink(outside.path(), parent.path().join(".registry.lock")).unwrap();
    assert!(OwnedDir::new(parent.path()).is_err());
    assert_eq!(fs::read_to_string(outside.path()).unwrap(), "persistent");
}
