//! The local end of the tunnel: a private Unix socket whose connections each become one stream.
//!
//! It takes the place of `ssh -L`. The crate docs describe what its caller can rely on.

use std::{
    collections::VecDeque,
    fs::{remove_file, set_permissions, Permissions},
    future::Future,
    io::{self, ErrorKind, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    pin::pin,
    time::{Duration, SystemTime},
};

use anyhow::{anyhow, Context};
use quinn::{Connection, ConnectionError, Endpoint, RecvStream, SendStream, VarInt, WriteError};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::Notify,
    task::JoinSet,
    time::{interval_at, sleep, timeout, Instant, MissedTickBehavior},
};

use crate::{
    endpoint::{closable_client, IDLE_TIMEOUT},
    recovery::Closing,
    Fingerprint, Identity, SERVER_NAME,
};

/// How long the relay may take to complete a connection and accept this client's certificate.
///
/// The caller falls back to SSH afterwards, so a longer limit delays every start on a network that
/// blocks UDP. On the `Rtt500` profile (500 ms, 5% loss each way) about 15% of the attempts to reach
/// a working relay miss it. On `Rtt150` none of 600 did.
const CONNECT_LIMIT: Duration = Duration::from_secs(3);

/// How often to look for the relay's confirmation. Quinn has no event for it.
const CONFIRMATION_POLL: Duration = Duration::from_millis(10);

/// How long to stay after closing an established connection. The close leaves at once. Until it has
/// expired Quinn repeats it whenever the relay sends something, in case it was lost.
const CLOSE_LIMIT: Duration = Duration::from_secs(1);

/// The same for an attempt that failed. The relay has not accepted this client, so the close is a
/// courtesy, and the caller is waiting to fall back.
const ABANDON_LIMIT: Duration = Duration::from_millis(50);

/// How much of one connection's input waits here while the relay cannot take it. Quinn holds more,
/// up to the credit the relay has given.
const INPUT_LIMIT: usize = 1024 * 1024;

/// The most one read moves.
const CHUNK: usize = 16 * 1024;

/// How often to check whether datagrams still arrive.
const CONTACT_TICK: Duration = Duration::from_millis(250);

/// Bound reports on a busy tunnel without changing the keep-alive interval.
const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// Allow the full ping interval and the same 2.5 s of slack as at 500 ms.
/// Round up because only whole checks count toward a report.
fn silent_ticks(keep_alive_ms: u16) -> u32 {
    (u32::from(keep_alive_ms) + 2500).div_ceil(CONTACT_TICK.as_millis() as u32)
}

/// Awake time without datagrams when the helper first reports lost contact.
pub fn contact_lost_after(keep_alive_ms: u16) -> Duration {
    CONTACT_TICK * silent_ticks(keep_alive_ms)
}

/// How long to wait after a failed accept, for example when the process has no descriptors left.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// The error code for every close, reset and stop. The relay does not interpret it.
const NO_CODE: VarInt = VarInt::from_u32(0);

/// What [`run_helper`] reports while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperStatus {
    /// The relay has accepted this client and the socket accepts connections. Reported once, first.
    Ready,
    /// A long sleep may have outlasted the relay. Wait for fresh contact or timeout.
    CheckingContact,
    /// Nothing has arrived from the relay for [`contact_lost_after`]. Connections stay open and their input waits.
    ContactLost,
    /// Datagrams arrive again after a loss or a wake check.
    ContactRestored,
    /// Quinn's smoothed and minimum round trips and its outgoing packet counts.
    Stats {
        rtt: Duration,
        min_rtt: Duration,
        sent_packets: u64,
        lost_packets: u64,
    },
    /// No connection was completed within 3 s, or the attempt failed without either side judging the
    /// other's certificate. The caller can fall back to SSH. Reported once, last.
    Unreachable,
    /// One side rejected the other's certificate, so something other than the expected peer may have
    /// answered. That is no reason to fall back. Reported once, last.
    Refused,
}

