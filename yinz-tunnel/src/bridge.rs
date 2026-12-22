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
};

use crate::relay::SESSION_UNAVAILABLE;

/// How much each direction holds between a read and the write that follows it. Everything else that
/// waits is in the kernel's socket buffers or within QUIC's flow-control window.
const BUFFER_LEN: usize = 16 * 1024;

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
/// - When the client stops the stream or the connection is lost, the socket's read side is shut
///   down. The session's writes then fail with `EPIPE`, as they do when a local client has gone. A
///   session that is blocked in a write wakes up and can read the rest of its input.
///
/// That a read shutdown wakes a blocked writer and makes its write fail has been verified on Linux
/// only. On a system where it does not, such a write lasts until the socket is closed, which happens
/// when the other direction has ended too.
pub async fn bridge(mut socket: UnixStream, send: SendStream, recv: RecvStream) {
    let (from_session, to_session) = socket.split();
    tokio::join!(
        client_to_session(recv, to_session),
        session_to_client(from_session, send)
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

async fn session_to_client(mut socket: ReadHalf<'_>, mut send: SendStream) {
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
    if shut_down_reads(&socket).is_ok() {
        // Closing a Unix socket that holds unread bytes gives the peer an error in place of the end
        // of its input. Nothing can be added now, so this ends without waiting for the session.
        while matches!(socket.read(&mut buffer).await, Ok(len) if len > 0) {}
    }
}

/// Tokio has no call for this, but a shutdown applies to every descriptor of the socket.
fn shut_down_reads(socket: &ReadHalf<'_>) -> io::Result<()> {
    let socket = socket.as_ref().as_fd().try_clone_to_owned()?;
    std::os::unix::net::UnixStream::from(socket).shutdown(Shutdown::Read)
}

#[cfg(test)]
#[path = "unit/bridge.rs"]
pub(crate) mod tests;
