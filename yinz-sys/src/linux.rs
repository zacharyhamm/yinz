//! Linux calls.

use std::ffi::CStr;
use std::io;
use std::os::fd::{AsFd, AsRawFd};

/// Calls `statx`. Fields that the kernel does not report are zero.
///
/// rustix means to drop request bits that it does not know, such as `STATX_MNT_ID_UNIQUE`. Version
/// 1.1 lets them through, but only because its flag type counts every bit as known. It also
/// reports `ENOSYS` for other errors when it finds `statx` unavailable. The C library emulates the
/// call on `ENOSYS`. This does none of that.
#[expect(
    unsafe_code,
    reason = "no safe crate promises to pass on newer request bits"
)]
pub fn statx(
    directory: impl AsFd,
    name: &CStr,
    flags: i32,
    request: u32,
) -> io::Result<libc::statx> {
    // SAFETY: statx is integers and arrays of integers, which all accept zero.
    let mut status: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: the name is terminated and `status` is writable. The kernel never writes more than
    // the 256 bytes that its ABI fixes for this structure, whatever the request asks for.
    let result = unsafe {
        libc::syscall(
            libc::SYS_statx,
            directory.as_fd().as_raw_fd(),
            name.as_ptr(),
            flags,
            request,
            &raw mut status,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(status)
}

// Miri does not know the system call number.
#[cfg(all(test, not(miri)))]
#[path = "unit/linux.rs"]
mod tests;
