//! Constructors for the two pinned endpoints and the settings they share.

use std::{
    net::{SocketAddr, UdpSocket},
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use quinn::{
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
    Endpoint, EndpointConfig, TokioRuntime, TransportConfig,
};
use rustls::{
    client::Resumption,
    crypto::{aws_lc_rs, CryptoProvider},
    server::NoServerSessionStorage,
    version::TLS13,
};

use crate::{
    identity::{Fingerprint, Identity, PinnedPeer},
    recovery::{Closing, ProbingCubicConfig, STALLED},
};

/// Standalone endpoints keep their original cadence. Native windows supply their own.
const STANDALONE_KEEP_ALIVE_MS: u16 = 500;

/// The server name to pass to [`Endpoint::connect`]. TLS needs one, but neither side checks it:
/// the pinned fingerprint alone identifies the server.
pub const SERVER_NAME: &str = "yinz-tunnel";

/// How many bidirectional streams the peer may have open at once.
///
/// A freed slot is not reusable at once. Quinn announces new credit only after more than 1/8 of
/// the limit has been freed, which is 5 streams at 32. A peer at the limit can therefore stay
/// blocked with up to 4 slots free, so count on only 28 long-lived streams at a time, not 32.
pub const MAX_BIDIRECTIONAL_STREAMS: u32 = 32;

/// How many unidirectional streams the peer may have open at once. The tunnel uses none.
pub const MAX_UNIDIRECTIONAL_STREAMS: u32 = 0;

/// How long a connection survives without hearing from its peer.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// Binds an endpoint that accepts only the client whose certificate has `client_fingerprint`.
/// Must be called within a Tokio runtime.
///
/// Await each incoming connection to get its [`quinn::Connection`]; a client with a wrong or
/// missing certificate makes that await fail. Never call [`quinn::Connecting::into_0rtt`] here.
/// Quinn always allows it on the server side, and it yields a connection that can send before the
/// client has been authenticated.
///
/// Put a time limit on that await too. Only the idle timeout ends a handshake whose client has gone
/// silent, so without a limit it can last 10 minutes. Dropping the timed-out future ends it.
///
/// Closing a connection has the same limits as with [`client`]. [`listen`] is for a relay, which
/// closes one with output queued.
pub fn server(
    bind: SocketAddr,
    identity: Identity,
    client_fingerprint: Fingerprint,
) -> anyhow::Result<Endpoint> {
    server_on(bind_server(bind)?, identity, client_fingerprint)
}

/// Like [`server`], on a socket that is already bound. A caller that tries several addresses can
/// then do so before it has an [`Identity`], which building an endpoint consumes.
pub fn server_on(
    socket: UdpSocket,
    identity: Identity,
    client_fingerprint: Fingerprint,
) -> anyhow::Result<Endpoint> {
    server_endpoint(socket, server_tls(identity, client_fingerprint)?)
}

/// The endpoint of a relay that is ready to be [served](crate::serve).
pub struct Listener {
    pub(crate) endpoint: Endpoint,
    pub(crate) closing: Closing,
}

/// Like [`server_on`], for [`serve`](crate::serve), which may close its connection while output is
/// still queued.
pub fn listen(
    socket: UdpSocket,
    identity: Identity,
    client_fingerprint: Fingerprint,
    keep_alive_ms: u16,
) -> anyhow::Result<Listener> {
    let closing = Closing::default();
    let tls = server_tls(identity, client_fingerprint)?;
    let endpoint = server_endpoint_with(
        socket,
        tls,
        ProbingCubicConfig::new(closing.clone()),
        keep_alive_ms,
    )?;
    Ok(Listener { endpoint, closing })
}

/// Binds an endpoint whose connections accept only the server whose certificate has
/// `server_fingerprint`. Must be called within a Tokio runtime. Connect with [`SERVER_NAME`].
///
/// A successful connect proves who the server is, but not that the server accepted this client's
/// certificate: TLS 1.3 lets the client finish first. A rejection arrives afterwards as a
/// connection close, through [`quinn::Connection::closed`] or a failed stream operation.
///
/// Put a time limit on the connect await. Only the idle timeout ends an attempt that nobody
/// answers, so without a limit it can last 10 minutes. Dropping the timed-out future ends it.
///
/// Bind to a wildcard address. A socket bound to one interface's address cannot follow the host to
/// another network.
///
/// Before closing a connection, wait until the server has acknowledged what was written. While data
/// waits for the congestion window Quinn also holds back the close, and it may give up before the
/// close has left. The server would then keep the connection for its idle timeout.
/// [`run_helper`](crate::run_helper) is not affected.
pub fn client(
    bind: SocketAddr,
    identity: Identity,
    server_fingerprint: Fingerprint,
) -> anyhow::Result<Endpoint> {
    client_endpoint(bind, client_tls(identity, server_fingerprint)?)
}

/// Like [`client`], for a caller that closes connections while data may still be queued. It calls
/// [`Closing::begin`] first.
pub(crate) fn closable_client(
    bind: SocketAddr,
    identity: Identity,
    server_fingerprint: Fingerprint,
    keep_alive_ms: u16,
) -> anyhow::Result<(Endpoint, Closing)> {
    let closing = Closing::default();
    let tls = client_tls(identity, server_fingerprint)?;
    let endpoint = client_endpoint_with(
        bind,
        tls,
        ProbingCubicConfig::new(closing.clone()),
        keep_alive_ms,
    )?;
    Ok((endpoint, closing))
}

/// Named explicitly so that no process-wide default provider can replace it.
fn provider() -> Arc<CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}

