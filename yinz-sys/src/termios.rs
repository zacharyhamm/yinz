//! The parts of `termios` that differ between C libraries.
//!
//! nix panics on a baud rate it has no name for, and rustix only converts what it read from a
//! terminal itself.

/// Settings with every flag, control character and speed zero.
#[expect(
    unsafe_code,
    reason = "the fields differ by platform, so no literal covers them"
)]
pub fn zeroed() -> libc::termios {
    // SAFETY: termios is integers and an array of integers, which all accept zero.
    unsafe { std::mem::zeroed() }
}

/// The input and output speeds.
#[expect(
    unsafe_code,
    reason = "only the C library knows where it keeps the speeds"
)]
pub fn speeds(termios: &libc::termios) -> (libc::speed_t, libc::speed_t) {
    // SAFETY: both calls only read the structure behind the reference.
    unsafe { (libc::cfgetispeed(termios), libc::cfgetospeed(termios)) }
}

/// Sets the input and output speeds. One the C library rejects stays unchanged.
///
/// Linux keeps the speed in `c_cflag`, so set that field first.
#[expect(
    unsafe_code,
    reason = "only the C library knows where it keeps the speeds"
)]
pub fn set_speeds(termios: &mut libc::termios, input: libc::speed_t, output: libc::speed_t) {
    // SAFETY: both calls only write the structure behind the exclusive reference.
    unsafe {
        libc::cfsetispeed(termios, input);
        libc::cfsetospeed(termios, output);
    }
}

#[cfg(test)]
#[path = "unit/termios.rs"]
mod tests;
