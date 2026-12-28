//! Conservative process-exit observations for recoverable ownership transfers.
use yinz_runtime::errors::prelude::*;
use yinz_types::session_migration::ProcessIncarnation;

/// A missing PID or an observed zombie (or reaping) process cannot retain server descriptors. A live
/// reused PID is deliberately indistinguishable from the original owner here:
/// callers must inspect its process incarnation before taking any action.
pub fn has_exited(pid: u32) -> Result<bool> {
    has_exited_since(pid, None, probe_pid)
}

fn has_exited_since(
    pid: u32,
    recorded_boot: Option<&str>,
    probe: impl FnOnce(i32) -> Result<bool>,
) -> Result<bool> {
    let raw = i32::try_from(pid).context("invalid process id")?;
    anyhow::ensure!(raw > 1, "invalid process id");
    // A different boot proves exit even if another user now owns this PID.
    if let Some(then) = recorded_boot
        && let Ok(Some(now)) = boot()
        && then != now
    {
        return Ok(true);
    }
    probe(raw)
}

fn probe_pid(raw: i32) -> Result<bool> {
    let signal_probe = || match nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None) {
        Err(nix::errno::Errno::ESRCH) => Ok(false),
        Err(error) => Err(error).context("inspect process liveness"),
        Ok(()) => Ok(true),
    };
    observe_exit(signal_probe, || {
        #[cfg(target_os = "linux")]
        if let Some(exited) = pidfd_exited(raw) {
            return Some(exited);
        }
        terminated(raw)
    })
}

/// An adopted PTY host can remain unreaped after exit. A process pidfd reports
/// exit of the last thread even when we cannot read the zombie's status or task list.
/// Fall back to the existing probes on older kernels or under syscall filters.
#[cfg(target_os = "linux")]
fn pidfd_exited(pid: i32) -> Option<bool> {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    use std::os::fd::{AsFd, FromRawFd, OwnedFd};

    // SAFETY: pidfd_open takes only scalar arguments. Zero flags select the whole process.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    if raw < 0 {
        return None;
    }
    // SAFETY: a successful pidfd_open returns a new descriptor owned by this caller.
    let fd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
    let mut fds = [PollFd::new(fd.as_fd(), PollFlags::POLLIN)];
    match poll(&mut fds, PollTimeout::ZERO).ok()? {
        0 => Some(false),
        _ if fds[0].revents()?.contains(PollFlags::POLLIN) => Some(true),
        _ => None,
    }
}

/// What tells the process that has `pid` now from every other one that gets it. An error if it
/// has exited.
pub fn incarnation(pid: u32) -> Result<ProcessIncarnation> {
    anyhow::ensure!(!has_exited(pid)?, "process {pid} has exited");
    let id = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[id]),
        true,
        sysinfo::ProcessRefreshKind::nothing(),
    );
    let started = system
        .process(id)
        .and_then(crate::process_start::start_token)
        .with_context(|| format!("read when process {pid} started"))?;
    Ok(ProcessIncarnation {
        started,
        boot: boot()?,
    })
}

#[cfg(target_os = "linux")]
fn boot() -> Result<Option<String>> {
    let id =
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id").context("read the boot id")?;
    Ok(Some(id.trim().to_owned()))
}

#[cfg(not(target_os = "linux"))]
fn boot() -> Result<Option<String>> {
    Ok(None)
}

/// [`has_exited`] for the process that had `pid` when `recorded` was read: another process that
/// has the pid now proves that one gone. Without a record, any live process counts as it.
pub fn incarnation_has_exited(pid: u32, recorded: Option<&ProcessIncarnation>) -> Result<bool> {
    if has_exited_since(pid, recorded.and_then(|id| id.boot.as_deref()), probe_pid)? {
        return Ok(true);
    }
    let Some(recorded) = recorded else {
        return Ok(false);
    };
    match incarnation(pid) {
        Ok(current) => Ok(is_another(recorded, &current)),
        // It can exit in between.
        Err(error) => match has_exited(pid) {
            Ok(true) => Ok(true),
            _ => Err(error),
        },
    }
}

fn is_another(recorded: &ProcessIncarnation, current: &ProcessIncarnation) -> bool {
    recorded.started != current.started
        || matches!((&recorded.boot, &current.boot), (Some(then), Some(now)) if then != now)
}

/// Whether the process has terminated and only waits to be reaped, or `None` when it could not
/// be read.
#[cfg(not(target_os = "macos"))]
fn terminated(pid: i32) -> Option<bool> {
    let id = sysinfo::Pid::from_u32(pid.cast_unsigned());
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[id]),
        true,
        sysinfo::ProcessRefreshKind::nothing(),
    );
    let terminated = is_terminated(system.process(id)?.status());
    // Linux also shows a process as a zombie when only its main thread has exited. The main
    // thread stays listed until the process is reaped, so any second entry is a live thread.
    #[cfg(target_os = "linux")]
    if terminated {
        let threads = std::fs::read_dir(format!("/proc/{pid}/task"))
            .ok()?
            .collect::<std::io::Result<Vec<_>>>()
            .ok()?;
        return Some(threads.len() <= 1);
    }
    Some(terminated)
}

/// Whether the process has terminated and only waits to be reaped, or `None` when it could not
/// be read. sysinfo cannot tell here: XNU finds a zombie only when this query's argument is
/// nonzero, and sysinfo passes zero.
#[cfg(target_os = "macos")]
fn terminated(pid: i32) -> Option<bool> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the buffer is writable for the size passed with it.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    // SAFETY: the kernel filled the whole structure, and zeroes are valid for it anyway.
    (read == size).then(|| unsafe { info.assume_init() }.pbi_status == libc::SZOMB)
}

/// While its parent reaps it, a zombie is briefly `Dead` (`X`) and still
/// accepts signal probes before it leaves the process table.
#[cfg(not(target_os = "macos"))]
fn is_terminated(status: sysinfo::ProcessStatus) -> bool {
    matches!(
        status,
        sysinfo::ProcessStatus::Zombie | sysinfo::ProcessStatus::Dead
    )
}

/// `is_present` reports whether the PID still exists; `is_terminated` inspects its
/// status, returning `None` when the process could not be read.
fn observe_exit(
    is_present: impl Fn() -> Result<bool>,
    is_terminated: impl FnOnce() -> Option<bool>,
) -> Result<bool> {
    if !is_present()? {
        return Ok(true);
    }
    match is_terminated() {
        Some(terminated) => Ok(terminated),
        // A zombie reaped between the two probes vanishes from the process table.
        // Probe again so that reaping is not mistaken for a live process; failure
        // to inspect a still-present process is uncertainty, not death.
        None => Ok(!is_present()?),
    }
}

#[cfg(test)]
#[path = "unit/liveness.rs"]
mod tests;
