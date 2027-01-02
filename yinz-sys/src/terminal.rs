//! Terminal ownership.

use rustix::process::Pid;
use std::{io, os::fd::AsFd};

/// Makes `group` the foreground process group of `terminal`, also from a background group.
///
/// The kernel stops a background caller with SIGTTOU unless this thread blocks it. This only
/// makes system calls, so it can run between fork and exec.
#[expect(
    unsafe_code,
    reason = "rustix has no safe way to change the signal mask"
)]
pub fn set_foreground(terminal: impl AsFd, group: Pid) -> io::Result<()> {
    // SAFETY: sigset_t is plain integers, which accept zero.
    let (mut blocked, mut previous): (libc::sigset_t, libc::sigset_t) =
        unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    // SAFETY: both sets are initialized and live for the calls. The mask belongs to this
    // thread, and the matching call below restores it.
    let error = unsafe {
        libc::sigemptyset(&mut blocked);
        libc::sigaddset(&mut blocked, libc::SIGTTOU);
        libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, &mut previous)
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error));
    }
    let result = rustix::termios::tcsetpgrp(terminal, group);
    // SAFETY: `previous` is the mask the successful call above stored. A null old set is allowed.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut()) };
    Ok(result?)
}
