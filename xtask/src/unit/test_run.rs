use super::*;
use crate::owned_dir::TEST_CACHE_ROOT_ENV;
use std::io::{BufRead, Read};
use std::process::{Command, Stdio};

#[test]
fn test_creation_mask_is_private() {
    if std::env::var_os("YINZ_TEST_CREATION_MASK_CHILD").is_some() {
        private_creation_mask();
        let directory = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            directory.path().metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        return;
    }
    let output = Command::new("sh")
        .args(["-c", "umask 0002; exec \"$1\" --exact test_run::tests::test_creation_mask_is_private --nocapture", "sh"])
        .arg(std::env::current_exe().unwrap())
        .env("YINZ_TEST_CREATION_MASK_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn test_child() {
    let Ok(mode) = std::env::var("YINZ_TEST_RUN_CHILD") else {
        return;
    };
    let cache = std::path::PathBuf::from(std::env::var_os(TEST_CACHE_ROOT_ENV).unwrap())
        .join(std::process::id().to_string())
        .join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("artifact"), "test output").unwrap();
    // Deliberately leave a normal tempfile behind, as abrupt test exits do.
    let temporary = tempfile::NamedTempFile::new().unwrap().keep().unwrap();
    assert!(temporary.1.starts_with(std::env::var_os("TMPDIR").unwrap()));
    println!("READY");
    if mode == "killed" {
        let _ = std::io::stdin().read(&mut [0]);
    }
    if mode == "failed" {
        std::process::exit(1);
    }
}

#[test]
fn removes_artifacts_after_passing_failing_and_killed_children() {
    for mode in ["passed", "failed", "killed"] {
        let run = TestRun::new().unwrap();
        let path = run.path().to_path_buf();
        let worker = run
            .retain_worker(Path::new("/usr/bin/true"), false)
            .unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "test_run::tests::test_child", "--nocapture"])
            .env(TEST_CACHE_ROOT_ENV, &path)
            .env("TMPDIR", run.temp_dir())
            .env("YINZ_TEST_RUN_CHILD", mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                if line.unwrap() == "READY" {
                    send.send(()).unwrap();
                }
            }
        });
        let ready = receive.recv_timeout(std::time::Duration::from_secs(30));
        if ready.is_err() || mode == "killed" {
            child.kill().unwrap();
        }
        let status = child.wait().unwrap();
        ready.unwrap();
        assert_eq!(status.success(), mode == "passed");
        assert!(path
            .join(child.id().to_string())
            .join("cache/artifact")
            .exists());
        assert!(worker.exists());
        assert_eq!(std::fs::read_dir(run.temp_dir()).unwrap().count(), 1);
        drop(run);
        assert!(!path.exists(), "{mode} child's files survived runner exit");
    }
}

#[test]
fn worker_snapshot_survives_source_writes_and_replacement_until_runner_exit() {
    let source = tempfile::tempdir().unwrap();
    let binary = source.path().join("yinz");
    std::fs::copy("/usr/bin/true", &binary).unwrap();
    let run = TestRun::new().unwrap();
    let worker = run.retain_worker(&binary, false).unwrap();
    // A hardlink to a Cargo artifact would change along with an in-place write.
    std::fs::write(&binary, b"overwritten build artifact").unwrap();
    assert!(Command::new(&worker).status().unwrap().success());
    let replacement = source.path().join("replacement");
    std::fs::copy("/usr/bin/false", &replacement).unwrap();
    std::fs::rename(replacement, &binary).unwrap();
    assert!(!Command::new(&binary).status().unwrap().success());
    assert!(Command::new(&worker).status().unwrap().success());
    drop(run);
    assert!(!worker.exists());
}

#[test]
fn v1_retained_worker_is_a_private_copy() {
    use std::os::unix::fs::MetadataExt;
    let run = TestRun::new().unwrap();
    let binary = std::env::current_exe().unwrap();
    let worker = run
        .retain_worker(&binary, cfg!(target_os = "linux"))
        .unwrap();
    let output = Command::new(&worker).arg("--list").output().unwrap();
    assert!(output.status.success());
    let copy = worker.symlink_metadata().unwrap();
    let source = binary.metadata().unwrap();
    assert!(copy.is_file());
    let receipt = std::fs::read_to_string(worker.with_extension("receipt")).unwrap();
    assert!(receipt.starts_with(&format!("{} {} ", copy.dev(), copy.ino())));
    // The build and the temporary directory can be on different devices.
    assert_ne!((copy.dev(), copy.ino()), (source.dev(), source.ino()));
    drop(run);
    assert!(!worker.exists());
}

#[test]
#[cfg(target_os = "linux")]
fn memory_directory_is_private_and_removed_with_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let shared = tempfile::tempdir().unwrap();
    let memory = lease_memory_dir(&shared.path().join("runs")).unwrap();
    let path = memory.path().to_path_buf();
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    std::fs::write(path.join("left-by-a-killed-test"), "x").unwrap();
    drop(memory);
    assert!(!path.exists());
}

#[test]
#[cfg(target_os = "linux")]
fn memory_directory_is_optional() {
    assert!(!is_roomy_tmpfs(Path::new("/proc")));
    assert!(!is_roomy_tmpfs(Path::new("/dev/shm/no-such-directory")));
    // A file where the parent belongs refuses the directory for every user, root included.
    let shared = tempfile::tempdir().unwrap();
    let blocked = shared.path().join("runs");
    std::fs::write(&blocked, "").unwrap();
    assert!(lease_memory_dir(&blocked).is_none());
    // The host decides whether there is one, but asking never fails.
    if let Some(memory) = memory_dir() {
        assert!(memory.path().starts_with("/dev/shm"));
    }
}

#[test]
fn ci_rejects_flaky_results_while_development_inherits_the_policy() {
    let sh = xshell::Shell::new().unwrap();
    let _flaky = sh.push_env("NEXTEST_FLAKY_RESULT", "pass");
    let _retries = sh.push_env("NEXTEST_RETRIES", "1");
    let run = TestRun::new().unwrap();
    for (policy, expected) in [
        (TestPolicy::Inherit, "pass 1"),
        (TestPolicy::Check, "fail 1"),
    ] {
        let command = sh
            .cmd("sh")
            .args(["-c", r#"echo "$NEXTEST_FLAKY_RESULT $NEXTEST_RETRIES""#]);
        assert_eq!(policy.apply(&run, command).read().unwrap(), expected);
    }
}
