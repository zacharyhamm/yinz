use super::*;
use yinz_test_support::Watched;

use std::io::{Read as _, Write};
use std::os::unix::net::UnixStream;

use crate::pty_host::protocol::WireWinsize;
use crate::pty_host::remote::protocol::{write_control, write_output, ServerToBrokerMsg};

fn reader_pair() -> (RemoteReader, Arc<RemoteConn>, UnixStream) {
    let (ours, theirs) = UnixStream::pair().expect("socketpair failed");
    let for_conn = ours.try_clone().expect("clone failed");
    let conn = Arc::new(
        RemoteConn::new(
            for_conn,
            "build-box".to_owned(),
            "tok".to_owned(),
            RunCommand::default(),
            None,
        )
        .expect("conn failed"),
    );
    let reader = RemoteReader::new(conn.clone(), ours).expect("reader failed");
    (reader, conn, theirs)
}

fn send(peer: &mut UnixStream, bytes: &[u8]) {
    peer.write_all(bytes).expect("peer write failed");
    peer.flush().expect("peer flush failed");
}

async fn read_to_string(reader: &mut RemoteReader, want: usize) -> String {
    let mut got = Vec::new();
    while got.len() < want {
        let mut buf = [0u8; 1024];
        let n = reader.read(&mut buf).await.expect("read failed");
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    String::from_utf8_lossy(&got).into_owned()
}

#[tokio::test]
async fn output_frames_arrive_as_plain_pty_bytes() {
    let (mut reader, _conn, mut peer) = reader_pair();
    let mut framed = Vec::new();
    write_output(&mut framed, b"hello ").expect("frame failed");
    write_output(&mut framed, b"world").expect("frame failed");
    send(&mut peer, &framed);

    assert_eq!(read_to_string(&mut reader, 11).await, "hello world");
}

#[tokio::test]
async fn accepted_input_and_control_drain_without_another_write() {
    let (mut reader, conn, mut peer) = reader_pair();
    let read = tokio::spawn(async move { reader.read(&mut [0; 16]).await });
    // Let the reader start waiting for output before input makes the socket full.
    tokio::task::yield_now().await;
    let payload = vec![b'x'; 64 * 1024];
    let mut accepted = 0;
    loop {
        let count = conn.write_input(&payload).unwrap();
        accepted += count;
        if count == 0 {
            break;
        }
    }
    assert!(conn.has_pending_writes());
    let size = WireWinsize {
        cols: 120,
        rows: 40,
        width_in_pixels: 0,
        height_in_pixels: 0,
    };
    conn.resize(size).unwrap();
    let peer = tokio::task::spawn_blocking(move || {
        peer.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut delivered = 0;
        let mut resized = false;
        while delivered < accepted || !resized {
            match protocol::read_frame(&mut peer).unwrap().unwrap() {
                Frame::Input(bytes) => {
                    assert!(bytes.iter().all(|byte| *byte == b'x'));
                    delivered += bytes.len();
                },
                frame @ Frame::Control(_) => {
                    assert_eq!(
                        frame.decode_control::<ServerToBrokerMsg>().unwrap(),
                        ServerToBrokerMsg::Resize(size)
                    );
                    resized = true;
                },
                other => panic!("unexpected frame: {other:?}"),
            }
        }
        assert_eq!(delivered, accepted);
        write_control(
            &mut peer,
            &BrokerToServerMsg::ChildExited { status: Some(0) },
        )
        .unwrap();
    });
    peer.await.unwrap();
    assert_eq!(read.await.unwrap().unwrap(), 0);
}

#[tokio::test]
async fn gaps_between_replay_chunks_advance_offsets_without_counting_notices() {
    let (mut reader, conn, mut peer) = reader_pair();
    let mut framed = Vec::new();
    write_output(&mut framed, b"before").unwrap();
    for (dropped, output) in [(4096, "after"), (10, "tail"), (0, "end")] {
        write_control(&mut framed, &BrokerToServerMsg::OutputGap { dropped }).unwrap();
        write_output(&mut framed, output.as_bytes()).unwrap();
    }
    write_control(
        &mut framed,
        &BrokerToServerMsg::ChildExited { status: Some(0) },
    )
    .unwrap();
    send(&mut peer, &framed);

    assert_eq!(read_to_string(&mut reader, 6).await, "before");
    let mut received = 6;
    assert_eq!(conn.received(), received);
    for (dropped, output) in [(4096, "after"), (10, "tail"), (0, "end")] {
        received += dropped;
        if dropped > 0 {
            let notice = format!(
                "\x1b[2J\x1b[H\x1b[33m── reconnected; {dropped} bytes of output were lost ──\x1b[0m\r\n"
            );
            for expected in notice.bytes() {
                let mut byte = [0];
                assert_eq!(reader.read(&mut byte).await.unwrap(), 1);
                assert_eq!(byte[0], expected);
                assert_eq!(conn.received(), received, "a notice is not remote output");
            }
        }
        for expected in output.bytes() {
            let mut byte = [0];
            assert_eq!(reader.read(&mut byte).await.unwrap(), 1);
            assert_eq!(byte[0], expected);
            received += 1;
            assert_eq!(conn.received(), received);
        }
    }
    assert_eq!(reader.read(&mut [0]).await.unwrap(), 0);
}

/// Frames are split across reads routinely over a network, so the decoder must
/// hold a partial frame rather than mistaking it for a corrupt one.
#[tokio::test]
async fn a_frame_split_across_reads_is_reassembled() {
    let (mut reader, _conn, mut peer) = reader_pair();
    let mut framed = Vec::new();
    write_output(&mut framed, b"split payload").expect("frame failed");

    let (head, tail) = framed.split_at(5);
    send(&mut peer, head);
    let head = head.to_vec();
    let tail = tail.to_vec();
    let handle = tokio::task::spawn_blocking(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = head;
        send(&mut peer, &tail);
        peer
    });

    assert_eq!(read_to_string(&mut reader, 13).await, "split payload");
    handle.await.expect("peer task failed");
}

/// The rule this whole type exists to enforce. `TerminalBytes` reads `Ok(0)` as
/// EOF and tears the pane down, killing the child — so a transport failure must
/// surface as an error instead, leaving the still-running remote process alone.
#[tokio::test]
async fn a_transport_loss_is_not_reported_as_a_child_exit() {
    let (mut reader, conn, peer) = reader_pair();
    drop(peer);

    let mut buf = [0u8; 64];
    let err = reader
        .read(&mut buf)
        .await
        .expect_err("a transport loss must not look like EOF");
    assert_eq!(err.kind(), std::io::ErrorKind::ConnectionReset);
    assert!(conn.transport_lost());
    assert_eq!(
        conn.child_exit(),
        None,
        "no exit status should be invented for a dropped connection"
    );
}