impl HelperStatus {
    /// The status name on the local helper pipe.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::CheckingContact => "checking-contact",
            Self::ContactLost => "contact-lost",
            Self::ContactRestored => "contact-restored",
            Self::Stats { .. } => "stats",
            Self::Unreachable => "unreachable",
            Self::Refused => "refused",
        }
    }
}

/// Why no connection to the relay came about.
#[derive(Debug)]
struct NotConnected {
    status: HelperStatus,
    error: anyhow::Error,
}

impl NotConnected {
    fn unreachable(error: anyhow::Error) -> Self {
        Self {
            status: HelperStatus::Unreachable,
            error,
        }
    }
}

/// Connects to the relay at `relay` and serves `socket` until `stop` resolves or the connection
/// fails. Every connection to the socket becomes one bidirectional stream.
///
/// `socket` must not exist yet. It is created with mode 0600, but only its directory can keep other
/// users out during the moment before that, so the directory must be private. The socket is removed
/// before this returns.
///
/// Ending because of `stop` is a success. Everything else is an error, including a relay that closes
/// the connection.
///
/// An attempt to connect that `stop` does not interrupt reports exactly one of
/// [`Ready`](HelperStatus::Ready), [`Unreachable`](HelperStatus::Unreachable) and
/// [`Refused`](HelperStatus::Refused), unless the relay accepts and only the socket fails.
/// For a contact transition, `report` receives the wall time sampled before the datagram count.
pub async fn run_helper(
    relay: SocketAddr,
    relay_fingerprint: Fingerprint,
    identity: Identity,
    socket: &Path,
    keep_alive_ms: u16,
    stop: impl Future<Output = ()>,
    mut report: impl FnMut(HelperStatus, SystemTime),
) -> anyhow::Result<()> {
    let wildcard: IpAddr = match relay {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let (endpoint, closing) = closable_client(
        SocketAddr::new(wildcard, 0),
        identity,
        relay_fingerprint,
        keep_alive_ms,
    )?;
    let mut stop = pin!(stop);

    let connected = tokio::select! {
        biased;
        () = &mut stop => Ok(None),
        connected = connect(&endpoint, relay) => connected.map(Some),
    };
    let connection = match connected {
        Ok(Some(connection)) => connection,
        ended => {
            // Before the close, because the caller is waiting to fall back.
            let ended = ended.map(drop).map_err(|failure| {
                report(failure.status, SystemTime::now());
                failure.error
            });
            close(&endpoint, &closing, ABANDON_LIMIT).await;
            return ended;
        },
    };
    // Outlives the close below: aborting a task drops its stream, which would finish it.
    let mut forwards = JoinSet::new();
    let served = serve(
        &connection,
        &mut forwards,
        socket,
        keep_alive_ms,
        stop,
        SystemTime::now,
        &mut report,
    )
    .await;
    close(&endpoint, &closing, CLOSE_LIMIT).await;
    served.with_context(|| format!("The tunnel to the relay at {relay} failed"))
}

/// Returns when `stop` resolves or the connection is lost. The socket is then gone, and the
/// connection, if it still exists, is open.
async fn serve(
    connection: &Connection,
    forwards: &mut JoinSet<()>,
    socket: &Path,
    keep_alive_ms: u16,
    stop: impl Future<Output = ()>,
    wall: impl Fn() -> SystemTime,
    report: &mut impl FnMut(HelperStatus, SystemTime),
) -> anyhow::Result<()> {
    let local = PrivateSocket::bind(socket)?;
    report(HelperStatus::Ready, wall());
    let lost = tokio::select! {
        biased;
        () = stop => return Ok(()),
        error = connection.closed() => error,
        error = accept_connections(&local.listener, connection, forwards) => error,
        error = watch_contact(connection, keep_alive_ms, wall, report) => error,
    };
    Err(anyhow!(lost).context("Lost the connection"))
}

/// Closes every connection of `endpoint`. Input that is still queued is lost, but it does not hold
/// back the close.
async fn close(endpoint: &Endpoint, closing: &Closing, limit: Duration) {
    closing.begin();
    endpoint.close(NO_CODE, b"");
    // Only the limit can fail, and the relay's own idle timeout covers a close that never arrived.
    let _ = timeout(limit, endpoint.wait_idle()).await;
}

/// Returns only once the relay has accepted this client's certificate.
async fn connect(endpoint: &Endpoint, relay: SocketAddr) -> Result<Connection, NotConnected> {
    let attempt = async {
        let connection = endpoint
            .connect(relay, SERVER_NAME)
            .with_context(|| format!("Cannot connect to the relay at {relay}"))
            .map_err(NotConnected::unreachable)?
            .await
            .map_err(|error| connect_error(relay, error))?;
        // The client finishes its handshake before the relay has checked its certificate. The relay
        // confirms the handshake only if it accepts.
        while connection.stats().frame_rx.handshake_done == 0 {
            tokio::select! {
                error = connection.closed() => return Err(connect_error(relay, error)),
                () = sleep(CONFIRMATION_POLL) => {},
            }
        }
        Ok(connection)
    };
    timeout(CONNECT_LIMIT, attempt).await.unwrap_or_else(|_| {
        Err(NotConnected::unreachable(anyhow!(
            "The relay at {relay} did not answer within {CONNECT_LIMIT:?}"
        )))
    })
}

fn connect_error(relay: SocketAddr, error: ConnectionError) -> NotConnected {
    let code = match &error {
        ConnectionError::TransportError(error) => Some(u64::from(error.code)),
        ConnectionError::ConnectionClosed(close) => Some(u64::from(close.error_code)),
        _ => None,
    };
    // QUIC carries TLS alerts as 0x100 plus the alert.
    let refused = code.is_some_and(|code| (0x100..0x200).contains(&code));
    let context = if refused {
        match error {
            ConnectionError::TransportError(_) => {
                format!(
                    "TLS rejected the relay at {relay}: its certificate is not the expected one"
                )
            },
            _ => format!("The relay at {relay} rejected this client's TLS certificate"),
        }
    } else {
        format!("Failed to connect to the relay at {relay}")
    };
    NotConnected {
        status: if refused {
            HelperStatus::Refused
        } else {
            HelperStatus::Unreachable
        },
        error: anyhow!(error).context(context),
    }
}

/// A listening socket that only this user can connect to, removed on drop.
struct PrivateSocket {
    listener: UnixListener,
    path: PathBuf,
}

impl PrivateSocket {
    fn bind(path: &Path) -> anyhow::Result<Self> {
        let listener = UnixListener::bind(path)
            .with_context(|| format!("Failed to bind the tunnel socket {}", path.display()))?;
        // From here on the path is this process's, so an error removes it.
        let socket = Self {
            listener,
            path: path.to_owned(),
        };
        set_permissions(path, Permissions::from_mode(0o600))
            .with_context(|| format!("Failed to make {} private", path.display()))?;
        Ok(socket)
    }
}

impl Drop for PrivateSocket {
    fn drop(&mut self) {
        // It fails only if someone else has removed the socket.
        let _ = remove_file(&self.path);
    }
}

/// Reserves a stream before it accepts, so connections beyond the relay's limit wait in the kernel's
/// backlog instead of being accepted and then stalling. Returns when the connection is lost.
async fn accept_connections(
    listener: &UnixListener,
    connection: &Connection,
    forwards: &mut JoinSet<()>,
) -> ConnectionError {
    loop {
        let (send, recv) = match connection.open_bi().await {
            Ok(stream) => stream,
            Err(error) => return error,
        };
        let local = loop {
            match listener.accept().await {
                Ok((local, _)) => break local,
                Err(_) => sleep(ACCEPT_RETRY).await,
            }
        };
        // The set keeps finished tasks until they are collected.
        while forwards.try_join_next().is_some() {}
        forwards.spawn(forward(local, send, recv));
    }
}

/// What one check of [`Contact`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checked {
    Unchanged,
    /// A change in contact with the relay.
    Report(HelperStatus),
    /// The relay has not heard this client for its idle timeout either, so it has exited.
    RelayGone,
}

