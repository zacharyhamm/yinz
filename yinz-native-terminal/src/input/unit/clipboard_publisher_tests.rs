use super::protocol::{self, Frame, FrameReader, Kind, Next, Outcome, FRAME_DEADLINE, HEADER};
use super::*;
use crate::input::clipboard_helper::WaylandSeat;
use std::sync::mpsc;
use yinz_test_support::{default_timeout, Watched};

const REGULAR: ClipboardTarget = ClipboardTarget::Regular;
const PRIMARY: ClipboardTarget = ClipboardTarget::Primary;

fn context() -> DesktopContext {
    DesktopContext::Wayland {
        socket: "/run/test/wayland-1".into(),
        seat: WaylandSeat {
            global: 7,
            name: "seat0".into(),
        },
        primary: true,
    }
}

fn pair() -> (UnixStream, UnixStream) {
    let (left, right) = UnixStream::pair().unwrap();
    left.set_nonblocking(true).unwrap();
    right.set_nonblocking(true).unwrap();
    (left, right)
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn send(stream: &mut UnixStream, kind: Kind, target: u8, id: u32, payload: &[u8]) {
    protocol::write_frame(
        stream,
        &Frame::new(kind, target, id, payload.to_vec()),
        soon(),
    )
    .unwrap();
}

fn receive(stream: &mut UnixStream, reader: &mut FrameReader) -> Frame {
    protocol::read_frame(stream, reader, soon()).unwrap()
}

#[test]
fn clipboard_publisher_frames_round_trip_and_enforce_their_limit() {
    let (mut left, mut right) = pair();
    let text = "界".repeat(1000);
    send(&mut left, Kind::Write, 1, 9, text.as_bytes());
    send(&mut left, Kind::Idle, 0, 3, &[]);
    let mut reader = FrameReader::default();
    assert_eq!(
        receive(&mut right, &mut reader),
        Frame::new(Kind::Write, 1, 9, text.into_bytes())
    );
    assert_eq!(
        receive(&mut right, &mut reader),
        Frame::new(Kind::Idle, 0, 3, vec![])
    );
    // A header announcing more than the offer limit is refused before any payload.
    let header = protocol::encode_header(Kind::Write, 0, 1, OFFER_LIMIT + 1);
    protocol::write_parts(&mut left, &[&header], soon()).unwrap();
    assert!(FrameReader::default()
        .poll(&mut right, Instant::now())
        .is_err());
    // The limit itself is accepted.
    let (mut left, mut right) = pair();
    let big = vec![b'x'; OFFER_LIMIT];
    let writer = std::thread::spawn(move || send(&mut left, Kind::Write, 0, 2, &big));
    let frame = receive(&mut right, &mut FrameReader::default());
    writer.join().unwrap();
    assert_eq!(frame.payload.len(), OFFER_LIMIT);
}

#[test]
fn clipboard_publisher_partial_frames_expire_and_eof_cancels_them() {
    let (mut left, mut right) = pair();
    let header = protocol::encode_header(Kind::Write, 0, 1, 10);
    protocol::write_parts(&mut left, &[&header, b"abc"], soon()).unwrap();
    let mut reader = FrameReader::default();
    let started = Instant::now();
    assert_eq!(reader.poll(&mut right, started).unwrap(), Next::Partial);
    assert!(!reader.expired(started));
    assert!(reader.expired(started + FRAME_DEADLINE));
    drop(left);
    assert_eq!(
        reader.poll(&mut right, Instant::now()).unwrap(),
        Next::Closed
    );
    assert_eq!(reader.deadline(), None);
    const { assert!(HEADER == 10) };
}

/// A server whose offers succeed or fail as scripted.
#[derive(Default)]
struct FakeServer {
    offers: [Option<Arc<[u8]>>; 2],
    fail: bool,
    released: Arc<Mutex<bool>>,
}

impl Server for FakeServer {
    fn service(
        &mut self,
        _: &[(RawFd, PollFlags)],
        _: Instant,
        _: &mut Vec<ClipboardTarget>,
    ) -> Result<()> {
        Ok(())
    }
    fn descriptors(&self) -> Vec<(RawFd, PollFlags)> {
        vec![]
    }
    fn offer(
        &mut self,
        target: ClipboardTarget,
        data: Arc<[u8]>,
        _: &mut Vec<ClipboardTarget>,
    ) -> Outcome {
        if self.fail {
            Outcome::Failed
        } else {
            self.offers[index(target)] = Some(data);
            Outcome::Owned
        }
    }
    fn release(&mut self, target: ClipboardTarget) {
        self.offers[index(target)] = None;
    }
    fn owned(&self) -> u8 {
        protocol::mask(
            TARGETS
                .into_iter()
                .filter(|target| self.offers[index(*target)].is_some()),
        )
    }
    fn transfers(&self) -> usize {
        0
    }
    fn next_deadline(&self) -> Option<Instant> {
        None
    }
    fn release_all(&mut self) {
        *self.released.lock().unwrap() = true;
    }
}

fn serve_fake(server: FakeServer) -> (UnixStream, std::thread::JoinHandle<Result<()>>) {
    let (controller, publisher) = pair();
    let thread = std::thread::spawn(move || Publisher::new(server, publisher)?.serve());
    (controller, thread)
}

#[test]
fn clipboard_publisher_reports_idle_and_exits_only_on_shutdown() {
    let released = Arc::new(Mutex::new(false));
    let (mut control, thread) = serve_fake(FakeServer {
        released: released.clone(),
        ..Default::default()
    });
    let mut reader = FrameReader::default();
    // Without offers, it reports Idle for no write and keeps waiting for its controller.
    assert_eq!(
        receive(&mut control, &mut reader),
        Frame::new(Kind::Idle, 0, 0, vec![])
    );
    // A write racing that Idle is still processed.
    send(&mut control, Kind::Write, 0, 1, b"copied");
    assert_eq!(
        receive(&mut control, &mut reader),
        Frame::new(Kind::Written, 0, 1, vec![Outcome::Owned as u8])
    );
    send(&mut control, Kind::Settle, 0, 0, &[]);
    assert_eq!(
        receive(&mut control, &mut reader),
        Frame::new(Kind::Settled, 0, 0, vec![protocol::mask([REGULAR])])
    );
    // Releasing the last offer makes it idle again, naming the last write.
    send(&mut control, Kind::Release, 0, 0, &[]);
    assert_eq!(
        receive(&mut control, &mut reader),
        Frame::new(Kind::Idle, 0, 1, vec![])
    );
    assert!(!thread.is_finished());
    send(&mut control, Kind::Shutdown, 0, 0, &[]);
    thread.join().unwrap().unwrap();
    assert!(*released.lock().unwrap());
}

#[test]
fn clipboard_publisher_canceled_write_keeps_the_earlier_offer_until_control_closes() {
    let released = Arc::new(Mutex::new(false));
    let (controller, publisher) = pair();
    let server = FakeServer {
        released: released.clone(),
        ..Default::default()
    };
    let (offers_tx, offers_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut publisher = Publisher::new(server, publisher).unwrap();
        let result = publisher.serve_until_exit();
        offers_tx
            .send(publisher.server.offers[0].as_deref().map(<[u8]>::to_vec))
            .unwrap();
        publisher.server.release_all();
        result
    });
    let mut control = controller;
    let mut reader = FrameReader::default();
    assert_eq!(receive(&mut control, &mut reader).kind, Kind::Idle);
    send(&mut control, Kind::Write, 0, 1, b"offer A");
    assert_eq!(receive(&mut control, &mut reader).kind, Kind::Written);
    // A partial Write that misses its deadline is discarded and never published.
    let header = protocol::encode_header(Kind::Write, 0, 2, 100);
    protocol::write_parts(&mut control, &[&header, b"partial"], soon()).unwrap();
    std::thread::sleep(FRAME_DEADLINE + Duration::from_millis(300));
    assert!(!thread.is_finished());
    // Nothing more is answered on the desynchronized channel; closing it releases.
    drop(control);
    thread.join().unwrap().unwrap();
    assert_eq!(offers_rx.recv().unwrap().as_deref(), Some(&b"offer A"[..]));
    assert!(*released.lock().unwrap());
}