/// The other half of the same rule: a real exit *is* EOF, so the pane closes
/// normally and `quit_cb` fires with the true status.
#[tokio::test]
async fn a_reported_child_exit_ends_the_stream_cleanly() {
    let (mut reader, conn, mut peer) = reader_pair();
    let mut framed = Vec::new();
    write_output(&mut framed, b"bye").expect("frame failed");
    write_control(
        &mut framed,
        &BrokerToServerMsg::ChildExited { status: Some(130) },
    )
    .expect("frame failed");
    send(&mut peer, &framed);
    drop(peer);

    // The child's last output is delivered before the EOF, not discarded with it.
    assert_eq!(read_to_string(&mut reader, 3).await, "bye");
    let mut buf = [0u8; 64];
    assert_eq!(reader.read(&mut buf).await.expect("read failed"), 0);
    assert_eq!(conn.child_exit(), Some(Some(130)));
}

/// A recorder for what the pane's end was reported as, and how often.
fn exit_recorder() -> (Arc<Mutex<Vec<Option<i32>>>>, QuitCb) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let cb: QuitCb = Box::new(move |_pane_id, status, _cmd| {
        sink.lock().expect("poisoned").push(status);
    });
    (seen, cb)
}

/// `TerminalBytes::listen` only breaks its loop at `Ok(0)`; the instruction that
/// actually retires the pane comes from this callback and nowhere else. A remote
/// pane that never fires it sits on screen, dead, until the user closes it.
#[tokio::test]
async fn a_child_exit_is_reported_to_the_pty_thread() {
    let (reader, _conn, mut peer) = reader_pair();
    let (seen, cb) = exit_recorder();
    let mut reader = reader.on_exit(TerminalId::new(7), RunCommand::default(), cb);

    let mut framed = Vec::new();
    write_control(
        &mut framed,
        &BrokerToServerMsg::ChildExited { status: Some(3) },
    )
    .expect("frame failed");
    send(&mut peer, &framed);
    drop(peer);

    let mut buf = [0u8; 64];
    assert_eq!(reader.read(&mut buf).await.expect("read failed"), 0);
    assert_eq!(
        *seen.lock().expect("poisoned"),
        vec![Some(3)],
        "the child's exit never reached the pty thread, so nothing will close the pane"
    );
}

/// A pane that has no way back has ended just as surely as if its child had exited,
/// and has to be reported the same way — with no status, exactly as a dead
/// supervisor is reported on the local path.
#[tokio::test]
async fn a_loss_without_a_way_to_reconnect_is_reported_as_the_end_of_the_pane() {
    let (reader, _conn, peer) = reader_pair();
    let (seen, cb) = exit_recorder();
    // No reconnector, so the first transport loss is terminal.
    let mut reader = reader.on_exit(TerminalId::new(7), RunCommand::default(), cb);
    drop(peer);

    let mut buf = [0u8; 64];
    reader
        .read(&mut buf)
        .await
        .expect_err("an unreconnectable transport loss must surface as an error");
    assert_eq!(
        *seen.lock().expect("poisoned"),
        vec![None],
        "a pane that can never come back was left on screen with nothing to close it"
    );
}

/// Two exits would close a pane twice, and the second may land on whatever pane
/// has since taken the id.
#[tokio::test]
async fn the_end_of_a_pane_is_reported_only_once() {
    let (reader, _conn, mut peer) = reader_pair();
    let (seen, cb) = exit_recorder();
    let mut reader = reader.on_exit(TerminalId::new(7), RunCommand::default(), cb);

    let mut framed = Vec::new();
    write_control(
        &mut framed,
        &BrokerToServerMsg::ChildExited { status: None },
    )
    .expect("frame failed");
    send(&mut peer, &framed);
    drop(peer);

    let mut buf = [0u8; 64];
    for _ in 0..3 {
        assert_eq!(reader.read(&mut buf).await.expect("read failed"), 0);
    }
    assert_eq!(
        seen.lock().expect("poisoned").len(),
        1,
        "the pane's end was reported more than once"
    );
}

