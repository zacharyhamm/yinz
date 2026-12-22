//! The remote end of the tunnel: binds a port, takes one client and gives each of its streams a
//! connection of its own.

use std::{
    fmt,
    future::IntoFuture,
    io::{self, ErrorKind},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
    ops::RangeInclusive,
    os::unix::net::UnixStream,
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use quinn::{Connection, ConnectionError, Endpoint, RecvStream, SendStream, VarInt};
use tokio::{task::JoinSet, time::timeout};

use crate::bridge::bridge;

/// The code with which the relay resets and stops a stream that it cannot connect to the session,
/// and stops one whose session has closed its connection. Other streams are not affected.
pub const SESSION_UNAVAILABLE: VarInt = VarInt::from_u32(1);

/// How long the relay waits for a client to connect and prove who it is.
const CLIENT_LIMIT: Duration = Duration::from_secs(30);

/// How many handshakes may run at once. The peers are not authenticated yet.
const MAX_HANDSHAKES: usize = 32;

/// How long the relay goes on writing input that it already holds after the connection has ended.
const DRAIN_LIMIT: Duration = Duration::from_secs(10);

/// How long QUIC may take to finish closing. A lost close costs the peer only its idle timeout.
const CLOSE_LIMIT: Duration = Duration::from_secs(1);

/// Why [`serve`] returned.
#[derive(Debug)]
pub enum Exit {
    /// No client authenticated itself in time.
    NoClient,
    /// The client closed the connection, or nothing was heard from it for the idle timeout.
    ConnectionEnded(ConnectionError),
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Exit::NoClient => write!(f, "no client connected within {CLIENT_LIMIT:?}"),
            Exit::ConnectionEnded(reason) => write!(f, "the connection ended: {reason}"),
        }
    }
}

