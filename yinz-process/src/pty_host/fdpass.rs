//! Passing a pty master descriptor between the supervisor and yinz-server over
//! the control socket, via `SCM_RIGHTS`.
//!
//! The handoff is deliberately its own one-byte `sendmsg`/`recvmsg` pair rather
//! than ancillary data bolted onto a framed message. Ancillary data is delivered
//! to whichever `recvmsg` consumes the byte it was attached to, and is silently
//! dropped if a plain `read` gets there first — so the control socket is always
//! read with exact-sized reads and never wrapped in a `BufReader`.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

use nix::{
    errno::Errno,
    fcntl::{fcntl, FcntlArg, FdFlag},
    sys::socket::{sendmsg, ControlMessage, MsgFlags},
};
use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
use yinz_runtime::errors::prelude::*;

/// Payload byte carrying the descriptor. The value is arbitrary; `sendmsg` needs
/// at least one byte for the ancillary data to have somewhere to attach.
const FD_SENTINEL: u8 = b'F';

/// How many descriptors a single handoff is willing to receive. Only the first is
/// kept; the rest are closed, including the descriptors installed before an
/// oversized ancillary message is truncated.
const MAX_HANDOFF_FDS: usize = 4;

// XNU installs every descriptor before copying out ancillary bytes and does not
// close the ones hidden by MSG_CTRUNC. Its sockargs(MT_CONTROL) rejects buffers
// larger than MCLBYTES (2048), so receive that full bound on Apple platforms.
// https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/uipc_syscalls.c
// rustix skips up to one word to align the buffer, so leave room for that.
#[cfg(target_vendor = "apple")]
const HANDOFF_CONTROL_BYTES: usize = 2048 + std::mem::size_of::<usize>();
#[cfg(not(target_vendor = "apple"))]
const HANDOFF_CONTROL_BYTES: usize = rustix::cmsg_space!(ScmRights(MAX_HANDOFF_FDS));

pub fn send_fd(sock: &UnixStream, fd: impl AsFd) -> Result<()> {
    let err_context = || "failed to hand off pty descriptor".to_string();
    let fds = [fd.as_fd().as_raw_fd()];
    let cmsgs = [ControlMessage::ScmRights(&fds)];
    let payload = [FD_SENTINEL];
    let iov = [IoSlice::new(&payload)];
    loop {
        match sendmsg::<()>(sock.as_raw_fd(), &iov, &cmsgs, MsgFlags::empty(), None) {
            Ok(0) => {
                return Err(anyhow!("peer accepted no bytes of the descriptor handoff"))
                    .with_context(err_context)
            },
            Ok(_) => return Ok(()),
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e).with_context(err_context),
        }
    }
}

pub fn recv_fd(sock: &UnixStream) -> Result<OwnedFd> {
    let err_context = || "failed to receive pty descriptor".to_string();
    // MSG_CMSG_CLOEXEC where it exists, so a concurrently spawned process cannot
    // inherit the master. macOS has no such flag, so it gets a (racy, but
    // best-available) fcntl right after the receive.
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd"
    ))]
    let flags = RecvFlags::CMSG_CLOEXEC;
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd"
    )))]
    let flags = RecvFlags::empty();

    let mut byte = [0u8; 1];
    let mut space = [MaybeUninit::uninit(); HANDOFF_CONTROL_BYTES];
    // nix refuses to iterate any SCM_RIGHTS after MSG_CTRUNC, but the kernel has
    // already installed the descriptors that fit. rustix yields an owner for each
    // one even then, and the buffer closes those nobody took when it drops.
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let message = rustix::io::retry_on_intr(|| {
        recvmsg(
            sock,
            &mut [IoSliceMut::new(&mut byte)],
            &mut ancillary,
            flags,
        )
    })
    .with_context(err_context)?;
    let mut received: Option<OwnedFd> = None;
    let mut received_count = 0;
    for control in ancillary.drain() {
        if let RecvAncillaryMessage::ScmRights(descriptors) = control {
            for descriptor in descriptors {
                received_count += 1;
                received.get_or_insert(descriptor);
            }
        }
    }
    if message.bytes == 0 {
        return Err(anyhow!(
            "control channel closed before the pty descriptor arrived"
        ))
        .with_context(err_context);
    }
    if message.flags.contains(ReturnFlags::CTRUNC) {
        return Err(anyhow!("descriptor handoff was truncated")).with_context(err_context);
    }
    if received_count > MAX_HANDOFF_FDS {
        return Err(anyhow!("descriptor handoff carried too many descriptors"))
            .with_context(err_context);
    }
    if byte[0] != FD_SENTINEL {
        return Err(anyhow!("invalid descriptor handoff sentinel")).with_context(err_context);
    }
    let received = received
        .ok_or_else(|| anyhow!("handoff carried no descriptor"))
        .with_context(err_context)?;
    set_cloexec(&received).with_context(err_context)?;
    Ok(received)
}

/// No-op where `MSG_CMSG_CLOEXEC` already did the job, and the close-the-window
/// fallback where it does not exist.
pub fn set_cloexec(fd: impl AsFd) -> Result<()> {
    let current = fcntl(&fd, FcntlArg::F_GETFD).context("failed to read fd flags")?;
    let mut flags = FdFlag::from_bits_truncate(current);
    if flags.contains(FdFlag::FD_CLOEXEC) {
        return Ok(());
    }
    flags.insert(FdFlag::FD_CLOEXEC);
    fcntl(&fd, FcntlArg::F_SETFD(flags)).context("failed to set FD_CLOEXEC")?;
    Ok(())
}

#[cfg(test)]
#[path = "../unit/pty_host_fdpass_tests.rs"]
mod pty_host_fdpass_tests;