/// Status is cached from the broker's own machine, because the local server
/// cannot inspect a process it does not have.
#[tokio::test]
async fn a_status_report_updates_the_cache_without_disturbing_the_stream() {
    let (mut reader, conn, mut peer) = reader_pair();
    let mut framed = Vec::new();
    write_control(
        &mut framed,
        &BrokerToServerMsg::StatusReport {
            resolved_theme: None,
            detected_theme: Some(yinz_types::agent::theme::DetectedAgentTheme {
                launch_id: "detected:remote".into(),
                provider: "claude".into(),
                snapshot: None,
            }),
            child_group_terminated: false,
            cwd: Some("/home/me/work".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: Some(vec!["claude".to_owned()]),
        },
    )
    .expect("frame failed");
    write_output(&mut framed, b"prompt$ ").expect("frame failed");
    send(&mut peer, &framed);

    assert_eq!(read_to_string(&mut reader, 8).await, "prompt$ ");
    let status = conn.status();
    assert_eq!(
        status.detected_theme.as_ref().unwrap().launch_id,
        "detected:remote"
    );
    assert_eq!(
        conn.take_theme_change(),
        Some(status.detected_theme.clone())
    );
    assert!(conn.take_theme_change().is_none());
    assert_eq!(status.cwd.as_deref(), Some("/home/me/work"));
    assert_eq!(status.foreground_argv, Some(vec!["claude".to_owned()]));
}

/// An agent's hook event is an event, not state: it goes to the callback at
/// once, without touching the byte stream the pane renders.
#[tokio::test]
async fn an_agent_report_control_frame_reaches_the_callback() {
    let (reader, _conn, mut peer) = reader_pair();
    let seen: Arc<Mutex<Vec<(TerminalId, String, String)>>> = Arc::new(Mutex::new(vec![]));
    let sink = seen.clone();
    let mut reader = reader
        .on_exit(
            TerminalId::new(7),
            RunCommand::default(),
            Box::new(|_, _, _| {}),
        )
        .on_agent_report(Arc::new(move |terminal_id, kind, json| {
            sink.lock()
                .expect("poisoned")
                .push((terminal_id, kind, json));
        }));
    let mut framed = Vec::new();
    write_control(
        &mut framed,
        &BrokerToServerMsg::AgentReport {
            kind: "claude".to_owned(),
            json: r#"{"hook_event_name":"Stop"}"#.to_owned(),
        },
    )
    .expect("frame failed");
    write_output(&mut framed, b"prompt$ ").expect("frame failed");
    send(&mut peer, &framed);

    assert_eq!(read_to_string(&mut reader, 8).await, "prompt$ ");
    assert_eq!(
        seen.lock()
            .expect("poisoned")
            .iter()
            .map(|(id, kind, json)| {
                (
                    *id,
                    kind.clone(),
                    serde_json::from_str::<serde_json::Value>(json).expect("valid report JSON"),
                )
            })
            .collect::<Vec<_>>(),
        vec![(
            TerminalId::new(7),
            "claude".to_owned(),
            serde_json::json!({"hook_event_name": "Stop"})
        )]
    );
}

/// A caller's buffer is whatever size it is; a frame larger than it must be
/// handed over across several reads rather than truncated.
#[tokio::test]
async fn output_larger_than_the_callers_buffer_is_not_truncated() {
    let (mut reader, _conn, mut peer) = reader_pair();
    let payload = vec![b'z'; 4096];
    let mut framed = Vec::new();
    write_output(&mut framed, &payload).expect("frame failed");
    send(&mut peer, &framed);

    let mut got = Vec::new();
    while got.len() < payload.len() {
        let mut buf = [0u8; 100];
        let n = reader.read(&mut buf).await.expect("read failed");
        assert!(n > 0, "unexpected EOF part way through a payload");
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, payload);
}

// ---- reconnect ----
//
// The point of all of this: a dropped link must not end a pane whose process is
// still running on the other machine.

use crate::pty_host::remote::conn::{Reconnected, Reconnector, ResumeRefusedError};
use crate::pty_host::remote::protocol::ResumeRefusal;
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;

/// Hands back a fresh socketpair each time, and tells the test about it so it
/// can play the broker on the other end.
struct TestReconnector {
    peers: mpsc::Sender<UnixStream>,
    dropped: u64,
    at_least: std::sync::atomic::AtomicBool,
    /// The `received` value each reconnect was asked to resume from — the number
    /// a real broker would replay from.
    seen: Mutex<Vec<u64>>,
    fail_first: Mutex<u32>,
    /// What the broker answers when the link is up again, if it refuses.
    refusal: Mutex<Option<ResumeRefusal>>,
}

impl Reconnector for TestReconnector {
    fn reconnect(
        &self,
        _host: &str,
        _pane_token: &str,
        received: u64,
    ) -> yinz_runtime::errors::prelude::Result<Reconnected> {
        {
            let mut fails = self.fail_first.lock().unwrap();
            if *fails > 0 {
                *fails -= 1;
                return Err(yinz_runtime::errors::prelude::anyhow!("still down"));
            }
        }
        if let Some(kind) = *self.refusal.lock().unwrap() {
            return Err(ResumeRefusedError {
                kind,
                message: "build-box would not give this pane back".to_owned(),
            }
            .into());
        }
        self.seen.lock().unwrap().push(received);
        let (ours, theirs) = UnixStream::pair().expect("socketpair failed");
        let read_socket = ours.try_clone().expect("clone failed");
        self.peers.send(theirs).expect("peer send failed");
        Ok(Reconnected {
            at_least: self.at_least.load(std::sync::atomic::Ordering::SeqCst),
            windows_input: false,
            write_socket: ours,
            read_socket,
            dropped: self.dropped,
        })
    }
}

type ReconnectingPair = (
    RemoteReader,
    Arc<RemoteConn>,
    UnixStream,
    mpsc::Receiver<UnixStream>,
    Arc<TestReconnector>,
);

fn reconnecting_pair(dropped: u64, fail_first: u32) -> ReconnectingPair {
    let (ours, theirs) = UnixStream::pair().expect("socketpair failed");
    let for_conn = ours.try_clone().expect("clone failed");
    let (peer_tx, peer_rx) = mpsc::channel();
    let reconnector = Arc::new(TestReconnector {
        peers: peer_tx,
        dropped,
        at_least: Default::default(),
        seen: Mutex::new(Vec::new()),
        fail_first: Mutex::new(fail_first),
        refusal: Mutex::new(None),
    });
    let conn = Arc::new(
        RemoteConn::new(
            for_conn,
            "build-box".to_owned(),
            "tok".to_owned(),
            RunCommand::default(),
            Some(reconnector.clone() as Arc<dyn Reconnector>),
        )
        .expect("conn failed"),
    );
    let reader = RemoteReader::new(conn.clone(), ours).expect("reader failed");
    (reader, conn, theirs, peer_rx, reconnector)
}

/// Serve replayed bytes on whichever socket the next reconnect produces.
fn answer_next_reconnect(peer_rx: mpsc::Receiver<UnixStream>, replay: &'static [u8]) {
    std::thread::spawn(move || {
        if let Ok(mut peer) = peer_rx.recv_timeout(std::time::Duration::from_secs(10)) {
            let mut framed = Vec::new();
            write_output(&mut framed, replay).expect("frame failed");
            let _ = peer.write_all(&framed);
            let _ = peer.flush();
            // Hold the socket open, or the reader would see another EOF.
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    });
}

#[tokio::test]
async fn a_dropped_link_reconnects_instead_of_ending_the_pane() {
    let (mut reader, conn, mut peer, peer_rx, _rc) = reconnecting_pair(0, 0);
    let mut framed = Vec::new();
    write_output(&mut framed, b"before").expect("frame failed");
    send(&mut peer, &framed);
    assert_eq!(read_to_string(&mut reader, 6).await, "before");

    answer_next_reconnect(peer_rx, b"after");
    drop(peer);

    // Everything from here is the reconnect: a notice, then the pane's output
    // again. Crucially, not `Ok(0)` and not an error.
    let mut got = String::new();
    while !got.contains("after") {
        let mut buf = [0u8; 256];
        let n = reader
            .read(&mut buf)
            .await
            .expect("a dropped link must not end the pane");
        assert!(n > 0, "a dropped link must not look like EOF");
        got.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert!(
        got.contains("disconnected"),
        "the user should be told: {got}"
    );
    assert!(
        got.contains("reconnected"),
        "and told when it came back: {got}"
    );
    assert_eq!(
        conn.child_exit(),
        None,
        "no exit status may be invented for a transport failure"
    );
}

/// A resize made while the link was down never reached the broker: the send
/// failed on a broken connection and the outbound queues were cleared behind it.
/// Nothing else will ever mention it either — the size is only sent when it
/// changes — so the reconnect has to, or the remote application keeps drawing at
/// the old shape inside a grid that has since changed.
#[tokio::test]
async fn a_resize_made_during_an_outage_is_sent_again_on_reconnect() {
    let (mut reader, conn, peer, peer_rx, _rc) = reconnecting_pair(0, 0);
    conn.resize(WireWinsize {
        cols: 80,
        rows: 24,
        width_in_pixels: 0,
        height_in_pixels: 0,
    })
    .expect("the first resize goes over a healthy link");

    // The link dies, and the user reshapes the window while it is down.
    drop(peer);
    // The reconnect is picked up on a helper thread and handed back through a `Watched`, so the
    // wait below is for the socket actually arriving rather than for a duration. The two used to
    // disagree - the helper allowed 10s, the main flow gave up after ~5 and then read the slot -
    // so a reconnect landing in between failed the test with "never produced a socket".
    let taken: Watched<Option<UnixStream>> = Watched::default();
    let sink = taken.clone();
    std::thread::spawn(move || {
        if let Ok(peer) = peer_rx.recv_timeout(yinz_test_support::default_timeout()) {
            *sink.lock() = Some(peer);
        }
    });

    // The outage is announced before the first try to end it.
    read_until(&mut reader, "disconnected").await;
    let read = read_until(&mut reader, "reconnected");
    tokio::pin!(read);
    // Resize into the outage: `last_size` records it, the send cannot land.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let _ = conn.resize(WireWinsize {
        cols: 120,
        rows: 40,
        width_in_pixels: 0,
        height_in_pixels: 0,
    });
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), &mut read).await;

    // Whatever the broker is told after the reconnect must include the new size.
    taken.wait_until(
        "the reconnect to produce a socket",
        yinz_test_support::default_timeout(),
        |slot| slot.is_some().then_some(()),
    );
    let mut peer = taken.lock().take().expect("just waited for it to arrive");
    peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .expect("failed to set a read timeout");
    let mut seen = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = peer.read(&mut chunk) {
        if n == 0 {
            break;
        }
        seen.extend_from_slice(&chunk[..n]);
        if seen.len() > 2048 {
            break;
        }
    }
    let resized_to_the_new_size = std::iter::successors(Some(seen.as_slice()), |rest| {
        protocol::try_decode_frame(rest)
            .ok()
            .flatten()
            .map(|(_, consumed)| &rest[consumed..])
    })
    .filter_map(|rest| protocol::try_decode_frame(rest).ok().flatten())
    .any(|(frame, _)| {
        matches!(
            frame.decode_control::<ServerToBrokerMsg>(),
            Ok(ServerToBrokerMsg::Resize(size)) if size.cols == 120 && size.rows == 40
        )
    });
    assert!(
        resized_to_the_new_size,
        "the size the pane was given during the outage never reached the broker, so the \
         remote application is still drawing at the old one"
    );
}

