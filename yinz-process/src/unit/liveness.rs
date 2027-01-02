use super::*;

#[test]
fn process_exit_observation_refuses_live_processes_and_invalid_pids() {
    assert!(!has_exited(std::process::id()).unwrap());
    assert!(has_exited(0).is_err());
    assert!(has_exited(1).is_err());
}

#[test]
fn process_exit_observation_recognizes_unreaped_children() {
    use std::time::{Duration, Instant};
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let exited = yinz_test_support::Watched::new(false);
    std::thread::scope(|scope| {
        let exited = &exited;
        let pid = child.id();
        scope.spawn(move || {
            let deadline = Instant::now() + yinz_test_support::default_timeout();
            while Instant::now() < deadline {
                if has_exited(pid).unwrap() {
                    *exited.lock() = true;
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(5));
            }
        });
        exited.wait_until(
            "unreaped child to be observed exited",
            yinz_test_support::default_timeout(),
            |exited| (*exited).then_some(()),
        );
    });
    assert!(child.wait().unwrap().success());
    assert!(has_exited(child.id()).unwrap());
}

/// Linux shows a process as a zombie once its main thread has exited, even while others run.
#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "std cannot end a process's main thread and leave another one running"
)]
#[test]
fn a_process_whose_main_thread_has_exited_is_not_observed_exited() {
    use nix::sys::signal::{kill, Signal};
    use nix::sys::wait::{waitid, waitpid, Id, WaitPidFlag};
    use nix::unistd::Pid;

    extern "C" fn run(_: *mut libc::c_void) -> *mut libc::c_void {
        loop {
            // SAFETY: pause has no arguments and only suspends this thread.
            unsafe { libc::pause() };
        }
    }
    // SAFETY: the child only starts a thread and ends its own main thread. glibc allows
    // pthread_create after a fork, and nothing here depends on another thread's state.
    let pid = match unsafe { libc::fork() } {
        // SAFETY: as above. `thread` is an integer and writable, `run` takes no argument and
        // never returns, and the exit call ends only this thread.
        0 => unsafe {
            let mut thread = std::mem::zeroed();
            if libc::pthread_create(&mut thread, std::ptr::null(), run, std::ptr::null_mut()) != 0 {
                libc::_exit(1);
            }
            libc::syscall(libc::SYS_exit, 0);
            unreachable!()
        },
        pid => pid,
    };
    assert!(pid > 0);
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    let leader_exited = loop {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        if stat.rsplit_once(") ").unwrap().1.starts_with('Z') {
            break true;
        }
        if std::time::Instant::now() >= deadline {
            break false;
        }
        // The kernel publishes no event for the exit of a main thread alone.
        std::thread::park_timeout(std::time::Duration::from_millis(5));
    };
    let exited = has_exited(pid as u32);
    let before = pidfd_exited(pid);
    let fallback = terminated(pid);
    let child = Pid::from_raw(pid);
    kill(child, Signal::SIGKILL).unwrap();
    // Keep the multithreaded process unreaped, as it can be after server replacement.
    waitid(Id::Pid(child), WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT).unwrap();
    let after = pidfd_exited(pid);
    let observed = has_exited(pid as u32);
    waitpid(child, None).unwrap();
    assert!(observed.unwrap());
    if let Some(before) = before {
        assert!(!before, "another thread was still running");
        assert_eq!(after, Some(true), "the whole process exited");
    }
    assert!(leader_exited, "the main thread did not exit");
    assert!(!exited.unwrap());
    assert_ne!(fallback, Some(true));
}

#[test]
fn a_zombie_reaped_between_probes_is_observed_exited() {
    let probes = std::cell::Cell::new(0);
    let present = || {
        probes.set(probes.get() + 1);
        Ok(probes.get() == 1)
    };
    assert!(observe_exit(present, || None).unwrap());
    assert_eq!(probes.get(), 2);
}

#[test]
fn an_unreadable_process_that_remains_present_is_not_observed_exited() {
    assert!(!observe_exit(|| Ok(true), || None).unwrap());
    assert!(!observe_exit(|| Ok(true), || Some(false)).unwrap());
    assert!(observe_exit(|| Ok(true), || Some(true)).unwrap());
    assert!(observe_exit(|| Ok(false), || unreachable!()).unwrap());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn zombie_and_reaping_processes_are_terminated() {
    use sysinfo::ProcessStatus;
    assert!(is_terminated(ProcessStatus::Zombie));
    assert!(is_terminated(ProcessStatus::Dead));
    assert!(!is_terminated(ProcessStatus::Run));
    assert!(!is_terminated(ProcessStatus::Sleep));
    assert!(!is_terminated(ProcessStatus::UninterruptibleDiskSleep));
}

#[test]
fn an_incarnation_is_stable_and_ends_with_its_process() {
    let mut child = std::process::Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let recorded = incarnation(pid).unwrap();
    assert_eq!(incarnation(pid).unwrap(), recorded);
    assert_eq!(recorded.boot.is_some(), cfg!(target_os = "linux"));
    assert!(!incarnation_has_exited(pid, Some(&recorded)).unwrap());
    assert!(!incarnation_has_exited(pid, None).unwrap());
    drop(child.stdin.take());
    child.wait().unwrap();
    incarnation(pid).unwrap_err();
    assert!(incarnation_has_exited(pid, Some(&recorded)).unwrap());
    assert!(incarnation_has_exited(pid, None).unwrap());
}

/// A pid is reused after a crash, and starts are counted again after a reboot.
#[test]
fn another_process_with_the_pid_proves_the_recorded_one_gone() {
    let pid = std::process::id();
    let current = incarnation(pid).unwrap();
    let earlier = ProcessIncarnation {
        started: current.started - 1,
        ..current.clone()
    };
    assert!(incarnation_has_exited(pid, Some(&earlier)).unwrap());
    let before_the_reboot = ProcessIncarnation {
        boot: Some("another boot".into()),
        ..current.clone()
    };
    assert_eq!(
        incarnation_has_exited(pid, Some(&before_the_reboot)).unwrap(),
        cfg!(target_os = "linux")
    );
    let without_a_boot = ProcessIncarnation {
        boot: None,
        ..current
    };
    assert!(!incarnation_has_exited(pid, Some(&without_a_boot)).unwrap());
}

#[cfg(target_os = "linux")]
#[test]
fn a_new_boot_proves_exit_even_when_the_reused_pid_denies_probes() {
    let pid = std::process::id();
    let denied = |_| Err(nix::errno::Errno::EPERM).context("probe denied");
    assert!(has_exited_since(pid, boot().unwrap().as_deref(), denied).is_err());
    assert!(has_exited_since(pid, None, denied).is_err());
    assert!(has_exited_since(pid, Some("previous boot"), denied).unwrap());
    assert!(has_exited_since(0, Some("previous boot"), denied).is_err());
}
