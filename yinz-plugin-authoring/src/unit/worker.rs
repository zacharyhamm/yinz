use super::*;
#[cfg(target_os = "linux")]
use rustix::process::{getpid, set_child_subreaper};
use rustix::{
    io::Errno,
    process::{test_kill_process, waitpid, WaitOptions},
};

#[test]
fn worker_generation_survives_installed_executable_replacement_and_cleans_up() {
    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("yinz");
    yinz_test_support::write_warm_script(&binary, "#!/bin/sh\nprintf old-worker\n");
    let pinned = pin_executable(&binary, None).unwrap();
    let retained = pinned.path.clone();
    let replacement = root.path().join("replacement");
    yinz_test_support::write_warm_script(&replacement, "#!/bin/sh\nprintf new-worker\n");
    std::fs::rename(&replacement, &binary).unwrap();
    assert_eq!(
        Command::new(&retained).output().unwrap().stdout,
        b"old-worker"
    );
    assert_eq!(
        Command::new(&binary).output().unwrap().stdout,
        b"new-worker"
    );
    drop(pinned);
    assert!(!retained.exists());
}

#[test]
fn worker_generation_borrows_only_the_runners_matching_snapshot() {
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir().unwrap();
    let generation = root.path().join("generation");
    yinz_test_support::write_warm_script(&generation, "#!/bin/sh\nprintf shared-worker\n");
    // Multiple test processes (or sequential sessions) must keep using the same
    // inode without allocating another executable or taking ownership of cleanup.
    for _ in 0..16 {
        let pinned = pin_executable(&generation, Some(&generation)).unwrap();
        assert!(pinned._directory.is_none());
        let pinned_file = pinned.path.metadata().unwrap();
        let original = generation.metadata().unwrap();
        assert_eq!(
            (pinned_file.dev(), pinned_file.ino()),
            (original.dev(), original.ino())
        );
        assert_eq!(
            Command::new(&pinned.path).output().unwrap().stdout,
            b"shared-worker"
        );
        drop(pinned);
        assert!(generation.exists());
    }
    // A child that overrides its worker must still retain its own generation,
    // even if it inherited the runner's snapshot metadata.
    let other = root.path().join("other");
    yinz_test_support::write_warm_script(&other, "#!/bin/sh\nprintf other-worker\n");
    let pinned = pin_executable(&other, Some(&generation)).unwrap();
    let retained = pinned.path.clone();
    assert!(pinned._directory.is_some());
    std::fs::remove_file(other).unwrap();
    assert_eq!(
        Command::new(&retained).output().unwrap().stdout,
        b"other-worker"
    );
    drop(pinned);
    assert!(!retained.exists());
}

#[test]
fn worker_transport_rejects_abnormal_exit_and_invalid_output() {
    for script in [
        "printf garbage",
        "printf '{\"Ok\":{\"Analysis\":{\"diagnostics\":[],\"outline\":[],\"permissions\":[],\"warnings\":[]}}}'; exit 7",
        "kill -KILL $$",
    ] {
        assert!(exchange(Command::new("/bin/sh").args(["-c", script]), b"", DEADLINE).is_err());
    }
    assert!(exchange(&mut Command::new("/does/not/exist"), b"", DEADLINE).is_err());
}

#[test]
fn worker_that_exits_without_reading_reports_its_status_and_stderr() {
    // A binary that rejects the worker argument never reads its request. Whether it exits
    // before the first write, mid-write or after it, the error must be the worker's own.
    // A default pipe holds 16 pages, 1 MiB with 64 KiB pages, and an unprivileged pipe
    // cannot grow past the default 1 MiB `pipe-max-size`; 4 MiB fits neither.
    for (size, fits_pipe) in [(16, true), (4 * 1024 * 1024, false)] {
        let error = exchange(
            Command::new("/bin/sh")
                .args([
                    "-c",
                    "echo \"unexpected argument $1\" >&2; exit 3",
                    "worker",
                ])
                .arg("--unknown"),
            &vec![b' '; size],
            DEADLINE,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("unexpected argument --unknown"),
            "{message}"
        );
        assert!(message.contains("exit status: 3"), "{message}");
        assert!(!message.contains("Broken pipe"), "{message}");
        // No pipe buffer holds this request, so the worker cannot have taken all of it.
        if !fits_pipe {
            assert!(message.contains("before reading its request"), "{message}");
        }
    }
}

#[test]
fn worker_timeout_reaps_the_child_even_when_input_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let error = exchange(
        Command::new("/bin/sh")
            .args(["-c", "echo $$ > \"$1\"; exec sleep 60", "worker"])
            .arg(&pid_file),
        &vec![b' '; 1024 * 1024],
        Duration::from_secs(2),
    )
    .unwrap_err();
    assert!(error.to_string().contains("deadline"), "{error:#}");
    let pid = read_pid(&pid_file);
    assert_eq!(
        waitpid(Some(pid), WaitOptions::NOHANG).unwrap_err(),
        Errno::CHILD
    );
    assert!(test_kill_process(pid).is_err());
}