/// The accounting the replay depends on. Notices this side made up must not
/// count as delivered output, or the broker resumes from the wrong offset and
/// silently skips real bytes.
#[tokio::test]
async fn injected_notices_do_not_count_as_delivered_output() {
    let (mut reader, conn, mut peer, peer_rx, rc) = reconnecting_pair(0, 0);
    let mut framed = Vec::new();
    write_output(&mut framed, b"0123456789").expect("frame failed");
    send(&mut peer, &framed);
    assert_eq!(read_to_string(&mut reader, 10).await, "0123456789");
    assert_eq!(conn.received(), 10);

    answer_next_reconnect(peer_rx, b"more");
    drop(peer);

    let mut got = String::new();
    while !got.contains("more") {
        let mut buf = [0u8; 256];
        let n = reader.read(&mut buf).await.expect("read failed");
        got.push_str(&String::from_utf8_lossy(&buf[..n]));
    }

    // The reconnect must have asked to resume from 10 — the real bytes taken —
    // not from 10 plus the length of the banners.
    let seen = rc.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![10],
        "resumed from the wrong offset; synthetic bytes leaked into the count"
    );
    assert_eq!(
        conn.received(),
        14,
        "only real output counts: 10 before, 4 after"
    );
}

/// A replay with a hole cannot be spliced into the grid — it would look like
/// real output. Clear the screen and say so instead.
#[tokio::test]
async fn a_lossy_replay_clears_the_screen_and_says_so() {
    let (mut reader, conn, peer, peer_rx, _rc) = reconnecting_pair(4096, 0);
    answer_next_reconnect(peer_rx, b"fresh");
    drop(peer);

    let mut got = String::new();
    while !got.contains("fresh") {
        let mut buf = [0u8; 256];
        let n = reader.read(&mut buf).await.expect("read failed");
        got.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert!(
        got.contains("\x1b[2J"),
        "a lossy replay must clear the grid rather than splice a torn stream: {got:?}"
    );
    assert!(
        got.contains("4096 bytes of output were lost"),
        "and must say how much was lost: {got}"
    );
    assert_eq!(
        conn.received(),
        4101,
        "lost bytes must advance the stream offset"
    );
}

#[test]
fn successive_lossy_reconnects_resume_after_delivered_and_lost_bytes() {
    let (_reader, conn, _peer, _peer_rx, rc) = reconnecting_pair(4096, 0);
    // A warp restores both its old offset and the gap encountered during adoption.
    conn.restore_received(10, 4);
    conn.reconnect().unwrap();
    conn.note_received(5);
    conn.reconnect().unwrap();
    assert_eq!(*rc.seen.lock().unwrap(), [14, 4115]);
    assert_eq!(conn.received(), 8211);
}

#[tokio::test]
async fn a_gap_received_before_transport_loss_is_in_the_next_resume_offset() {
    let (mut reader, conn, mut peer, peer_rx, rc) = reconnecting_pair(0, 0);
    write_control(&mut peer, &BrokerToServerMsg::OutputGap { dropped: 17 }).unwrap();
    drop(peer);

    let notice = read_to_string(&mut reader, 1).await;
    assert!(notice.contains("17 bytes of output were lost"));
    assert_eq!(conn.received(), 17);

    let broker = std::thread::spawn(move || {
        let mut peer = peer_rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        write_output(&mut peer, b"tail").unwrap();
        write_control(
            &mut peer,
            &BrokerToServerMsg::ChildExited { status: Some(0) },
        )
        .unwrap();
    });
    let mut output = Vec::new();
    loop {
        let mut bytes = [0; 256];
        let received = reader.read(&mut bytes).await.unwrap();
        if received == 0 {
            break;
        }
        output.extend_from_slice(&bytes[..received]);
    }
    broker.join().unwrap();
    assert!(output.ends_with(b"tail"));
    assert_eq!(*rc.seen.lock().unwrap(), [17]);
    assert_eq!(conn.received(), 21);
}

/// A link that is down for a moment is the ordinary case, so one failure must
/// not end the pane.
#[tokio::test]
async fn a_reconnect_retries_before_giving_up() {
    let (mut reader, _conn, peer, peer_rx, rc) = reconnecting_pair(0, 2);
    answer_next_reconnect(peer_rx, b"eventually");
    drop(peer);

    let mut got = String::new();
    while !got.contains("eventually") {
        let mut buf = [0u8; 256];
        let n = reader
            .read(&mut buf)
            .await
            .expect("two failures must not end the pane");
        got.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert_eq!(
        *rc.fail_first.lock().unwrap(),
        0,
        "both scheduled failures should have been consumed"
    );
}

#[test]
fn git_probe_target_changed_during_an_outage_is_restored_on_reconnect() {
    use crate::pty_host::remote::protocol::read_frame;
    use std::time::Duration;
    let (_reader, conn, mut peer, peer_rx, _rc) = reconnecting_pair(0, 0);
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(conn.git_probe("/first").unwrap(), None);
    read_frame(&mut peer).unwrap().unwrap();
    conn.mark_transport_lost();
    assert!(conn
        .git_probe_with_refresh("/agent", Some("fresh"))
        .is_err());
    let _ = conn.reconnect().unwrap();
    let mut resumed = peer_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    resumed
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let message = read_frame(&mut resumed)
        .unwrap()
        .unwrap()
        .decode_control::<ServerToBrokerMsg>()
        .unwrap();
    assert!(
        matches!(message, ServerToBrokerMsg::GetGitProbe { cwd, refresh_token } if cwd == "/agent" && refresh_token.as_deref() == Some("fresh"))
    );
}

#[tokio::test]
async fn a_ping_is_answered_and_does_not_reach_the_screen() {
    use crate::pty_host::remote::protocol::read_frame;
    let (mut reader, _conn, mut peer) = reader_pair();
    let mut framed = Vec::new();
    write_control(&mut framed, &BrokerToServerMsg::Ping).unwrap();
    write_output(&mut framed, b"output").unwrap();
    send(&mut peer, &framed);

    let mut buf = [0; 64];
    let read = reader.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..read], b"output");
    peer.set_read_timeout(Some(yinz_test_support::default_timeout()))
        .unwrap();
    assert_eq!(
        read_frame(&mut peer)
            .unwrap()
            .unwrap()
            .decode_control::<ServerToBrokerMsg>()
            .unwrap(),
        ServerToBrokerMsg::Pong
    );
}

