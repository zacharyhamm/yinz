use super::*;
use crate::{
    bridge::tests::{input, read_after_the_client_left, INPUT_LEN},
    client,
    endpoint::tests::{within, LOOPBACK},
    listen,
    proxy::{ticker, Proxy, Shape},
    Fingerprint, Identity, SERVER_NAME,
};
use quinn::{ReadError, TransportErrorCode};
use std::net::SocketAddr;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch, Notify},
    task::JoinHandle,
    time::{sleep, Instant},
};

const DONE: VarInt = VarInt::from_u32(0);
const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// Quinn's default, which the endpoints keep.
const STREAM_WINDOW: usize = 1_250_000;

type Connect = Box<dyn Fn() -> io::Result<UnixStream> + Send + Sync>;

/// A relay whose sessions are the other ends of socket pairs.
struct Relay {
    address: SocketAddr,
    pin: Fingerprint,
    client_id: Identity,
    /// The session side of each connection the relay makes.
    sessions: mpsc::UnboundedReceiver<UnixStream>,
    stop: Arc<Notify>,
    task: JoinHandle<Exit>,
}

impl Relay {
    fn start() -> Self {
        Self::with_connect(|connect| connect)
    }

    fn with_connect(wrap: impl FnOnce(Connect) -> Connect) -> Self {
        let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let pin = server_id.fingerprint();
        let socket = bind(Some(LOOPBACK.ip()), 0..=0).unwrap();
        let address = socket.local_addr().unwrap();
        let listener = listen(socket, server_id, client_id.fingerprint(), 500).unwrap();
        let (connected, sessions) = mpsc::unbounded_channel();
        let connect = wrap(Box::new(move || {
            let (session, socket) = UnixStream::pair()?;
            connected.send(session).map_err(io::Error::other)?;
            Ok(socket)
        }));
        let stop = Arc::new(Notify::new());
        let stopped = stop.clone();
        Self {
            address,
            pin,
            client_id,
            sessions,
            stop,
            task: tokio::spawn(serve(
                listener,
                connect,
                async move { stopped.notified().await },
            )),
        }
    }

    /// An endpoint with the certificate that the relay expects.
    fn client(&self) -> Endpoint {
        let identity = Identity {
            certificate: self.client_id.certificate.clone(),
            key: self.client_id.key.clone_key(),
        };
        client(LOOPBACK, identity, self.pin).unwrap()
    }

    async fn connect(&self) -> (Endpoint, Connection) {
        let client = self.client();
        let connection = self.connect_from(&client).await.unwrap();
        (client, connection)
    }

    async fn connect_from(&self, client: &Endpoint) -> Result<Connection, ConnectionError> {
        within(
            "the handshake",
            client.connect(self.address, SERVER_NAME).unwrap(),
        )
        .await
    }

    /// The session's end of the connection made for the next stream.
    async fn session(&mut self) -> tokio::net::UnixStream {
        let session = self.blocking_session().await;
        session.set_nonblocking(true).unwrap();
        tokio::net::UnixStream::from_std(session).unwrap()
    }

    async fn blocking_session(&mut self) -> UnixStream {
        within("a session connection", self.sessions.recv())
            .await
            .unwrap()
    }

    /// Opens a stream and returns both of its ends.
    async fn open(
        &mut self,
        connection: &Connection,
    ) -> (SendStream, RecvStream, tokio::net::UnixStream) {
        let (mut send, recv) = connection.open_bi().await.unwrap();
        // The relay learns of the stream from its first byte.
        send.write_all(b"!").await.unwrap();
        let mut session = self.session().await;
        assert_eq!(
            within("the first byte", session.read_u8()).await.unwrap(),
            b'!'
        );
        (send, recv, session)
    }