pub(crate) fn server_tls(
    identity: Identity,
    client_fingerprint: Fingerprint,
) -> anyhow::Result<rustls::ServerConfig> {
    let provider = provider();
    let verifier = PinnedPeer::new(client_fingerprint, &provider);
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .context("Failed to select TLS 1.3 for the tunnel server")?
        .with_client_cert_verifier(Arc::new(verifier))
        .with_single_cert(vec![identity.certificate], identity.key)
        .context("Failed to load the tunnel server's certificate")?;
    // No 0-RTT and no resumption: every connection repeats the full certificate check.
    tls.max_early_data_size = 0;
    tls.send_tls13_tickets = 0;
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    Ok(tls)
}

pub(crate) fn client_tls(
    identity: Identity,
    server_fingerprint: Fingerprint,
) -> anyhow::Result<rustls::ClientConfig> {
    let provider = provider();
    let verifier = PinnedPeer::new(server_fingerprint, &provider);
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .context("Failed to select TLS 1.3 for the tunnel client")?
        // rustls calls every custom verifier dangerous; `PinnedPeer` documents what it checks.
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_auth_cert(vec![identity.certificate], identity.key)
        .context("Failed to load the tunnel client's certificate")?;
    // No 0-RTT and no resumption: every connection repeats the full certificate check.
    tls.enable_early_data = false;
    tls.resumption = Resumption::disabled();
    Ok(tls)
}

fn bind_server(bind: SocketAddr) -> anyhow::Result<UdpSocket> {
    UdpSocket::bind(bind).with_context(|| format!("Failed to bind the tunnel server to {bind}"))
}

fn server_endpoint(socket: UdpSocket, tls: rustls::ServerConfig) -> anyhow::Result<Endpoint> {
    server_endpoint_with(
        socket,
        tls,
        ProbingCubicConfig::default(),
        STANDALONE_KEEP_ALIVE_MS,
    )
}

fn server_endpoint_with(
    socket: UdpSocket,
    tls: rustls::ServerConfig,
    controller: ProbingCubicConfig,
    keep_alive_ms: u16,
) -> anyhow::Result<Endpoint> {
    let mut transport = transport(keep_alive_ms)?;
    transport.congestion_controller_factory(Arc::new(controller));
    Endpoint::new(
        EndpointConfig::default(),
        Some(server_config(tls, transport)?),
        socket,
        Arc::new(TokioRuntime),
    )
    .context("Failed to start the tunnel server on its socket")
}

fn client_endpoint(bind: SocketAddr, tls: rustls::ClientConfig) -> anyhow::Result<Endpoint> {
    client_endpoint_with(
        bind,
        tls,
        ProbingCubicConfig::default(),
        STANDALONE_KEEP_ALIVE_MS,
    )
}

fn client_endpoint_with(
    bind: SocketAddr,
    tls: rustls::ClientConfig,
    controller: ProbingCubicConfig,
    keep_alive_ms: u16,
) -> anyhow::Result<Endpoint> {
    let mut transport = transport(keep_alive_ms)?;
    transport.congestion_controller_factory(Arc::new(controller));
    let config = client_config(tls, transport)?;
    let mut endpoint = Endpoint::client(bind)
        .with_context(|| format!("Failed to bind the tunnel client to {bind}"))?;
    endpoint.set_default_client_config(config);
    Ok(endpoint)
}

pub(crate) fn server_config(
    tls: rustls::ServerConfig,
    transport: TransportConfig,
) -> anyhow::Result<quinn::ServerConfig> {
    let crypto = QuicServerConfig::try_from(tls)
        .context("The tunnel server's TLS settings do not support QUIC")?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

pub(crate) fn client_config(
    tls: rustls::ClientConfig,
    transport: TransportConfig,
) -> anyhow::Result<quinn::ClientConfig> {
    let crypto = QuicClientConfig::try_from(tls)
        .context("The tunnel client's TLS settings do not support QUIC")?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// Both endpoints use the same settings, because an outage stalls both senders. The crate docs
/// explain how they work together and what they cost.
pub(crate) fn transport(keep_alive_ms: u16) -> anyhow::Result<TransportConfig> {
    let keep_alive = Duration::from_millis(keep_alive_ms.into());
    anyhow::ensure!(
        keep_alive >= STALLED,
        "Keep-alive interval below the stall threshold"
    );
    let idle_timeout = IDLE_TIMEOUT
        .try_into()
        .context("The tunnel's idle timeout does not fit QUIC's encoding")?;
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(MAX_BIDIRECTIONAL_STREAMS.into())
        .max_concurrent_uni_streams(MAX_UNIDIRECTIONAL_STREAMS.into())
        // Long enough to outlast an outage of several minutes.
        .max_idle_timeout(Some(idle_timeout))
        // Finds out that the path is back, and shows the server the client's new address.
        .keep_alive_interval(Some(keep_alive))
        // Lets the keep-alive out while the congestion window is full of lost packets.
        .congestion_controller_factory(Arc::new(ProbingCubicConfig::default()))
        // Keeps datagrams at 1200 bytes. Larger ones would be lost if the path that returns has a
        // smaller MTU than the one that failed.
        .mtu_discovery_config(None)
        // An open window then releases one datagram, not a batch of up to ten.
        .enable_segmentation_offload(false);
    Ok(transport)
}

#[cfg(test)]
#[path = "unit/endpoint.rs"]
pub(crate) mod tests;