/// Judges the contact with the relay from regular checks.
///
/// It counts checks instead of elapsed time. A process that was suspended or starved then does not
/// report a loss before it has read the datagrams that are waiting for it.
///
/// Quinn's idle timer does not run while the machine sleeps, but the relay's does. Only the wall
/// clock shows that. A step of the wall clock looks the same, so the relay counts as gone only if it
/// is also silent.
struct Contact {
    /// Datagrams received up to the previous check.
    seen: u64,
    /// Checks in a row without a new one.
    silent: u32,
    lost_after: u32,
    /// Waiting for evidence that the relay survived a long sleep.
    checking: bool,
    /// The wall-clock times of the last two checks, the older one first.
    checks: [SystemTime; 2],
    /// The last datagram arrived at this wall-clock time or later.
    heard: SystemTime,
}

impl Contact {
    fn new(wall: SystemTime, received: u64, keep_alive_ms: u16) -> Self {
        Self {
            seen: received,
            silent: 0,
            lost_after: silent_ticks(keep_alive_ms),
            checking: false,
            checks: [wall; 2],
            heard: wall,
        }
    }

    /// `wall` must have been read before `received`. A sleep between the two then cannot make a
    /// datagram look newer than it is.
    fn check(&mut self, wall: SystemTime, received: u64) -> Checked {
        let [before_previous, previous] = self.checks;
        self.checks = [previous, wall];
        let was_lost = self.silent >= self.lost_after;
        if received != self.seen {
            // The time of this check would hide a sleep between the arrival and now. The previous
            // one can too: the first check after a sleep may run before the task that reads the
            // socket, and the datagram is then counted by the second.
            self.heard = before_previous;
            self.seen = received;
            self.silent = 0;
        } else {
            self.silent = self.silent.saturating_add(1);
        }
        // It fails if the clock was set back. Quinn's own timer then decides alone.
        let unheard = wall.duration_since(self.heard).unwrap_or_default();
        if self.silent >= self.lost_after {
            self.checking = false;
            return if unheard >= IDLE_TIMEOUT {
                Checked::RelayGone
            } else if !was_lost {
                Checked::Report(HelperStatus::ContactLost)
            } else {
                Checked::Unchanged
            };
        }

        // A long sleep can lead straight to RelayGone. Warn while checking,
        // even if a datagram queued before sleep just reset the silent count.
        let remaining = CONTACT_TICK * (self.lost_after - self.silent);
        let at_risk = relay_may_expire(unheard, remaining);
        if at_risk && !self.checking {
            self.checking = true;
            Checked::Report(HelperStatus::CheckingContact)
        } else if self.silent == 0 && (was_lost || self.checking) && !at_risk {
            self.checking = false;
            Checked::Report(HelperStatus::ContactRestored)
        } else {
            Checked::Unchanged
        }
    }
}