    /// Waits for the relay to end, and checks that its port is then released. Returns when it ended.
    async fn ended(self) -> (Exit, Instant) {
        let exit = self.task.await.unwrap();
        let ended = Instant::now();
        // Quinn's own task holds the socket for a few round trips after a connection has closed.
        within("the port to be released", async {
            while UdpSocket::bind(self.address).is_err() {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        (exit, ended)
    }
}

/// Sends `payload` each way over a stream that stays open.
async fn exchange(
    (send, recv, session): &mut (SendStream, RecvStream, tokio::net::UnixStream),
    payload: &[u8],
) {
    let mut arrived = vec![0; payload.len()];
    let mut returned = vec![0; payload.len()];
    within("an exchange", async {
        let (sent, received) =
            tokio::join!(send.write_all(payload), session.read_exact(&mut arrived));
        sent.unwrap();
        received.unwrap();
        let (sent, received) =
            tokio::join!(session.write_all(&arrived), recv.read_exact(&mut returned));
        sent.unwrap();
        received.unwrap();
    })
    .await;
    assert!(arrived == payload && returned == payload);
}

async fn assert_session_ended(session: &mut tokio::net::UnixStream) {
    let mut rest = Vec::new();
    within("the end of the input", session.read_to_end(&mut rest))
        .await
        .unwrap();
    assert!(rest.is_empty(), "{rest:?}");
}

/// Finishes the stream, and waits until the relay has everything that was sent on it.
async fn acknowledged(send: &mut SendStream) {
    send.finish().unwrap();
    let stopped = within("the acknowledgement", send.stopped()).await;
    assert_eq!(stopped.unwrap(), None);
}

/// A peer whose datagrams reach the relay and which never hears the answers.
struct SilentPeer {
    _client: Endpoint,
    _tasks: JoinSet<()>,
}

impl SilentPeer {
    /// Returns once the relay has answered its first packets, so its handshake is under way.
    async fn start(relay: &Relay) -> Self {
        let front = tokio::net::UdpSocket::bind(LOOPBACK).await.unwrap();
        let upstream = tokio::net::UdpSocket::bind(LOOPBACK).await.unwrap();
        upstream.connect(relay.address).await.unwrap();
        let client = relay.client();
        let connecting = client
            .connect(front.local_addr().unwrap(), SERVER_NAME)
            .unwrap();
        let (answered, mut answer) = watch::channel(false);
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let _ = connecting.await;
        });
        tasks.spawn(async move {
            let (mut datagram, mut reply) = ([0; 2048], [0; 2048]);
            loop {
                tokio::select! {
                    len = front.recv(&mut datagram) => {
                        // The relay may have closed its port.
                        let _ = upstream.send(&datagram[..len.unwrap()]).await;
                    },
                    Ok(_) = upstream.recv(&mut reply) => {
                        answered.send_replace(true);
                    },
                }
            }
        });
        within("the relay's answer", answer.wait_for(|answered| *answered))
            .await
            .unwrap();
        Self {
            _client: client,
            _tasks: tasks,
        }
    }
}

/// Connects with a certificate that the relay does not expect, and waits to be rejected.
async fn wrong_certificate(relay: &Relay) -> ConnectionError {
    let client = client(LOOPBACK, Identity::generate().unwrap(), relay.pin).unwrap();
    match relay.connect_from(&client).await {
        // TLS 1.3 lets the client finish before the relay has seen its certificate.
        Ok(connection) => within("the rejection", connection.closed()).await,
        Err(error) => error,
    }
}

fn assert_refused(error: ConnectionError) {
    let ConnectionError::ConnectionClosed(close) = error else {
        panic!("expected a refusal, got {error:?}");
    };
    assert_eq!(
        close.error_code,
        TransportErrorCode::CONNECTION_REFUSED,
        "{close}"
    );
}

#[tokio::test]
async fn each_stream_has_its_own_session_connection() {
    let mut relay = Relay::start();
    let (_client, connection) = relay.connect().await;
    // Open all of them before any carries more data, so they are concurrent.
    let mut streams = Vec::new();
    for _ in 0..4 {
        streams.push(relay.open(&connection).await);
    }
    for (seed, stream) in streams.iter_mut().enumerate() {
        let payload: Vec<u8> = input(70_000).iter().map(|b| b ^ seed as u8).collect();
        exchange(stream, &payload).await;
    }

    // Half-close passes each way, and ends only its own stream.
    let (mut send, mut recv, mut session) = streams.remove(0);
    send.finish().unwrap();
    assert_session_ended(&mut session).await;
    session.write_all(b"reply").await.unwrap();
    drop(session);
    let reply = within("the reply", recv.read_to_end(100)).await;
    assert_eq!(reply.unwrap(), b"reply");
    for stream in &mut streams {
        exchange(stream, b"still here").await;
    }
}

#[tokio::test]
async fn a_stalled_stream_buffers_a_bounded_amount_and_does_not_stop_another() {
    /// The window, the bridge's buffer, and generous room for the socket's buffers.
    const BOUND: usize = STREAM_WINDOW + 1_000_000;
    let mut relay = Relay::start();
    let (_client, connection) = relay.connect().await;
    let (mut send, _recv, _session) = relay.open(&connection).await;
    let mut other = relay.open(&connection).await;

    let (written, progress) = watch::channel(0);
    let writer = tokio::spawn(async move {
        let chunk = [0; 10_000];
        while *written.borrow() < 4 * BOUND {
            send.write_all(&chunk).await.unwrap();
            written.send_modify(|written| *written += chunk.len());
        }
    });
    within(
        "the window to fill",
        progress
            .clone()
            .wait_for(|written| *written >= STREAM_WINDOW - 10_000),
    )
    .await
    .unwrap();
    // The writer has stalled once a whole exchange passes without progress.
    within("the writer to stall", async {
        loop {
            let before = *progress.borrow();
            exchange(&mut other, &input(500_000)).await;
            if *progress.borrow() == before {
                break;
            }
        }
    })
    .await;
    assert!(!writer.is_finished(), "nothing held the writer back");
    assert!(*progress.borrow() <= BOUND, "{}", *progress.borrow());
    writer.abort();
}

#[tokio::test]
async fn a_failed_session_connection_ends_only_its_stream() {
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut relay = Relay::with_connect(|connect| {
        let fail = fail.clone();
        Box::new(move || {
            if fail.load(std::sync::atomic::Ordering::SeqCst) {
                Err(ErrorKind::ConnectionRefused.into())
            } else {
                connect()
            }
        })
    });
    let (_client, connection) = relay.connect().await;
    let mut first = relay.open(&connection).await;

    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    send.write_all(b"!").await.unwrap();
    let read = within("the reset", recv.read(&mut [0])).await;
    assert_eq!(read, Err(ReadError::Reset(SESSION_UNAVAILABLE)));
    let stopped = within("the stop", send.stopped()).await;
    assert_eq!(stopped.unwrap(), Some(SESSION_UNAVAILABLE));

    exchange(&mut first, b"still here").await;
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut third = relay.open(&connection).await;
    exchange(&mut third, b"back again").await;
}

#[tokio::test]
async fn unauthenticated_peers_do_not_keep_the_right_client_out() {
    let mut relay = Relay::start();
    let _silent = SilentPeer::start(&relay).await;
    let rejection = wrong_certificate(&relay).await;
    assert!(
        matches!(&rejection, ConnectionError::ConnectionClosed(close)
            if close.error_code != TransportErrorCode::CONNECTION_REFUSED),
        "{rejection:?}"
    );
    let (_client, connection) = relay.connect().await;
    let mut stream = relay.open(&connection).await;
    exchange(&mut stream, b"hello").await;
}

#[tokio::test]
async fn a_second_client_is_refused_and_the_first_is_undisturbed() {
    let mut relay = Relay::start();
    let (_client, connection) = relay.connect().await;
    let mut stream = relay.open(&connection).await;

    let second = relay.client();
    assert_refused(relay.connect_from(&second).await.unwrap_err());
    assert_refused(wrong_certificate(&relay).await);

    exchange(&mut stream, b"still here").await;
    let mut another = relay.open(&connection).await;
    exchange(&mut another, b"and a new one").await;
}

#[test]
fn bind_skips_a_busy_port_and_reports_an_exhausted_range() {
    // Retried with another port if the one after it does not exist or is in use as well.
    let (busy, next) = (0..100)
        .find_map(|_| {
            let busy = UdpSocket::bind(LOOPBACK).unwrap();
            let port = busy.local_addr().unwrap().port();
            let last = port.checked_add(1)?;
            let next = bind(Some(LOOPBACK.ip()), port..=last).ok()?;
            Some((busy, next))
        })
        .expect("no two adjacent ports");
    let port = busy.local_addr().unwrap().port();
    assert_eq!(
        next.local_addr().unwrap(),
        SocketAddr::new(LOOPBACK.ip(), port + 1)
    );

    let error = bind(Some(LOOPBACK.ip()), port..=port)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(&format!("{port}..={port} on 127.0.0.1 is in use")),
        "{error}"
    );
}

