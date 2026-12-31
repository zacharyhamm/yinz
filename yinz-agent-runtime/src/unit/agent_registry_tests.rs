use super::*;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, UNIX_EPOCH};

#[test]
fn symlinked_registry_does_not_route_to_a_planted_binding() {
    let scratch = tempfile::tempdir().unwrap();
    let planted = scratch.path().join("planted");
    let root = scratch.path().join("registry");
    let live = Registration::new(&planted, "fake-", HashMap::new(), &sockets(), secure).unwrap();
    write_json(
        &live.dir.path().join("binding.json"),
        &json!({"session":"selected", "env":{"YINZ_SOCKET_DIR":"/untrusted"}}),
    )
    .unwrap();
    std::os::unix::fs::symlink(&planted, &root).unwrap();
    let agent = crate::test_environment(scratch.path());
    let trace = std::sync::Mutex::new(crate::report::ReportTrace::new(
        std::time::Instant::now(),
        Some(agent.report_log()),
    ));
    assert!(Reader::for_hook(&root, &agent, &trace).is_none());
    assert!(std::fs::read_to_string(&agent.log_file)
        .unwrap()
        .contains("outcome=refused"));

    let entry = scratch.path().join("entry");
    std::fs::create_dir(&entry).unwrap();
    std::os::unix::fs::symlink(live.dir.path(), entry.join("fake")).unwrap();
    let lookup = |root: &Path| {
        Reader::for_hook(root, &agent, &trace)
            .unwrap()
            .latest_binding::<Value>(|b| b["session"] == "selected")
            .unwrap()
    };
    assert!(lookup(&entry).is_none());
    assert_eq!(
        lookup(&planted).unwrap()["env"]["YINZ_SOCKET_DIR"],
        "/untrusted"
    );
}

#[test]
fn a_probe_in_progress_does_not_make_a_dead_lease_look_held() {
    let root = tempfile::tempdir().unwrap();
    let uid = root.path().metadata().unwrap().uid();
    let reader = Reader::open(root.path(), secure, uid).unwrap();
    let registration =
        Registration::new(root.path(), "dead-", HashMap::new(), &sockets(), secure).unwrap();
    registration._lease.unlock().unwrap();
    // Another hook's probe of the same dead lease, caught while it holds its lock.
    let concurrent_probe = File::open(registration.dir.path().join("lease")).unwrap();
    concurrent_probe.try_lock_shared().unwrap();
    assert!(!reader.lease_held(registration.dir.path()).unwrap());
    concurrent_probe.unlock().unwrap();
    registration._lease.lock().unwrap();
    assert!(reader.lease_held(registration.dir.path()).unwrap());
}

#[test]
fn lookup_uses_the_latest_live_binding_and_ignores_invalid_entries() {
    let root = tempfile::tempdir().unwrap();
    let uid = root.path().metadata().unwrap().uid();
    let reader = Reader::open(root.path(), secure, uid).unwrap();
    assert!(Reader::open(&root.path().join("missing"), secure, uid)
        .unwrap()
        .latest_binding::<Value>(|_| true)
        .unwrap()
        .is_none());
    assert!(!root.path().join("missing").exists());
    let first =
        Registration::new(root.path(), "first-", HashMap::new(), &sockets(), secure).unwrap();
    let second =
        Registration::new(root.path(), "second-", HashMap::new(), &sockets(), secure).unwrap();
    for (registration, number) in [(&first, 1), (&second, 2)] {
        let path = registration.dir.path().join("binding.json");
        write_json(&path, &json!({"session": "selected", "number": number})).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(number)),
            )
            .unwrap();
    }
    let lookup = || {
        reader
            .latest_binding::<Value>(|b| b["session"] == "selected")
            .unwrap()
    };
    assert_eq!(lookup().unwrap()["number"], 2);
    second._lease.unlock().unwrap();
    assert_eq!(lookup().unwrap()["number"], 1);
    second._lease.lock().unwrap();
    let path = second.dir.path().join("binding.json");
    for invalid in ["broken JSON".to_owned(), " ".repeat(16 * 1024 + 1)] {
        std::fs::write(&path, invalid).unwrap();
        assert_eq!(lookup().unwrap()["number"], 1);
    }
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(first.dir.path().join("binding.json"), &path).unwrap();
    assert!(reader.read_binding::<Value>(second.dir.path()).is_err());
    assert_eq!(lookup().unwrap()["number"], 1);
    std::fs::remove_file(path).unwrap();
    std::fs::create_dir(second.dir.path().join("binding.json")).unwrap();
    assert!(reader.read_binding::<Value>(second.dir.path()).is_err());
    assert_eq!(lookup().unwrap()["number"], 1);
    drop(first);
    assert!(lookup().is_none());
}

#[test]
fn leases_reject_symlinks_and_atomic_publication_keeps_the_old_binding_on_error() {
    let root = tempfile::tempdir().unwrap();
    let uid = root.path().metadata().unwrap().uid();
    let reader = Reader::open(root.path(), secure, uid).unwrap();
    let registration =
        Registration::new(root.path(), "live-", HashMap::new(), &sockets(), secure).unwrap();
    assert_eq!(
        std::fs::metadata(root.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(reader.lease_held(registration.dir.path()).unwrap());
    let fake = tempfile::tempdir_in(root.path()).unwrap();
    std::os::unix::fs::symlink(
        registration.dir.path().join("lease"),
        fake.path().join("lease"),
    )
    .unwrap();
    assert!(reader.lease_held(fake.path()).is_err());

    let path = registration.dir.path().join("binding.json");
    write_json(&path, &json!({"session": "original"})).unwrap();
    let foreign = Reader::open(root.path(), secure, uid ^ 1).unwrap();
    assert!(foreign.lease_held(registration.dir.path()).is_err());
    assert!(foreign
        .read_binding::<Value>(registration.dir.path())
        .is_err());
    let invalid = std::collections::BTreeMap::from([(vec![1, 2], "not a JSON object key")]);
    assert!(write_json(&path, &invalid).is_err());
    let (value, _) = reader
        .read_binding::<Value>(registration.dir.path())
        .unwrap()
        .unwrap();
    assert_eq!(value, json!({"session": "original"}));
}

fn sockets() -> std::path::PathBuf {
    std::path::PathBuf::from("/run/yinz-test/cv1")
}

/// Create the registry dir private to this user, as an installation's secure-dir helper does.
fn secure(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path).context("create registry dir")?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .context("protect registry dir")
}