/// Returns once the relay must have given up, see [`Contact`].
async fn watch_contact(
    connection: &Connection,
    keep_alive_ms: u16,
    wall: impl Fn() -> SystemTime,
    report: &mut impl FnMut(HelperStatus, SystemTime),
) -> ConnectionError {
    let mut ticks = interval_at(Instant::now() + CONTACT_TICK, CONTACT_TICK);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut contact = Contact::new(wall(), connection.stats().udp_rx.datagrams, keep_alive_ms);
    let mut last_sample: Option<(Instant, u64)> = None;
    loop {
        ticks.tick().await;
        let now = wall();
        let stats = connection.stats();
        match contact.check(now, stats.udp_rx.datagrams) {
            Checked::Unchanged => {},
            Checked::Report(status) => {
                report(status, now);
                last_sample = None;
            },
            Checked::RelayGone => return ConnectionError::TimedOut,
        }
        // The handshake already measured the path. After that, wait for fresh traffic and
        // never publish a sample while checking contact or during an outage.
        if !contact.checking
            && contact.silent < contact.lost_after
            && last_sample
                .is_none_or(|(at, seen)| at.elapsed() >= STATS_INTERVAL && seen != contact.seen)
        {
            last_sample = Some((Instant::now(), contact.seen));
            let path = stats.path;
            report(
                HelperStatus::Stats {
                    rtt: path.rtt,
                    min_rtt: path.min_rtt,
                    sent_packets: path.sent_packets,
                    lost_packets: path.lost_packets,
                },
                now,
            );
        }
    }
}

