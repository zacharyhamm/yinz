use super::*;
use crate::{
    client,
    endpoint::tests::{connect, within, LOOPBACK},
    server, Identity,
};
use quinn::{Connection, Endpoint, VarInt};
use std::{
    io::{ErrorKind, Read, Write},
    os::unix::net::UnixStream as BlockingStream,
    time::Duration,
};
use tokio::task::JoinHandle;

/// More than two Unix sockets' buffers hold, and less than Quinn's stream window. A client can send
/// it all and have it acknowledged while the session reads nothing.
pub(crate) const INPUT_LEN: usize = 1_000_000;
/// More than the client lets a session send while it reads nothing.
const TOO_MUCH_OUTPUT: usize = 8_000_000;
/// No test depends on how long anything takes.
const HANG: Duration = Duration::from_secs(60);
const DONE: VarInt = VarInt::from_u32(0);

/// The length of the repeated block is prime, so bytes that are lost or moved do not match.
pub(crate) fn input(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

/// Acts as a session that is behind when its client leaves: it reads nothing until its own write has
/// ended, which it does only once the bridge has released it. Returns what it could then read before
/// the end of its input.
pub(crate) fn read_after_the_client_left(mut session: BlockingStream) -> Vec<u8> {
    session.set_nonblocking(false).unwrap();
    session.set_read_timeout(Some(HANG)).unwrap();
    session.set_write_timeout(Some(HANG)).unwrap();
    let written = session.write_all(&vec![7; TOO_MUCH_OUTPUT]);
    if READ_SHUTDOWN_RELEASES_WRITER {
        let error = written.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
    } else {
        // All of it, although the client took less: the bridge has read and discarded the rest.
        written.unwrap();
    }
    let mut input = Vec::new();
    session.read_to_end(&mut input).unwrap();
    // The bridge closes the socket once the input is delivered.
    let error = loop {
        if let Err(error) = session.write_all(&[7; 4096]) {
            break error;
        }
    };
    assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
    input
}

/// A client's stream, bridged to a session.
struct Bridged {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
    session: UnixStream,
    bridge: JoinHandle<()>,
    /// Dropping the last handle to a connection closes it, and discards what is still on its way.
    _accepted: Connection,
    _endpoints: [Endpoint; 2],
}

impl Bridged {
    async fn start() -> Self {
        let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());
        let server = server(LOOPBACK, server_id, client_pin).unwrap();
        let client = client(LOOPBACK, client_id, server_pin).unwrap();
        let (accepted, connected) = connect(&server, &client).await;
        let (accepted, connection) = (accepted.unwrap(), connected.unwrap());
        let (mut send, recv) = connection.open_bi().await.unwrap();
        // The server learns of the stream from its first byte.
        send.write_all(b"!").await.unwrap();
        let (to_client, from_client) = within("the stream", accepted.accept_bi()).await.unwrap();
        let (mut session, socket) = UnixStream::pair().unwrap();
        let bridge = tokio::spawn(bridge(socket, to_client, from_client));
        let mut first = [0];
        within("the first byte", session.read_exact(&mut first))
            .await
            .unwrap();
        assert_eq!(&first, b"!");
        Self {
            connection,
            send,
            recv,
            session,
            bridge,
            _accepted: accepted,
            _endpoints: [server, client],
        }
    }
}

async fn read_to_end(session: &mut (impl AsyncReadExt + Unpin)) -> Vec<u8> {
    let mut bytes = Vec::new();
    within("the end of the input", session.read_to_end(&mut bytes))
        .await
        .unwrap();
    bytes
}

#[tokio::test]
async fn output_still_flows_after_the_client_has_finished() {
    let mut test = Bridged::start().await;
    test.send.write_all(b"request").await.unwrap();
    test.send.finish().unwrap();
    assert_eq!(read_to_end(&mut test.session).await, b"request");

    // Written only after the end of the input was seen.
    let output = input(INPUT_LEN);
    let (written, received) = within("the output", async {
        tokio::join!(
            async {
                test.session.write_all(&output).await?;
                test.session.shutdown().await
            },
            test.recv.read_to_end(INPUT_LEN)
        )
    })
    .await;
    written.unwrap();
    assert!(received.unwrap() == output);
    within("the bridge", test.bridge).await.unwrap();
}

#[tokio::test]
async fn input_still_flows_after_the_session_has_finished() {
    let mut test = Bridged::start().await;
    test.session.write_all(b"goodbye").await.unwrap();
    test.session.shutdown().await.unwrap();
    let output = within("the output", test.recv.read_to_end(100)).await;
    assert_eq!(output.unwrap(), b"goodbye");

    // Written only after the end of the output was seen.
    let sent = input(INPUT_LEN);
    let (written, received) = tokio::join!(
        async {
            test.send.write_all(&sent).await.unwrap();
            test.send.finish()
        },
        read_to_end(&mut test.session)
    );
    written.unwrap();
    assert!(received == sent);
    within("the bridge", test.bridge).await.unwrap();
}

/// The session's kernel reports an error instead of the end of its output here. The client must get
/// the last message and a normal end all the same.
#[tokio::test]
async fn a_session_that_closes_with_unread_input_still_delivers_its_last_bytes() {
    let mut test = Bridged::start().await;
    // The bridge writes this at once, so the rest is waiting when the first byte arrives.
    test.send.write_all(b"unread").await.unwrap();
    within("the input", test.session.read_u8()).await.unwrap();
    test.session.write_all(b"exit message").await.unwrap();
    drop(test.session);
    let output = within("the output", test.recv.read_to_end(100)).await;
    assert_eq!(output.unwrap(), b"exit message");

    // The client learns that its input has nowhere to go.
    let stopped = within("the stop", async {
        while test.send.write_all(b"more").await.is_ok() {}
        test.send.stopped().await
    })
    .await;
    assert_eq!(stopped.unwrap(), Some(SESSION_UNAVAILABLE));
    within("the bridge", test.bridge).await.unwrap();
}

#[tokio::test]
async fn a_client_that_leaves_at_once_still_delivers_its_last_bytes() {
    let mut test = Bridged::start().await;
    test.session.write_all(b"never read").await.unwrap();
    test.send.write_all(b"last command").await.unwrap();
    test.send.finish().unwrap();
    test.recv.stop(DONE).unwrap();
    assert_eq!(read_to_end(&mut test.session).await, b"last command");
    within("the bridge", test.bridge).await.unwrap();
}

/// Nothing is written on either side, so only the client's stop can end the bridge.
#[tokio::test]
async fn a_client_that_stops_reading_ends_an_idle_bridge() {
    let mut test = Bridged::start().await;
    test.send.finish().unwrap();
    test.recv.stop(DONE).unwrap();
    within("the bridge", test.bridge).await.unwrap();
    let error = test.session.write_all(b"anyone?").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
}

#[tokio::test]
async fn a_lost_connection_wakes_a_blocked_session_and_keeps_its_input() {
    let mut test = Bridged::start().await;
    let session = test.session.into_std().unwrap();
    let session = tokio::task::spawn_blocking(move || read_after_the_client_left(session));
    let sent = input(INPUT_LEN);
    within("the acknowledgement", async {
        test.send.write_all(&sent).await.unwrap();
        test.send.finish().unwrap();
        assert_eq!(test.send.stopped().await.unwrap(), None);
    })
    .await;
    test.connection.close(DONE, b"");
    let received = within("the session", session).await.unwrap();
    assert!(received == sent, "received {} bytes", received.len());
    within("the bridge", test.bridge).await.unwrap();
}
