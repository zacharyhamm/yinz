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
#[test]
fn a_process_whose_main_thread_has_exited_is_not_observed_exited() {
    extern "C" fn run(_: *mut libc::c_void) -> *mut libc::c_void {
        loop {
            // SAFETY: pause only suspends this thread.
            unsafe { libc::pause() };
        }
    }
    // SAFETY: the child only starts a thread and ends its own main thread. glibc allows
    // pthread_create after a fork, and nothing here depends on another thread's state.
    let pid = match unsafe { libc::fork() } {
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
    // SAFETY: the PID belongs to our unreaped child.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
        libc::waitpid(pid, std::ptr::null_mut(), 0);
    }
    assert!(leader_exited, "the main thread did not exit");
    assert!(!exited.unwrap());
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
