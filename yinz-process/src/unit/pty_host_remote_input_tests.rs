use super::*;

use std::io::Read;

use nix::sys::termios::{cfmakeraw, tcgetattr, tcsetattr, SetArg};
use yinz_types::internal_ids::ProcessId;

use crate::pty_host::client::PtyHostHandle;
use crate::pty_host::remote::protocol::{self, MAX_STREAM_PAYLOAD};

struct Pane {
    session: Arc<PaneSession>,
    slave: std::fs::File,
    wire: Wire,
    /// What the session on the other end of the wire is sent.
    peer: UnixStream,
    generation: u64,
    _control_peer: UnixStream,
}

/// A pane whose program takes its input as it is, and so far reads none.
fn pane() -> Pane {
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut raw = tcgetattr(&pty.slave).unwrap();
    cfmakeraw(&mut raw);
    tcsetattr(&pty.slave, SetArg::TCSANOW, &raw).unwrap();
    let (control, control_peer) = UnixStream::pair().unwrap();
    let session = Arc::new(PaneSession::new(
        "token".to_owned(),
        vec!["/bin/sh".to_owned()],
        PtyHostHandle::for_test(control),
        pty.master,
        ProcessId::new(std::process::id()),
    ));
    let (wire, peer) = wire();
    let generation = session.attach(wire.clone(), None);
    Pane {
        session,
        slave: pty.slave.into(),
        wire,
        peer,
        generation,
        _control_peer: control_peer,
    }
}

fn wire() -> (Wire, UnixStream) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(yinz_test_support::default_timeout()))
        .unwrap();
    (Arc::new(Mutex::new(ours)), theirs)
}

impl Pane {
    fn writer(&self, windowed: bool) -> InputWriter {
        InputWriter::start(&self.session, self.generation, &self.wire, windowed).unwrap()
    }

    /// Everything that has arrived at the program by now.
    fn arrived(&mut self) -> Vec<u8> {
        let mut arrived = Vec::new();
        let mut chunk = [0; 4096];
        while readable(&self.slave, Duration::from_millis(50)) {
            let read = self.slave.read(&mut chunk).unwrap();
            arrived.extend_from_slice(&chunk[..read]);
        }
        arrived
    }
}

fn readable(slave: &std::fs::File, within: Duration) -> bool {
    let mut ready = [PollFd::new(slave.as_fd(), PollFlags::POLLIN)];
    poll(&mut ready, PollTimeout::try_from(within).unwrap()).unwrap() > 0
}

fn numbered(bytes: usize) -> Vec<u8> {
    (0u32..)
        .flat_map(|number| format!("{number:07}\n").into_bytes())
        .take(bytes)
        .collect()
}