#[test]
fn clipboard_publisher_handoff_exits_without_adopt_and_continues_after_it() {
    for adopt in [false, true] {
        let released = Arc::new(Mutex::new(false));
        let (mut control, thread) = serve_fake(FakeServer {
            released: released.clone(),
            ..Default::default()
        });
        let mut reader = FrameReader::default();
        assert_eq!(receive(&mut control, &mut reader).kind, Kind::Idle);
        send(&mut control, Kind::Write, 0, 1, b"kept");
        assert_eq!(receive(&mut control, &mut reader).kind, Kind::Written);
        send(&mut control, Kind::Handoff, 0, 300, &[]);
        if adopt {
            send(&mut control, Kind::Adopt, 0, 0, &[]);
            let ready = receive(&mut control, &mut reader);
            assert_eq!(ready.kind, Kind::Ready);
            assert_eq!(ready.id, std::process::id());
            std::thread::sleep(Duration::from_millis(500));
            assert!(!thread.is_finished(), "an adopted publisher keeps serving");
            send(&mut control, Kind::Shutdown, 0, 0, &[]);
        }
        let limit = Instant::now() + Duration::from_secs(5);
        while !thread.is_finished() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(thread.is_finished(), "adopt={adopt}");
        thread.join().unwrap().unwrap();
        assert!(*released.lock().unwrap());
    }
}

