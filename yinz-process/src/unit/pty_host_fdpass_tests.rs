use super::*;

use nix::pty::openpty;
use nix::sys::stat::fstat;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

fn stream_pair() -> (UnixStream, UnixStream) {
    // `UnixStream::pair` sets FD_CLOEXEC on every platform, unlike
    // `SockFlag::SOCK_CLOEXEC`, which does not exist on macOS.
    UnixStream::pair().expect("socketpair failed")
}

fn is_cloexec(fd: impl AsFd) -> bool {
    let flags = fcntl(&fd, FcntlArg::F_GETFD).expect("F_GETFD failed");
    FdFlag::from_bits_truncate(flags).contains(FdFlag::FD_CLOEXEC)
}

/// The whole design rests on this: the supervisor opens the pty and the server
/// drives the master it was handed, with no byte proxying in between.
#[test]
fn a_handed_off_pty_master_is_usable_by_the_receiver() {
    let (sender, receiver) = stream_pair();
    let pty = openpty(None, &None).expect("openpty failed");

    send_fd(&sender, &pty.master).expect("send_fd failed");
    let received = recv_fd(&receiver).expect("recv_fd failed");

    // Writing to the received master must show up on the slave, proving it is the
    // same pty and not a copy of something else.
    let mut master = std::fs::File::from(received);
    master
        .write_all(b"hello\n")
        .expect("write to master failed");
    master.flush().expect("flush failed");

    let mut slave = std::fs::File::from(pty.slave);
    let mut buf = [0u8; 6];
    slave.read_exact(&mut buf).expect("read from slave failed");
    assert_eq!(&buf, b"hello\n");
}

/// Without this a pty master briefly exists as an inheritable descriptor, and a
/// supervisor spawned concurrently for another pane would inherit it — keeping a
/// dead pane's pty open and suppressing its EOF.
#[test]
fn received_descriptors_are_close_on_exec() {
    let (sender, receiver) = stream_pair();
    let pty = openpty(None, &None).expect("openpty failed");

    send_fd(&sender, &pty.master).expect("send_fd failed");
    let received = recv_fd(&receiver).expect("recv_fd failed");

    assert!(
        is_cloexec(&received),
        "handed-off pty master must not be inheritable across exec"
    );
}

#[test]
fn recv_fd_reports_a_closed_channel_rather_than_blocking() {
    let (sender, receiver) = stream_pair();
    drop(sender);
    let err = recv_fd(&receiver).expect_err("expected an error on a closed channel");
    assert!(
        format!("{err:#}").contains("closed"),
        "unexpected error: {err:#}"
    );
}

/// `recv_fd` also calls this on a descriptor that `MSG_CMSG_CLOEXEC` already marked.
#[test]
fn set_cloexec_is_idempotent() {
    let (sock, _peer) = stream_pair();
    fcntl(&sock, FcntlArg::F_SETFD(FdFlag::empty())).unwrap();
    assert!(!is_cloexec(&sock));
    for _ in 0..2 {
        set_cloexec(&sock).expect("set_cloexec failed");
        assert!(is_cloexec(&sock));
    }
}

/// A peer that sends the sentinel byte without attaching a descriptor — a
/// supervisor that got its `sendmsg` wrong, or a plain `write` racing the
/// ancillary data — must be reported rather than leaving the server holding a
/// descriptor it never received.
#[test]
fn a_handoff_that_carries_no_descriptor_is_reported() {
    let (mut sender, receiver) = stream_pair();
    sender.write_all(b"F").expect("write failed");

    let err = recv_fd(&receiver).expect_err("a payload with no descriptor should be refused");
    assert!(
        format!("{err:#}").contains("no descriptor"),
        "unexpected error: {err:#}"
    );
}

fn send_two_fds(sock: &UnixStream, first: impl AsFd, second: impl AsFd) {
    let fds = [first.as_fd().as_raw_fd(), second.as_fd().as_raw_fd()];
    let cmsgs = [ControlMessage::ScmRights(&fds)];
    let payload = *b"F";
    let iov = [IoSlice::new(&payload)];
    sendmsg::<()>(sock.as_raw_fd(), &iov, &cmsgs, MsgFlags::empty(), None)
        .expect("sendmsg with two descriptors failed");
}