/// Read until `needle` has been shown. The pane must not end before.
async fn read_until(reader: &mut RemoteReader, needle: &str) -> String {
    let mut got = String::new();
    while !got.contains(needle) {
        let mut buf = [0; 1024];
        let read = reader
            .read(&mut buf)
            .await
            .unwrap_or_else(|e| panic!("the pane ended before {needle:?}: {e}. It showed: {got}"));
        assert!(
            read > 0,
            "the pane ended before {needle:?}. It showed: {got}"
        );
        got.push_str(&String::from_utf8_lossy(&buf[..read]));
    }
    got
}

/// The process of a pane that cannot be reached is still running. Ending the pane would offer to
/// run its command again on Enter, which starts a second copy.
#[tokio::test(start_paused = true)]
async fn a_pane_whose_link_stays_down_is_not_reported_as_exited() {
    let (reader, conn, peer, _peer_rx, rc) = reconnecting_pair(0, u32::MAX);
    let (seen, cb) = exit_recorder();
    let mut reader = reader.on_exit(TerminalId::new(7), RunCommand::default(), cb);
    drop(peer);

    let notice = read_until(&mut reader, "adopt --host build-box tok").await;
    assert!(notice.contains("disconnected from build-box"), "{notice}");
    assert!(notice.contains("still down"), "{notice}");
    assert!(notice.contains("Press Enter"), "{notice}");
    // Nobody waits for longer than the broker keeps the pane.
    let attempts = u32::MAX - *rc.fail_first.lock().unwrap();
    assert!((180..200).contains(&attempts), "{attempts} attempts");

    // It does nothing more by itself, and stays.
    let mut buf = [0; 64];
    let idle = tokio::time::timeout(Duration::from_secs(24 * 3600), reader.read(&mut buf));
    assert!(idle.await.is_err());
    assert_eq!(u32::MAX - *rc.fail_first.lock().unwrap(), attempts);
    assert_eq!(*seen.lock().unwrap(), []);
    assert_eq!(conn.child_exit(), None);
}

/// Until `RECONNECT_FOR` has passed, input neither reaches the pane nor changes the schedule.
#[tokio::test(start_paused = true)]
async fn a_key_reconnects_a_pane_that_has_stopped_trying() {
    let (mut reader, conn, peer, peer_rx, rc) = reconnecting_pair(0, u32::MAX);
    drop(peer);
    read_until(&mut reader, "disconnected").await;
    assert!(conn.write_input(b"early").is_err());
    read_until(&mut reader, "adopt --host").await;

    // The link is still down: the pane starts over instead of ending.
    let failed_before = *rc.fail_first.lock().unwrap();
    assert!(conn.write_input(b"").is_err());
    let error = conn.write_input(b"\r").unwrap_err();
    assert!(error.to_string().contains("was lost"), "{error}");
    assert!(conn.write_input(b"\r").is_err());
    let notice = read_until(&mut reader, "adopt --host").await;
    assert!(notice.contains("reconnecting to build-box"), "{notice}");
    assert!(*rc.fail_first.lock().unwrap() < failed_before);

    // And now it is up.
    *rc.fail_first.lock().unwrap() = 0;
    conn.write_input(b"\r").unwrap_err();
    read_until(&mut reader, "reconnected").await;
    let mut peer = peer_rx.recv().unwrap();
    assert!(!conn.transport_lost());
    write_output(&mut peer, b"output").unwrap();
    read_until(&mut reader, "output").await;
    conn.write_input(b"input").unwrap();
    assert_eq!(
        protocol::read_frame(&mut peer).unwrap(),
        Some(Frame::Input(b"input".to_vec())),
        "a key that asked for the retry was sent to the pane"
    );
}

