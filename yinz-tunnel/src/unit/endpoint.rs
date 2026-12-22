use super::*;
use quinn::{Connection, ConnectionError, TransportErrorCode, VarInt};
use rustls::{
    client::{ClientSessionMemoryCache, ResolvesClientCert},
    pki_types::{CertificateDer, PrivateKeyDer},
    server::ServerSessionMemoryCache,
    sign::{CertifiedKey, SingleCertAndKey},
    AlertDescription, SignatureScheme,
};
use std::{
    future::{poll_fn, Future},
    net::{IpAddr, Ipv4Addr},
    pin::{pin, Pin},
    sync::atomic::{AtomicUsize, Ordering},
    task::Poll,
    time::Duration,
};

pub(crate) const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
const PAYLOAD_LEN: usize = 70_000;

/// Fails the test if `future` hangs. No test depends on how long anything takes.
pub(crate) async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Polls `future` exactly once.
async fn is_pending<F: Future>(mut future: Pin<&mut F>) -> bool {
    poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx).is_pending())).await
}

/// Both sides of one connection attempt, driven together.
pub(crate) async fn connect(
    server: &Endpoint,
    client: &Endpoint,
) -> (
    Result<Connection, ConnectionError>,
    Result<Connection, ConnectionError>,
) {
    let connecting = client
        .connect(server.local_addr().unwrap(), SERVER_NAME)
        .unwrap();
    within("the handshake", async {
        tokio::join!(async { server.accept().await.unwrap().await }, connecting)
    })
    .await
}

/// Echoes every bidirectional stream until the connection closes.
fn spawn_echo(connection: Connection) {
    tokio::spawn(async move {
        while let Ok((mut send, mut recv)) = connection.accept_bi().await {
            tokio::spawn(async move {
                let bytes = recv.read_to_end(PAYLOAD_LEN).await.unwrap();
                send.write_all(&bytes).await.unwrap();
                send.finish().unwrap();
            });
        }
    });
}

async fn echo(mut send: quinn::SendStream, mut recv: quinn::RecvStream, payload: &[u8]) -> Vec<u8> {
    within("an echo", async {
        send.write_all(payload).await.unwrap();
        send.finish().unwrap();
        recv.read_to_end(PAYLOAD_LEN).await.unwrap()
    })
    .await
}

/// This side rejected the peer and sent `alert`.
fn assert_rejected(error: ConnectionError, alert: AlertDescription) {
    let ConnectionError::TransportError(error) = error else {
        panic!("expected a local TLS failure, got {error:?}");
    };
    assert_eq!(
        error.code,
        TransportErrorCode::crypto(alert.into()),
        "{error}"
    );
}

/// The peer rejected this side with `alert`.
fn assert_rejected_by_peer(error: ConnectionError, alert: AlertDescription) {
    let ConnectionError::ConnectionClosed(close) = error else {
        panic!("expected the peer to close the connection, got {error:?}");
    };
    assert_eq!(
        close.error_code,
        TransportErrorCode::crypto(alert.into()),
        "{close}"
    );
}

/// The client checks the server first, so neither side gets a connection.
async fn assert_server_refused(server: &Endpoint, client: &Endpoint, alert: AlertDescription) {
    let (accepted, connected) = connect(server, client).await;
    assert_rejected_by_peer(accepted.unwrap_err(), alert);
    assert_rejected(connected.unwrap_err(), alert);
}

/// The server never gets a connection. The client finishes its handshake before the server has
/// seen its certificate, so it learns of the rejection from the close.
async fn assert_client_refused(server: &Endpoint, client: &Endpoint, alert: AlertDescription) {
    let (accepted, connected) = connect(server, client).await;
    assert_rejected(accepted.unwrap_err(), alert);
    let closed = within("the rejection", connected.unwrap().closed()).await;
    assert_rejected_by_peer(closed, alert);
}

/// Presents `chain` signed for by `key`, which rustls would refuse to load if they differ.
fn presenting(chain: Vec<CertificateDer<'static>>, key: &PrivateKeyDer<'_>) -> SingleCertAndKey {
    let key = aws_lc_rs::sign::any_supported_type(key).unwrap();
    CertifiedKey::new(chain, key).into()
}

#[tokio::test]
async fn matching_pins_exchange_bytes_over_concurrent_streams() {
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
    let server = server(LOOPBACK, server_id, client_pin).unwrap();
    let client = client(LOOPBACK, client_id, server_pin).unwrap();
    let (accepted, connected) = connect(&server, &client).await;
    spawn_echo(accepted.unwrap());
    let connection = connected.unwrap();

    // Open all of them before any carries data, so they are concurrent.
    let mut streams = Vec::new();
    for seed in 0..4u8 {
        let (send, recv) = within("a stream", connection.open_bi()).await.unwrap();
        let payload: Vec<u8> = (0..PAYLOAD_LEN).map(|i| (i % 251) as u8 ^ seed).collect();
        streams.push(tokio::spawn(async move {
            let echoed = echo(send, recv, &payload).await;
            assert!(echoed == payload, "stream {seed} returned other bytes");
        }));
    }
    for stream in streams {
        stream.await.unwrap();
    }
}

