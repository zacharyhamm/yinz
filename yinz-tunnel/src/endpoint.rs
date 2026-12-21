//! Constructors for the two pinned endpoints and the settings they share.

use std::{net::SocketAddr, sync::Arc};

use anyhow::Context;
use quinn::{
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
    Endpoint, TransportConfig,
};
use rustls::{
    client::Resumption,
    crypto::{aws_lc_rs, CryptoProvider},
    server::NoServerSessionStorage,
    version::TLS13,
};

use crate::identity::{Fingerprint, Identity, PinnedPeer};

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

/// Binds an endpoint that accepts only the client whose certificate has `client_fingerprint`.
/// Must be called within a Tokio runtime.
///
/// Await each incoming connection to get its [`quinn::Connection`]; a client with a wrong or
/// missing certificate makes that await fail. Never call [`quinn::Connecting::into_0rtt`] here.
/// Quinn always allows it on the server side, and it yields a connection that can send before the
/// client has been authenticated.
pub fn server(
    bind: SocketAddr,
    identity: Identity,
    client_fingerprint: Fingerprint,
) -> anyhow::Result<Endpoint> {
    server_endpoint(bind, server_tls(identity, client_fingerprint)?)
}

/// Binds an endpoint whose connections accept only the server whose certificate has
/// `server_fingerprint`. Must be called within a Tokio runtime. Connect with [`SERVER_NAME`].
///
/// A successful connect proves who the server is, but not that the server accepted this client's
/// certificate: TLS 1.3 lets the client finish first. A rejection arrives afterwards as a
/// connection close, through [`quinn::Connection::closed`] or a failed stream operation.
pub fn client(
    bind: SocketAddr,
    identity: Identity,
    server_fingerprint: Fingerprint,
) -> anyhow::Result<Endpoint> {
    client_endpoint(bind, client_tls(identity, server_fingerprint)?)
}

/// Named explicitly so that no process-wide default provider can replace it.
fn provider() -> Arc<CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}

fn server_tls(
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

fn client_tls(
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

fn server_endpoint(bind: SocketAddr, tls: rustls::ServerConfig) -> anyhow::Result<Endpoint> {
    let crypto = QuicServerConfig::try_from(tls)
        .context("The tunnel server's TLS settings do not support QUIC")?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(transport());
    Endpoint::server(config, bind)
        .with_context(|| format!("Failed to bind the tunnel server to {bind}"))
}

fn client_endpoint(bind: SocketAddr, tls: rustls::ClientConfig) -> anyhow::Result<Endpoint> {
    let crypto = QuicClientConfig::try_from(tls)
        .context("The tunnel client's TLS settings do not support QUIC")?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(transport());
    let mut endpoint = Endpoint::client(bind)
        .with_context(|| format!("Failed to bind the tunnel client to {bind}"))?;
    endpoint.set_default_client_config(config);
    Ok(endpoint)
}

fn transport() -> Arc<TransportConfig> {
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(MAX_BIDIRECTIONAL_STREAMS.into())
        .max_concurrent_uni_streams(MAX_UNIDIRECTIONAL_STREAMS.into());
    Arc::new(transport)
}

#[cfg(test)]
#[path = "unit/endpoint.rs"]
mod tests;
