use yinz_runtime::session_socket::validate_socket_path;
pub use yinz_runtime::session_socket::{
    is_session_socket_name, pty_broker_socket_name, validate_session_name,
    PTY_BROKER_SOCKET_PREFIX, SESSION_CREATION_LOCK_DIR, SESSION_OWNERSHIP_DIR,
};

#[cfg(unix)]
pub fn is_ipc_socket(file_type: &std::fs::FileType) -> bool {
    use std::os::unix::fs::FileTypeExt;
    file_type.is_socket()
}

#[cfg(not(unix))]
pub fn is_ipc_socket(file_type: &std::fs::FileType) -> bool {
    file_type.is_file()
}

/// How long to keep trying to connect to a session socket.
///
/// A server whose listen backlog is full accepts no new connection and refuses
/// none either: a blocking `connect` to it never returns, and a non-blocking
/// one reports `EAGAIN` for as long as the condition lasts. That is how a
/// single wedged session hung `yinz`, `yinz ls`, `yinz attach` and even
/// `yinz kill-session` — for every unrelated session on the machine, since
/// all of them sweep the socket directory. One server observed here had leaked
/// 65,538 connections and 131,085 threads over three days, and its backlog had
/// been full ever since.
///
/// Long enough that a healthy server briefly behind on `accept` — a burst of
/// hook clients, say — is waited for rather than declared wedged, and short
/// enough that a genuinely wedged one costs a person half a second once.
pub const IPC_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// How long to wait between connect attempts while the backlog is full.
#[cfg(unix)]
const IPC_CONNECT_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);

/// Whether this kernel refuses a connection outright when the listener's backlog
/// is full.
///
/// Linux queues the connect and answers `EAGAIN`, which says exactly "the
/// backlog is full" and nothing else. The BSDs return `ECONNREFUSED` — the same
/// errno they give for a socket file whose server is gone — so on those the
/// answer carries no information on its own and can only be retried, never
/// believed. Left `false` on Linux so nothing there changes.
#[cfg(unix)]
pub(crate) const A_FULL_BACKLOG_IS_REFUSED: bool = cfg!(any(
    target_vendor = "apple",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
));

/// The address of the socket at `path`.
#[cfg(unix)]
pub(crate) fn unix_socket_address(
    path: &std::path::Path,
) -> std::io::Result<rustix::net::SocketAddrUnix> {
    validate_socket_path(path, 0)?;
    Ok(rustix::net::SocketAddrUnix::new(path)?)
}

/// Connect to an IPC socket, giving up after `IPC_CONNECT_TIMEOUT` if the peer
/// never accepts.
///
/// Done with raw syscalls rather than through `interprocess`, which cannot
/// express this case. Its `ConnectWaitMode::Timeout` connects non-blocking and
/// then polls for `POLLOUT` — but a unix socket that answered `EAGAIN` was
/// never queued at all, and polling an unconnected one returns `POLLOUT` (with
/// `POLLHUP`, and `SO_ERROR` clear) straight away. So it reports success and
/// hands back a stream that is not connected to anything, which is a worse
/// failure than the hang: it moves the error to whoever writes to it first.
///
/// `EAGAIN` here means precisely "the backlog is full", and for a unix socket
/// retrying it on the same descriptor is fine — nothing is queued to conflict
/// with. So the retry loop below waits out a server that is briefly behind on
/// `accept`, and gives up on one that is never coming back.
///
/// The deadline lives here rather than at the probe call site so that *every*
/// connect is bounded, `kill_session` included — the remedy a person is told to
/// run for a wedged session must not itself hang on it. The probe's own
/// `PROBE_TIMEOUT` covers only the reply, because it is applied to the stream
/// this function returns: it can do nothing about a connect that never returns
/// one.
/// A non-blocking `AF_UNIX` stream socket with the descriptor flags std would
/// have given it.
///
/// `std::os::unix::net::UnixStream` cannot connect non-blocking, which is the
/// one thing `ipc_connect` needs, so the socket has to be made by hand — but
/// "by hand" must not mean "with fewer guarantees". Two matter here:
///
/// - **close-on-exec.** std sets it on every socket it creates. Without it,
///   every IPC connection a client holds open is inherited by any process
///   forked while it is open — a `yinz run` child, a plugin's command — which
///   keeps the connection alive after the client is gone, and is precisely the
///   sort of leak the server's connection cap exists to survive.
/// - **portability.** `SOCK_NONBLOCK` and `SOCK_CLOEXEC` are not part of
///   `socket(2)` on apple targets; there the flags are set after the fact,
///   exactly as std does. Where the kernel does take them, they are passed
///   atomically so that no fork can slip in between.
///
/// Also as in std: `SO_NOSIGPIPE` on apple, so that writing to a server that
/// has gone away comes back as `EPIPE` rather than killing the process.
#[cfg(unix)]
pub(crate) fn nonblocking_unix_stream_socket() -> std::io::Result<std::os::fd::OwnedFd> {
    use rustix::net::{socket_with, AddressFamily, SocketFlags, SocketType};

    #[cfg(not(target_vendor = "apple"))]
    let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
    #[cfg(target_vendor = "apple")]
    let flags = SocketFlags::empty();
    let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
    #[cfg(target_vendor = "apple")]
    {
        rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
        rustix::io::ioctl_fionbio(&fd, true)?;
        rustix::net::sockopt::set_socket_nosigpipe(&fd, true)?;
    }
    Ok(fd)
}