/// The broker has answered that the process cannot be reached any more. Now the pane is over, and
/// running its command again is the right offer.
#[tokio::test(start_paused = true)]
async fn a_pane_that_the_broker_no_longer_has_ends_with_an_explanation() {
    let (reader, _conn, peer, _peer_rx, rc) = reconnecting_pair(0, 3);
    *rc.refusal.lock().unwrap() = Some(ResumeRefusal::Unknown);
    let (seen, cb) = exit_recorder();
    let mut reader = reader.on_exit(TerminalId::new(7), RunCommand::default(), cb);
    drop(peer);

    read_until(&mut reader, "would not give this pane back").await;
    assert_eq!(*seen.lock().unwrap(), [], "ended before it said why");
    for _ in 0..2 {
        let mut buf = [0; 64];
        let error = match reader.read(&mut buf).await {
            // The rest of the notice.
            Ok(read) => {
                assert!(read > 0);
                reader.read(&mut buf).await.unwrap_err()
            },
            Err(error) => error,
        };
        assert!(error.to_string().contains("would not give"), "{error}");
    }
    assert_eq!(*seen.lock().unwrap(), [None]);
}

/// Somebody else has the pane, and may let go of it.
#[tokio::test(start_paused = true)]
async fn a_pane_that_another_session_holds_is_not_given_up() {
    let (mut reader, _conn, peer, _peer_rx, rc) = reconnecting_pair(0, 0);
    *rc.refusal.lock().unwrap() = Some(ResumeRefusal::AlreadyAttached);
    drop(peer);
    read_until(&mut reader, "disconnected").await;
    let mut buf = [0; 64];
    let waiting = tokio::time::timeout(Duration::from_secs(600), reader.read(&mut buf));
    assert!(waiting.await.is_err(), "the pane ended or said something");
    *rc.refusal.lock().unwrap() = None;
    read_until(&mut reader, "reconnected").await;
}

/// The process runs on for the session that has adopted it, so this is neither an exit nor something
/// that waiting or a stray key may change.
#[tokio::test(start_paused = true)]
async fn a_pane_that_another_session_adopted_says_so_and_stops() {
    let (reader, conn, peer, _peer_rx, rc) = reconnecting_pair(0, 3);
    *rc.refusal.lock().unwrap() = Some(ResumeRefusal::AdoptedElsewhere);
    let (seen, cb) = exit_recorder();
    let mut reader = reader.on_exit(TerminalId::new(7), RunCommand::default(), cb);
    drop(peer);

    let notice = read_until(&mut reader, "adopt --host build-box tok").await;
    assert!(notice.contains("would not give this pane back"), "{notice}");
    assert!(notice.contains("Close this pane"), "{notice}");
    assert!(!notice.contains("Press Enter"), "{notice}");

    // The other session loses its link, and the pane would be free.
    *rc.refusal.lock().unwrap() = None;
    let error = conn.check_can_be_released().unwrap_err().to_string();
    assert!(error.contains("another session has adopted"), "{error}");
    conn.write_input(b"\r").unwrap_err();
    let idle = read_until(&mut reader, "connect");
    let idle = tokio::time::timeout(Duration::from_secs(24 * 3600), idle);
    assert!(idle.await.is_err(), "the pane tried to come back");
    assert!(rc.seen.lock().unwrap().is_empty(), "it asked again");
    assert_eq!(*seen.lock().unwrap(), []);
    assert_eq!(conn.child_exit(), None);
}

/// A broker that sends something this side cannot read has not said that the process ended either.
/// A replay would bring the same bytes, so the next try is left to the user.
#[tokio::test(start_paused = true)]
async fn an_unreadable_message_does_not_end_the_pane_or_repeat_forever() {
    let (reader, conn, mut peer, peer_rx, rc) = reconnecting_pair(0, 0);
    let (seen, cb) = exit_recorder();
    let mut reader = reader.on_exit(TerminalId::new(7), RunCommand::default(), cb);
    let mut framed = Vec::new();
    write_output(&mut framed, b"before").unwrap();
    write_control(&mut framed, &"NotAMessage").unwrap();
    send(&mut peer, &framed);

    let shown = read_until(&mut reader, "adopt --host").await;
    assert!(shown.starts_with("before"), "{shown}");
    let mut buf = [0; 64];
    let idle = tokio::time::timeout(Duration::from_secs(3600), reader.read(&mut buf));
    assert!(idle.await.is_err());
    assert!(rc.seen.lock().unwrap().is_empty());
    assert_eq!(*seen.lock().unwrap(), []);

    conn.write_input(b"\r").unwrap_err();
    read_until(&mut reader, "reconnected").await;
    assert_eq!(
        *rc.seen.lock().unwrap(),
        [6],
        "resumed from the wrong place"
    );
    drop(peer_rx);
}

/// A migration pauses the reader by dropping the future that `read` returned.
#[tokio::test(start_paused = true)]
async fn a_disconnected_pane_can_be_paused_at_any_wait() {
    let (mut reader, conn, peer, _peer_rx, rc) = reconnecting_pair(0, u32::MAX);
    let mut safe = reader.migration_pause_safety().unwrap();
    drop(peer);
    read_until(&mut reader, "disconnected").await;

    let mut buf = [0; 2048];
    let mut shown = String::new();
    while !shown.contains("adopt --host") {
        // Paused at whatever point this happens to hit, as soon as that is safe.
        let read = tokio::select! {
            biased;
            () = async {
                tokio::time::sleep(Duration::from_millis(700)).await;
                safe.wait_for(|safe| *safe).await.unwrap();
            } => continue,
            read = reader.read(&mut buf) => read.unwrap(),
        };
        shown.push_str(&String::from_utf8_lossy(&buf[..read]));
    }
    *rc.fail_first.lock().unwrap() = 0;
    // Asked for while nobody is reading.
    conn.write_input(b"\r").unwrap_err();
    read_until(&mut reader, "reconnected").await;
}

