//! Waiting for input.

use rustix::{
    event::{fd_set_insert, fd_set_num_elements, FdSetElement, FdSetIter, Timespec},
    fd::{AsRawFd, BorrowedFd},
};

/// Waits until one of `fds` is readable or the timeout expires, and says which are.
///
/// macOS terminals support `select` but not `poll`. Unlike nix's `FdSet`, this takes any
/// descriptor number: a process with many inherited descriptors can exceed FD_SETSIZE.
#[expect(
    unsafe_code,
    reason = "nix's safe select cannot take a descriptor past FD_SETSIZE"
)]
pub fn readable<const N: usize>(
    fds: [BorrowedFd<'_>; N],
    timeout: Option<&Timespec>,
) -> rustix::io::Result<[bool; N]> {
    let fds = fds.map(|fd| fd.as_raw_fd());
    let nfds = fds.iter().max().map_or(0, |highest| highest + 1);
    let mut readable = vec![FdSetElement::default(); fd_set_num_elements(N, nfds)];
    for fd in fds {
        fd_set_insert(&mut readable, fd);
    }
    // SAFETY: the set holds only borrowed descriptors, which stay open during the call, and has
    // room for every number below nfds.
    unsafe { rustix::event::select(nfds, Some(&mut readable), None, None, timeout) }?;
    Ok(fds.map(|fd| FdSetIter::new(&readable).any(|ready| ready == fd)))
}
