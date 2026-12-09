//! The publisher's lease state machine (#333), served in process by a [`Publisher`] around a
//! fake server, against a real #361 bound record whose attempt entry names the current
//! claimant.
use super::super::protocol::{self, Frame, FrameReader, Kind};
use super::super::tests::{context, soon, FakeServer};
use super::super::Publisher;
use super::*;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use yinz_client::update::resume::{BoundRecord, Direction, ExecutableIdentity, Executables};
use yinz_test_support::default_timeout;
use yinz_types::data::ClientId;
use yinz_types::session_update::ServerIdentity;
use yinz_types::update_client::NativeClaim;

const CLIENT: u32 = 7;

fn operation() -> uuid::Uuid {
    uuid::Uuid::from_u128(0x333)
}

fn grant(generation: u32) -> NativeClaim {
    NativeClaim {
        attempt: uuid::Uuid::from_u128(u128::from(generation) << 64 | 0x99),
        generation,
        destination: ServerIdentity {
            server_pid: 40,
            server_instance: "destination".into(),
        },
    }
}

fn executables() -> Executables {
    let running = ExecutableIdentity::current().unwrap();
    Executables {
        forward: running,
        rollback: running,
    }
}

/// A publisher serving a fake server in this process, its control channel and a private root.
struct Fixture {
    root: tempfile::TempDir,
    control: UnixStream,
    reader: FrameReader,
    thread: Option<std::thread::JoinHandle<Result<()>>>,
    released: Arc<Mutex<bool>>,
    retired: Arc<Mutex<bool>>,
    record: Option<BoundRecord>,
}

impl Fixture {
    fn new() -> Self {
        Self::with(FakeServer::default())
    }

    fn with(mut server: FakeServer) -> Self {
        let released = server.released.clone();
        let retired = server.retired.clone();
        // The publisher owns the regular selection, so it has something to hand off.
        server.offers[0] = Some(Arc::from(&b"kept"[..]));
        let (control, publisher) = UnixStream::pair().unwrap();
        control.set_nonblocking(true).unwrap();
        let thread =
            std::thread::spawn(move || Publisher::new(server, publisher, context())?.serve());
        Self {
            root: tempfile::tempdir().unwrap(),
            control,
            reader: FrameReader::default(),
            thread: Some(thread),
            released,
            retired,
            record: None,
        }
    }

    fn request(&mut self, frame: &Frame) -> Frame {
        protocol::write_frame(&mut self.control, frame, soon()).unwrap();
        protocol::read_frame(&mut self.control, &mut self.reader, soon()).unwrap()
    }

    fn prepare_with(&mut self, grace: Duration) -> std::result::Result<PublisherLease, Refusal> {
        let request = PrepareRequest {
            operation: operation(),
            nonce: new_nonce().unwrap(),
            grace_ms: grace_ms(grace),
            endpoint_root: self.root.path().to_owned(),
        };
        let reply = self.request(&json_frame(Kind::Prepare, &request).unwrap());
        match reply.kind {
            Kind::Prepared => Ok(decode(&reply).unwrap()),
            Kind::LeaseRefused => Err(decode_refusal(&reply)),
            other => panic!("unexpected reply {other:?}"),
        }
    }

    fn prepare(&mut self, grace: Duration) -> PublisherLease {
        self.prepare_with(grace).unwrap()
    }

    /// Create #361's record for this operation and authorize its first attempt.
    fn record(&mut self) -> AttemptTicket {
        let root = tempfile::tempdir_in(self.root.path()).unwrap().into_path();
        let mut record = BoundRecord::create_in(
            &root,
            operation(),
            ClientId::new(CLIENT),
            executables(),
            &serde_json::json!({"state": "bound"}),
        )
        .unwrap();
        let ticket = record.authorize(Direction::Forward, &grant(1)).unwrap();
        self.record = Some(record);
        ticket
    }

    /// Authorize the next attempt, which makes every earlier ticket stale.
    fn authorize(&mut self, generation: u32) -> AttemptTicket {
        self.record
            .as_mut()
            .unwrap()
            .authorize(Direction::Rollback, &grant(generation))
            .unwrap()
    }