/// The far machine writes some of what the notices say.
#[tokio::test(start_paused = true)]
async fn an_error_in_a_notice_cannot_control_the_terminal() {
    let (mut reader, _conn, _peer) = reader_pair();
    reader.inject_line(31, "a\x1b]0;title\x07\nb");
    let mut buf = [0; 128];
    let read = reader.read(&mut buf).await.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&buf[..read]),
        "\r\n\x1b[31m── a ]0;title  b ──\x1b[0m\r\n"
    );
}

/// A move stops the reader wherever it is. With a pane that prints without a pause, that is
/// usually in the middle of a frame.
#[tokio::test]
async fn a_pane_can_be_released_while_a_frame_is_half_read() {
    let (mut reader, conn, mut peer) = reader_pair();
    let mut framed = Vec::new();
    write_output(&mut framed, b"shown").expect("frame failed");
    let shown = framed.len();
    write_output(&mut framed, &[b'y'; 64]).expect("frame failed");
    // One write on a socket pair arrives in one read.
    let (first, rest) = framed.split_at(shown + 20);
    send(&mut peer, first);
    assert_eq!(read_to_string(&mut reader, 5).await, "shown");
    // What stopping the reader task does.
    drop(reader);

    let rest = rest.to_vec();
    let broker = std::thread::spawn(move || {
        send(&mut peer, &rest);
        loop {
            let frame = protocol::read_frame(&mut peer)
                .expect("read the session's request")
                .expect("the session hung up");
            if frame.decode_control::<ServerToBrokerMsg>().unwrap() == ServerToBrokerMsg::Release {
                break;
            }
        }
        // More of the same, then the answer.
        let mut reply = Vec::new();
        write_output(&mut reply, &[b'y'; 64]).expect("frame failed");
        write_control(&mut reply, &BrokerToServerMsg::Released).expect("frame failed");
        send(&mut peer, &reply);
        peer
    });
    let released =
        tokio::task::spawn_blocking(move || (conn.release_for_warp(Duration::from_secs(10)), conn));
    let (released, conn) = released.await.expect("release task failed");
    let _peer = broker.join().expect("the broker never saw the release");
    released.expect("the broker let the pane go");
    // The broker replays from here, so nothing that was dropped is lost.
    assert_eq!(conn.received(), 5);
}

/// The rest of a frame that a lost connection cut off never comes.
#[tokio::test]
async fn a_release_after_a_reconnect_does_not_read_what_the_old_connection_left() {
    let (mut reader, conn, mut peer, peer_rx, _rc) = reconnecting_pair(0, 0);
    let mut framed = Vec::new();
    write_output(&mut framed, b"shown").unwrap();
    let shown = framed.len();
    write_output(&mut framed, &[b'y'; 64]).unwrap();
    send(&mut peer, &framed[..shown + 20]);
    assert_eq!(read_to_string(&mut reader, 5).await, "shown");
    drop(reader);

    conn.reconnect().unwrap();
    let mut peer = peer_rx.recv().unwrap();
    write_control(&mut peer, &BrokerToServerMsg::Released).unwrap();
    conn.release_for_warp(yinz_test_support::default_timeout())
        .unwrap();
    assert_eq!(conn.received(), 5);
}

#[tokio::test]
async fn managed_theme_subscription_survives_marker_delivery_and_transport_loss() {
    use crate::pty_host::remote::protocol::read_frame;
    use yinz_types::agent::theme::*;
    let (mut reader, conn, mut peer, peers, _) = reconnecting_pair(0, 0);
    let mut framed = Vec::new();
    write_output(&mut framed, b"start").unwrap();
    send(&mut peer, &framed);
    assert_eq!(read_to_string(&mut reader, 5).await, "start");
    conn.mark_transport_lost();
    let mut request = AgentThemeEvent {
        version: EVENT_VERSION,
        launch_id: "first".into(),
        snapshot: Some(AgentThemeSnapshot::pending("claude")),
    };
    let reconnect = || {
        let _ = conn.reconnect().unwrap();
        let peer = peers
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        peer.set_read_timeout(Some(yinz_test_support::default_timeout()))
            .unwrap();
        peer
    };
    let next = |peer: &mut UnixStream| {
        read_frame(peer)
            .unwrap()
            .unwrap()
            .decode_control::<ServerToBrokerMsg>()
            .unwrap()
    };
    assert!(conn.retain_agent_theme(request.clone()).is_err());
    let mut resumed = reconnect();
    assert_eq!(
        next(&mut resumed),
        ServerToBrokerMsg::AgentTheme(request.clone())
    );
    for end in [true, false] {
        conn.mark_transport_lost();
        let mut retired = request.clone();
        retired.snapshot = None;
        request.launch_id.push('x');
        assert!(conn.retain_agent_theme(request.clone()).is_err());
        assert!(conn.retain_agent_theme(retired.clone()).is_err());
        let mut peer = reconnect();
        assert_eq!(
            next(&mut peer),
            ServerToBrokerMsg::AgentTheme(request.clone())
        );
        conn.mark_transport_lost();
        retired.launch_id.clone_from(&request.launch_id);
        if !end {
            let mut resolved = AgentThemeSnapshot::pending("claude");
            resolved.availability = Availability::Available;
            retired.snapshot = Some(resolved);
        }
        assert!(conn.retain_agent_theme(retired).is_err());
        let mut peer = reconnect();
        conn.answer_ping().unwrap();
        assert_eq!(next(&mut peer), ServerToBrokerMsg::Pong);
    }
}

#[tokio::test]
async fn queued_managed_theme_reply_cannot_mask_new_foreground() {
    use crate::pty_host::remote::status::Probe;
    use yinz_types::agent::theme::*;
    let (mut reader, conn, mut peer) = reader_pair();
    let mut palette = AgentThemeSnapshot::pending("claude");
    palette.availability = Availability::Available;
    let mut next = DetectedAgentTheme {
        launch_id: "detected:next".into(),
        provider: "claude".into(),
        snapshot: None,
    };
    // The foreground has already changed when the broker polls the
    // supervisor. The pending and resolved states must both reach the server.
    for id in ["first", "second"] {
        let reply = AgentThemeLaunch {
            launch_id: id.into(),
            snapshot: palette.clone(),
        };
        let probe = Probe {
            detected_theme: Some(next.clone()),
            ..Default::default()
        };
        let mut framed = Vec::new();
        write_control(&mut framed, &probe.into_report(Some(reply))).unwrap();
        write_output(&mut framed, b"B").unwrap();
        send(&mut peer, &framed);
        assert_eq!(read_to_string(&mut reader, 1).await, "B");
        assert_eq!(conn.status().detected_theme, Some(next.clone()));
        assert_eq!(conn.take_theme_change(), Some(Some(next.clone())));
        next.snapshot = Some(palette.clone());
    }
    for id in ["first", "second"] {
        let reply = conn.take_theme_change().flatten().unwrap();
        assert_eq!(reply.launch_id, id);
        assert_eq!(reply.snapshot.as_ref(), Some(&palette));
    }
    assert_eq!(conn.take_theme_change(), None);
    assert_eq!(conn.status().detected_theme, Some(next));
}

