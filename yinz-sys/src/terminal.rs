//! Terminal ownership.

use nix::sys::signal::{SigSet, SigmaskHow, Signal};
use rustix::process::Pid;
use std::{io, os::fd::AsFd};

/// Makes `group` the foreground process group of `terminal`, also from a background group.
///
/// The kernel stops a background caller with SIGTTOU unless this thread blocks it. This only
/// makes system calls, so it can run between fork and exec.
pub fn set_foreground(terminal: impl AsFd, group: Pid) -> io::Result<()> {
    let mut blocked = SigSet::empty();
    blocked.add(Signal::SIGTTOU);
    let previous = blocked.thread_swap_mask(SigmaskHow::SIG_BLOCK)?;
    let result = rustix::termios::tcsetpgrp(terminal, group);
    previous.thread_set_mask()?;
    Ok(result?)
}