#[tokio::test]
async fn wrong_server_certificate_fails_the_handshake() {
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let other = Identity::generate().unwrap().fingerprint();
    let server = server(LOOPBACK, server_id, client_id.fingerprint()).unwrap();
    let client = client(LOOPBACK, client_id, other).unwrap();
    assert_server_refused(&server, &client, AlertDescription::AccessDenied).await;
}

#[tokio::test]
async fn wrong_client_certificate_fails_the_handshake() {
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let server_pin = server_id.fingerprint();
    let other = Identity::generate().unwrap().fingerprint();
    let server = server(LOOPBACK, server_id, other).unwrap();
    let client = client(LOOPBACK, client_id, server_pin).unwrap();
    assert_client_refused(&server, &client, AlertDescription::AccessDenied).await;
}

#[tokio::test]
async fn missing_client_certificate_fails_the_handshake() {
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let provider = provider();
    let verifier = PinnedPeer::new(server_id.fingerprint(), &provider);
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let server = server(LOOPBACK, server_id, client_id.fingerprint()).unwrap();
    let client = client_endpoint(LOOPBACK, tls).unwrap();
    assert_client_refused(&server, &client, AlertDescription::CertificateRequired).await;
}

#[tokio::test]
async fn pinned_server_certificate_with_another_key_fails_the_handshake() {
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
    let other = Identity::generate().unwrap();
    let forged = presenting(vec![server_id.certificate.clone()], &other.key);
    let mut tls = server_tls(server_id, client_pin).unwrap();
    tls.cert_resolver = Arc::new(forged);
    let server = server_endpoint(bind_server(LOOPBACK).unwrap(), tls).unwrap();
    let client = client(LOOPBACK, client_id, server_pin).unwrap();
    assert_server_refused(&server, &client, AlertDescription::DecryptError).await;
}

#[tokio::test]
async fn pinned_client_certificate_with_another_key_fails_the_handshake() {
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
    let other = Identity::generate().unwrap();
    let forged = presenting(vec![client_id.certificate.clone()], &other.key);
    let mut tls = client_tls(client_id, server_pin).unwrap();
    tls.client_auth_cert_resolver = Arc::new(forged);
    let server = server(LOOPBACK, server_id, client_pin).unwrap();
    let client = client_endpoint(LOOPBACK, tls).unwrap();
    assert_client_refused(&server, &client, AlertDescription::DecryptError).await;
}

#[tokio::test]
async fn pinned_certificate_with_an_intermediate_fails_the_handshake() {
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
    let other = Identity::generate().unwrap();
    let chain = vec![server_id.certificate.clone(), other.certificate];
    let presented = presenting(chain, &server_id.key);
    let mut tls = server_tls(server_id, client_pin).unwrap();
    tls.cert_resolver = Arc::new(presented);
    let server = server_endpoint(bind_server(LOOPBACK).unwrap(), tls).unwrap();
    let client = client(LOOPBACK, client_id, server_pin).unwrap();
    assert_server_refused(&server, &client, AlertDescription::AccessDenied).await;
}

#[tokio::test]
async fn concurrent_streams_are_limited() {
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
    let server = server(LOOPBACK, server_id, client_pin).unwrap();
    let client = client(LOOPBACK, client_id, server_pin).unwrap();
    let (accepted, connected) = connect(&server, &client).await;
    spawn_echo(accepted.unwrap());
    let connection = connected.unwrap();

    let mut held = Vec::new();
    for _ in 0..MAX_BIDIRECTIONAL_STREAMS {
        held.push(within("a stream", connection.open_bi()).await.unwrap());
    }
    let mut extra = pin!(connection.open_bi());
    assert!(is_pending(extra.as_mut()).await);
    assert!(is_pending(pin!(connection.open_uni())).await);

    // Finish all of them: Quinn announces no new credit until several slots are free. A slot is
    // free only when both directions are done, so read each echo to its end.
    for (send, recv) in held {
        assert_eq!(echo(send, recv, b"held").await, b"held");
    }
    let (send, recv) = within("a freed stream", extra).await.unwrap();
    assert_eq!(echo(send, recv, b"extra").await, b"extra");
}

