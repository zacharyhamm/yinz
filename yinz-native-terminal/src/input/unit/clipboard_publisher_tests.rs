use super::protocol::{self, Frame, FrameReader, Kind, Next, Outcome, FRAME_DEADLINE, HEADER};
use super::*;
use crate::input::clipboard_helper::WaylandSeat;
use std::sync::mpsc;
use yinz_test_support::{default_timeout, Watched};

const REGULAR: ClipboardTarget = ClipboardTarget::Regular;
const PRIMARY: ClipboardTarget = ClipboardTarget::Primary;

pub(crate) fn context() -> DesktopContext {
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

pub(super) fn soon() -> Instant {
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
pub(super) struct FakeServer {
    pub(super) offers: [Option<Arc<[u8]>>; 2],
    pub(super) fail: bool,
    pub(super) released: Arc<Mutex<bool>>,
    pub(super) retired: Arc<Mutex<bool>>,
    /// Barriers complete only when the test allows them, standing in for a compositor.
    pub(super) withhold_sync: bool,
    pub(super) barriers: u64,
    /// The display server identity; the test process stands in for it.
    pub(super) anonymous: bool,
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
    fn sync(&mut self) -> Result<u64> {
        self.barriers += 1;
        Ok(self.barriers)
    }
    fn synced(&self) -> u64 {
        if self.withhold_sync {
            0
        } else {
            self.barriers
        }
    }
    fn display_server(&self) -> Option<lease::ProcessIdentity> {
        (!self.anonymous)
            .then(|| lease::ProcessIdentity::current().ok())
            .flatten()
    }
    fn release_all(&mut self) {
        *self.released.lock().unwrap() = true;
    }
    fn retire_orphan(&mut self) {
        *self.retired.lock().unwrap() = true;
        self.offers = [None, None];
    }
}

pub(super) fn serve_fake(server: FakeServer) -> (UnixStream, std::thread::JoinHandle<Result<()>>) {
    let (controller, publisher) = pair();
    let thread = std::thread::spawn(move || Publisher::new(server, publisher, context())?.serve());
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
    // Settled names this publisher's process and reports the owned mask and transfers.
    assert_eq!(
        receive(&mut control, &mut reader),
        Frame::new(
            Kind::Settled,
            0,
            std::process::id(),
            vec![protocol::mask([REGULAR]), 0]
        )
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
        let mut publisher = Publisher::new(server, publisher, context()).unwrap();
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
fn clipboard_publisher_adopted_controller_ignores_a_stale_idle_for_a_reused_id() {
    let (control, _publisher) = pair();
    let mut worker = Worker::new(
        Launcher::Scripted(Arc::new(|| panic!("the test installs its publisher"))),
        context(),
    )
    .unwrap();
    // An adopted controller's first write reuses id 1, which the publisher's Idle named for the
    // previous controller's last write. That Idle arrives before the new write is answered.
    let mut running = Running::new(Supervisor::Scripted, control, FrameReader::default());
    running.in_flight = vec![(1, REGULAR, 1)];
    running.last_sent = 1;
    worker.running = Some(running);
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
    clipboard.bind(Binding::Refused("no data-control".into()), None, true);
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

// ---------------------------------------------------------------------------------------
// #333: the write gate, the strict fence and lease preparation on the controller.

/// A launcher whose publisher is a real [`Publisher`] around `server` on a thread. Each
/// write's text is reported on the returned channel in the order the publisher served it.
pub(crate) fn real_publisher(
    fail: bool,
) -> (
    impl Fn() -> UnixStream + Send + Sync + 'static,
    mpsc::Receiver<(ClipboardTarget, String)>,
) {
    let (served_tx, served_rx) = mpsc::channel();
    let served_tx = Arc::new(Mutex::new(served_tx));
    let launch = move || {
        let (controller, mut publisher) = pair();
        let served_tx = served_tx.clone();
        std::thread::spawn(move || {
            let mut reader = FrameReader::default();
            let hello = protocol::read_frame(&mut publisher, &mut reader, soon()).unwrap();
            assert_eq!(hello.kind, Kind::Hello);
            protocol::write_frame(&mut publisher, &ready_frame(), soon()).unwrap();
            let server = RecordingServer {
                inner: FakeServer {
                    fail,
                    ..FakeServer::default()
                },
                served: served_tx,
            };
            let _ = Publisher::new(server, publisher, context()).and_then(Publisher::serve);
        });
        controller
    };
    (launch, served_rx)
}

struct RecordingServer {
    inner: FakeServer,
    served: Arc<Mutex<mpsc::Sender<(ClipboardTarget, String)>>>,
}

impl Server for RecordingServer {
    fn service(
        &mut self,
        ready: &[(RawFd, PollFlags)],
        now: Instant,
        lost: &mut Vec<ClipboardTarget>,
    ) -> Result<()> {
        self.inner.service(ready, now, lost)
    }
    fn descriptors(&self) -> Vec<(RawFd, PollFlags)> {
        self.inner.descriptors()
    }
    fn offer(
        &mut self,
        target: ClipboardTarget,
        data: Arc<[u8]>,
        lost: &mut Vec<ClipboardTarget>,
    ) -> Outcome {
        let _ = self
            .served
            .lock()
            .unwrap()
            .send((target, String::from_utf8_lossy(&data).into_owned()));
        self.inner.offer(target, data, lost)
    }
    fn release(&mut self, target: ClipboardTarget) {
        self.inner.release(target);
    }
    fn owned(&self) -> u8 {
        self.inner.owned()
    }
    fn transfers(&self) -> usize {
        self.inner.transfers()
    }
    fn next_deadline(&self) -> Option<Instant> {
        self.inner.next_deadline()
    }
    fn sync(&mut self) -> Result<u64> {
        self.inner.sync()
    }
    fn synced(&self) -> u64 {
        self.inner.synced()
    }
    fn display_server(&self) -> Option<lease::ProcessIdentity> {
        self.inner.display_server()
    }
    fn release_all(&mut self) {
        self.inner.release_all();
    }
    fn retire_orphan(&mut self) {
        self.inner.retire_orphan();
    }
}

fn lease_refusal(error: &anyhow::Error) -> lease::Refusal {
    lease::refusal(error)
        .cloned()
        .unwrap_or_else(|| panic!("untyped lease error: {error:#}"))
}

fn operation() -> uuid::Uuid {
    uuid::Uuid::from_u128(0x333)
}

/// Copies made after preparation starts are held, never sent: release is refused with
/// NewerWrite, and cancel delivers the held copies in their order.
#[test]
fn clipboard_publisher_lease_gate_holds_copies_until_cancel() {
    let root = tempfile::tempdir().unwrap();
    let (launch, served) = real_publisher(false);
    let handle = PublisherHandle::scripted(context(), launch).unwrap();
    handle.submit(REGULAR, "before");
    assert_eq!(
        served.recv_timeout(default_timeout()).unwrap(),
        (REGULAR, "before".into())
    );
    let lease = handle
        .prepare_lease(operation(), Duration::from_secs(30), root.path(), soon())
        .unwrap();
    assert_eq!(lease.publisher.pid, std::process::id());
    handle.submit(PRIMARY, "held primary");
    handle.submit(REGULAR, "held regular");
    assert!(handle.held());
    let record = root.path().join("absent");
    let error = handle
        .release_for_exec(&record, ClientId::new(7), soon())
        .unwrap_err();
    assert_eq!(lease_refusal(&error), lease::Refusal::NewerWrite);
    assert!(served.try_recv().is_err());
    handle.cancel_lease(soon()).unwrap();
    assert!(!lease.endpoint.parent().unwrap().exists());
    // Each target's newest held copy is sent once the gate reopens.
    let mut delivered = vec![
        served.recv_timeout(default_timeout()).unwrap(),
        served.recv_timeout(default_timeout()).unwrap(),
    ];
    delivered.sort_by_key(|(target, _)| index(*target));
    assert_eq!(
        delivered,
        vec![
            (REGULAR, "held regular".into()),
            (PRIMARY, "held primary".into())
        ]
    );
    assert!(!handle.held());
    assert_eq!(
        handle.settle(soon()),
        SettleOutcome::Settled {
            owned: vec![REGULAR, PRIMARY]
        }
    );
}

/// A lease step that shares a worker turn with a queued copy leaves the copy queued, so it is
/// still sent and acknowledged afterwards: a CloseRecovery on an adopted controller (whose gate
/// is open) and a repeated cancel after the gate reopened both used to discard it.
#[test]
fn clipboard_publisher_lease_step_keeps_a_copy_queued_in_the_same_turn() {
    for request in [LeaseRequest::Close, LeaseRequest::Cancel] {
        let close = matches!(request, LeaseRequest::Close);
        let (control, mut publisher) = pair();
        let (frames_tx, frames_rx) = mpsc::channel();
        let script = std::thread::spawn(move || {
            let mut reader = FrameReader::default();
            while let Ok(frame) = protocol::read_frame(&mut publisher, &mut reader, soon()) {
                let reply = match frame.kind {
                    Kind::Write => Some((Kind::Written, vec![Outcome::Owned as u8])),
                    Kind::CloseRecovery => Some((Kind::Closed, vec![])),
                    Kind::Cancel => Some((Kind::Cancelled, vec![])),
                    _ => None,
                };
                let _ = frames_tx.send((frame.kind, frame.payload.clone()));
                if let Some((kind, payload)) = reply {
                    send(&mut publisher, kind, frame.target, frame.id, &payload);
                }
            }
        });
        let mut worker = Worker::new(
            Launcher::Scripted(Arc::new(|| panic!("the test installs its publisher"))),
            context(),
        )
        .unwrap();
        worker.running = Some(Running::new(
            Supervisor::Scripted,
            control,
            FrameReader::default(),
        ));
        {
            // The copy and the lease request are both queued before the worker's first turn
            // takes its snapshot, as when Clipboard::adopt is followed by close_recovery.
            let mut state = worker.shared.lock();
            state.pid = Some(std::process::id());
            state.leased = close;
            state.submitted[index(REGULAR)] = 1;
            state.pending[index(REGULAR)] = Some((1, Arc::from(&b"queued copy"[..])));
            state.lease_request = Some((request, soon()));
        }
        let handle = PublisherHandle::start(worker).unwrap();
        assert!(handle
            .shared
            .wait_until(soon(), |state| state.lease_reply.is_some()));
        assert!(matches!(
            handle.shared.lock().lease_reply.take(),
            Some(Ok(LeaseReply::Done))
        ));
        assert!(
            handle.waiter(REGULAR).wait(soon()),
            "the copy queued with the lease step was never acknowledged"
        );
        let mut kinds = Vec::new();
        while kinds.last() != Some(&Kind::Write) {
            let (kind, payload) = frames_rx.recv_timeout(default_timeout()).unwrap();
            if kind == Kind::Write {
                assert_eq!(payload, b"queued copy");
            }
            kinds.push(kind);
        }
        let expected = if close {
            vec![Kind::CloseRecovery, Kind::Write]
        } else {
            vec![Kind::Write]
        };
        assert_eq!(kinds, expected);
        drop(handle);
        script.join().unwrap();
    }
}

/// A gate closed by a refused preparation stays closed: a first copy cannot start a
/// publisher after the decision. Without a publisher there is nothing to transfer.
#[test]
fn clipboard_publisher_lease_refusals_keep_the_gate_closed() {
    let root = tempfile::tempdir().unwrap();
    let (launch, served) = real_publisher(false);
    let handle = PublisherHandle::scripted(context(), launch).unwrap();
    let error = handle
        .prepare_lease(operation(), Duration::from_secs(30), root.path(), soon())
        .unwrap_err();
    assert_eq!(lease_refusal(&error), lease::Refusal::NothingToTransfer);
    handle.submit(REGULAR, "after the decision");
    assert!(handle.held());
    assert_eq!(handle.pid(), None);
    assert!(served.try_recv().is_err());
    handle.cancel_lease(soon()).unwrap();
    assert_eq!(
        served.recv_timeout(default_timeout()).unwrap(),
        (REGULAR, "after the decision".into())
    );

    // A publisher that owns nothing (its copy failed) has nothing to transfer either.
    let (launch, _served) = real_publisher(true);
    let failing = PublisherHandle::scripted(context(), launch).unwrap();
    failing.submit(REGULAR, "refused copy");
    failing.waiter(REGULAR).wait(soon());
    let error = failing
        .prepare_lease(operation(), Duration::from_secs(30), root.path(), soon())
        .unwrap_err();
    assert_eq!(lease_refusal(&error), lease::Refusal::NothingToTransfer);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

/// The strict fence requires a Settled from the very publisher the controller started: a
/// Settled naming another process is Unavailable, unlike the ordinary settle.
#[test]
fn clipboard_publisher_lease_fence_requires_the_controller_s_own_publisher() {
    let root = tempfile::tempdir().unwrap();
    let handle = PublisherHandle::scripted(
        context(),
        scripted(|publisher, reader| {
            while let Ok(frame) = protocol::read_frame(publisher, reader, soon()) {
                match frame.kind {
                    Kind::Write => send(
                        publisher,
                        Kind::Written,
                        frame.target,
                        frame.id,
                        &[Outcome::Owned as u8],
                    ),
                    // This Settled names another process than the one the controller runs.
                    Kind::Settle => send(publisher, Kind::Settled, 0, 4242, &[1, 0]),
                    _ => {},
                }
            }
        }),
    )
    .unwrap();
    handle.submit(REGULAR, "copy");
    assert!(handle.waiter(REGULAR).wait(soon()));
    let error = handle
        .prepare_lease(operation(), Duration::from_secs(30), root.path(), soon())
        .unwrap_err();
    assert_eq!(lease_refusal(&error), lease::Refusal::Unavailable);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

/// A lease-carrying window holds its copies (newest per target, in order) until it adopts the
/// leased publisher or abandons the lease; nothing in between owns a selection or pastes.
#[test]
fn clipboard_publisher_lease_window_holds_copies_until_adoption() {
    use crate::input::clipboard::Clipboard;
    let mut clipboard = Clipboard::in_memory();
    clipboard.await_adoption();
    assert!(clipboard.holding());
    clipboard.write(PRIMARY, "first primary");
    clipboard.write(REGULAR, "regular");
    clipboard.write(PRIMARY, "newest primary");
    assert_eq!(clipboard.get(), None);
    assert_eq!(clipboard.get_primary(), None);
    assert!(clipboard.desktop_identity().is_none());
    let (launch, served) = real_publisher(false);
    let handle = PublisherHandle::scripted(context(), launch).unwrap();
    clipboard.adopt(handle, context());
    assert!(!clipboard.holding());
    let mut delivered = vec![
        served.recv_timeout(default_timeout()).unwrap(),
        served.recv_timeout(default_timeout()).unwrap(),
    ];
    delivered.sort_by_key(|(target, _)| index(*target));
    assert_eq!(
        delivered,
        vec![
            (REGULAR, "regular".into()),
            (PRIMARY, "newest primary".into())
        ]
    );
    assert!(served.try_recv().is_err());

    // Abandoning sends the held copies to the window's ordinary provider.
    let mut abandoned = Clipboard::in_memory();
    abandoned.await_adoption();
    abandoned.write(REGULAR, "kept");
    abandoned.abandon_adoption();
    assert!(!abandoned.holding());
    assert_eq!(abandoned.get().as_deref(), Some("kept"));
}

/// A barrier's wl_display.sync queued behind a full display socket is not lost: the flush
/// that would block is recorded, the display descriptor is polled for POLLOUT, and a later
/// flush delivers every queued request once the compositor reads again.
#[test]
fn clipboard_publisher_wayland_output_waits_for_a_full_display_socket() {
    use std::io::Read as _;
    use wayland_client::{protocol::wl_callback, Connection, Dispatch, QueueHandle};
    struct Barriers;
    impl Dispatch<wl_callback::WlCallback, u64> for Barriers {
        fn event(
            _: &mut Self,
            _: &wl_callback::WlCallback,
            _: wl_callback::Event,
            _: &u64,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    let (client, mut compositor) = UnixStream::pair().unwrap();
    nix::sys::socket::setsockopt(&client, nix::sys::socket::sockopt::SndBuf, &4096).unwrap();
    let connection = Connection::from_socket(client).unwrap();
    let queue = connection.new_event_queue::<Barriers>();
    let output = wayland::DisplayOutput::new(connection);
    assert_eq!(output.descriptor().1, PollFlags::POLLIN);
    // The compositor stops reading; barriers accumulate until the socket is full.
    let mut barriers = 0u64;
    while !output.pending() {
        barriers += 1;
        assert!(barriers < 1_000_000, "the display socket never filled");
        output
            .connection()
            .display()
            .sync(&queue.handle(), barriers);
        output.flush().unwrap();
    }
    assert_eq!(
        output.descriptor().1,
        PollFlags::POLLIN | PollFlags::POLLOUT
    );
    // The compositor drains; POLLOUT readiness drives the flush that completes delivery.
    compositor.set_nonblocking(true).unwrap();
    // wl_display.sync is 12 bytes: object, opcode and size, and the new callback.
    let expected = barriers as usize * 12;
    let mut received = 0usize;
    let mut buffer = [0u8; 65536];
    let end = Instant::now() + default_timeout();
    while received < expected {
        assert!(
            Instant::now() < end,
            "received {received} of {expected} bytes"
        );
        match compositor.read(&mut buffer) {
            Ok(count) => received += count,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let (fd, events) = output.descriptor();
                let ready = poll_descriptors(vec![(fd, events)], Some(soon())).unwrap();
                if ready[0].1.contains(PollFlags::POLLOUT) {
                    output.flush().unwrap();
                }
            },
            Err(error) => panic!("{error}"),
        }
    }
    assert_eq!(received, expected);
    output.flush().unwrap();
    assert!(!output.pending());
    assert_eq!(output.descriptor().1, PollFlags::POLLIN);
}

#[test]
fn clipboard_publisher_lease_reservation_orders_abandonment_and_retry() {
    let root = tempfile::tempdir().unwrap();
    let (launch, served) = real_publisher(false);
    let handle = PublisherHandle::scripted(context(), launch).unwrap();
    handle.submit(REGULAR, "first");
    assert_eq!(served.recv_timeout(default_timeout()).unwrap().1, "first");
    let mut old = handle.lease_control().unwrap();
    let revoked = Arc::new(AtomicBool::new(false));
    old.reserve(revoked.clone(), soon()).unwrap();
    let lease = old
        .prepare_lease(operation(), Duration::from_secs(30), root.path(), soon())
        .unwrap();
    handle.submit(REGULAR, "held");
    revoked.store(true, Ordering::Release);
    let mut stale = handle.lease_control().unwrap();
    assert!(stale.reserve(revoked, soon()).is_err());
    assert!(stale.cancel_lease(soon()).is_err());
    let mut next = handle.lease_control().unwrap();
    std::thread::scope(|scope| {
        let retry = scope.spawn(|| next.reserve(Arc::new(AtomicBool::new(false)), soon()));
        drop(old);
        retry.join().unwrap().unwrap();
    });
    assert!(!lease.endpoint.exists());
    assert_eq!(served.recv_timeout(default_timeout()).unwrap().1, "held");
    let current = next
        .prepare_lease(operation(), Duration::from_secs(30), root.path(), soon())
        .unwrap();
    drop(stale);
    assert_eq!(lease::status(&current).unwrap().state, LeaseState::Prepared);
    drop(next);
    handle.submit(REGULAR, "after");
    assert_eq!(served.recv_timeout(default_timeout()).unwrap().1, "after");
    assert!(!current.endpoint.exists());
}
