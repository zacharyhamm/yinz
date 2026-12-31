//! The helper serves a real Unix socket and talks to an in-process relay, through a proxy where a
//! test cuts the path. Tests that time something pause the clock and keep it accurate with
//! `ticker`.

use super::*;
use crate::{
    proxy::{ticker, Proxy, Shape},
    server, MAX_BIDIRECTIONAL_STREAMS,
};
use quinn::ReadError;
use std::{
    cell::Cell,
    future::pending,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tempfile::TempDir;
use tokio::{
    sync::{oneshot, watch},
    task::{yield_now, JoinHandle},
};

const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
/// Quinn's default stream window, which the endpoints keep.
const STREAM_WINDOW: usize = 1_250_000;
const REPLY_LEN: usize = 300_000;

/// Fails the test if `future` hangs. Generous, because on a paused clock this is virtual time.
async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(50), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Bytes that differ between seeds and do not repeat with any chunk size in use.
fn bytes(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8 ^ seed).collect()
}

struct Pins {
    relay: Option<Identity>,
    helper: Option<Identity>,
    relay_pin: Fingerprint,
    helper_pin: Fingerprint,
}

impl Pins {
    fn new() -> Self {
        let (relay, helper) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        Self {
            relay_pin: relay.fingerprint(),
            helper_pin: helper.fingerprint(),
            relay: Some(relay),
            helper: Some(helper),
        }
    }

    fn relay(&mut self) -> Endpoint {
        server(LOOPBACK, self.relay.take().unwrap(), self.helper_pin).unwrap()
    }
}

type Statuses = Vec<(Instant, HelperStatus)>;

