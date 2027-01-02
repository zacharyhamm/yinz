//! Bounds the life of a fixture child, even if the test that owns it dies.
use nix::sys::signal::{SigSet, Signal};
use std::{os::unix::process::CommandExt, process::Command};

/// Ends the child with SIGALRM after this many seconds. The alarm survives exec.
#[expect(unsafe_code, reason = "yinz-sys has no step that sets an alarm")]
pub(crate) fn end_after(command: &mut Command, seconds: u32) {
    // SAFETY: the closure only makes async-signal-safe system calls on the child's own signal
    // state. It neither allocates nor locks, and its errors are plain errno values.
    unsafe {
        command.pre_exec(move || {
            yinz_sys::signal::reset(libc::SIGALRM)?;
            let mut alarm = SigSet::empty();
            alarm.add(Signal::SIGALRM);
            alarm.thread_unblock()?;
            nix::unistd::alarm::set(seconds);
            Ok(())
        });
    }
}
