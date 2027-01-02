//! The calling process.

use std::io;

/// Runs `callback` when this process exits normally, before the callbacks registered earlier.
///
/// [`std::process::exit`] runs it too. `signal_hook::low_level::exit` does not.
#[expect(unsafe_code, reason = "std, nix and rustix have no exit hook")]
pub fn at_exit(callback: extern "C" fn()) -> io::Result<()> {
    // SAFETY: a safe `extern "C"` function can be called at any time, and aborts instead of
    // unwinding into C. It lives as long as the code that registers it: the C library runs the
    // callbacks of a shared object before unloading it.
    if unsafe { libc::atexit(callback) } != 0 {
        return Err(io::Error::from_raw_os_error(libc::ENOMEM));
    }
    Ok(())
}