fn read_pid(file: &Path) -> Pid {
    let pid = std::fs::read_to_string(file).unwrap();
    Pid::from_raw(pid.trim().parse().unwrap()).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn worker_timeout_kills_descendants_that_hold_its_pipes_open() {
    // Act as init for this test so we can inspect the orphan's exit status without
    // depending on the machine's init process to reap it promptly.
    set_child_subreaper(Some(getpid())).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("descendant");
    let result = supervise(
        Command::new("/bin/sh")
            .args(["-c", "sleep 60 & echo $! > \"$1\"; exit 0", "worker"])
            .arg(&pid_file),
        &[],
        Duration::from_secs(2),
    );
    let pid = read_pid(&pid_file);
    let (reaped, status) = waitpid(Some(pid), WaitOptions::empty()).unwrap().unwrap();
    assert_eq!(reaped, pid);
    set_child_subreaper(None).unwrap();
    assert!(result.unwrap_err().to_string().contains("deadline"));
    assert_eq!(status.terminating_signal(), Some(libc::SIGKILL));
}

/// A reaped leader gives up the number of its group, and the group that gets it next would be
/// killed in its place at the deadline.
#[cfg(target_os = "linux")]
#[test]
fn worker_leader_keeps_its_number_while_a_helper_outside_the_group_holds_a_pipe() {
    use rustix::process::{kill_process, waitid, WaitId, WaitIdOptions};
    let dir = tempfile::tempdir().unwrap();
    let pids = dir.path().join("pids");
    let script = "setsid sleep 60 & echo $$ $! > \"$1.new\"; mv \"$1.new\" \"$1\"";
    std::thread::scope(|scope| {
        let result = scope.spawn(|| {
            supervise(
                Command::new("/bin/sh")
                    .args(["-c", script, "worker"])
                    .arg(&pids),
                &[],
                Duration::from_secs(2),
            )
        });
        while !pids.exists() && !result.is_finished() {
            std::thread::yield_now();
        }
        let pids = std::fs::read_to_string(&pids).unwrap();
        let [leader, helper] = [0, 1].map(|index| {
            let pid = pids.split_whitespace().nth(index).unwrap();
            Pid::from_raw(pid.parse().unwrap()).unwrap()
        });
        // The supervisor looks every millisecond, and its deadline is two seconds away.
        let exit = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
        waitid(WaitId::Pid(leader), exit).unwrap();
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            assert!(
                waitid(WaitId::Pid(leader), exit).is_ok(),
                "reaped too early"
            );
            std::thread::yield_now();
        }
        let error = result.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("deadline"), "{error:#}");
        kill_process(helper, Signal::KILL).unwrap();
    });
}

#[test]
fn worker_drains_both_pipes_before_accepting_a_response() {
    let output = exchange(Command::new("/bin/sh").args(["-c", "head -c 1000000 /dev/zero >&2; cat >/dev/null; printf '{\"Ok\":{\"Analysis\":{\"diagnostics\":[],\"outline\":[],\"permissions\":[],\"warnings\":[]}}}'"]), &vec![b' '; 1024 * 1024], DEADLINE).unwrap();
    assert_eq!(output["Analysis"]["diagnostics"], serde_json::json!([]));
}

#[test]
fn worker_frame_limits_cover_requests_and_both_output_streams() {
    assert!(exchange(
        &mut Command::new("/does/not/exist"),
        &vec![0; MAX + 1],
        DEADLINE
    )
    .unwrap_err()
    .to_string()
    .contains("request exceeds"));
    // stdout and stderr use the same bounded reader.
    assert!(drain(&mut std::io::Cursor::new([1]), &mut vec![0; MAX])
        .unwrap_err()
        .to_string()
        .contains("output exceeds"));
}

#[test]
fn v1_launch_origin_requires_verified_image() {
    let binary = std::env::current_exe().unwrap();
    let pin = pin_executable(&binary, None).unwrap();
    assert!(!pin.verified_image().unwrap());
    assert!(pin.image().is_none());
    let borrowed = pin_executable(&binary, Some(&binary)).unwrap();
    assert!(!borrowed.verified_image().unwrap());
    assert!(borrowed.image().is_none());
    assert!(!pin.is_test_companion() && !borrowed.is_test_companion());
    #[cfg(target_os = "linux")]
    {
        generation_identity::verify(pin.path()).unwrap();
        let wrong = tempfile::NamedTempFile::new().unwrap();
        assert!(generation_identity::verify(wrong.path()).is_err());
    }
}

#[test]
fn worker_test_companion_keeps_its_unverified_pin_alive() {
    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("yinz");
    yinz_test_support::write_warm_script(&binary, "#!/bin/sh\nprintf companion\n");
    let pin = std::sync::Arc::new(pin_executable(&binary, None).unwrap());
    let retained = pin.path.clone();
    let companion = pin.clone().into_test_companion();
    assert!(companion.is_test_companion());
    assert!(!pin.is_test_companion());
    // A companion never passes for the server's own verified image.
    assert!(!companion.verified_image().unwrap());
    assert!(companion.image().is_none());
    let same = companion.clone().into_test_companion();
    assert!(std::sync::Arc::ptr_eq(&same, &companion));
    drop((pin, same));
    assert_eq!(
        Command::new(companion.path()).output().unwrap().stdout,
        b"companion"
    );
    drop(companion);
    assert!(!retained.exists());
}