/// A running helper.
struct Helper {
    _dir: TempDir,
    socket: PathBuf,
    statuses: watch::Receiver<Statuses>,
    sample: watch::Receiver<Option<HelperStatus>>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Helper {
    fn start(relay: SocketAddr, pins: &mut Pins) -> Self {
        Self::with_keep_alive(relay, pins, 500)
    }

    fn with_keep_alive(relay: SocketAddr, pins: &mut Pins, keep_alive_ms: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("tunnel.sock");
        let (reports, statuses) = watch::channel(Vec::new());
        let (samples, sample) = watch::channel(None);
        let (stop, stopped) = oneshot::channel::<()>();
        let (pin, identity) = (pins.relay_pin, pins.helper.take().unwrap());
        let path = socket.clone();
        let task = tokio::spawn(async move {
            let stop = async { drop(stopped.await) };
            let report = |status, _| {
                if matches!(status, HelperStatus::Stats { .. }) {
                    samples.send_replace(Some(status));
                    return;
                }
                let failed = matches!(status, HelperStatus::Unreachable | HelperStatus::Refused);
                assert_eq!(path.exists(), !failed, "{status:?}");
                reports.send_modify(|all: &mut Statuses| all.push((Instant::now(), status)));
            };
            run_helper(relay, pin, identity, &path, keep_alive_ms, stop, report).await
        });
        Self {
            _dir: dir,
            socket,
            statuses,
            sample,
            stop: Some(stop),
            task,
        }
    }

    async fn status(&mut self, count: usize) -> (Instant, HelperStatus) {
        let all = within("a status", self.statuses.wait_for(|all| all.len() >= count));
        all.await.unwrap()[count - 1]
    }

    fn reported(&self) -> Vec<HelperStatus> {
        self.statuses.borrow().iter().map(|(_, s)| *s).collect()
    }

    async fn connect(&self) -> UnixStream {
        UnixStream::connect(&self.socket).await.unwrap()
    }

    /// Connects, writes `first` and returns the relay's end of the stream after it has read that.
    async fn open(&self, relay: &Connection, first: &[u8]) -> (UnixStream, SendStream, RecvStream) {
        let mut local = self.connect().await;
        local.write_all(first).await.unwrap();
        let (send, mut recv) = within("a stream", relay.accept_bi()).await.unwrap();
        let mut read = vec![0; first.len()];
        within("the first bytes", recv.read_exact(&mut read))
            .await
            .unwrap();
        assert_eq!(read, first);
        (local, send, recv)
    }

    /// Returns what it had reported by then.
    async fn stop(mut self) -> Vec<HelperStatus> {
        self.stop.take().unwrap().send(()).unwrap();
        self.ended().await.unwrap();
        self.reported()
    }

    /// The helper's result. It never leaves its socket behind.
    async fn ended(&mut self) -> anyhow::Result<()> {
        let result = (&mut self.task).await.unwrap();
        assert!(!self.socket.exists());
        result
    }
}

#[tokio::test(start_paused = true)]
async fn quic_stats_measure_a_shaped_path_and_track_new_traffic() {
    let _ticker = ticker();
    let (_endpoint, relay, mut helper, proxy) = ready_through(Shape::lossless(100)).await;
    within("initial measurements", helper.sample.changed())
        .await
        .unwrap();
    let Some(HelperStatus::Stats {
        rtt,
        min_rtt,
        sent_packets,
        lost_packets,
    }) = *helper.sample.borrow_and_update()
    else {
        panic!("missing QUIC measurements")
    };
    assert!(
        (Duration::from_millis(100)..Duration::from_millis(200)).contains(&rtt),
        "{rtt:?}"
    );
    assert!(
        (Duration::from_millis(100)..Duration::from_millis(200)).contains(&min_rtt),
        "{min_rtt:?}"
    );
    assert!(sent_packets > 0);
    assert_eq!(lost_packets, 0);
    let (mut local, _send, mut recv) = helper.open(&relay, b"hello").await;
    within("updated measurements", helper.sample.wait_for(|sample| {
        matches!(sample, Some(HelperStatus::Stats { sent_packets: sent, .. }) if *sent > sent_packets)
    })).await.unwrap();
    // The proxy discards the first transmissions. The stream still delivers its bytes,
    // and Quinn should account for the lost packets after contact resumes.
    proxy.cut();
    local.write_all(b"!").await.unwrap();
    assert_eq!(helper.status(2).await.1, HelperStatus::ContactLost);
    proxy.restore(0);
    assert_eq!(helper.status(3).await.1, HelperStatus::ContactRestored);
    within("the retransmitted byte", recv.read_exact(&mut [0]))
        .await
        .unwrap();
    within(
        "outgoing loss",
        helper.sample.wait_for(|sample| {
            matches!(
                sample,
                Some(HelperStatus::Stats {
                    lost_packets: 1..,
                    ..
                })
            )
        }),
    )
    .await
    .unwrap();
    helper.stop().await;
}

async fn accept(relay: &Endpoint) -> Connection {
    within("the helper", async { relay.accept().await.unwrap().await })
        .await
        .unwrap()
}

/// A helper that is ready, connected straight to a relay.
async fn ready() -> (Endpoint, Connection, Helper) {
    let mut pins = Pins::new();
    let relay = pins.relay();
    let mut helper = Helper::start(relay.local_addr().unwrap(), &mut pins);
    let connection = accept(&relay).await;
    assert_eq!(helper.status(1).await.1, HelperStatus::Ready);
    (relay, connection, helper)
}

/// The same through a proxy. The clock is accurate until the helper is ready: on macOS a datagram
/// can still be on its way over loopback when the runtime is idle, and a paused clock would then jump
/// to the connect limit.
async fn ready_through(shape: Shape) -> (Endpoint, Connection, Helper, Proxy) {
    let _ticker = ticker();
    let mut pins = Pins::new();
    let relay = pins.relay();
    let proxy = Proxy::new(relay.local_addr().unwrap(), shape, 0);
    let mut helper = Helper::start(proxy.address(), &mut pins);
    let connection = accept(&relay).await;
    assert_eq!(helper.status(1).await.1, HelperStatus::Ready);
    (relay, connection, helper, proxy)
}

async fn read_all(recv: &mut RecvStream) -> Result<Vec<u8>, quinn::ReadToEndError> {
    within("the end of a stream", recv.read_to_end(usize::MAX)).await
}

async fn read_local(local: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    let mut read = Vec::new();
    within("the end of the output", local.read_to_end(&mut read)).await?;
    Ok(read)
}

// Connecting.

#[tokio::test]
async fn ready_means_accepted_by_the_relay_and_a_private_socket() {
    let (_relay, connection, helper) = ready().await;
    let mode = std::fs::metadata(&helper.socket)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    helper.stop().await;
    let closed = within("the close", connection.closed()).await;
    assert!(
        matches!(closed, ConnectionError::ApplicationClosed(_)),
        "{closed:?}"
    );
}

/// The client finishes its own handshake before the relay rejects it, so a helper that did not wait
/// for the relay's confirmation would report ready.
#[tokio::test]
async fn a_relay_that_rejects_the_helper_never_makes_it_ready() {
    let mut pins = Pins::new();
    pins.helper_pin = Identity::generate().unwrap().fingerprint();
    let relay = pins.relay();
    let mut helper = Helper::start(relay.local_addr().unwrap(), &mut pins);
    let incoming = within("the helper", relay.accept()).await.unwrap();
    assert!(within("the rejection", async { incoming.await })
        .await
        .is_err());
    let error = format!("{:#}", helper.ended().await.unwrap_err());
    assert!(
        error.contains("rejected this client's TLS certificate"),
        "{error}"
    );
    assert_eq!(helper.reported(), [HelperStatus::Refused]);
}

#[tokio::test]
async fn a_relay_with_another_certificate_never_makes_the_helper_ready() {
    let mut pins = Pins::new();
    pins.relay_pin = Identity::generate().unwrap().fingerprint();
    let relay = pins.relay();
    let mut helper = Helper::start(relay.local_addr().unwrap(), &mut pins);
    let incoming = within("the helper", relay.accept()).await.unwrap();
    assert!(within("the rejection", async { incoming.await })
        .await
        .is_err());
    let error = format!("{:#}", helper.ended().await.unwrap_err());
    assert!(error.contains("TLS rejected the relay"), "{error}");
    assert_eq!(helper.reported(), [HelperStatus::Refused]);
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_port_fails_at_the_connect_limit() {
    let silent = std::net::UdpSocket::bind(LOOPBACK).unwrap();
    let start = Instant::now();
    let mut helper = Helper::start(silent.local_addr().unwrap(), &mut Pins::new());
    let error = format!("{:#}", helper.ended().await.unwrap_err());
    assert!(error.contains("did not answer within 3s"), "{error}");
    let took = start.elapsed();
    let latest = CONNECT_LIMIT + 2 * ABANDON_LIMIT;
    assert!((CONNECT_LIMIT..latest).contains(&took), "{took:?}");
    assert_eq!(helper.reported(), [HelperStatus::Unreachable]);
}

/// Everything the relay sends after the client's side of the handshake is lost, so the client is
/// connected but never learns that it was accepted.
#[tokio::test(start_paused = true)]
async fn a_missing_confirmation_fails_at_the_connect_limit() {
    let mut pins = Pins::new();
    let relay = pins.relay();
    let proxy = Proxy::new(relay.local_addr().unwrap(), Shape::lossless(10), 0);
    let _ticker = ticker();
    let start = Instant::now();
    let mut helper = Helper::start(proxy.address(), &mut pins);
    let connection = accept(&relay).await;
    proxy.cut();
    let error = format!("{:#}", helper.ended().await.unwrap_err());
    assert!(error.contains("did not answer within 3s"), "{error}");
    let took = start.elapsed();
    let latest = CONNECT_LIMIT + 2 * ABANDON_LIMIT;
    assert!((CONNECT_LIMIT..latest).contains(&took), "{took:?}");
    assert_eq!(helper.reported(), [HelperStatus::Unreachable]);
    drop(connection);
}

#[tokio::test(start_paused = true)]
async fn stop_interrupts_the_connection_attempt() {
    let silent = tokio::net::UdpSocket::bind(LOOPBACK).await.unwrap();
    let start = Instant::now();
    let helper = Helper::start(silent.local_addr().unwrap(), &mut Pins::new());
    within("the attempt", silent.recv(&mut [0; 2048]))
        .await
        .unwrap();
    assert_eq!(helper.stop().await, []);
    assert!(start.elapsed() < CONNECT_LIMIT, "{:?}", start.elapsed());
}

// The socket.

#[tokio::test]
async fn an_existing_path_is_neither_replaced_nor_removed() {
    let mut pins = Pins::new();
    let relay = pins.relay();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("taken");
    std::fs::write(&path, "mine").unwrap();
    let mut reported = Vec::new();
    let (result, _connection) = tokio::join!(
        run_helper(
            relay.local_addr().unwrap(),
            pins.relay_pin,
            pins.helper.take().unwrap(),
            &path,
            500,
            pending(),
            |status, _| reported.push(status),
        ),
        accept(&relay),
    );
    let error = format!("{:#}", result.unwrap_err());
    assert!(
        error.contains("Failed to bind the tunnel socket"),
        "{error}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    assert_eq!(reported, []);
}

#[tokio::test]
async fn a_relay_that_closes_ends_the_helper_with_its_reason() {
    let (_relay, connection, mut helper) = ready().await;
    connection.close(7u32.into(), b"session ended");
    let error = within("the helper to end", helper.ended())
        .await
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("Lost the connection"), "{error}");
    assert!(error.contains("session ended"), "{error}");
}

/// Exercise the production endpoint constructors. A 500 ms ping from either end
/// would mask a premature contact warning from the helper.
#[tokio::test(start_paused = true)]
async fn keep_alive_idle_tunnel_stays_in_contact_until_the_path_is_cut() {
    let _ticker = ticker();
    let mut pins = Pins::new();
    let listener = crate::listen(
        std::net::UdpSocket::bind(LOOPBACK).unwrap(),
        pins.relay.take().unwrap(),
        pins.helper_pin,
        5000,
    )
    .unwrap();
    let proxy = Proxy::new(
        listener.endpoint.local_addr().unwrap(),
        Shape::lossless(10),
        0,
    );
    let mut helper = Helper::with_keep_alive(proxy.address(), &mut pins, 5000);
    let relay = accept(&listener.endpoint).await;
    assert_eq!(helper.status(1).await.1, HelperStatus::Ready);
    // Let handshake ACKs settle, then stay idle through two real ping cycles.
    sleep(Duration::from_secs(1)).await;
    let before = relay.stats();
    sleep(Duration::from_secs(10)).await;
    let after = relay.stats();
    for count in [
        after.udp_tx.datagrams - before.udp_tx.datagrams,
        after.udp_rx.datagrams - before.udp_rx.datagrams,
    ] {
        assert!((1..=4).contains(&count), "{count} datagrams");
    }
    assert_eq!(helper.reported(), [HelperStatus::Ready]);
    // Start the cut immediately after a known response, independent of ping phase.
    let (mut local, mut send, _recv) = helper.open(&relay, b"?").await;
    send.write_all(b"!").await.unwrap();
    within("the reply", local.read_exact(&mut [0]))
        .await
        .unwrap();
    proxy.cut();
    let cut = Instant::now();
    let (lost, status) = helper.status(2).await;
    assert_eq!(status, HelperStatus::ContactLost);
    assert!(
        (Duration::from_millis(7498)..Duration::from_secs(8)).contains(&(lost - cut)),
        "{:?}",
        lost - cut
    );
    proxy.restore(0);
    assert_eq!(helper.status(3).await.1, HelperStatus::ContactRestored);
    helper.stop().await;
}

/// No ticker after the start: nothing here is timed closely, and ten minutes of it would be slow.
#[tokio::test(start_paused = true)]
async fn a_relay_that_falls_silent_ends_the_helper_at_the_idle_timeout() {
    let (_relay, _connection, mut helper, proxy) = ready_through(Shape::lossless(10)).await;
    proxy.cut();
    let start = Instant::now();
    let error = format!("{:#}", helper.ended().await.unwrap_err());
    assert!(error.contains("timed out"), "{error}");
    let took = start.elapsed().as_secs();
    assert!((590..=610).contains(&took), "{took} s");
    assert_eq!(
        helper.reported(),
        [HelperStatus::Ready, HelperStatus::ContactLost]
    );
}

// Forwarding.

/// The client ends its input first on even connections, and the relay its output first on odd ones.
#[tokio::test]
async fn concurrent_connections_carry_their_own_bytes_and_half_close_either_way() {
    let (_relay, connection, helper) = ready().await;
    let mut open = Vec::new();
    // All of them are open before any carries more than its first byte.
    for seed in 1..=4 {
        open.push((seed, helper.open(&connection, &[seed]).await));
    }
    let mut running = JoinSet::new();
    for (seed, (mut local, mut send, mut recv)) in open {
        let (input, output) = (bytes(seed, REPLY_LEN), bytes(!seed, REPLY_LEN));
        running.spawn(async move {
            if seed % 2 == 0 {
                local.write_all(&input).await.unwrap();
                local.shutdown().await.unwrap();
                assert!(read_all(&mut recv).await.unwrap() == input);
                let (sent, read) = tokio::join!(
                    async {
                        send.write_all(&output).await.unwrap();
                        send.finish()
                    },
                    read_local(&mut local)
                );
                sent.unwrap();
                assert!(read.unwrap() == output);
            } else {
                let (sent, read) = tokio::join!(
                    async {
                        send.write_all(&output).await.unwrap();
                        send.finish()
                    },
                    read_local(&mut local)
                );
                sent.unwrap();
                assert!(read.unwrap() == output);
                local.write_all(&input).await.unwrap();
                local.shutdown().await.unwrap();
                assert!(read_all(&mut recv).await.unwrap() == input);
            }
        });
    }
    while let Some(done) = within("the connections", running.join_next()).await {
        done.unwrap();
    }
    helper.stop().await;
}

#[tokio::test]
async fn a_client_that_writes_and_closes_at_once_loses_nothing() {
    let (_relay, connection, helper) = ready().await;
    let input = bytes(1, 100_000);
    let mut local = helper.connect().await;
    local.write_all(&input).await.unwrap();
    drop(local);
    let (_send, mut recv) = within("a stream", connection.accept_bi()).await.unwrap();
    assert!(read_all(&mut recv).await.unwrap() == input);
    helper.stop().await;
}

/// Linux reports this close as ECONNRESET after the input, and not as its end. macOS reports a plain
/// end, so the helper learns that the client has gone only when it writes more output.
#[tokio::test(start_paused = true)]
async fn input_survives_a_client_that_closes_with_output_unread_during_a_cut() {
    let (_relay, connection, helper, proxy) = ready_through(Shape::lossless(10)).await;
    let _ticker = ticker();
    let (mut local, mut send, mut recv) = helper.open(&connection, b"?").await;
    send.write_all(b"never read").await.unwrap();
    within("the output", local.readable()).await.unwrap();

    proxy.cut();
    let input = bytes(2, 256 * 1024);
    within("the helper to take the input", local.write_all(&input))
        .await
        .unwrap();
    drop(local);
    proxy.restore(0);
    // A reset would make this fail.
    assert!(read_all(&mut recv).await.unwrap() == input);
    if cfg!(target_vendor = "apple") {
        within("the output to be stopped", async {
            while send.write_all(b"more").await.is_ok() {}
        })
        .await;
    }
    let stopped = within("the output to be refused", send.stopped()).await;
    assert_eq!(stopped.unwrap(), Some(NO_CODE));
    helper.stop().await;
}

/// Linux refuses output for a client that has shut down its read side. macOS accepts it and throws it
/// away, so there the output must not stall, and nothing is refused.
#[tokio::test]
async fn a_client_that_no_longer_reads_can_still_write() {
    let (_relay, connection, helper) = ready().await;
    let (local, mut send, mut recv) = helper.open(&connection, b"?").await;
    let local = local.into_std().unwrap();
    local.shutdown(Shutdown::Read).unwrap();
    let mut local = UnixStream::from_std(local).unwrap();
    if cfg!(target_vendor = "apple") {
        // More than every buffer on the way holds.
        within("the output", send.write_all(&bytes(4, 4 * STREAM_WINDOW)))
            .await
            .unwrap();
        send.finish().unwrap();
        let taken = within("the output to be taken", send.stopped()).await;
        assert_eq!(taken.unwrap(), None);
    } else {
        send.write_all(b"refused").await.unwrap();
        let stopped = within("the output to be refused", send.stopped()).await;
        assert_eq!(stopped.unwrap(), Some(NO_CODE));
    }
    let input = bytes(3, 100_000);
    local.write_all(&input).await.unwrap();
    drop(local);
    assert!(read_all(&mut recv).await.unwrap() == input);
    helper.stop().await;
}

#[tokio::test]
async fn a_relay_that_refuses_input_still_delivers_its_output() {
    let (_relay, connection, helper) = ready().await;
    let (local, mut send, mut recv) = helper.open(&connection, b"?").await;
    recv.stop(NO_CODE).unwrap();
    let (mut reader, mut writer) = local.into_split();
    // More than every buffer on the way holds, so it proves that the input is thrown away.
    let input = bytes(4, 4 * INPUT_LIMIT);
    within("the refused input", writer.write_all(&input))
        .await
        .unwrap();
    // The client is still writing when the output ends.
    let writing = tokio::spawn(async move {
        loop {
            if let Err(error) = writer.write_all(&[0; 4096]).await {
                return error.kind();
            }
        }
    });
    let output = bytes(5, REPLY_LEN);
    let (sent, read) = tokio::join!(
        async {
            send.write_all(&output).await.unwrap();
            send.finish()
        },
        read_local(&mut reader)
    );
    sent.unwrap();
    assert!(read.unwrap() == output);
    let ended = within("the client's writes to fail", writing)
        .await
        .unwrap();
    assert_eq!(ended, ErrorKind::BrokenPipe);
    helper.stop().await;
}

/// The test above reaches this state only if the client writes at the right moment.
#[tokio::test]
async fn unread_input_does_not_hide_the_end_of_the_output() {
    for (clean, expected) in [(true, Ok(0)), (false, Err(ErrorKind::ConnectionReset))] {
        // Only Linux is known to report an unclean close this way.
        if !clean && !cfg!(target_os = "linux") {
            continue;
        }
        let (mut client, mut local) = UnixStream::pair().unwrap();
        client.write_all(b"unread").await.unwrap();
        local.shutdown().await.unwrap();
        if clean {
            close_cleanly(local);
        } else {
            drop(local);
        }
        let end = within("the end", client.read(&mut [0])).await;
        assert_eq!(end.map_err(|error| error.kind()), expected);
    }
}

#[tokio::test]
async fn a_relay_reset_closes_only_its_own_connection() {
    let (_relay, connection, helper) = ready().await;
    let (mut first, mut first_send, mut first_recv) = helper.open(&connection, b"1").await;
    let (mut second, mut second_send, mut second_recv) = helper.open(&connection, b"2").await;
    first_send.reset(9u32.into()).unwrap();
    // The client sees its connection close.
    let ended = within("the close", first.read(&mut [0])).await;
    assert!(!matches!(ended, Ok(1..)), "{ended:?}");
    // Its input was cut short, so it must not look finished.
    let input = read_all(&mut first_recv).await;
    assert!(
        matches!(
            input,
            Err(quinn::ReadToEndError::Read(ReadError::Reset(NO_CODE)))
        ),
        "{input:?}"
    );

    second.write_all(b"still here").await.unwrap();
    second.shutdown().await.unwrap();
    assert_eq!(read_all(&mut second_recv).await.unwrap(), b"still here");
    second_send.write_all(b"yes").await.unwrap();
    second_send.finish().unwrap();
    assert_eq!(read_local(&mut second).await.unwrap(), b"yes");
    helper.stop().await;
}

#[tokio::test]
async fn connections_beyond_the_stream_limit_wait_for_a_free_stream() {
    let (_relay, connection, helper) = ready().await;
    let mut held = Vec::new();
    for _ in 0..MAX_BIDIRECTIONAL_STREAMS {
        held.push(helper.open(&connection, b"held").await);
    }
    let mut waiting = helper.connect().await;
    waiting.write_all(b"waited").await.unwrap();
    waiting.shutdown().await.unwrap();
    for (local, mut send, _recv) in held {
        send.finish().unwrap();
        drop(local);
    }
    let (_send, mut recv) = within("a freed stream", connection.accept_bi())
        .await
        .unwrap();
    assert_eq!(read_all(&mut recv).await.unwrap(), b"waited");
    helper.stop().await;
}

/// A cut leaves the congestion window full, with input waiting behind it, and the helper stops as
/// soon as the path is back. Quinn holds back the close along with the input. It also gives up on the
/// close after a few round trips, before the window would open because of missing ACKs. The relay
/// would then keep the connection for its idle timeout, which is longer than `within` allows.
#[tokio::test(start_paused = true)]
async fn stopping_with_queued_input_still_closes_the_connection() {
    // Before the handshake, whose round trips decide when Quinn gives up.
    let _ticker = ticker();
    let (_relay, connection, helper, proxy) = ready_through(Shape::lossless(10)).await;
    let (mut local, _send, _recv) = helper.open(&connection, b"?").await;
    proxy.cut();
    within(
        "the helper to take the input",
        local.write_all(&bytes(9, INPUT_LIMIT)),
    )
    .await
    .unwrap();
    // The length of the cut is what the test is about: long enough for pacing to fill the window, and
    // well short of the 500 ms without an ACK after which the window opens by itself.
    sleep(Duration::from_millis(100)).await;
    proxy.restore(0);
    helper.stop().await;
    let closed = within("the close", connection.closed()).await;
    assert!(
        matches!(closed, ConnectionError::ApplicationClosed(_)),
        "{closed:?}"
    );
}

// The input buffer.

/// Takes nothing until it is opened.
struct Gate {
    open: bool,
    taken: Vec<u8>,
}

impl AsyncWrite for Gate {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut TaskContext<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if !self.open {
            return Poll::Pending;
        }
        // Part of what is offered, as a stream with little credit does.
        let len = bytes.len().min(7919);
        self.taken.extend(&bytes[..len]);
        Poll::Ready(Ok(len))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn a_blocked_stream_takes_exactly_one_mebibyte_of_input() {
    let input = bytes(6, INPUT_LIMIT + 100_000);
    let (mut reader, mut buffer) = (&input[..], VecDeque::new());
    let mut gate = Gate {
        open: false,
        taken: Vec::new(),
    };
    {
        let mut reading = pin!(read_input(&mut reader, &mut gate, &mut buffer));
        // Far more turns than the chunks in the input. The reader is always ready, so a loop that did
        // not stop at the limit would reach the end.
        for _ in 0..1000 {
            tokio::select! {
                biased;
                end = &mut reading => panic!("the input ended: {end:?}"),
                () = yield_now() => {},
            }
        }
    }
    assert_eq!(buffer.len(), 1024 * 1024);
    assert_eq!(reader.len(), 100_000);

    gate.open = true;
    let end = read_input(&mut reader, &mut gate, &mut buffer).await;
    assert_eq!(end.unwrap(), InputEnd::Finished);
    drain(&mut gate, &mut buffer).await.unwrap();
    assert!(gate.taken == input);
}

#[test]
fn only_a_reset_by_the_client_counts_as_the_end_of_its_input() {
    let of = |kind: ErrorKind| InputEnd::of(Err(kind.into())).map_err(|Broken| "broken");
    assert_eq!(
        of(ErrorKind::ConnectionReset),
        Ok(Some(InputEnd::ClientGone))
    );
    assert_eq!(of(ErrorKind::Other), Err("broken"));
}

/// The relay does not read, and the path is cut. Each client can then write what the relay's credit
/// covers and 1 MiB more. The kernel's socket buffers are far too small to explain the difference.
#[tokio::test(start_paused = true)]
async fn each_connection_buffers_its_own_input_through_a_cut() {
    let (_relay, connection, helper, proxy) = ready_through(Shape::lossless(10)).await;
    let _ticker = ticker();
    let (mut first, _first_send, mut first_recv) = helper.open(&connection, b"1").await;
    let (mut second, _second_send, mut second_recv) = helper.open(&connection, b"2").await;
    proxy.cut();
    let (one, two) = (
        bytes(7, STREAM_WINDOW + INPUT_LIMIT),
        bytes(8, STREAM_WINDOW + INPUT_LIMIT),
    );
    for (local, input) in [(&mut first, &one), (&mut second, &two)] {
        within("the helper to take the input", local.write_all(input))
            .await
            .unwrap();
        local.shutdown().await.unwrap();
    }
    proxy.restore(0);
    let (first, second) = tokio::join!(read_all(&mut first_recv), read_all(&mut second_recv));
    assert!(first.unwrap() == one);
    assert!(second.unwrap() == two);
    helper.stop().await;
}

// Contact.

const MINUTE: Duration = Duration::from_secs(60);

/// A wall clock that follows the test's clock, except where the test makes it jump as a sleep does.
struct Wall {
    start: (SystemTime, Instant),
    slept: Cell<Duration>,
}

impl Wall {
    fn new() -> Self {
        Self {
            start: (SystemTime::now(), Instant::now()),
            slept: Cell::default(),
        }
    }

    fn sleep(&self, time: Duration) {
        self.slept.set(self.slept.get() + time);
    }

    fn now(&self) -> SystemTime {
        self.start.0 + self.start.1.elapsed() + self.slept.get()
    }
}

/// Serves a connection that the test can observe, and cuts the path for `cut` while a stream is
/// open. The wall clock jumps by `slept` as the cut begins. Returns when the client had last
/// received a datagram as the path returned, when that was, and what was reported.
async fn cut_for(rtt_ms: u64, cut: Duration, slept: Duration) -> (Instant, Instant, Statuses) {
    let mut pins = Pins::new();
    let relay = pins.relay();
    let proxy = Proxy::new(relay.local_addr().unwrap(), Shape::lossless(rtt_ms), 0);
    let _ticker = ticker();
    let identity = pins.helper.take().unwrap();
    let (endpoint, closing) = closable_client(LOOPBACK, identity, pins.relay_pin, 500).unwrap();
    let (connection, accepted) = tokio::join!(connect(&endpoint, proxy.address()), accept(&relay));
    let connection = connection.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("tunnel.sock");
    let (reports, mut statuses) = watch::channel(Statuses::new());
    let mut report = |status, _| {
        if !matches!(status, HelperStatus::Stats { .. }) {
            reports.send_modify(|all: &mut Statuses| all.push((Instant::now(), status)));
        }
    };
    let (stop, stopped) = oneshot::channel::<()>();
    let mut forwards = JoinSet::new();
    // When the client last received a datagram. The cut itself can be 500 ms later.
    let last = Cell::new(Instant::now());
    let wall = Wall::new();

    let serving = serve(
        &connection,
        &mut forwards,
        &socket,
        500,
        async { drop(stopped.await) },
        || wall.now(),
        &mut report,
    );
    let test = async {
        within("ready", statuses.wait_for(|all| !all.is_empty()))
            .await
            .unwrap();
        let mut local = UnixStream::connect(&socket).await.unwrap();
        local.write_all(b"before ").await.unwrap();
        let (_send, mut recv) = within("a stream", accepted.accept_bi()).await.unwrap();

        proxy.cut();
        wall.sleep(slept);
        local.write_all(b"during ").await.unwrap();
        // The length of the cut is what the test is about.
        sleep(cut).await;
        let last = last.get();
        let returned = Instant::now();
        proxy.restore(0);
        local.write_all(b"after").await.unwrap();
        local.shutdown().await.unwrap();
        assert_eq!(read_all(&mut recv).await.unwrap(), b"before during after");
        // Not a wait for a condition: a report that must not come would have come by then.
        sleep(2 * silent_ticks(500) * CONTACT_TICK).await;
        stop.send(()).unwrap();
        (last, returned)
    };
    // The clock moves in steps of 1 ms, so this sees every arrival within that time.
    let arrivals = async {
        let mut seen = 0;
        loop {
            let now = connection.stats().udp_rx.datagrams;
            if now != seen {
                seen = now;
                last.set(Instant::now());
            }
            sleep(Duration::from_millis(1)).await;
        }
    };
    let (served, (last, returned)) = tokio::select! {
        ended = async { tokio::join!(serving, test) } => ended,
        () = arrivals => unreachable!(),
    };
    served.unwrap();
    close(&endpoint, &closing, CLOSE_LIMIT).await;
    let all = statuses.borrow().clone();
    (last, returned, all)
}

#[tokio::test(start_paused = true)]
async fn a_five_second_cut_reports_lost_and_then_restored_contact() {
    for rtt in [10, 100] {
        let (last, returned, statuses) = cut_for(rtt, Duration::from_secs(5), Duration::ZERO).await;
        let [(_, HelperStatus::Ready), (lost, HelperStatus::ContactLost), (restored, HelperStatus::ContactRestored)] =
            statuses[..]
        else {
            panic!("{statuses:?} at {rtt} ms");
        };
        let silence = lost - last;
        println!("{rtt} ms: lost {silence:?} after the last datagram");
        assert!(
            (Duration::from_millis(2998)..Duration::from_millis(3500)).contains(&silence),
            "{silence:?} at {rtt} ms"
        );
        assert!(restored > returned, "{rtt} ms");
    }
}

/// Between about 2 and 3 s the result depends on where in the keep-alive cycle a cut starts.
#[tokio::test(start_paused = true)]
async fn a_cut_of_a_second_and_a_half_reports_nothing() {
    for rtt in [10, 100] {
        let (_, _, statuses) = cut_for(rtt, Duration::from_millis(1500), Duration::ZERO).await;
        let [(_, HelperStatus::Ready)] = statuses[..] else {
            panic!("{statuses:?} at {rtt} ms");
        };
    }
}

/// The relay still waits for its client. `cut_for` checks that every byte arrives.
#[tokio::test(start_paused = true)]
async fn a_sleep_of_nine_minutes_with_a_cut_only_loses_contact() {
    let (_, _, statuses) = cut_for(10, Duration::from_secs(5), 9 * MINUTE).await;
    let statuses: Vec<_> = statuses.iter().map(|(_, status)| *status).collect();
    assert_eq!(
        statuses,
        [
            HelperStatus::Ready,
            HelperStatus::ContactLost,
            HelperStatus::ContactRestored
        ]
    );
}

/// The relay has given up by then, but a path that carries datagrams shows that it has not.
#[tokio::test(start_paused = true)]
async fn a_sleep_of_eleven_minutes_ends_the_helper_only_if_the_relay_is_silent() {
    let mut pins = Pins::new();
    let relay = pins.relay();
    let proxy = Proxy::new(relay.local_addr().unwrap(), Shape::lossless(10), 0);
    let _ticker = ticker();
    let identity = pins.helper.take().unwrap();
    let (endpoint, closing) = closable_client(LOOPBACK, identity, pins.relay_pin, 500).unwrap();
    let (connection, _accepted) = tokio::join!(connect(&endpoint, proxy.address()), accept(&relay));
    let connection = connection.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("tunnel.sock");
    let wall = Wall::new();
    let statuses = std::cell::RefCell::new(Vec::new());
    let mut report = |status, observed| {
        // The paused clock advances only between polls. The check and
        // its report must share the simulated wall clock, including sleep.
        assert_eq!(observed, wall.now());
        if !matches!(status, HelperStatus::Stats { .. }) {
            statuses.borrow_mut().push(status);
        }
    };
    let mut forwards = JoinSet::new();

    let mut serving = pin!(serve(
        &connection,
        &mut forwards,
        &socket,
        500,
        pending(),
        || wall.now(),
        &mut report,
    ));
    // Not a wait for a condition: the end that must not come would have come by then.
    let live = 2 * silent_ticks(500) * CONTACT_TICK;
    assert!(timeout(live, &mut serving).await.is_err());
    wall.sleep(11 * MINUTE);
    let ended = timeout(live, &mut serving).await;
    assert!(ended.is_err(), "{ended:?}");

    proxy.cut();
    wall.sleep(11 * MINUTE);
    let start = Instant::now();
    let error = format!("{:#}", within("the end", serving).await.unwrap_err());
    let took = start.elapsed();
    assert_eq!(error, "Lost the connection: timed out");
    // The last datagram may have come one keep-alive before the cut.
    assert!(
        (Duration::from_millis(2500)..Duration::from_millis(3500)).contains(&took),
        "{took:?}"
    );
    assert_eq!(
        *statuses.borrow(),
        [
            HelperStatus::Ready,
            HelperStatus::CheckingContact,
            HelperStatus::ContactRestored,
            HelperStatus::CheckingContact,
        ]
    );
    assert!(!socket.exists());
    close(&endpoint, &closing, CLOSE_LIMIT).await;
}

/// Checks at the times a test gives.
struct Checks {
    contact: Contact,
    wall: SystemTime,
    received: u64,
}

impl Checks {
    /// A path on which datagrams arrive.
    fn new() -> Self {
        let wall = SystemTime::UNIX_EPOCH + 1000 * MINUTE;
        let mut checks = Self {
            contact: Contact::new(wall, 0, 500),
            wall,
            received: 0,
        };
        checks.live(8);
        checks
    }

    /// One check, a tick after the last one, that counts `arrived` new datagrams.
    fn check(&mut self, arrived: u64) -> Checked {
        self.wall += CONTACT_TICK;
        self.received += arrived;
        self.contact.check(self.wall, self.received)
    }

    fn live(&mut self, checks: u32) {
        for _ in 0..checks {
            assert_eq!(self.check(1), Checked::Unchanged);
        }
    }

    fn silent(&mut self, checks: u32) {
        for _ in 0..checks {
            assert_eq!(self.check(0), Checked::Unchanged);
        }
    }
}

const LOST: Checked = Checked::Report(HelperStatus::ContactLost);
const RESTORED: Checked = Checked::Report(HelperStatus::ContactRestored);
const CHECKING: Checked = Checked::Report(HelperStatus::CheckingContact);

#[test]
fn keep_alive_checks_contact_until_a_long_sleep_times_out() {
    for ms in [500, 5000, 30000] {
        let mut checks = Checks::new();
        checks.contact = Contact::new(checks.wall, checks.received, ms);
        checks.wall += IDLE_TIMEOUT - contact_lost_after(ms);
        assert_eq!(checks.check(0), CHECKING);
        checks.silent(silent_ticks(ms) - 2);
        assert_eq!(checks.check(0), Checked::RelayGone);
    }
}

#[test]
fn keep_alive_contact_reports_wait_for_the_interval_and_allow_for_an_ack() {
    for (ms, delay) in [(500, 3000), (501, 3250), (5000, 7500), (30000, 32500)] {
        assert_eq!(contact_lost_after(ms), Duration::from_millis(delay));
        let mut checks = Checks::new();
        checks.contact = Contact::new(checks.wall, checks.received, ms);
        for _ in 0..3 {
            checks.silent(u32::from(ms).div_ceil(250));
            checks.live(1);
        }
        checks.silent(silent_ticks(ms) - 1);
        assert_eq!(checks.check(0), LOST);
        checks.silent(10);
        assert_eq!(checks.check(1), RESTORED);
    }
}

/// A datagram that arrived just before the sleep says nothing about the time after it. The first
/// check after waking can run before the task that reads the socket.
#[test]
fn a_datagram_from_before_a_sleep_does_not_hide_it() {
    for (minutes, expected) in [(9, LOST), (11, Checked::RelayGone)] {
        for late in [0, 1] {
            let mut checks = Checks::new();
            checks.wall += minutes * MINUTE;
            let first = if minutes == 11 {
                CHECKING
            } else {
                Checked::Unchanged
            };
            assert_eq!(checks.check(u64::from(late == 0)), first);
            checks.live(late);
            checks.silent(silent_ticks(500) - 1);
            assert_eq!(checks.check(0), expected, "{minutes} min, {late} late");
        }
    }
}

#[test]
fn a_sleep_that_the_relay_survived_leaves_no_trace() {
    let mut checks = Checks::new();
    checks.wall += 11 * MINUTE;
    assert_eq!(checks.check(1), CHECKING);
    checks.live(1);
    assert_eq!(checks.check(1), RESTORED);
    checks.silent(silent_ticks(500) - 1);
    assert_eq!(checks.check(0), LOST);
    checks.silent(100);
    assert_eq!(checks.check(1), RESTORED);
}

#[test]
fn sleeps_without_a_datagram_between_them_add_up() {
    let mut checks = Checks::new();
    checks.wall += 6 * MINUTE;
    checks.silent(silent_ticks(500) - 1);
    assert_eq!(checks.check(0), LOST);
    checks.silent(4);
    checks.wall += 6 * MINUTE;
    assert_eq!(checks.check(0), Checked::RelayGone);
}

#[test]
fn a_clock_that_is_set_back_ends_nothing() {
    let mut checks = Checks::new();
    checks.wall -= 60 * MINUTE;
    checks.silent(silent_ticks(500) - 1);
    assert_eq!(checks.check(0), LOST);
    checks.silent(100);
    assert_eq!(checks.check(1), RESTORED);
}