/// The kernel installs every descriptor a peer attaches, asked for or not, so a
/// supervisor that sent two would leak one into the server for the life of the
/// session. `recv_fd` keeps the first and drops the rest, and dropping an
/// `OwnedFd` closes it.
///
/// Proven by what the extra descriptor keeps alive rather than by counting open
/// files: `/proc/self/fd` is process-wide, and the rest of the suite is opening
/// and closing descriptors on other threads throughout. Here the second
/// descriptor is one end of a socketpair whose only other copy we drop, so the
/// probe reads EOF once the descriptor is gone.
///
/// Retried against a deadline rather than read once: other tests in this binary
/// fork, and a child that has forked but not yet exec'd holds a dup of every
/// descriptor open in this process, this handoff's extra one included. That keeps
/// the probe's peer alive for the microseconds until the exec, which has nothing
/// to do with the rule under test. A descriptor `recv_fd` really leaked is held
/// for the life of the test process and never reports EOF, so the deadline still
/// fails the case this test is for.
#[test]
fn only_the_first_descriptor_of_a_handoff_is_kept() {
    let (sender, receiver) = stream_pair();
    let pty = openpty(None, &None).expect("openpty failed");
    let (probe, extra) = stream_pair();
    probe
        .set_nonblocking(true)
        .expect("set_nonblocking failed on the probe");

    send_two_fds(&sender, &pty.master, &extra);
    // Our own copy goes, so the descriptor the kernel installed for `recv_fd` is
    // the only one left holding the probe's peer open.
    drop(extra);

    let received = recv_fd(&receiver).expect("recv_fd failed");
    assert!(
        is_cloexec(&received),
        "the descriptor that was kept must not be inheritable across exec"
    );

    // Which of the two was kept, not merely that one was: both arrive marked
    // cloexec, so the flag alone would be just as happy if `recv_fd` had kept the
    // socket that followed the master. A descriptor the kernel installs from
    // `SCM_RIGHTS` shares its open file description with the one that was sent, so
    // device and inode match the master exactly and match nothing else.
    let sent = fstat(pty.master.as_fd()).expect("fstat on the sent master failed");
    let kept = fstat(received.as_fd()).expect("fstat on the received descriptor failed");
    assert_eq!(
        (kept.st_dev, kept.st_ino),
        (sent.st_dev, sent.st_ino),
        "the kept descriptor should be the pty master, the first of the two sent"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = [0u8; 1];
    loop {
        match (&probe).read(&mut buf) {
            Ok(0) => break,
            Ok(n) => panic!("the probe unexpectedly carried {n} bytes"),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    panic!(
                        "the second descriptor of the handoff was still open for the whole \
                         deadline — recv_fd leaked it, and a supervisor could hold a pane's \
                         pty open forever"
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            },
            Err(e) => panic!("reading the probe failed: {e}"),
        }
    }
}

#[test]
fn rejected_handoffs_close_every_installed_descriptor() {
    for (sentinel, count) in [(FD_SENTINEL, MAX_HANDOFF_FDS + 4), (b'X', 1)] {
        let (sender, receiver) = stream_pair();
        let (mut probe, extra) = stream_pair();
        probe
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let fds = vec![extra.as_raw_fd(); count];
        sendmsg::<()>(
            sender.as_raw_fd(),
            &[IoSlice::new(&[sentinel])],
            &[ControlMessage::ScmRights(&fds)],
            MsgFlags::empty(),
            None,
        )
        .unwrap();
        drop(extra);

        assert!(recv_fd(&receiver).is_err());
        assert_eq!(
            probe
                .read(&mut [0u8; 1])
                .expect("rejected handoff leaked a descriptor"),
            0,
            "no received descriptor may keep the peer alive after rejection"
        );
    }
}

#[cfg(target_vendor = "apple")]
#[test]
fn a_control_only_handoff_closes_its_descriptor_before_reporting_eof() {
    let (sender, receiver) = stream_pair();
    let (mut probe, extra) = stream_pair();
    probe
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    sendmsg::<()>(
        sender.as_raw_fd(),
        &[IoSlice::new(&[])],
        &[ControlMessage::ScmRights(&[extra.as_raw_fd()])],
        MsgFlags::empty(),
        None,
    )
    .unwrap();
    sender.shutdown(std::net::Shutdown::Write).unwrap();
    drop(extra);

    assert!(recv_fd(&receiver).is_err());
    assert_eq!(probe.read(&mut [0u8; 1]).unwrap(), 0);
}
