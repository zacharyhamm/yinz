//! The process's real-time timer, which also counts through exec.

use nix::sys::signal::{SigSet, Signal};
use std::{io, time::Duration};

/// Ends this process with SIGALRM after this time, even if it inherited that signal blocked or
/// ignored. Replaces an earlier timer. This only makes system calls, so it can run between fork
/// and exec.
pub fn end_after(after: Duration) -> io::Result<()> {
    crate::signal::reset(libc::SIGALRM)?;
    let mut alarm = SigSet::empty();
    alarm.add(Signal::SIGALRM);
    alarm.thread_unblock()?;
    arm(after)
}

#[expect(
    unsafe_code,
    reason = "no crate wraps setitimer, and nix's alarm only counts whole seconds"
)]
fn arm(after: Duration) -> io::Result<()> {
    // Zero would stop the timer.
    let after = after.max(Duration::from_micros(1));
    let timer = libc::itimerval {
        it_interval: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        it_value: libc::timeval {
            tv_sec: after.as_secs() as libc::time_t,
            tv_usec: after.subsec_micros() as libc::suseconds_t,
        },
    };
    // SAFETY: setitimer reads one local itimerval and discards the old one.
    if unsafe { libc::setitimer(libc::ITIMER_REAL, &timer, std::ptr::null_mut()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The time left until the timer fires, or `None` if it does not run.
#[expect(unsafe_code, reason = "no crate wraps getitimer")]
pub fn remaining() -> Option<Duration> {
    let zero = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut timer = libc::itimerval {
        it_interval: zero,
        it_value: zero,
    };
    // SAFETY: getitimer writes one local itimerval.
    if unsafe { libc::getitimer(libc::ITIMER_REAL, &mut timer) } != 0 {
        return None;
    }
    let remaining = Duration::from_secs(timer.it_value.tv_sec.max(0) as u64)
        + Duration::from_micros(timer.it_value.tv_usec.max(0) as u64);
    (!remaining.is_zero()).then_some(remaining)
}