/// A scripted publisher: answers Hello with Ready, then runs `script`.
fn scripted(
    script: impl Fn(&mut UnixStream, &mut FrameReader) + Send + Sync + Clone + 'static,
) -> impl Fn() -> UnixStream + Send + Sync + 'static {
    move || {
        let (controller, mut publisher) = pair();
        let script = script.clone();
        std::thread::spawn(move || {
            let mut reader = FrameReader::default();
            let Ok(hello) = protocol::read_frame(&mut publisher, &mut reader, soon()) else {
                return;
            };
            assert_eq!(hello.kind, Kind::Hello);
            assert_eq!(
                serde_json::from_slice::<DesktopContext>(&hello.payload).unwrap(),
                context()
            );
            send(
                &mut publisher,
                Kind::Ready,
                0,
                0,
                &protocol::PROTOCOL.to_be_bytes(),
            );
            script(&mut publisher, &mut reader);
        });
        controller
    }
}

fn answer_writes(publisher: &mut UnixStream, reader: &mut FrameReader, delay: Duration) {
    while let Ok(frame) = protocol::read_frame(publisher, reader, soon()) {
        if frame.kind == Kind::Write {
            std::thread::sleep(delay);
            send(
                publisher,
                Kind::Written,
                frame.target,
                frame.id,
                &[Outcome::Owned as u8],
            );
        } else if frame.kind == Kind::Settle {
            send(publisher, Kind::Settled, 0, 0, &[protocol::mask([REGULAR])]);
        }
    }
}

#[test]
fn clipboard_publisher_paste_waits_for_its_window_s_earlier_copies() {
    let handle = PublisherHandle::scripted(
        context(),
        scripted(|publisher, reader| answer_writes(publisher, reader, Duration::from_millis(400))),
    )
    .unwrap();
    // Nothing submitted: nothing to wait for.
    assert!(handle
        .waiter(REGULAR)
        .wait(Instant::now() + Duration::from_millis(10)));
    handle.submit(REGULAR, "copied");
    let waiter = handle.waiter(REGULAR);
    // The other target has no pending copy.
    assert!(handle
        .waiter(PRIMARY)
        .wait(Instant::now() + Duration::from_millis(10)));
    assert!(!waiter.wait(Instant::now() + Duration::from_millis(100)));
    assert!(waiter.wait(Instant::now() + PASTE_SETTLE_DEADLINE * 2));
    assert_eq!(
        handle.settle(soon()),
        SettleOutcome::Settled {
            owned: vec![REGULAR]
        }
    );
}

#[test]
fn clipboard_publisher_paste_skips_when_the_copy_is_never_acknowledged() {
    let handle = PublisherHandle::scripted(
        context(),
        scripted(|publisher, reader| {
            // Read but never answer.
            while protocol::read_frame(publisher, reader, soon()).is_ok() {}
        }),
    )
    .unwrap();
    handle.submit(REGULAR, "copied");
    assert!(!handle
        .waiter(REGULAR)
        .wait(Instant::now() + Duration::from_millis(300)));
    assert_eq!(
        handle.settle(Instant::now() + Duration::from_millis(200)),
        SettleOutcome::TimedOut {
            pending: vec![REGULAR]
        }
    );
}

