//! The calling process.

/// Ends the process at once, without running destructors, `atexit` handlers or stdio flushes.
#[expect(unsafe_code, reason = "neither rustix nor nix wraps _exit")]
pub fn exit_immediately(status: i32) -> ! {
    // SAFETY: _exit takes any status. It ends every thread without running more of this
    // program's code, so nothing can observe a value that was never dropped.
    unsafe { libc::_exit(status) }
}
