//! Copies one QUIC stream to and from one connection on the session's Unix socket.
//!
//! The local helper does not use this. It also buffers input during an outage, and it resets a stream
//! that fails, where this one delivers whatever has arrived.

use std::{io, net::Shutdown, os::fd::AsFd, pin::pin};

use quinn::{RecvStream, SendStream};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        unix::{ReadHalf, WriteHalf},
        UnixStream,
    },
    sync::Notify,
};

use crate::relay::SESSION_UNAVAILABLE;

/// How much each direction holds between a read and the write that follows it. Everything else that
/// waits is in the kernel's socket buffers or within QUIC's flow-control window.
const BUFFER_LEN: usize = 16 * 1024;

/// Whether shutting down a Unix socket's read side wakes a peer that is blocked in a write, and makes
/// its writes fail with `EPIPE`. Linux does both. macOS does neither: a blocked write stays blocked.
const READ_SHUTDOWN_RELEASES_WRITER: bool = !cfg!(target_vendor = "apple");

/// Copies bytes between `socket` and the QUIC stream until both directions have ended.
///
/// It returns before the client has received everything, so the caller must keep the
/// [`quinn::Connection`]. Dropping the last handle closes the connection and discards the rest.
///
/// Each direction ends by itself, and an error in one never cancels the other. Ending both at once,
/// as `tokio::io::copy_bidirectional` does on an error, could lose a session's final message or a
/// client's last command.
///
/// - From the client: when the stream is finished or reset, or the connection is lost, the socket's
///   write side is shut down. Quinn reports a lost connection only after it has handed over every
///   byte that had arrived, so those bytes are written first. If the session no longer reads, the
///   client's stream is stopped with [`SESSION_UNAVAILABLE`].
/// - From the session: at the end of its output the stream is finished. A read error also finishes
///   it, because a reset would discard bytes that the client has not received yet. A session that
///   closes with unread input causes such an error after its last bytes.
/// - When the client stops the stream or the connection is lost, a session that is blocked in a write
///   is released, so that it can read the rest of its input. How depends on the system.
///
/// On Linux the socket's read side is shut down. The session's writes then fail with `EPIPE`, as they
/// do when a local client has gone.
///
/// On macOS a read shutdown does not do that, and only closing the socket does. Closing it at once
/// would lose the input that has not been written yet. So the session's output is read and discarded
/// until the other direction has ended, and then the socket is closed. Until then the session's
/// writes succeed although nobody reads them. Input that the session has not read by the time of the
/// close stays readable.
///
/// Nothing here limits how long that lasts. It ends with the client's input: when the stream is
/// finished or reset, or the connection is lost, and what had arrived has been written. If the
/// session does not read, the relay's drain limit ends it, but only after the connection has ended.
/// While the connection lives, a session that keeps writing and never reads its input is drained for
/// as long, where Linux gives it `EPIPE`. A time limit would be wrong, because a client may stop
/// reading and go on writing.
pub async fn bridge(mut socket: UnixStream, send: SendStream, recv: RecvStream) {
    let (from_session, to_session) = socket.split();
    let input_ended = Notify::new();
    tokio::join!(
        async {
            client_to_session(recv, to_session).await;
            // Kept for `session_to_client` if it is not waiting yet.
            input_ended.notify_one();
        },
        session_to_client(from_session, send, &input_ended)
    );
}

async fn client_to_session(mut recv: RecvStream, mut socket: WriteHalf<'_>) {
    let mut buffer = vec![0; BUFFER_LEN];
    while let Ok(Some(len)) = recv.read(&mut buffer).await {
        if socket.write_all(&buffer[..len]).await.is_err() {
            // It fails only if the stream has already ended.
            let _ = recv.stop(SESSION_UNAVAILABLE);
            return;
        }
    }
    // It fails only if the session has already gone.
    let _ = socket.shutdown().await;
}

async fn session_to_client(mut socket: ReadHalf<'_>, mut send: SendStream, input_ended: &Notify) {
    let mut buffer = vec![0; BUFFER_LEN];
    // The session may be silent when the client leaves, so a failed write is not enough to notice.
    let mut client_left = pin!(send.stopped());
    loop {
        let read = tokio::select! {
            read = socket.read(&mut buffer) => read,
            _ = &mut client_left => break,
        };
        match read {
            Ok(len) if len > 0 => {
                if send.write_all(&buffer[..len]).await.is_err() {
                    break;
                }
            },
            Ok(_) | Err(_) => {
                // It fails only if the client has already stopped the stream.
                let _ = send.finish();
                return;
            },
        }
    }
    // The client has left.
    if !READ_SHUTDOWN_RELEASES_WRITER {
        tokio::select! {
            () = input_ended.notified() => {},
            () = discard(&mut socket, &mut buffer) => {},
        }
    } else if shut_down_reads(&socket).is_ok() {
        // Closing a Unix socket that holds unread bytes gives the peer an error in place of the end
        // of its input. Nothing can be added now, so this ends without waiting for the session.
        discard(&mut socket, &mut buffer).await;
    }
}

/// Reads until the end of the output or an error.
async fn discard(socket: &mut ReadHalf<'_>, buffer: &mut [u8]) {
    while matches!(socket.read(buffer).await, Ok(len) if len > 0) {}
}

/// Tokio has no call for this, but a shutdown applies to every descriptor of the socket.
fn shut_down_reads(socket: &ReadHalf<'_>) -> io::Result<()> {
    let socket = socket.as_ref().as_fd().try_clone_to_owned()?;
    std::os::unix::net::UnixStream::from(socket).shutdown(Shutdown::Read)
}

#[cfg(test)]
#[path = "unit/bridge.rs"]
pub(crate) mod tests;