#[test]
fn bind_falls_back_to_the_wildcard_address() {
    // Reserved for documentation, so no host has them.
    let missing = Some("192.0.2.1".parse().unwrap());
    let bound = bind(missing, 0..=0).unwrap().local_addr().unwrap();
    assert_eq!(bound.ip(), IpAddr::V4(Ipv4Addr::UNSPECIFIED));

    let has_ipv6 = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).is_ok();
    let any = bind(None, 0..=0).unwrap().local_addr().unwrap();
    assert!(any.ip().is_unspecified());
    assert_eq!(any.is_ipv6(), has_ipv6);
    if has_ipv6 {
        let missing = Some("2001:db8::1".parse().unwrap());
        let bound = bind(missing, 0..=0).unwrap().local_addr().unwrap();
        assert_eq!(bound.ip(), IpAddr::V6(Ipv6Addr::UNSPECIFIED));
    }
}

/// The client was told that all of its input had arrived, so a session that is merely slow must get
/// it. The session reads only after its own write has ended, so the relay has seen the close by
/// then.
#[tokio::test]
async fn acknowledged_input_reaches_a_session_that_is_behind_when_the_client_closes() {
    let mut relay = Relay::start();
    let (_client, connection) = relay.connect().await;
    let sent = input(INPUT_LEN);
    let (mut send, _recv) = connection.open_bi().await.unwrap();
    within("the input", send.write_all(&sent)).await.unwrap();
    let session = relay.blocking_session().await;
    let session = tokio::task::spawn_blocking(move || read_after_the_client_left(session));
    acknowledged(&mut send).await;

    let (mut last, _recv) = connection.open_bi().await.unwrap();
    last.write_all(b"last command").await.unwrap();
    acknowledged(&mut last).await;
    connection.close(DONE, b"");

    let received = within("the session", session).await.unwrap();
    assert!(received == sent, "received {} bytes", received.len());
    let mut command = Vec::new();
    let mut session = relay.session().await;
    within("the last command", session.read_to_end(&mut command))
        .await
        .unwrap();
    assert_eq!(command, b"last command");
    let (exit, _) = within("the relay", relay.ended()).await;
    assert!(matches!(
        exit,
        Exit::ConnectionEnded(ConnectionError::ApplicationClosed(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_session_that_never_reads_delays_the_exit_by_the_drain_limit() {
    let mut relay = Relay::start();
    let (_client, connection) = relay.connect().await;
    let (mut send, _recv) = connection.open_bi().await.unwrap();
    send.write_all(&input(INPUT_LEN)).await.unwrap();
    acknowledged(&mut send).await;
    let mut session = relay.session().await;
    let closed = Instant::now();
    connection.close(DONE, b"");
    let (_, ended) = relay.ended().await;
    let elapsed = ended - closed;
    assert!(
        (DRAIN_LIMIT..DRAIN_LIMIT + 2 * CLOSE_LIMIT).contains(&elapsed),
        "{elapsed:?}"
    );
    // The connection is closed, with only what had fitted into it.
    let mut received = Vec::new();
    within("the end of the input", session.read_to_end(&mut received))
        .await
        .unwrap();
    assert!(received.len() < INPUT_LEN, "{}", received.len());
}

#[tokio::test]
async fn the_relay_exits_when_the_client_closes_the_connection() {
    let mut relay = Relay::start();
    let (_client, connection) = relay.connect().await;
    let (_send, _recv, mut idle) = relay.open(&connection).await;
    connection.close(DONE, b"");
    let (exit, _) = within("the relay", relay.ended()).await;
    assert!(
        matches!(
            exit,
            Exit::ConnectionEnded(ConnectionError::ApplicationClosed(_))
        ),
        "{exit:?}"
    );
    assert_session_ended(&mut idle).await;
}

/// The client's view of a relay that was told to stop.
async fn assert_closed_by_the_stop(connection: &Connection) {
    let closed = within("the close", connection.closed()).await;
    assert!(
        matches!(&closed, ConnectionError::ApplicationClosed(close)
            if close.reason == b"the relay was stopped"[..]),
        "{closed:?}"
    );
}

/// The session reads only after its own write has ended, so the relay has closed by then.
#[tokio::test]
async fn a_stopped_relay_closes_the_connection_and_still_delivers_the_input_it_has() {
    let mut relay = Relay::start();
    let (_client, connection) = relay.connect().await;
    let (_send, _recv, mut idle) = relay.open(&connection).await;
    let sent = input(INPUT_LEN);
    let (mut send, _recv) = connection.open_bi().await.unwrap();
    within("the input", send.write_all(&sent)).await.unwrap();
    let session = relay.blocking_session().await;
    let session = tokio::task::spawn_blocking(move || read_after_the_client_left(session));
    acknowledged(&mut send).await;

    relay.stop.notify_one();
    assert_closed_by_the_stop(&connection).await;
    let received = within("the session", session).await.unwrap();
    assert!(received == sent, "received {} bytes", received.len());
    assert_session_ended(&mut idle).await;
    let (exit, _) = within("the relay", relay.ended()).await;
    assert!(matches!(exit, Exit::Stopped), "{exit:?}");
}

#[tokio::test(start_paused = true)]
async fn a_relay_stops_while_it_waits_for_a_client() {
    let relay = Relay::start();
    let _silent = SilentPeer::start(&relay).await;
    let stopped = Instant::now();
    relay.stop.notify_one();
    let (exit, ended) = relay.ended().await;
    assert!(matches!(exit, Exit::Stopped), "{exit:?}");
    let elapsed = ended - stopped;
    assert!(elapsed < 2 * CLOSE_LIMIT, "{elapsed:?}");
}

/// The mirror of the helper's `stopping_with_queued_input_still_closes_the_connection`, which
/// explains the cut: it leaves the congestion window full, with output waiting behind it.
#[tokio::test(start_paused = true)]
async fn stopping_with_queued_output_still_closes_the_connection() {
    // Before the handshake, whose round trips decide when Quinn gives up.
    let _ticker = ticker();
    let mut relay = Relay::start();
    let proxy = Proxy::new(relay.address, Shape::lossless(10), 0);
    let client = relay.client();
    let connection = within(
        "the handshake",
        client.connect(proxy.address(), SERVER_NAME).unwrap(),
    )
    .await
    .unwrap();
    let (_send, _recv, mut session) = relay.open(&connection).await;
    proxy.cut();
    within(
        "the relay to take the output",
        session.write_all(&input(1024 * 1024)),
    )
    .await
    .unwrap();
    // Long enough for pacing to fill the window, and well short of the 500 ms without an ACK after
    // which the window opens by itself.
    sleep(Duration::from_millis(100)).await;
    proxy.restore(0);
    relay.stop.notify_one();
    assert_closed_by_the_stop(&connection).await;
    let (exit, _) = relay.ended().await;
    assert!(matches!(exit, Exit::Stopped), "{exit:?}");
}

#[tokio::test(start_paused = true)]
async fn the_relay_exits_when_no_client_connects() {
    let start = Instant::now();
    let (exit, ended) = Relay::start().ended().await;
    assert!(matches!(exit, Exit::NoClient), "{exit:?}");
    let elapsed = ended - start;
    assert!(
        (CLIENT_LIMIT..CLIENT_LIMIT + 2 * CLOSE_LIMIT).contains(&elapsed),
        "{elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn unauthenticated_peers_do_not_extend_the_wait_for_a_client() {
    let start = Instant::now();
    let mut relay = Relay::start();
    let _silent = SilentPeer::start(&relay).await;
    wrong_certificate(&relay).await;
    assert!(relay.sessions.try_recv().is_err());
    let (exit, ended) = relay.ended().await;
    assert!(matches!(exit, Exit::NoClient), "{exit:?}");
    let elapsed = ended - start;
    assert!(
        (CLIENT_LIMIT..CLIENT_LIMIT + 2 * CLOSE_LIMIT).contains(&elapsed),
        "{elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_relay_exits_after_ten_minutes_without_contact() {
    let mut relay = Relay::start();
    let proxy = Proxy::new(relay.address, Shape::lossless(10), 0);
    let client = relay.client();
    let connection = within(
        "the handshake",
        client.connect(proxy.address(), SERVER_NAME).unwrap(),
    )
    .await
    .unwrap();
    let mut stream = relay.open(&connection).await;
    exchange(&mut stream, b"hello").await;

    proxy.cut();
    let cut = Instant::now();
    let (exit, ended) = relay.ended().await;
    assert!(
        matches!(exit, Exit::ConnectionEnded(ConnectionError::TimedOut)),
        "{exit:?}"
    );
    // The timer starts at the last packet from the client or the first one sent after it, and each
    // side sends one at least every 500 ms.
    let (elapsed, slack) = (ended - cut, Duration::from_secs(2));
    assert!(
        (IDLE_TIMEOUT - slack..IDLE_TIMEOUT + slack).contains(&elapsed),
        "{elapsed:?}"
    );
    assert_session_ended(&mut stream.2).await;
}