#[test]
fn a_slow_program_gets_all_of_a_long_paste_in_order() {
    let mut pane = pane();
    let mut writer = pane.writer(false);
    let sent = numbered(3 << 20);
    let most_queued = std::thread::scope(|scope| {
        let (sent, writer) = (&sent, &writer);
        let pasting = scope.spawn(move || {
            let mut most_queued = 0;
            for frame in sent.chunks(MAX_STREAM_PAYLOAD) {
                assert_eq!(writer.push(frame.to_vec()).unwrap(), Queued::Yes);
                most_queued = most_queued.max(writer.queued());
            }
            most_queued
        });
        let mut got = Vec::new();
        let mut chunk = [0; 4096];
        while got.len() < sent.len() {
            assert!(
                readable(&pane.slave, yinz_test_support::default_timeout()),
                "only {} of {} bytes arrived",
                got.len(),
                sent.len()
            );
            let read = pane.slave.read(&mut chunk).unwrap();
            got.extend_from_slice(&chunk[..read]);
        }
        assert!(got == *sent, "the paste arrived damaged");
        pasting.join().unwrap()
    });
    assert!(most_queued <= UNWINDOWED_CAPACITY, "{most_queued}");
    assert!(most_queued > UNWINDOWED_CAPACITY / 2, "{most_queued}");
    writer.stop(Duration::ZERO);
    // A server that did not ask for reports would end the pane at the first.
    pane.peer.set_nonblocking(true).unwrap();
    let unsent = pane.peer.read(&mut [0]).unwrap_err();
    assert_eq!(unsent.kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn a_server_with_a_window_hears_of_every_written_byte() {
    let mut pane = pane();
    let writer = pane.writer(true);
    let sent = numbered(INPUT_WINDOW);
    writer.push(sent.clone()).unwrap();
    assert!(
        writer.push(vec![b'x'; INPUT_WINDOW]).is_err(),
        "a server that ignores its window was not stopped"
    );
    let mut got = Vec::new();
    while got.len() < sent.len() {
        let arrived = pane.arrived();
        assert!(!arrived.is_empty(), "{} bytes arrived", got.len());
        got.extend(arrived);
    }
    assert!(got == sent);
    let mut reported = 0;
    while reported < sent.len() as u64 {
        let frame = protocol::read_frame(&mut pane.peer).unwrap().unwrap();
        match frame.decode_control().unwrap() {
            BrokerToServerMsg::InputWritten { bytes } => reported += bytes,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(reported, sent.len() as u64);
    drop(writer);
}

impl Pane {
    /// Wait for `wanted` to reach the program.
    fn expect(&mut self, wanted: &[u8]) {
        let mut arrived = Vec::new();
        while arrived.len() < wanted.len() {
            assert!(
                readable(&self.slave, yinz_test_support::default_timeout()),
                "only {arrived:?} arrived"
            );
            arrived.extend(self.arrived());
        }
        assert_eq!(arrived, wanted);
    }

    /// The input that the session is told of before its connection ends or falls silent.
    fn reported(&mut self) -> u64 {
        self.peer
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut reported = 0;
        while let Ok(Some(frame)) = protocol::read_frame(&mut self.peer) {
            match frame.decode_control().unwrap() {
                BrokerToServerMsg::InputWritten { bytes } => reported += bytes,
                other => panic!("{other:?}"),
            }
        }
        reported
    }
}

/// On a slow link, output that is being sent has the wire for seconds. Ctrl-C must not wait for it.
#[test]
fn typing_does_not_wait_for_a_wire_that_is_busy_with_output() {
    let mut pane = pane();
    let mut writer = pane.writer(true);
    let wire = pane.wire.clone();
    let output = wire.lock().unwrap();
    for key in [b"a", b"b", b"\x03"] {
        writer.push(key.to_vec()).unwrap();
        pane.expect(key);
    }
    // Nor does the end of the pane, or input for a terminal that has failed.
    writer.stop(Duration::ZERO);
    writer.queue.lock().broken = true;
    writer.push(b"lost".to_vec()).unwrap();
    drop(writer);
    drop(output);
}

/// The session takes what it is not told of for lost, and says so to the user.
#[test]
fn a_session_that_gives_the_pane_back_hears_of_all_that_was_written() {
    let mut pane = pane();
    let mut writer = pane.writer(true);
    let wire = pane.wire.clone();
    let output = wire.lock().unwrap();
    writer.push(vec![b'o'; 200_000]).unwrap();
    writer.stop(Duration::from_millis(100));
    let written = 200_000 - writer.queued() as u64;
    assert!(written > 0 && written < 200_000, "{written}");
    std::thread::scope(|scope| {
        let reporting = scope.spawn(|| writer.finish_reports());
        drop(output);
        reporting.join().unwrap();
    });
    assert_eq!(pane.reported(), written);
}

/// What is left over must not turn up in front of what the next owner types.
#[test]
fn nothing_is_written_once_a_connection_is_done_with_the_pane() {
    let mut pane = pane();
    let mut writer = pane.writer(false);
    writer.push(vec![b'o'; 200_000]).unwrap();
    let stopping = Instant::now();
    writer.stop(Duration::from_millis(100));
    assert!(stopping.elapsed() < Duration::from_secs(5));
    let (next_wire, _next) = wire();
    let generation = pane.session.attach(next_wire.clone(), None);
    let next = InputWriter::start(&pane.session, generation, &next_wire, false).unwrap();

    let held = pane.arrived();
    assert!(held.len() < 200_000 && held.iter().all(|byte| *byte == b'o'));
    next.push(b"new".to_vec()).unwrap();
    assert_eq!(pane.arrived(), b"new");
}

/// The old connection's thread can still be busy when a reconnect takes the pane.
#[test]
fn a_replaced_connection_writes_nothing_more() {
    let mut pane = pane();
    let old = pane.writer(false);
    old.push(vec![b'o'; UNWINDOWED_CAPACITY]).unwrap();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| old.push(vec![b'o'; UNWINDOWED_CAPACITY]));
        let (next_wire, _next) = wire();
        let generation = pane.session.attach(next_wire.clone(), None);
        let mut next = InputWriter::start(&pane.session, generation, &next_wire, false).unwrap();
        next.push(b"new".to_vec()).unwrap();
        assert_eq!(waiting.join().unwrap().unwrap(), Queued::Superseded);
        let arrived = pane.arrived();
        let typed = arrived.len() - 3;
        assert!(arrived[..typed].iter().all(|byte| *byte == b'o'));
        assert_eq!(&arrived[typed..], b"new");
        assert!(typed < UNWINDOWED_CAPACITY);
        next.stop(Duration::ZERO);
    });
}

/// A terminal that no program has open is always "ready", with a hangup, and takes nothing.
#[test]
fn waiting_for_a_terminal_that_nobody_has_open_costs_no_time() {
    fn cpu_time() -> Duration {
        // SAFETY: the call only fills in `time`, for which all zeroes are a valid value.
        let time = unsafe {
            let mut time: libc::timespec = std::mem::zeroed();
            assert_eq!(
                libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &raw mut time),
                0
            );
            time
        };
        Duration::from_secs(u64::try_from(time.tv_sec).unwrap())
            + Duration::from_nanos(u64::try_from(time.tv_nsec).unwrap())
    }

    let pane = pane();
    let writer = pane.writer(false);
    writer.push(vec![b'x'; 200_000]).unwrap();
    drop(pane.slave);
    std::thread::sleep(Duration::from_millis(200));
    let before = cpu_time();
    std::thread::sleep(Duration::from_secs(1));
    let spent = cpu_time().saturating_sub(before);
    assert!(spent < Duration::from_millis(300), "{spent:?}");
    let stopping = Instant::now();
    drop(writer);
    assert!(stopping.elapsed() < Duration::from_secs(5));
}