    fn release(&mut self) -> Frame {
        let request = ReleaseRequest {
            original_record: self.record.as_ref().unwrap().path(),
            source_client: CLIENT,
        };
        self.request(&json_frame(Kind::ReleaseForExec, &request).unwrap())
    }

    /// The source execs: its end of the control channel closes.
    fn exec(&mut self) {
        let (closed, _) = UnixStream::pair().unwrap();
        drop(std::mem::replace(&mut self.control, closed));
    }

    fn join(&mut self) -> Result<()> {
        self.thread.take().unwrap().join().unwrap()
    }

    fn exited(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(|thread| thread.is_finished())
    }
}

/// Observe state another thread or process changes, as the desktop tests do.
fn wait_for(what: &str, mut observe: impl FnMut() -> bool) {
    let end = Instant::now() + default_timeout();
    while !observe() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn desktop() -> DesktopIdentity {
    DesktopIdentity {
        context: context(),
        server: ProcessIdentity::current().unwrap(),
    }
}

fn refused(result: Result<impl Sized>) -> Refusal {
    match result {
        Ok(_) => panic!("expected a refusal"),
        Err(error) => refusal(&error)
            .cloned()
            .unwrap_or_else(|| panic!("untyped lease error: {error:#}")),
    }
}

fn state(lease: &PublisherLease) -> LeaseState {
    status(lease).unwrap().state
}

/// Send Activate on a provisional stream and read the publisher's answer.
fn activate_raw(claim: &mut Provisional) -> Frame {
    protocol::write_frame(
        &mut claim.stream,
        &Frame::new(Kind::Activate, 0, 0, vec![]),
        soon(),
    )
    .unwrap();
    claim.reader.set_limit(protocol::OFFER_LIMIT);
    protocol::read_frame(&mut claim.stream, &mut claim.reader, soon()).unwrap()
}

fn wait_closed(stream: &mut UnixStream, reader: &mut FrameReader) -> bool {
    protocol::read_frame(stream, reader, soon()).is_err()
}

#[test]
fn native_clipboard_lease_validates_its_shape() {
    let mut fixture = Fixture::new();
    let lease = fixture.prepare(Duration::from_secs(30));
    lease.validate(operation()).unwrap();
    assert!(lease.validate(uuid::Uuid::from_u128(1)).is_err());
    let broken = |change: fn(&mut PublisherLease)| {
        let mut broken = lease.clone();
        change(&mut broken);
        broken.validate(operation()).is_err()
    };
    assert!(broken(|lease| lease.revision = 2));
    assert!(broken(|lease| lease.nonce = "ab".repeat(31)));
    assert!(broken(|lease| lease.nonce = "AB".repeat(32)));
    assert!(broken(|lease| lease.grace_ms = 0));
    assert!(broken(
        |lease| lease.grace_ms = MAX_GRACE.as_millis() as u64 + 1
    ));
    assert!(broken(|lease| lease.endpoint = "relative/.yl-x/l".into()));
    assert!(broken(|lease| lease.endpoint = "/tmp/other/l".into()));
    assert!(broken(|lease| lease.publisher.pid = 0));
    // The endpoint is a private socket in a private directory.
    use std::os::unix::fs::PermissionsExt;
    let directory = lease.endpoint.parent().unwrap();
    assert_eq!(
        std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::symlink_metadata(&lease.endpoint)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn native_clipboard_lease_identities_nonces_and_grace() {
    let stat = "4242 (a (b) c) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 20 21";
    assert_eq!(start_time(stat), Some(987_654));
    assert_eq!(start_time("4242 (short) S 1 2"), None);
    let me = ProcessIdentity::current().unwrap();
    assert!(me.alive());
    assert!(!ProcessIdentity {
        start_time: me.start_time + 1,
        ..me
    }
    .alive());
    assert!(ProcessIdentity::of(0).is_err());
    let nonce = new_nonce().unwrap();
    assert!(valid_nonce(&nonce));
    assert_ne!(nonce, new_nonce().unwrap());
    assert!(nonce_matches(&nonce, &nonce.clone()));
    assert!(!nonce_matches(&nonce, &"0".repeat(64)));
    assert!(!nonce_matches(&nonce, &nonce[..63]));
    assert_eq!(
        grace_ms(Duration::from_secs(3600)),
        MAX_GRACE.as_millis() as u64
    );
    assert_eq!(grace_ms(Duration::ZERO), 1);
}

/// Prepared, Released, Provisional and Active, with each refusal leaving the state and the
/// single deadline as they were.
#[test]
fn native_clipboard_lease_claims_follow_the_current_attempt() {
    let mut fixture = Fixture::new();
    let lease = fixture.prepare(Duration::from_secs(60));
    let first = fixture.record();
    assert_eq!(
        status(&lease).unwrap(),
        LeaseStatus {
            state: LeaseState::Prepared,
            remaining_ms: None,
        }
    );
    // Nothing is claimable before ReleaseForExec.
    assert_eq!(refused(claim(&lease, &first, &desktop())), Refusal::Busy);
    // A second Prepare is refused.
    assert_eq!(
        fixture.prepare_with(Duration::from_secs(1)).unwrap_err(),
        Refusal::Busy
    );
    assert_eq!(fixture.release().kind, Kind::Released);
    let released = status(&lease).unwrap();
    assert_eq!(released.state, LeaseState::Released);
    let remaining = released.remaining_ms.unwrap();
    assert!(remaining > 50_000 && remaining <= 60_000, "{remaining}");

    // Refusals: another nonce, another desktop, a ticket that is not current.
    let mut wrong = lease.clone();
    wrong.nonce = new_nonce().unwrap();
    assert_eq!(
        refused(claim(&wrong, &first, &desktop())),
        Refusal::Mismatch
    );
    let mut elsewhere = desktop();
    elsewhere.server.start_time += 1;
    assert_eq!(
        refused(claim(&lease, &first, &elsewhere)),
        Refusal::DesktopMismatch
    );
    // The claimant checks the desktop itself; the publisher checks it too.
    let mut forged = lease.clone();
    forged.desktop = elsewhere.clone();
    assert_eq!(
        refused(claim(&forged, &first, &elsewhere)),
        Refusal::DesktopMismatch
    );
    let mut stale = first.clone();
    stale.sequence += 1;
    assert_eq!(refused(claim(&lease, &stale, &desktop())), Refusal::Stale);
    assert_eq!(state(&lease), LeaseState::Released);

    // The current attempt claims provisionally; the same ticket again is Busy.
    let mut provisional = claim(&lease, &first, &desktop()).unwrap();
    assert_eq!(provisional.pid(), std::process::id());
    assert_eq!(provisional.owned(), vec![ClipboardTarget::Regular]);
    assert_eq!(state(&lease), LeaseState::Provisional(first.clone()));
    assert_eq!(refused(claim(&lease, &first, &desktop())), Refusal::Busy);

    // A newer attempt fences the older provisional claimant.
    let second = fixture.authorize(2);
    let mut newer = claim(&lease, &second, &desktop()).unwrap();
    assert_eq!(state(&lease), LeaseState::Provisional(second.clone()));
    assert!(wait_closed(
        &mut provisional.stream,
        &mut provisional.reader
    ));

    // Activate re-checks currency in the same turn.
    let ready = activate_raw(&mut newer);
    assert_eq!(ready.kind, Kind::Ready);
    assert_eq!(ready.id, std::process::id());
    assert_eq!(protocol::payload_u32(&ready), Some(protocol::PROTOCOL));
    assert_eq!(
        ready.payload.get(4),
        Some(&protocol::mask([ClipboardTarget::Regular]))
    );
    let active = status(&lease).unwrap();
    assert_eq!(active.state, LeaseState::Active(second.clone()));
    // The deadline was never restarted.
    assert!(active.remaining_ms.unwrap() <= remaining);
    assert_eq!(refused(claim(&lease, &second, &desktop())), Refusal::Busy);

    // The adopted controller numbers writes from 1 and is answered on its stream.
    let mut reader = std::mem::take(&mut newer.reader);
    protocol::write_frame(
        &mut newer.stream,
        &Frame::new(
            Kind::Write,
            protocol::target_byte(ClipboardTarget::Primary),
            1,
            b"new".to_vec(),
        ),
        soon(),
    )
    .unwrap();
    let written = protocol::read_frame(&mut newer.stream, &mut reader, soon()).unwrap();
    assert_eq!((written.kind, written.id), (Kind::Written, 1));

    // The active controller dies before CloseRecovery: back to Released, same deadline,
    // and a recovery claimant for the current attempt may claim again.
    drop(newer);
    wait_for("the lease returns to Released", || {
        state(&lease) == LeaseState::Released
    });
    let recovery = fixture.authorize(3);
    let mut again = claim(&lease, &recovery, &desktop()).unwrap();
    assert_eq!(activate_raw(&mut again).kind, Kind::Ready);
    // CloseRecovery ends the lease, idempotently, and ordinary Idle resumes.
    let mut reader = std::mem::take(&mut again.reader);
    for _ in 0..2 {
        protocol::write_frame(
            &mut again.stream,
            &Frame::new(Kind::CloseRecovery, 0, 0, vec![]),
            soon(),
        )
        .unwrap();
        loop {
            let frame = protocol::read_frame(&mut again.stream, &mut reader, soon()).unwrap();
            if frame.kind == Kind::Closed {
                break;
            }
        }
    }
    assert!(!lease.endpoint.exists());
    assert!(!lease.endpoint.parent().unwrap().exists());
    drop(again);
    fixture.exec();
    fixture.join().unwrap();
    assert!(*fixture.released.lock().unwrap());
}

#[test]
fn native_clipboard_lease_activate_refuses_an_attempt_that_is_no_longer_current() {
    let mut fixture = Fixture::new();
    let lease = fixture.prepare(Duration::from_secs(60));
    let first = fixture.record();
    assert_eq!(fixture.release().kind, Kind::Released);
    fixture.exec();
    let mut provisional = claim(&lease, &first, &desktop()).unwrap();
    // The coordinator authorizes a rollback while the forward claimant is provisional.
    fixture.authorize(2);
    let reply = activate_raw(&mut provisional);
    assert_eq!(reply.kind, Kind::LeaseRefused);
    assert_eq!(decode_refusal(&reply), Refusal::Stale);
    assert_eq!(state(&lease), LeaseState::Released);
    assert!(!fixture.exited());
}

/// An unclaimed lease retires the orphan at its single deadline: the publisher exits without
/// releasing, so a competitor's selection is never cleared, and the endpoint goes away.
#[test]
fn native_clipboard_lease_expiry_retires_the_unadopted_orphan() {
    for provisional in [false, true] {
        let mut fixture = Fixture::new();
        let lease = fixture.prepare(Duration::from_millis(400));
        let ticket = fixture.record();
        assert_eq!(fixture.release().kind, Kind::Released);
        fixture.exec();
        let claimed = provisional.then(|| claim(&lease, &ticket, &desktop()).unwrap());
        wait_for("the orphan retires", || fixture.exited());
        fixture.join().unwrap();
        assert!(
            *fixture.retired.lock().unwrap(),
            "provisional {provisional}"
        );
        assert!(
            !*fixture.released.lock().unwrap(),
            "provisional {provisional}"
        );
        assert!(!lease.endpoint.parent().unwrap().exists());
        drop(claimed);
    }
}

/// Expiry while Active only closes the endpoint: the adopted controller keeps the publisher.
#[test]
fn native_clipboard_lease_expiry_while_active_only_closes_the_endpoint() {
    let mut fixture = Fixture::new();
    let lease = fixture.prepare(Duration::from_millis(600));
    let ticket = fixture.record();
    assert_eq!(fixture.release().kind, Kind::Released);
    fixture.exec();
    let mut claimed = claim(&lease, &ticket, &desktop()).unwrap();
    assert_eq!(activate_raw(&mut claimed).kind, Kind::Ready);
    wait_for("the endpoint closes", || {
        !lease.endpoint.parent().unwrap().exists()
    });
    assert!(!fixture.exited());
    assert!(!*fixture.retired.lock().unwrap());
    let mut reader = std::mem::take(&mut claimed.reader);
    protocol::write_frame(
        &mut claimed.stream,
        &Frame::new(Kind::Settle, 0, 0, vec![]),
        soon(),
    )
    .unwrap();
    let settled = protocol::read_frame(&mut claimed.stream, &mut reader, soon()).unwrap();
    assert_eq!(settled.kind, Kind::Settled);
    assert_eq!(settled.id, std::process::id());
}

/// EOF before ReleaseForExec aborts the lease: the publisher releases and exits as before.
#[test]
fn native_clipboard_lease_eof_before_release_aborts_and_releases() {
    let mut fixture = Fixture::new();
    let lease = fixture.prepare(Duration::from_secs(60));
    fixture.exec();
    fixture.join().unwrap();
    assert!(*fixture.released.lock().unwrap());
    assert!(!*fixture.retired.lock().unwrap());
    assert!(!lease.endpoint.parent().unwrap().exists());
}

#[test]
fn native_clipboard_lease_cancel_ends_a_prepared_lease_only() {
    let mut fixture = Fixture::new();
    let lease = fixture.prepare(Duration::from_secs(60));
    assert_eq!(
        fixture
            .request(&Frame::new(Kind::Cancel, 0, 0, vec![]))
            .kind,
        Kind::Cancelled
    );
    assert!(!lease.endpoint.parent().unwrap().exists());
    // Cancel is idempotent, and a new lease may be prepared.
    assert_eq!(
        fixture
            .request(&Frame::new(Kind::Cancel, 0, 0, vec![]))
            .kind,
        Kind::Cancelled
    );
    let lease = fixture.prepare(Duration::from_secs(60));
    fixture.record();
    assert_eq!(fixture.release().kind, Kind::Released);
    let refused = fixture.request(&Frame::new(Kind::Cancel, 0, 0, vec![]));
    assert_eq!(decode_refusal(&refused), Refusal::Busy);
    // A released publisher takes no copy from the source it left.
    let written = fixture.request(&Frame::new(
        Kind::Write,
        protocol::target_byte(ClipboardTarget::Regular),
        5,
        b"late".to_vec(),
    ));
    assert_eq!(written.payload, vec![protocol::Outcome::Failed as u8]);
    assert_eq!(state(&lease), LeaseState::Released);
}

#[test]
fn native_clipboard_lease_release_requires_a_matching_record() {
    let mut fixture = Fixture::new();
    fixture.prepare(Duration::from_secs(60));
    fixture.record();
    let request = ReleaseRequest {
        original_record: fixture.record.as_ref().unwrap().path(),
        source_client: CLIENT + 1,
    };
    let reply = fixture.request(&json_frame(Kind::ReleaseForExec, &request).unwrap());
    assert_eq!(decode_refusal(&reply), Refusal::Mismatch);
    assert_eq!(fixture.release().kind, Kind::Released);
    assert_eq!(decode_refusal(&fixture.release()), Refusal::Busy);
}

/// A display server that cannot be named refuses Prepare; nothing changes.
#[test]
fn native_clipboard_lease_prepare_refuses_an_anonymous_display_server() {
    let mut fixture = Fixture::with(FakeServer {
        anonymous: true,
        ..FakeServer::default()
    });
    assert!(matches!(
        fixture.prepare_with(Duration::from_secs(1)),
        Err(Refusal::Unsupported(_))
    ));
    assert_eq!(std::fs::read_dir(fixture.root.path()).unwrap().count(), 0);
}

/// A first frame larger than the lease limit, or none within the frame deadline, closes the
/// connection without changing the lease.
#[test]
fn native_clipboard_lease_endpoint_bounds_its_first_frame() {
    use std::io::Write as _;
    let mut fixture = Fixture::new();
    let lease = fixture.prepare(Duration::from_secs(60));
    let ticket = fixture.record();
    assert_eq!(fixture.release().kind, Kind::Released);
    let mut oversized = UnixStream::connect(&lease.endpoint).unwrap();
    oversized
        .write_all(&protocol::encode_header(
            Kind::Claim,
            0,
            0,
            LEASE_FRAME_LIMIT + 1,
        ))
        .unwrap();
    oversized.set_nonblocking(true).unwrap();
    assert!(wait_closed(&mut oversized, &mut FrameReader::default()));
    let mut silent = UnixStream::connect(&lease.endpoint).unwrap();
    silent.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + protocol::FRAME_DEADLINE + default_timeout();
    assert!(protocol::read_frame(&mut silent, &mut FrameReader::default(), deadline).is_err());
    assert_eq!(state(&lease), LeaseState::Released);
    claim(&lease, &ticket, &desktop()).unwrap();
}