/// Follows the advice on `client` and `server`: the caller limits the handshake, because the crate
/// only ends it after 10 minutes. The client's address accepts datagrams and never answers. The
/// server hears only the first datagrams of an attempt.
#[tokio::test(start_paused = true)]
async fn a_callers_time_limit_ends_an_unanswered_handshake() {
    const CALLER_LIMIT: Duration = Duration::from_secs(10);
    let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
    let server = server(LOOPBACK, server_id, client_pin).unwrap();
    let client = client(LOOPBACK, client_id, server_pin).unwrap();
    let silent = tokio::net::UdpSocket::bind(LOOPBACK).await.unwrap();
    let start = tokio::time::Instant::now();

    let connecting = client
        .connect(silent.local_addr().unwrap(), SERVER_NAME)
        .unwrap();
    let attempt = tokio::time::timeout(CALLER_LIMIT, connecting);
    let accept = async {
        // Pass on what the client sends until the server sees an attempt, and nothing afterwards.
        let incoming = async {
            let mut datagram = [0; 2048];
            let mut accept = pin!(server.accept());
            loop {
                tokio::select! {
                    incoming = &mut accept => break incoming.unwrap(),
                    received = silent.recv(&mut datagram) => {
                        let datagram = &datagram[..received.unwrap()];
                        silent.send_to(datagram, server.local_addr().unwrap()).await.unwrap();
                    },
                }
            }
        };
        let incoming = within("the first packet", incoming).await;
        tokio::time::timeout(CALLER_LIMIT, incoming).await
    };
    let (connected, accepted) = tokio::join!(attempt, accept);
    assert!(connected.is_err(), "the connect attempt ended by itself");
    assert!(accepted.is_err(), "the accepted attempt ended by itself");

    for endpoint in [&client, &server] {
        within("the endpoint to become idle", endpoint.wait_idle()).await;
        assert_eq!(endpoint.open_connections(), 0);
    }
    assert!(start.elapsed() < IDLE_TIMEOUT / 4, "{:?}", start.elapsed());
}

/// Each side refuses 0-RTT by itself, even when the peer would allow it. The case where both
/// sides allow it shows that the other cases could have failed.
#[tokio::test]
async fn second_connection_cannot_use_0rtt() {
    for (server_allows, client_allows) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
        let mut tls = server_tls(server_id, client_pin).unwrap();
        if server_allows {
            tls.max_early_data_size = u32::MAX;
            tls.send_tls13_tickets = 2;
            tls.session_storage = ServerSessionMemoryCache::new(8);
        }
        let server = server_endpoint(bind_server(LOOPBACK).unwrap(), tls).unwrap();
        let mut tls = client_tls(client_id, server_pin).unwrap();
        if client_allows {
            tls.enable_early_data = true;
            tls.resumption = Resumption::store(Arc::new(ClientSessionMemoryCache::new(8)));
        }
        let client = client_endpoint(LOOPBACK, tls).unwrap();

        // The server sends any ticket before it can answer a stream, so after one echo the client
        // has everything it could use to resume.
        let (accepted, connected) = connect(&server, &client).await;
        spawn_echo(accepted.unwrap());
        let first = connected.unwrap();
        let (send, recv) = within("a stream", first.open_bi()).await.unwrap();
        echo(send, recv, b"first").await;
        first.close(VarInt::from_u32(0), b"");

        let second = client
            .connect(server.local_addr().unwrap(), SERVER_NAME)
            .unwrap();
        assert_eq!(
            second.into_0rtt().is_ok(),
            server_allows && client_allows,
            "server allows: {server_allows}, client allows: {client_allows}"
        );
    }
}

/// Counts how often the server asks for the client's certificate. A full handshake asks once; a
/// resumed one never asks, because it reuses the earlier certificate check.
#[derive(Debug)]
struct CountingResolver {
    inner: Arc<dyn ResolvesClientCert>,
    requests: AtomicUsize,
}

impl ResolvesClientCert for CountingResolver {
    fn resolve(
        &self,
        root_hint_subjects: &[&[u8]],
        schemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.inner.resolve(root_hint_subjects, schemes)
    }

    fn has_certs(&self) -> bool {
        self.inner.has_certs()
    }
}

/// Each side refuses to resume a session by itself, even when the peer would allow it. Early data
/// stays off throughout, so this does not depend on the 0-RTT settings. The case where both sides
/// allow resumption shows that the other cases could have failed.
#[tokio::test]
async fn second_connection_repeats_the_full_handshake() {
    for (server_allows, client_allows) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
        let mut tls = server_tls(server_id, client_pin).unwrap();
        if server_allows {
            tls.send_tls13_tickets = 2;
            tls.session_storage = ServerSessionMemoryCache::new(8);
        }
        let server = server_endpoint(bind_server(LOOPBACK).unwrap(), tls).unwrap();
        let mut tls = client_tls(client_id, server_pin).unwrap();
        if client_allows {
            tls.resumption = Resumption::store(Arc::new(ClientSessionMemoryCache::new(8)));
        }
        let resolver = Arc::new(CountingResolver {
            inner: tls.client_auth_cert_resolver.clone(),
            requests: AtomicUsize::new(0),
        });
        tls.client_auth_cert_resolver = resolver.clone();
        let client = client_endpoint(LOOPBACK, tls).unwrap();

        let resumes = server_allows && client_allows;
        for expected_requests in [1, if resumes { 1 } else { 2 }] {
            // The server sends any ticket before it can answer a stream, so after one echo the
            // client has everything it could use to resume.
            let (accepted, connected) = connect(&server, &client).await;
            spawn_echo(accepted.unwrap());
            let connection = connected.unwrap();
            let (send, recv) = within("a stream", connection.open_bi()).await.unwrap();
            assert_eq!(echo(send, recv, b"echo").await, b"echo");
            connection.close(VarInt::from_u32(0), b"");
            assert_eq!(
                resolver.requests.load(Ordering::SeqCst),
                expected_requests,
                "server allows: {server_allows}, client allows: {client_allows}"
            );
        }
    }
}
