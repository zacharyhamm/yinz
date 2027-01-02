use super::*;
use std::io::Read;
use std::os::unix::net::UnixStream;

#[test]
fn reserved_transport_backpressures_input_until_registration_and_fails_after_close() {
    let backend = UnixPtyBackend::with_termios(None).unwrap();
    let terminal = TerminalId::new(0);
    let input = b"startup input";
    backend.reserve_terminal_id(terminal).unwrap();
    assert_eq!(backend.write_to_tty_stdin(terminal, input).unwrap(), 0);

    let (socket, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    backend
        .register_transport(
            terminal,
            PaneTransport::Local(
                Arc::new(OwnedFd::from(socket)),
                TerminalSourceRef::new_opaque(),
            ),
        )
        .unwrap();
    assert!(backend.reserve_terminal_id(terminal).is_err());
    assert_eq!(
        backend.write_to_tty_stdin(terminal, input).unwrap(),
        input.len()
    );
    let mut received = vec![0; input.len()];
    peer.read_exact(&mut received).unwrap();
    assert_eq!(received, input);

    backend.clear_terminal_id(terminal).unwrap();
    assert!(backend.write_to_tty_stdin(terminal, input).is_err());
}

/// Nothing can start in it, and what is typed there is not kept for a program.
#[test]
fn app_pane_terminal_discards_input_and_never_gets_a_process() {
    let backend = UnixPtyBackend::with_termios(None).unwrap();
    let terminal = TerminalId::new(0);
    assert!(backend.give_terminal_to_app(terminal).is_err(), "unknown");
    backend.reserve_terminal_id(terminal).unwrap();
    backend.give_terminal_to_app(terminal).unwrap();
    assert!(backend.give_terminal_to_app(terminal).is_err(), "given");
    let input = b"rm -rf /\r";
    assert_eq!(
        backend.write_to_tty_stdin(terminal, input).unwrap(),
        input.len()
    );
    backend.tcdrain(terminal).unwrap();

    assert!(backend.reserve_terminal_id(terminal).is_err());
    assert!(backend.reserve_terminal_id_for_migration(terminal).is_err());
    assert!(backend.reset_terminal_id(terminal).is_err());
    assert_eq!(
        backend.write_to_tty_stdin(terminal, input).unwrap(),
        input.len(),
        "a rerun changed nothing"
    );

    backend.clear_terminal_id(terminal).unwrap();
    assert!(backend.write_to_tty_stdin(terminal, input).is_err());
    backend.reserve_terminal_id(terminal).unwrap();
}

#[test]
fn local_transport_and_inflight_writes_survive_reader_teardown() {
    let (socket, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let master = Arc::new(OwnedFd::from(socket));
    let reader = RawFdAsyncReader::new(master.clone()).unwrap();
    let backend = UnixPtyBackend::with_termios(None).unwrap();
    let terminal = TerminalId::new(0);
    backend.terminal_id_to_transport.lock().unwrap().insert(
        terminal,
        PaneTransport::Local(master, TerminalSourceRef::new_opaque()),
    );

    drop(reader);
    assert_eq!(backend.write_to_tty_stdin(terminal, b"first").unwrap(), 5);
    let mut bytes = [0; 5];
    peer.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"first");

    // A writer can release the map lock before teardown removes this entry.
    let writing = backend
        .terminal_id_to_transport
        .lock()
        .unwrap()
        .get(&terminal)
        .unwrap()
        .local_fd()
        .unwrap();
    backend.clear_terminal_id(terminal).unwrap();
    assert_eq!(try_write_to_fd(writing.as_ref(), b"final").unwrap(), 5);
    peer.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"final");

    drop(writing);
    assert_eq!(peer.read(&mut bytes).unwrap(), 0);
}

#[tokio::test]
async fn one_read_drains_ready_packets_without_waiting_to_fill_the_buffer() {
    // Packet boundaries force two short reads independently of scheduling.
    let (socket, peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
    let mut reader = RawFdAsyncReader::new(Arc::new(socket.into())).unwrap();
    peer.send(b"one").unwrap();
    peer.send(b"two").unwrap();
    let mut buf = [0; 16];
    let n = tokio::time::timeout(Duration::from_secs(5), reader.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..n], b"onetwo");
}

#[tokio::test]
async fn the_last_pty_bytes_arrive_before_eof() {
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut reader = RawFdAsyncReader::new(Arc::new(pty.master)).unwrap();
    unistd::write(&pty.slave, b"end").unwrap();
    // macOS discards output that is still unread when the last slave closes.
    #[cfg(target_os = "linux")]
    drop(pty.slave);
    let mut buf = [0; 16];
    let n = reader.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"end");
    #[cfg(not(target_os = "linux"))]
    drop(pty.slave);
    assert_eq!(reader.read(&mut buf).await.unwrap(), 0);
}

#[tokio::test]
async fn the_reader_keeps_its_descriptor_across_reactor_registration() {
    use std::io::Write;

    let (socket, mut peer) = UnixStream::pair().unwrap();
    let master = Arc::new(OwnedFd::from(socket));
    let mut reader = RawFdAsyncReader::new(master.clone()).unwrap();

    // epoll rejects a second registration of the same descriptor. Once the
    // first registration is gone the reader can try again with that descriptor.
    #[cfg(target_os = "linux")]
    {
        let first = AsyncFd::new(master).unwrap();
        assert_eq!(
            reader.get_async_fd().unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(first);
        reader.get_async_fd().unwrap();
    }

    peer.write_all(b"xy").unwrap();
    for expected in b"xy" {
        let mut byte = [0u8];
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read(&mut byte))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(byte[0], *expected);
    }
}
