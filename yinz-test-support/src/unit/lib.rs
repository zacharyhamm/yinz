use super::*;

const SHORT: Duration = Duration::from_millis(50);
const PATIENT: Duration = Duration::from_secs(30);

#[test]
fn reexec_isolates_environment() {
    let original = std::env::var_os("YINZ_ISOLATION_SENTINEL");
    if reexec_test_with(|child| {
        child.env("YINZ_ISOLATION_SENTINEL", "child-only");
    }) {
        assert_eq!(std::env::var_os("YINZ_ISOLATION_SENTINEL"), original);
        return;
    }
    assert_eq!(
        std::env::var("YINZ_ISOLATION_SENTINEL").unwrap(),
        "child-only"
    );
}

#[test]
fn the_python_fixture_still_runs_after_path_is_cleared() {
    let interpreter = python_executable();
    assert!(Path::new(&interpreter).is_absolute(), "{interpreter}");
    let output = Command::new(interpreter)
        .env_clear()
        .env("PATH", "")
        .args(["-c", "print('ready')"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"ready\n");
}

#[test]
fn returns_immediately_when_the_condition_already_holds() {
    let watched = Watched::new(vec![1, 2, 3]);
    let started = Instant::now();
    let found = watched.wait_until("three items", PATIENT, |v| (v.len() == 3).then_some(v[2]));
    assert_eq!(found, 3);
    assert!(started.elapsed() < SHORT, "should not have waited at all");
}

#[test]
fn wakes_when_another_thread_writes() {
    let watched: Watched<Vec<u32>> = Watched::default();
    let writer = watched.clone();
    let handle = std::thread::spawn(move || {
        for n in 0..5 {
            writer.lock().push(n);
            std::thread::sleep(Duration::from_millis(5));
        }
    });

    let found = watched.wait_until("the fifth item", PATIENT, |v| v.get(4).copied());
    assert_eq!(found, 4);
    handle.join().unwrap();
}

#[test]
#[should_panic(expected = "timed out")]
fn panics_on_timeout() {
    let watched = Watched::new(0u32);
    watched.wait_until("a value that never arrives", SHORT, |v| {
        (*v == 1).then_some(())
    });
}

#[test]
fn the_timeout_panic_carries_the_description() {
    let watched = Watched::new(vec!["only-this"]);
    let panicked = std::panic::catch_unwind(|| {
        watched.wait_until_described(
            "two items",
            SHORT,
            |v| (v.len() == 2).then_some(()),
            |v| format!("{} item(s): {v:?}", v.len()),
        )
    })
    .unwrap_err();

    let message = panicked
        .downcast_ref::<String>()
        .expect("panic payload should be a String");
    assert!(message.contains("two items"), "{message}");
    assert!(message.contains("only-this"), "{message}");
}

#[test]
fn a_poisoned_lock_is_recovered_rather_than_propagated() {
    let watched = Watched::new(0u32);
    let poisoner = watched.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.lock();
        panic!("poisoning the mutex");
    })
    .join();

    // The panic above is the real failure and surfaces from that thread's join. Later waiters
    // should still see the state rather than a poison error.
    *watched.lock() = 7;
    assert_eq!(watched.get(), 7);
}

#[test]
fn writes_from_a_guard_are_visible_to_waiters() {
    let watched: Watched<Vec<u32>> = Watched::default();
    let writer = watched.clone();
    let handle = std::thread::spawn(move || {
        let mut guard = writer.lock();
        guard.push(1);
        guard.push(2);
        // Both pushes land before any waiter observes the state.
    });

    let len = watched.wait_until("a non-empty vec", PATIENT, |v| {
        (!v.is_empty()).then_some(v.len())
    });
    assert_eq!(len, 2, "a waiter should never observe a half-written guard");
    handle.join().unwrap();
}

#[test]
fn deadline_covers_success_and_expiry_with_the_final_state() {
    let log = Watched::new(vec![1]);
    let end = Instant::now() + SHORT;
    assert_eq!(
        log.wait_deadline(end, |v| v.first().copied(), Vec::len),
        Ok(1)
    );
    assert_eq!(
        log.wait_deadline(end, |v| v.get(1).copied(), Vec::len),
        Err(1)
    );
    assert!(Instant::now() >= end);
    log.lock().push(2);
    assert_eq!(
        log.wait_deadline(end, |v| v.get(1).copied(), Vec::len),
        Ok(2)
    );
}

#[test]
fn deadline_does_not_treat_a_panic_as_expiry() {
    let value = Watched::new(17);
    let panic = std::panic::catch_unwind(|| {
        value.wait_deadline(
            Instant::now(),
            |_| -> Option<()> { panic!("predicate") },
            |_| (),
        )
    })
    .unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"predicate"));
    assert_eq!(value.wait_until("recovered", SHORT, |v| Some(*v)), 17);
}

#[test]
fn linked_executables_share_the_file_and_survive_removal_of_another_name() {
    use std::os::unix::fs::MetadataExt;
    let dir = std::env::temp_dir().join(format!("yz-linked-executable-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let [source, first, second] = ["source", "first", "second"].map(|name| dir.join(name));
    crate::write_script(&source, "#!/bin/sh\nexit 0\n");
    let supports_links = std::fs::hard_link(&source, dir.join("probe")).is_ok();
    crate::link_executable(&source, &first);
    crate::link_executable(&source, &second);
    if supports_links {
        let inode = |path: &std::path::Path| path.metadata().unwrap().ino();
        assert_eq!(inode(&source), inode(&first));
    }
    std::fs::remove_file(&first).unwrap();
    assert!(std::process::Command::new(&second)
        .status()
        .unwrap()
        .success());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_held_build_stops_when_its_fixture_is_removed() {
    let dir = std::env::temp_dir().join(format!("yz-held-build-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    write_manifest_build(&dir, "wait_for_file release");
    let script = dir.join("make");
    // Hold the executable under a different name to model teardown before
    // the child gets to check for the marker, without racing the scheduler.
    let held = dir.join("held");
    std::fs::rename(script, &held).unwrap();
    let run = || Command::new(&held).current_dir(&dir).status().unwrap();
    assert_eq!(run().code(), Some(125));
    std::fs::write(dir.join("release"), "").unwrap();
    assert!(run().success());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "synced-fixture")]
#[test]
fn owned_synced_fixture_uses_the_selected_parent_and_cleans_up() {
    // Exercise the choice even on a host where the runner falls back to TMPDIR.
    let supplied = tempfile::tempdir().unwrap();
    if reexec_test_with(|child| {
        child.env(MEMORY_DIR_ENV_VAR, supplied.path());
    }) {
        return;
    }
    let parent = PathBuf::from(std::env::var_os(MEMORY_DIR_ENV_VAR).unwrap())
        .canonicalize()
        .unwrap();
    assert_ne!(parent, std::env::temp_dir().canonicalize().unwrap());
    for dir in [
        SyncedFixture::new().unwrap(),
        SyncedFixture::with_prefix("checkpoint-").unwrap(),
    ] {
        let path = dir.path().canonicalize().unwrap();
        assert_eq!(path.parent(), Some(parent.as_path()));
        std::fs::write(path.join("record"), "pending").unwrap();
        drop(dir);
        assert!(!path.exists());
    }
}

#[test]
fn synced_fixtures_use_the_runs_memory_directory_or_the_ordinary_one() {
    assert_eq!(
        synced_fixture_parent_from(Some("/dev/shm/run".into())),
        Path::new("/dev/shm/run")
    );
    assert_eq!(synced_fixture_parent_from(None), std::env::temp_dir());
}