/// Whether the relay can reach its idle timeout before the next silence report.
pub fn relay_may_expire(unheard: Duration, delay: Duration) -> bool {
    unheard >= IDLE_TIMEOUT.saturating_sub(delay)
}

/// The stream cannot continue: the relay reset it, the connection is lost or the local socket
/// failed. Both directions end, and neither may look complete.
struct Broken;

/// What one direction tells the other.
#[derive(Default)]
struct Signals {
    /// The local client has closed its socket, so nobody reads the output.
    client_gone: Notify,
    output_ended: Notify,
}

/// Copies between one local connection and its stream until both directions have ended.
///
/// The directions are independent: a half-close, a relay that refuses input or a client that no
/// longer reads ends only its own direction. Only [`Broken`] ends both at once.
async fn forward(mut local: UnixStream, mut send: SendStream, mut recv: RecvStream) {
    let ended = {
        let (mut reader, mut writer) = local.split();
        let signals = Signals::default();
        // On an error this drops the other direction. Neither holds data that still counts then.
        tokio::try_join!(
            forward_input(&mut reader, &mut send, &signals),
            forward_output(&mut recv, &mut writer, &signals),
        )
    };
    // Each call below fails only if there is nothing left to do.
    match ended {
        Ok(_) => close_cleanly(local),
        Err(Broken) => {
            // Dropping the stream would finish it, and truncated input would look complete.
            let _ = send.reset(NO_CODE);
            let _ = recv.stop(NO_CODE);
        },
    }
}

/// Input that is still unread when a Unix socket closes gives its peer ECONNRESET instead of the end
/// of the output. That can only happen after the relay refused input. Without a reader the client's
/// writes fail, so what is left to read is finite.
fn close_cleanly(local: UnixStream) {
    let Ok(mut local) = local.into_std() else {
        return;
    };
    if local.shutdown(Shutdown::Both).is_ok() {
        // The socket is still nonblocking, so any error ends this too.
        while local.read(&mut [0; CHUNK]).is_ok_and(|len| len > 0) {}
    }
}

async fn forward_input(
    reader: &mut (impl AsyncRead + Unpin),
    send: &mut SendStream,
    signals: &Signals,
) -> Result<(), Broken> {
    let mut buffer = VecDeque::new();
    let delivered = async {
        if read_input(reader, send, &mut buffer).await? == InputEnd::ClientGone {
            signals.client_gone.notify_one();
        }
        drain(send, &mut buffer).await
    }
    .await;
    match delivered {
        Ok(()) => {
            // It fails only if the relay refuses input, which no longer matters.
            let _ = send.finish();
            Ok(())
        },
        Err(InputError::Refused) => {
            drop(buffer);
            tokio::select! {
                end = discard(reader) => {
                    if end? == InputEnd::ClientGone {
                        signals.client_gone.notify_one();
                    }
                },
                () = signals.output_ended.notified() => {},
            }
            Ok(())
        },
        Err(InputError::Broken) => Err(Broken),
    }
}

/// How a local client ended its input. Everything it wrote has been read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputEnd {
    /// It shut down its write side or closed the socket.
    Finished,
    /// It closed the socket with output unread.
    ClientGone,
}

impl InputEnd {
    /// `None` if the input goes on.
    fn of(read: io::Result<usize>) -> Result<Option<Self>, Broken> {
        match read {
            Ok(0) => Ok(Some(Self::Finished)),
            Ok(_) => Ok(None),
            // Linux returns it after all queued input. macOS reports a plain end instead, and the
            // next write of output finds that the client has gone.
            Err(error) if error.kind() == ErrorKind::ConnectionReset => Ok(Some(Self::ClientGone)),
            Err(_) => Err(Broken),
        }
    }
}