/// What was typed just before a link was lost may never have reached the pane, and nothing on its
/// screen says so.
#[tokio::test]
async fn a_reconnect_names_the_input_that_was_lost() {
    let (mut reader, conn, mut peer, peer_rx, _rc) = reconnecting_pair(0, 0);
    conn.set_input_window(true);
    assert_eq!(conn.write_input(b"typed blindly").unwrap(), 13);
    let mut written = Vec::new();
    write_control(&mut written, &BrokerToServerMsg::InputWritten { bytes: 5 }).unwrap();
    write_output(&mut written, b"before").unwrap();
    send(&mut peer, &written);
    assert_eq!(read_to_string(&mut reader, 6).await, "before");

    answer_next_reconnect(peer_rx, b"after");
    drop(peer);
    let shown = read_until(&mut reader, "after").await;
    assert!(
        shown.contains("reconnected; 8 bytes of input may not have arrived"),
        "{shown}"
    );
}

/// A broker that has picked the pane up from a dead one cannot count what went down with it.
#[tokio::test]
async fn a_loss_that_cannot_be_counted_is_not_called_exact() {
    let (mut reader, _conn, peer, peer_rx, rc) = reconnecting_pair(1, 0);
    rc.at_least.store(true, std::sync::atomic::Ordering::SeqCst);
    answer_next_reconnect(peer_rx, b"after");
    drop(peer);
    let shown = read_until(&mut reader, "after").await;
    assert!(
        shown.contains("reconnected; at least 1 byte of output was lost"),
        "{shown}"
    );
}

/// A session knows of a hook's question only while its broker keeps it up to date, and confirms an
/// answer only once the hook has.
#[tokio::test]
async fn an_offered_question_is_answered_through_the_sessions_endpoint() {
    use crate::questions::{request, Answer, HookQuestion, Question, Submission};
    use serde_json::json;

    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sockets = dir.path().to_owned();
    let (mut reader, conn, mut peer) = reader_pair();
    let question = |id: &str| {
        HookQuestion::new(
            "my-agent",
            "conversation",
            vec![Question {
                id: id.into(),
                header: String::new(),
                question: "Why?".into(),
                options: vec![],
                multiple: false,
                custom: true,
                secret: false,
            }],
        )
    };
    let [first, second] = ["first", "second"].map(question);
    let submission = |question: &HookQuestion| Submission {
        token: question.token.clone(),
        answers: vec![Answer {
            id: question.questions[0].id.clone(),
            choices: vec![],
            text: Some("Because".into()),
        }],
    };
    // Every step ends in output, so once that is read the reader has handled what came before.
    async fn step(reader: &mut RemoteReader, peer: &mut UnixStream, msgs: &[BrokerToServerMsg]) {
        let mut framed = Vec::new();
        for msg in msgs {
            write_control(&mut framed, msg).unwrap();
        }
        write_output(&mut framed, b".").unwrap();
        send(peer, &framed);
        assert_eq!(read_to_string(reader, 1).await, ".");
    }
    let offered = |question: &HookQuestion| BrokerToServerMsg::QuestionOffered {
        question: question.clone(),
    };

    step(&mut reader, &mut peer, &[offered(&first)]).await;
    assert_eq!(conn.question_endpoint(&sockets), None);
    step(
        &mut reader,
        &mut peer,
        &[BrokerToServerMsg::QuestionsCurrent, offered(&second)],
    )
    .await;
    let endpoint = conn.question_endpoint(&sockets).unwrap();
    assert_eq!(conn.question_endpoint(&sockets).unwrap(), endpoint);
    let ask = |conversation: &str, submission: Option<&Submission>| {
        request(&sockets, &endpoint, "my-agent", conversation, submission)
    };
    assert_eq!(ask("conversation", None).unwrap()["token"], first.token);
    assert!(ask("replacement", None).unwrap().is_null());
    assert!(ask("replacement", Some(&submission(&first))).unwrap()["error"].is_string());

    peer.set_read_timeout(Some(yinz_test_support::default_timeout()))
        .unwrap();
    for (question, delivered) in [(&first, true), (&second, false)] {
        let result = std::thread::scope(|scope| {
            let submitted = submission(question);
            let (sockets, endpoint) = (&sockets, &endpoint);
            let submit = scope.spawn(move || {
                request(
                    sockets,
                    endpoint,
                    "my-agent",
                    "conversation",
                    Some(&submitted),
                )
            });
            assert_eq!(
                protocol::read_frame(&mut peer)
                    .unwrap()
                    .unwrap()
                    .decode_control::<ServerToBrokerMsg>()
                    .unwrap(),
                ServerToBrokerMsg::AnswerQuestion {
                    token: question.token.clone(),
                    answer: json!({(question.questions[0].id.as_str()):{"choices":[],"text":"Because"}}),
                }
            );
            assert!(!submit.is_finished(), "confirmed before the hook did");
            conn.question_answered(&question.token, delivered).unwrap();
            submit.join().unwrap()
        });
        assert_eq!(result.is_ok_and(|reply| reply == true), delivered);
        assert!(ask("conversation", Some(&submission(question))).unwrap()["error"].is_string());
    }

    let third = question("third");
    step(&mut reader, &mut peer, &[offered(&third)]).await;
    assert_eq!(ask("conversation", None).unwrap()["token"], third.token);
    let token = third.token.clone();
    step(
        &mut reader,
        &mut peer,
        &[BrokerToServerMsg::QuestionClosed { token }],
    )
    .await;
    assert!(ask("conversation", None).unwrap().is_null());

    // Unknown is not the same as none.
    conn.mark_transport_lost();
    assert_eq!(conn.question_endpoint(&sockets), None);
    assert!(ask("conversation", None).is_err());
    // The endpoint's thread may still be finishing the last request, and then drops it.
    drop((reader, conn));
    crate::pty_host::tests::wait_until(
        || std::fs::read_dir(sockets.join("r")).unwrap().count() == 0,
        "the endpoint's socket to be removed",
    );
}