/// Try one Unix socket connect without waiting for backlog space or retaining the stream.
#[cfg(unix)]
pub fn ipc_probe(path: &std::path::Path) -> std::io::Result<()> {
    let addr = unix_socket_address(path)?;
    let fd = nonblocking_unix_stream_socket()?;
    Ok(rustix::net::connect(&fd, &addr)?)
}

#[cfg(unix)]
pub fn ipc_connect(path: &std::path::Path) -> std::io::Result<interprocess::local_socket::Stream> {
    ipc_connect_unix(path).map(|s| interprocess::os::unix::uds_local_socket::Stream::from(s).into())
}

/// A full backlog on BSD looks like a stale socket until the deadline passes.
/// Preserve a final refusal so a session with a stale socket can be recreated.
/// A full backlog reported as WouldBlock always belongs to a live server, so a
/// timeout must leave the socket alone.
#[cfg(unix)]
fn backlog_retry_delay(
    path: &std::path::Path,
    error: std::io::Error,
    refused_on_full: bool,
    remaining: std::time::Duration,
) -> std::io::Result<std::time::Duration> {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::ConnectionRefused if refused_on_full && !remaining.is_zero() => {},
        ErrorKind::WouldBlock if remaining.is_zero() => {
            return Err(std::io::Error::new(
                ErrorKind::TimedOut,
                format!(
                    "the server at {} did not accept the connection within \
                     {IPC_CONNECT_TIMEOUT:?}; its backlog is full",
                    path.display()
                ),
            ));
        },
        ErrorKind::WouldBlock => {},
        _ => return Err(error),
    }
    Ok(IPC_CONNECT_RETRY_INTERVAL.min(remaining))
}

/// Connect with the IPC backlog deadline and return a stream supporting half-close.
#[cfg(unix)]
pub fn ipc_connect_unix(path: &std::path::Path) -> std::io::Result<std::os::unix::net::UnixStream> {
    let addr = unix_socket_address(path)?;
    let fd = nonblocking_unix_stream_socket()?;

    let deadline = std::time::Instant::now() + IPC_CONNECT_TIMEOUT;
    while let Err(err) = rustix::net::connect(&fd, &addr) {
        if err == rustix::io::Errno::INTR {
            continue;
        }
        let delay = backlog_retry_delay(
            path,
            err.into(),
            A_FULL_BACKLOG_IS_REFUSED,
            deadline.saturating_duration_since(std::time::Instant::now()),
        )?;
        std::thread::sleep(delay);
    }

    // Every caller expects blocking reads and writes; the socket was only made
    // non-blocking so that the connect above could be bounded.
    let stream = std::os::unix::net::UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

#[cfg(unix)]
pub fn ipc_bind(path: &std::path::Path) -> std::io::Result<interprocess::local_socket::Listener> {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    validate_socket_path(path, 0)?;
    let fs_name = path.to_fs_name::<GenericFilePath>()?;
    ListenerOptions::new().name(fs_name).create_sync()
}

#[cfg(all(test, unix))]
#[path = "unit/socket_address.rs"]
mod socket_address;