#[derive(Debug)]
enum InputError {
    /// The relay takes no more input. The output may continue.
    Refused,
    Broken,
}

impl From<Broken> for InputError {
    fn from(_: Broken) -> Self {
        Self::Broken
    }
}

/// Moves input into `buffer` and on to the stream, until the client's input ends. What is then still
/// in `buffer` has to be written. While the stream takes nothing, `buffer` grows to
/// [`INPUT_LIMIT`], and then the client has to wait.
async fn read_input(
    reader: &mut (impl AsyncRead + Unpin),
    stream: &mut (impl AsyncWrite + Unpin),
    buffer: &mut VecDeque<u8>,
) -> Result<InputEnd, InputError> {
    let mut chunk = vec![0; CHUNK];
    loop {
        let room = CHUNK.min(INPUT_LIMIT - buffer.len());
        // Either future can be dropped without losing bytes.
        tokio::select! {
            read = reader.read(&mut chunk[..room]), if room > 0 => {
                if let Ok(len) = read {
                    buffer.extend(&chunk[..len]);
                }
                if let Some(end) = InputEnd::of(read)? {
                    return Ok(end);
                }
            },
            written = write_some(stream, buffer), if !buffer.is_empty() => {
                buffer.drain(..written?);
            },
        }
    }
}

async fn drain(
    stream: &mut (impl AsyncWrite + Unpin),
    buffer: &mut VecDeque<u8>,
) -> Result<(), InputError> {
    while !buffer.is_empty() {
        let written = write_some(stream, buffer).await?;
        buffer.drain(..written);
    }
    Ok(())
}

async fn write_some(
    stream: &mut (impl AsyncWrite + Unpin),
    buffer: &VecDeque<u8>,
) -> Result<usize, InputError> {
    match stream.write(buffer.as_slices().0).await {
        Ok(0) => Err(InputError::Broken),
        Ok(written) => Ok(written),
        // Its kind is ConnectionReset, like that of a local client that has gone.
        Err(error) => match error.get_ref().and_then(|error| error.downcast_ref()) {
            Some(WriteError::Stopped(_)) => Err(InputError::Refused),
            _ => Err(InputError::Broken),
        },
    }
}

/// Keeps a client from blocking on input that the relay refuses.
async fn discard(reader: &mut (impl AsyncRead + Unpin)) -> Result<InputEnd, Broken> {
    let mut chunk = vec![0; CHUNK];
    loop {
        if let Some(end) = InputEnd::of(reader.read(&mut chunk).await)? {
            return Ok(end);
        }
    }
}

async fn forward_output(
    recv: &mut RecvStream,
    writer: &mut (impl AsyncWrite + Unpin),
    signals: &Signals,
) -> Result<(), Broken> {
    let copied = tokio::select! {
        copied = copy_output(recv, writer) => copied?,
        () = signals.client_gone.notified() => OutputEnd::Unread,
    };
    match copied {
        OutputEnd::Complete => {
            // It fails only if the client has gone.
            let _ = writer.shutdown().await;
        },
        OutputEnd::Unread => {
            // It fails only if the relay has already finished.
            let _ = recv.stop(NO_CODE);
        },
    }
    signals.output_ended.notify_one();
    Ok(())
}

enum OutputEnd {
    Complete,
    /// The client does not read any more.
    Unread,
}

/// Holds no more than one chunk, so a client that reads slowly slows the relay down.
async fn copy_output(
    recv: &mut RecvStream,
    writer: &mut (impl AsyncWrite + Unpin),
) -> Result<OutputEnd, Broken> {
    loop {
        let Some(chunk) = recv.read_chunk(CHUNK, true).await.map_err(|_| Broken)? else {
            return Ok(OutputEnd::Complete);
        };
        if writer.write_all(&chunk.bytes).await.is_err() {
            return Ok(OutputEnd::Unread);
        }
    }
}

#[cfg(test)]
#[path = "unit/helper.rs"]
mod tests;