#[test]
fn clipboard_publisher_coalesced_pending_writes_acknowledge_together() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (writes_tx, writes_rx) = mpsc::channel();
    let launched = Watched::new(false);
    let launch = {
        let release_rx = release_rx.clone();
        let launched = launched.clone();
        move || {
            // The controller launches only after taking the pending write it will send.
            *launched.lock() = true;
            let (controller, mut publisher) = pair();
            let release_rx = release_rx.clone();
            let writes_tx = writes_tx.clone();
            std::thread::spawn(move || {
                // Hold the controller in its spawn until the window has queued more copies.
                release_rx.lock().unwrap().recv().unwrap();
                let mut reader = FrameReader::default();
                let hello = protocol::read_frame(&mut publisher, &mut reader, soon()).unwrap();
                assert_eq!(hello.kind, Kind::Hello);
                send(
                    &mut publisher,
                    Kind::Ready,
                    0,
                    0,
                    &protocol::PROTOCOL.to_be_bytes(),
                );
                while let Ok(frame) = protocol::read_frame(&mut publisher, &mut reader, soon()) {
                    if frame.kind == Kind::Write {
                        writes_tx.send(frame.payload.clone()).unwrap();
                        send(&mut publisher, Kind::Written, frame.target, frame.id, &[0]);
                    }
                }
            });
            controller
        }
    };
    let handle = PublisherHandle::scripted(context(), launch).unwrap();
    handle.submit(REGULAR, "A");
    // The controller has taken A and blocks in its spawn until the publisher is released.
    launched.wait_until(
        "the controller to launch for A",
        default_timeout(),
        |launched| launched.then_some(()),
    );
    handle.submit(REGULAR, "B");
    let waiter_b = handle.waiter(REGULAR);
    handle.submit(REGULAR, "C");
    release_tx.send(()).unwrap();
    assert!(waiter_b.wait(soon()));
    assert!(handle.waiter(REGULAR).wait(soon()));
    let writes: Vec<_> = writes_rx.try_iter().collect();
    assert_eq!(writes, vec![b"A".to_vec(), b"C".to_vec()]);
}

