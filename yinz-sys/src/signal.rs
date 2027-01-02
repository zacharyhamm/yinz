//! Signal dispositions that run no handler. `signal-hook` installs the ones that do.

use std::{ffi::c_int, io};

/// Discards `signal` from now on. An ignored signal stays ignored across exec.
pub fn ignore(signal: c_int) -> io::Result<()> {
    dispose(signal, libc::SIG_IGN)
}

/// Gives `signal` its default action.
pub fn reset(signal: c_int) -> io::Result<()> {
    dispose(signal, libc::SIG_DFL)
}

#[expect(
    unsafe_code,
    reason = "nix and rustix leave every disposition change unsafe"
)]
fn dispose(signal: c_int, disposition: libc::sighandler_t) -> io::Result<()> {
    debug_assert!(disposition == libc::SIG_IGN || disposition == libc::SIG_DFL);
    // SAFETY: both callers pass a disposition that installs no handler, so no code of ours can
    // run in signal context. The kernel rejects an invalid signal number with EINVAL.
    if unsafe { libc::signal(signal, disposition) } == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether this process ignores `signal`.
#[expect(unsafe_code, reason = "nix and rustix have no safe disposition query")]
pub fn is_ignored(signal: c_int) -> io::Result<bool> {
    // SAFETY: sigaction is integers, a signal set and a nullable function pointer, which all
    // accept zero.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new action makes this a query, and `action` is writable for its result.
    if unsafe { libc::sigaction(signal, std::ptr::null(), &mut action) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(action.sa_sigaction == libc::SIG_IGN)
}

// Miri cannot fork or change signal actions.
#[cfg(all(test, not(miri)))]
#[path = "unit/signal.rs"]
mod tests;