/// Binds the first free port in `ports`, in order, on `address`.
///
/// If the host does not have `address`, this uses the wildcard address of the same family. Without
/// an address it uses the IPv6 wildcard, which also takes IPv4 clients unless the host's
/// `net.ipv6.bindv6only` is set, or the IPv4 wildcard on a host without IPv6.
pub fn bind(address: Option<IpAddr>, ports: RangeInclusive<u16>) -> anyhow::Result<UdpSocket> {
    let (first, fallback) = match address {
        Some(address @ IpAddr::V4(_)) => (address, IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        Some(address @ IpAddr::V6(_)) => (address, IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
        None => (
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        ),
    };
    match bind_on(first, ports.clone()) {
        // How a host says that it has no IPv6 varies, so any error leads to the IPv4 wildcard. If
        // IPv6 was not the cause, that fails too and reports the error.
        Err(error) if address.is_none() || error.kind() == ErrorKind::AddrNotAvailable => {
            bind_on(fallback, ports.clone()).map(|socket| (fallback, socket))
        },
        bound => bound.map(|socket| (first, socket)),
    }
    .with_context(|| format!("Failed to bind a UDP port for the relay in {ports:?}"))
    .and_then(|(address, socket)| {
        socket.with_context(|| {
            format!(
                "Every UDP port in {ports:?} on {address} is in use; none is left for the relay"
            )
        })
    })
}

/// None means that every port is in use.
fn bind_on(address: IpAddr, ports: RangeInclusive<u16>) -> io::Result<Option<UdpSocket>> {
    for port in ports {
        match UdpSocket::bind((address, port)) {
            Err(error) if error.kind() == ErrorKind::AddrInUse => {},
            bound => return bound.map(Some),
        }
    }
    Ok(None)
}

/// Serves one client for the life of its connection, and returns why that ended. By then every
/// connection made by `connect` is closed. Quinn may hold the port for a few more round trips, until
/// the runtime is dropped at the latest.
///
/// `endpoint` comes from [`server`](crate::server) or [`server_on`](crate::server_on). The first
/// client that authenticates itself within 30 s is the only one: every later one is refused, even
/// with the right certificate. A client whose path fails keeps its connection; see the crate docs on
/// outages.
///
/// `connect` opens a new connection to the session. It runs once for each stream and may block. If
/// it fails, only that stream ends, with [`SESSION_UNAVAILABLE`].
///
/// # What the client must do
///
/// - A stream reaches the relay only once the client has sent bytes on it.
/// - Before it closes the connection, the client must wait until its finished streams have been
///   acknowledged ([`SendStream::stopped`] returns `None`). Closing a QUIC connection discards data
///   that has not been delivered. Quinn can even hold back the close behind such data and then give
///   up on it, and the relay stays until its idle timeout. [`run_helper`](crate::run_helper) prevents
///   that.
/// - An acknowledgement means that the relay has the bytes, not that the session has them. After the
///   connection ends, the relay has up to 10 s to write them; a session that does not read them in
///   that time loses them, and the relay logs it. A client that needs proof keeps the connection open
///   until the session's reply or the end of its output arrives.
pub async fn serve<C>(endpoint: Endpoint, connect: C) -> Exit
where
    C: Fn() -> io::Result<UnixStream> + Send + Sync + 'static,
{
    let exit = match first_client(&endpoint).await {
        Some(connection) => serve_client(&endpoint, connection, Arc::new(connect)).await,
        None => {
            endpoint.close(VarInt::from_u32(0), b"");
            Exit::NoClient
        },
    };
    let _ = timeout(CLOSE_LIMIT, endpoint.wait_idle()).await;
    exit
}

/// The handshakes run side by side, so a peer that is silent or has the wrong certificate does not
/// keep the right client waiting. Returning drops those that are left.
async fn first_client(endpoint: &Endpoint) -> Option<Connection> {
    let mut handshakes = JoinSet::new();
    let authenticated = async {
        loop {
            tokio::select! {
                Some(handshake) = handshakes.join_next() => {
                    if let Ok(Ok(connection)) = handshake {
                        return Some(connection);
                    }
                },
                incoming = endpoint.accept(), if handshakes.len() < MAX_HANDSHAKES => {
                    handshakes.spawn(incoming?.into_future());
                },
            }
        }
    };
    timeout(CLIENT_LIMIT, authenticated).await.ok().flatten()
}

async fn serve_client<C>(endpoint: &Endpoint, connection: Connection, connect: Arc<C>) -> Exit
where
    C: Fn() -> io::Result<UnixStream> + Send + Sync + 'static,
{
    let mut streams = JoinSet::new();
    let reason = loop {
        tokio::select! {
            // This also reports the end of the connection, but only after it has returned every
            // stream that had arrived. `closed()` could win over those.
            stream = connection.accept_bi() => match stream {
                Ok((send, recv)) => {
                    streams.spawn(serve_stream(connect.clone(), send, recv));
                },
                Err(reason) => break reason,
            },
            Some(_) = streams.join_next() => {},
            Some(later) = endpoint.accept() => later.refuse(),
        }
    };
    endpoint.close(VarInt::from_u32(0), b"");

    // Each stream now writes what the relay has already received and then ends. The client may have
    // been told that those bytes arrived, so they must not be dropped while the session reads.
    let drained = timeout(DRAIN_LIMIT, async {
        while streams.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        log::warn!(
            "The session did not read its input within {DRAIN_LIMIT:?} of the tunnel's end; {} \
             stream(s) lost input",
            streams.len()
        );
        streams.shutdown().await;
    }
    Exit::ConnectionEnded(reason)
}

async fn serve_stream<C>(connect: Arc<C>, mut send: SendStream, mut recv: RecvStream)
where
    C: Fn() -> io::Result<UnixStream> + Send + Sync + 'static,
{
    let connected = tokio::task::spawn_blocking(move || connect())
        .await
        .map_err(io::Error::other)
        .and_then(|socket| socket)
        .and_then(|socket| {
            socket.set_nonblocking(true)?;
            tokio::net::UnixStream::from_std(socket)
        });
    match connected {
        Ok(socket) => bridge(socket, send, recv).await,
        Err(error) => {
            log::warn!("Failed to connect a tunnel stream to the session: {error}");
            // They fail only if the client has already ended the stream.
            let _ = send.reset(SESSION_UNAVAILABLE);
            let _ = recv.stop(SESSION_UNAVAILABLE);
        },
    }
}

#[cfg(test)]
#[path = "unit/relay.rs"]
mod tests;