#[test]
fn clipboard_publisher_shuts_down_only_after_an_idle_naming_its_last_write() {
    let (frames_tx, frames_rx) = mpsc::channel();
    let launches = Arc::new(Mutex::new(0));
    let launch = {
        let launches = launches.clone();
        scripted(move |publisher, reader| {
            *launches.lock().unwrap() += 1;
            // A stale Idle, emitted before the controller's write arrives.
            send(publisher, Kind::Idle, 0, 0, &[]);
            while let Ok(frame) = protocol::read_frame(publisher, reader, soon()) {
                frames_tx.send((frame.kind, frame.id)).unwrap();
                match frame.kind {
                    Kind::Write => {
                        // Not published, so idle again right away, naming this write.
                        send(
                            publisher,
                            Kind::Written,
                            frame.target,
                            frame.id,
                            &[Outcome::Failed as u8],
                        );
                        send(publisher, Kind::Idle, 0, frame.id, &[]);
                    },
                    Kind::Shutdown => return,
                    _ => {},
                }
            }
        })
    };
    let handle = PublisherHandle::scripted(context(), launch).unwrap();
    handle.submit(REGULAR, "first");
    assert!(handle.waiter(REGULAR).wait(soon()));
    let first: Vec<_> = (0..2)
        .map(|_| frames_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect();
    assert_eq!(first, vec![(Kind::Write, 1), (Kind::Shutdown, 0)]);
    // The next copy starts a fresh publisher.
    handle.submit(REGULAR, "second");
    assert!(handle.waiter(REGULAR).wait(soon()));
    assert_eq!(
        frames_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        (Kind::Write, 2)
    );
    assert_eq!(*launches.lock().unwrap(), 2);
}

#[test]
fn clipboard_publisher_detaches_for_handoff_and_is_adopted() {
    let (frames_tx, frames_rx) = mpsc::channel();
    let launch = scripted(move |publisher, reader| {
        while let Ok(frame) = protocol::read_frame(publisher, reader, soon()) {
            frames_tx.send((frame.kind, frame.id)).unwrap();
            match frame.kind {
                Kind::Write => send(publisher, Kind::Written, frame.target, frame.id, &[0]),
                Kind::Settle => send(publisher, Kind::Settled, 0, 0, &[protocol::mask([REGULAR])]),
                Kind::Adopt => send(
                    publisher,
                    Kind::Ready,
                    0,
                    0,
                    &protocol::PROTOCOL.to_be_bytes(),
                ),
                Kind::Shutdown => return,
                _ => {},
            }
        }
    });
    let handle = PublisherHandle::scripted(context(), launch).unwrap();
    handle.submit(REGULAR, "kept");
    let handoff = handle
        .detach_for_handoff(Duration::from_millis(1500))
        .unwrap();
    // The controller returns once its frames are written; the script records them afterwards.
    let receive_frames = |count: usize| -> Vec<_> {
        (0..count)
            .map(|_| frames_rx.recv_timeout(default_timeout()).unwrap())
            .collect()
    };
    assert_eq!(
        receive_frames(3),
        vec![(Kind::Write, 1), (Kind::Settle, 0), (Kind::Handoff, 1500)]
    );
    let adopted = PublisherHandle::adopt_scripted(context(), handoff).unwrap();
    assert_eq!(receive_frames(1), vec![(Kind::Adopt, 0)]);
    adopted.submit(REGULAR, "after");
    assert!(adopted.waiter(REGULAR).wait(soon()));
    drop(adopted);
    assert_eq!(
        receive_frames(2),
        vec![(Kind::Write, 1), (Kind::Shutdown, 0)]
    );
}

#[test]
fn clipboard_publisher_adopted_controller_ignores_a_stale_idle_for_a_reused_id() {
    let (control, _publisher) = pair();
    let mut worker = Worker::new(
        Launcher::Scripted(Arc::new(|| panic!("the test installs its publisher"))),
        context(),
        None,
    )
    .unwrap();
    // An adopted controller's first write reuses id 1, which the publisher's Idle named for the
    // previous controller's last write. That Idle arrives before the new write is answered.
    worker.running = Some(Running {
        pid: None,
        control,
        reader: FrameReader::default(),
        in_flight: vec![(1, REGULAR, 1)],
        last_sent: 1,
        idle: None,
        settle_sent: false,
    });
    worker.handle_reply(Frame::new(Kind::Idle, 0, 1, vec![]));
    worker.handle_reply(Frame::new(Kind::Written, 0, 1, vec![Outcome::Owned as u8]));
    let running = worker.running.as_ref().unwrap();
    assert!(running.in_flight.is_empty());
    assert!(
        !running.idle_after_last_write(),
        "a stale Idle must not shut down the publisher that owns the new copy"
    );
    // The Idle sent after the write is answered still permits shutdown.
    worker.handle_reply(Frame::new(Kind::Idle, 0, 1, vec![]));
    assert!(worker.running.as_ref().unwrap().idle_after_last_write());
}

#[test]
fn clipboard_publisher_adopt_restarts_the_idle_write_ids() {
    let (mut control, thread) = serve_fake(FakeServer::default());
    let mut reader = FrameReader::default();
    assert_eq!(receive(&mut control, &mut reader).kind, Kind::Idle);
    send(&mut control, Kind::Write, 0, 5, b"kept");
    assert_eq!(receive(&mut control, &mut reader).kind, Kind::Written);
    send(&mut control, Kind::Handoff, 0, 5_000, &[]);
    send(&mut control, Kind::Adopt, 0, 0, &[]);
    assert_eq!(receive(&mut control, &mut reader).kind, Kind::Ready);
    // After adoption, Idle names no write of the adopting controller, not the earlier write 5.
    send(&mut control, Kind::Release, 0, 0, &[]);
    assert_eq!(
        receive(&mut control, &mut reader),
        Frame::new(Kind::Idle, 0, 0, vec![])
    );
    send(&mut control, Kind::Shutdown, 0, 0, &[]);
    thread.join().unwrap().unwrap();
}

#[test]
fn clipboard_publisher_refuses_oversized_copies_without_a_generation() {
    let handle = PublisherHandle::scripted(
        context(),
        scripted(|publisher, reader| answer_writes(publisher, reader, Duration::ZERO)),
    )
    .unwrap();
    handle.submit(REGULAR, &"x".repeat(OFFER_LIMIT + 1));
    assert_eq!(handle.waiter(REGULAR).generation, 0);
    assert_eq!(handle.pid(), None);
}

/// A refused binding keeps the window's own in-process provider, the one
/// `clipboard_publisher false` uses, instead of replacing it with a private clipboard.
#[test]
fn clipboard_publisher_refused_binding_keeps_the_window_s_own_provider() {
    use crate::input::clipboard::Clipboard;
    use crate::input::clipboard_context::Binding;
    // The in-memory provider stands in for arboard, which needs a desktop.
    let mut clipboard = Clipboard::in_memory();
    clipboard.write(REGULAR, "before");
    clipboard.write(PRIMARY, "selected");
    clipboard.bind(Binding::Refused("no data-control".into()), true);
    assert_eq!(clipboard.get().as_deref(), Some("before"));
    assert_eq!(clipboard.get_primary().as_deref(), Some("selected"));
    clipboard.write(REGULAR, "after");
    clipboard.set_publisher(false);
    clipboard.set_publisher(true);
    assert_eq!(clipboard.get().as_deref(), Some("after"));
    assert_eq!(clipboard.get_primary().as_deref(), Some("selected"));
}

#[test]
fn clipboard_publisher_plans_incr_above_the_core_request_size() {
    use super::x11::{plan, Plan, REQUEST_MARGIN};
    let limit = 262_140;
    let chunk = limit - REQUEST_MARGIN;
    assert_eq!(plan(0, limit), Plan::Single);
    assert_eq!(plan(200, limit), Plan::Single);
    assert_eq!(plan(limit - 32, limit), Plan::Single);
    assert_eq!(plan(limit - 31, limit), Plan::Incr { chunk, count: 2 });
    assert_eq!(
        plan(1 << 20, limit),
        Plan::Incr {
            chunk,
            count: (1usize << 20).div_ceil(chunk)
        }
    );
    assert_eq!(
        plan(OFFER_LIMIT, limit),
        Plan::Incr {
            chunk,
            count: OFFER_LIMIT.div_ceil(chunk)
        }
    );
}

#[test]
fn clipboard_publisher_transfers_serve_healthy_clients_and_bound_stalled_ones() {
    use super::wayland::Transfers;
    use std::io::Read;
    let data: Arc<[u8]> = "界".repeat(400_000).into_bytes().into();
    let mut transfers = Transfers::default();
    let start = Instant::now();
    let (mut healthy, healthy_write) = nix::unistd::pipe()
        .map(|(r, w)| (std::fs::File::from(r), w))
        .unwrap();
    let (stalled, stalled_write) = nix::unistd::pipe().unwrap();
    transfers.start(healthy_write, data.clone(), start);
    transfers.start(stalled_write, data.clone(), start);
    assert_eq!(transfers.len(), 2);
    // Fill the remaining slots; one more is closed at once.
    let mut extra = Vec::new();
    for _ in 2..MAX_TRANSFERS {
        let (read, write) = nix::unistd::pipe().unwrap();
        transfers.start(write, data.clone(), start);
        extra.push(read);
    }
    assert_eq!(transfers.len(), MAX_TRANSFERS);
    let (mut refused, refused_write) = nix::unistd::pipe()
        .map(|(r, w)| (std::fs::File::from(r), w))
        .unwrap();
    transfers.start(refused_write, data.clone(), start);
    assert_eq!(transfers.len(), MAX_TRANSFERS);
    let mut nothing = Vec::new();
    refused.read_to_end(&mut nothing).unwrap();
    assert!(nothing.is_empty());
    // The healthy client reads everything while the others never read.
    let mut received = Vec::new();
    let mut chunk = vec![0; 1 << 16];
    healthy.set_nonblocking_for_test();
    while received.len() < data.len() {
        transfers.pump(Instant::now());
        match healthy.read(&mut chunk) {
            Ok(count) => received.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {},
            Err(error) => panic!("{error}"),
        }
    }
    transfers.pump(Instant::now());
    let mut tail = Vec::new();
    healthy.read_to_end(&mut tail).unwrap();
    received.extend(tail);
    assert_eq!(&received[..], &data[..]);
    assert_eq!(transfers.len(), MAX_TRANSFERS - 1);
    // The stalled transfers end at their deadline and their descriptors close.
    transfers.pump(start + TRANSFER_DEADLINE);
    assert_eq!(transfers.len(), 0);
    let mut stalled = std::fs::File::from(stalled);
    let mut drained = Vec::new();
    stalled.read_to_end(&mut drained).unwrap();
    assert!(drained.len() < data.len());
}

trait NonblockingForTest {
    fn set_nonblocking_for_test(&self);
}

impl NonblockingForTest for std::fs::File {
    fn set_nonblocking_for_test(&self) {
        let flags = nix::fcntl::fcntl(self, nix::fcntl::FcntlArg::F_GETFL).unwrap();
        nix::fcntl::fcntl(
            self,
            nix::fcntl::FcntlArg::F_SETFL(
                nix::fcntl::OFlag::from_bits_truncate(flags) | nix::fcntl::OFlag::O_NONBLOCK,
            ),
        )
        .unwrap();
    }
}
