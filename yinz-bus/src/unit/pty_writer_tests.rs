use super::*;
use crate::os_input_output::AsyncReader;
use crate::os_input_output::{
    ClientTransport, RemotePanes, ServerEnvironment, SupervisorThemeHooks, TerminalIo,
    TerminalProcesses, TerminalSupervision,
};
use crate::thread_bus::Bus;
use crate::PaneId;
use interprocess::local_socket::Stream as LocalSocketStream;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use yinz_runtime::channels::SenderWithContext;
use yinz_types::internal_ids::ProcessId;
use yinz_types::style::Palette;

use yinz_types::input::command::RunCommand;
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::IpcReceiverWithContext,
    yinz_ipc::ipc::ServerToClientMsg,
};

use crate::ClientId;

/// Per-terminal write behavior for the mock.
#[derive(Clone)]
enum WriteBehavior {
    /// Accept all bytes (like a healthy terminal).
    AcceptAll,
    /// Accept at most `n` bytes per write call (simulates short writes).
    AcceptAtMost(usize),
    AcceptThenError(usize),
    /// Accept zero bytes (simulates EAGAIN / full buffer).
    AcceptNone,
    /// Return an error (simulates EBADF, EIO, etc).
    Error,
    ErrorOnce,
}

/// Log of (terminal_id, bytes) for each successful write, shared with the test thread.
type WriteLog = Arc<Mutex<Vec<(TerminalId, Vec<u8>)>>>;
/// The last resize each terminal was told about, shared with the test thread.
type CachedResizes = Arc<Mutex<Option<BTreeMap<TerminalId, (u16, u16)>>>>;

#[derive(Clone)]
struct MockServerOsApi {
    /// Controls how each terminal behaves on write.
    write_behavior: Arc<Mutex<HashMap<TerminalId, WriteBehavior>>>,
    /// Log of (terminal_id, bytes) for each successful write.
    write_log: WriteLog,
    cached_resizes: CachedResizes,
    applied_resizes: Arc<Mutex<Vec<(TerminalId, u16, u16)>>>,
    resizes_fail: Arc<std::sync::atomic::AtomicBool>,
}

impl MockServerOsApi {
    fn new() -> Self {
        MockServerOsApi {
            write_behavior: Arc::new(Mutex::new(HashMap::new())),
            write_log: Arc::new(Mutex::new(Vec::new())),
            cached_resizes: Arc::new(Mutex::new(None)),
            applied_resizes: Arc::new(Mutex::new(Vec::new())),
            resizes_fail: Default::default(),
        }
    }
    fn set_behavior(&self, terminal_id: TerminalId, behavior: WriteBehavior) {
        self.write_behavior
            .lock()
            .unwrap()
            .insert(terminal_id, behavior);
    }
    fn get_written_bytes(&self, terminal_id: TerminalId) -> Vec<u8> {
        self.write_log
            .lock()
            .unwrap()
            .iter()
            .filter(|(tid, _)| *tid == terminal_id)
            .flat_map(|(_, bytes)| bytes.clone())
            .collect()
    }
}

#[test]
fn unsupported_terminal_reservation_returns_an_error() {
    let os = MockServerOsApi::new();
    let processes: &dyn TerminalProcesses = &os;
    assert_eq!(
        processes.reserve_terminal_id().unwrap_err().to_string(),
        "this backend does not support reserving terminal IDs"
    );
}

impl SupervisorThemeHooks for MockServerOsApi {}

impl TerminalIo for MockServerOsApi {
    fn set_terminal_size_using_terminal_id(
        &self,
        id: TerminalId,
        cols: u16,
        rows: u16,
        _width_in_pixels: Option<u16>,
        _height_in_pixels: Option<u16>,
    ) -> Result<()> {
        if let Some(cached) = self.cached_resizes.lock().unwrap().as_mut() {
            cached.insert(id, (cols, rows));
        } else if self.resizes_fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(anyhow!("simulated resize error"));
        } else {
            self.applied_resizes.lock().unwrap().push((id, cols, rows));
        }
        Ok(())
    }
    fn cache_resizes(&mut self) {
        *self.cached_resizes.lock().unwrap() = Some(BTreeMap::new());
    }
    fn apply_cached_resizes(&mut self) -> Vec<(TerminalId, u16, u16)> {
        let fail = self.resizes_fail.load(std::sync::atomic::Ordering::SeqCst);
        let resizes: Vec<_> = self
            .cached_resizes
            .lock()
            .unwrap()
            .take()
            .unwrap_or_default()
            .into_iter()
            .filter(|_| !fail)
            .map(|(id, (cols, rows))| (id, cols, rows))
            .collect();
        self.applied_resizes.lock().unwrap().extend(&resizes);
        resizes
    }
    fn write_to_tty_stdin(&self, terminal_id: TerminalId, buf: &[u8]) -> Result<usize> {
        let behavior = self
            .write_behavior
            .lock()
            .unwrap()
            .get(&terminal_id)
            .cloned()
            .unwrap_or(WriteBehavior::AcceptAll);
        match behavior {
            WriteBehavior::AcceptAll => {
                self.write_log
                    .lock()
                    .unwrap()
                    .push((terminal_id, buf.to_vec()));
                Ok(buf.len())
            },
            WriteBehavior::AcceptAtMost(max) => {
                let n = buf.len().min(max);
                if n > 0 {
                    self.write_log
                        .lock()
                        .unwrap()
                        .push((terminal_id, buf[..n].to_vec()));
                }
                Ok(n)
            },
            WriteBehavior::AcceptThenError(max) => {
                self.set_behavior(terminal_id, WriteBehavior::Error);
                let n = buf.len().min(max);
                self.write_log
                    .lock()
                    .unwrap()
                    .push((terminal_id, buf[..n].to_vec()));
                Ok(n)
            },
            WriteBehavior::AcceptNone => Ok(0),
            WriteBehavior::Error | WriteBehavior::ErrorOnce => {
                if matches!(behavior, WriteBehavior::ErrorOnce) {
                    self.set_behavior(terminal_id, WriteBehavior::AcceptAll);
                }
                Err(anyhow::anyhow!(
                    "simulated write error for terminal {}",
                    terminal_id
                ))
            },
        }
    }
    fn tcdrain(&self, _id: TerminalId) -> Result<()> {
        Ok(())
    }
}

impl TerminalProcesses for MockServerOsApi {
    fn spawn_terminal(
        &self,
        _terminal_action: yinz_types::input::command::TerminalAction,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        _default_editor: Option<PathBuf>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        panic!("unexpected call to spawn_terminal in test")
    }
    fn kill(&self, _pid: ProcessId) -> Result<()> {
        Ok(())
    }
    fn force_kill(&self, _pid: ProcessId) -> Result<()> {
        Ok(())
    }
    fn send_sigint(&self, _pid: ProcessId) -> Result<()> {
        Ok(())
    }
    fn send_sigcont(&self, _pid: ProcessId) -> Result<()> {
        Ok(())
    }
    fn re_run_command_in_terminal(
        &self,
        _terminal_id: TerminalId,
        _run_command: RunCommand,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        panic!("unexpected call to re_run_command_in_terminal in test")
    }
    fn clear_terminal_id(&self, terminal_id: TerminalId) -> Result<()> {
        self.set_behavior(terminal_id, WriteBehavior::Error);
        Ok(())
    }
}

impl TerminalSupervision for MockServerOsApi {}

impl RemotePanes for MockServerOsApi {}

impl ClientTransport for MockServerOsApi {
    fn send_to_client(&self, _client_id: ClientId, _msg: ServerToClientMsg) -> Result<()> {
        Ok(())
    }
    fn new_client(
        &mut self,
        _client_id: ClientId,
        _stream: LocalSocketStream,
    ) -> Result<IpcReceiverWithContext<ClientToServerMsg>> {
        panic!("unexpected call to new_client in test")
    }
    fn remove_client(&mut self, _client_id: ClientId) -> Result<()> {
        Ok(())
    }
}

impl ServerEnvironment for MockServerOsApi {
    fn load_palette(&self) -> Palette {
        Palette::default()
    }
    fn get_cwd(&self, _pid: ProcessId) -> Option<PathBuf> {
        None
    }
    fn write_to_file(&mut self, _buf: String, _file: Option<String>) -> Result<()> {
        Ok(())
    }
}

/// Helper: create a Bus and sender for PtyWriteInstruction with the given mock.
fn make_test_bus(
    mock: MockServerOsApi,
) -> (
    Bus<PtyWriteInstruction>,
    SenderWithContext<PtyWriteInstruction>,
) {
    let (sender, receiver) = channels::unbounded();
    let sender_with_ctx = SenderWithContext::new(sender);
    let bus = Bus::new(
        vec![receiver],
        None,
        None,
        None,
        None,
        None,
        None,
        Some(Box::new(mock)),
    );
    (bus, sender_with_ctx)
}

/// Helper: send instructions and then Exit, run pty_writer_main, return when done.
fn run_pty_writer(
    bus: Bus<PtyWriteInstruction>,
    sender: SenderWithContext<PtyWriteInstruction>,
    instructions: Vec<PtyWriteInstruction>,
) {
    // Send all instructions followed by Exit
    for instruction in instructions {
        sender.send(instruction).unwrap();
    }
    sender.send(PtyWriteInstruction::Exit).unwrap();

    pty_writer_main(bus).unwrap();
}

#[test]
fn full_write_completes_immediately() {
    let mock = MockServerOsApi::new();
    mock.set_behavior(crate::TerminalId::new(1), WriteBehavior::AcceptAll);
    let mock_clone = mock.clone();

    let (bus, sender) = make_test_bus(mock);
    run_pty_writer(
        bus,
        sender,
        vec![PtyWriteInstruction::Write(
            b"hello world".to_vec(),
            crate::TerminalId::new(1),
            None,
        )],
    );

    let written = mock_clone.get_written_bytes(crate::TerminalId::new(1));
    assert_eq!(written, b"hello world");
}

#[test]
fn partial_write_is_buffered_and_drained() {
    let mock = MockServerOsApi::new();
    // Accept only 3 bytes at a time
    mock.set_behavior(crate::TerminalId::new(1), WriteBehavior::AcceptAtMost(3));
    let mock_clone = mock.clone();

    let (bus, sender) = make_test_bus(mock);
    run_pty_writer(
        bus,
        sender,
        vec![PtyWriteInstruction::Write(
            b"abcdefghij".to_vec(),
            crate::TerminalId::new(1),
            None,
        )],
    );

    let written = mock_clone.get_written_bytes(crate::TerminalId::new(1));
    assert_eq!(
        written, b"abcdefghij",
        "all bytes should eventually be written"
    );
}

#[test]
fn eagain_on_one_terminal_does_not_block_another() {
    let mock = MockServerOsApi::new();
    // Terminal 1 is stuck (EAGAIN)
    mock.set_behavior(crate::TerminalId::new(1), WriteBehavior::AcceptNone);
    // Terminal 2 accepts everything
    mock.set_behavior(crate::TerminalId::new(2), WriteBehavior::AcceptAll);
    let mock_clone = mock.clone();

    let (bus, sender) = make_test_bus(mock);
    run_pty_writer(
        bus,
        sender,
        vec![
            PtyWriteInstruction::Write(b"stuck data".to_vec(), crate::TerminalId::new(1), None),
            PtyWriteInstruction::Write(b"good data".to_vec(), crate::TerminalId::new(2), None),
        ],
    );

    // Terminal 2 should have received its bytes despite terminal 1 being stuck
    let written_2 = mock_clone.get_written_bytes(crate::TerminalId::new(2));
    assert_eq!(written_2, b"good data");

    // Terminal 1 data is lost (stuck until Exit, then dropped)
    // — this is expected behavior; no assertion on terminal 1
}

#[test]
fn writes_to_same_terminal_preserve_order() {
    let mock = MockServerOsApi::new();
    // Accept only 4 bytes at a time — forces buffering
    mock.set_behavior(crate::TerminalId::new(1), WriteBehavior::AcceptAtMost(4));
    let mock_clone = mock.clone();

    let (bus, sender) = make_test_bus(mock);
    run_pty_writer(
        bus,
        sender,
        vec![
            PtyWriteInstruction::Write(b"AAAA".to_vec(), crate::TerminalId::new(1), None),
            PtyWriteInstruction::Write(b"BBBB".to_vec(), crate::TerminalId::new(1), None),
            PtyWriteInstruction::Write(b"CCCC".to_vec(), crate::TerminalId::new(1), None),
        ],
    );

    let written = mock_clone.get_written_bytes(crate::TerminalId::new(1));
    assert_eq!(
        written, b"AAAABBBBCCCC",
        "writes must be delivered in order"
    );
}

#[tokio::test]
async fn startup_backpressure_retains_ordered_input_and_completions_until_delivery_or_close() {
    for close_before_startup in [false, true] {
        let terminal = TerminalId::new(1);
        let ready_terminal = TerminalId::new(2);
        let mock = MockServerOsApi::new();
        mock.set_behavior(terminal, WriteBehavior::AcceptNone);
        let (bus, sender) = make_test_bus(mock.clone());
        let (first_tx, mut first_rx) = tokio::sync::oneshot::channel();
        let (last_tx, mut last_rx) = tokio::sync::oneshot::channel();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        for instruction in [
            PtyWriteInstruction::Write(
                b"first".to_vec(),
                terminal,
                Some(NotificationEnd::new(first_tx)),
            ),
            PtyWriteInstruction::Write(b"middle".to_vec(), terminal, None),
            PtyWriteInstruction::Write(
                b"last".to_vec(),
                terminal,
                Some(NotificationEnd::new(last_tx)),
            ),
            PtyWriteInstruction::Write(
                b"ready".to_vec(),
                ready_terminal,
                Some(NotificationEnd::new(ready_tx)),
            ),
        ] {
            sender.send(instruction).unwrap();
        }
        let worker = std::thread::spawn(move || pty_writer_main(bus).unwrap());
        // This completion proves all preceding writes were queued while startup
        // was blocked, and that another terminal can still accept input.
        let ready = tokio::time::timeout(yinz_test_support::default_timeout(), ready_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(ready.error_message.is_none());
        assert_eq!(mock.get_written_bytes(ready_terminal), b"ready");
        assert!(mock.get_written_bytes(terminal).is_empty());
        for receiver in [&mut first_rx, &mut last_rx] {
            assert!(matches!(
                receiver.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
        }

        if close_before_startup {
            mock.clear_terminal_id(terminal).unwrap();
        } else {
            mock.set_behavior(terminal, WriteBehavior::AcceptAtMost(2));
        }
        // No new instruction wakes the writer: its retry must deliver the
        // retained input or report the closed terminal to both callers.
        for receiver in [first_rx, last_rx] {
            let result = tokio::time::timeout(yinz_test_support::default_timeout(), receiver)
                .await
                .unwrap()
                .unwrap();
            if close_before_startup {
                assert!(result.error_message.unwrap().contains("PTY write failed"));
            } else {
                assert!(result.error_message.is_none());
            }
        }
        if close_before_startup {
            assert!(mock.get_written_bytes(terminal).is_empty());
        } else {
            assert_eq!(mock.get_written_bytes(terminal), b"firstmiddlelast");
        }
        sender.send(PtyWriteInstruction::Exit).unwrap();
        worker.join().unwrap();
    }
}

#[test]
fn memory_cap_drops_buffer_when_exceeded() {
    let mock = MockServerOsApi::new();
    // Terminal is stuck — nothing drains
    mock.set_behavior(crate::TerminalId::new(1), WriteBehavior::AcceptNone);
    let mock_clone = mock.clone();

    let (bus, sender) = make_test_bus(mock);

    // Send enough data to exceed MAX_PENDING_BYTES
    let chunk_size = 1024 * 1024; // 1 MB
    let mut instructions = Vec::new();
    for _ in 0..(MAX_PENDING_BYTES / chunk_size + 1) {
        instructions.push(PtyWriteInstruction::Write(
            vec![0x42; chunk_size],
            crate::TerminalId::new(1),
            None,
        ));
    }
    // After the cap is exceeded, send a write to terminal 2 to verify
    // the writer thread is still functional
    instructions.push(PtyWriteInstruction::Write(
        b"still alive".to_vec(),
        crate::TerminalId::new(2),
        None,
    ));
    mock_clone.set_behavior(crate::TerminalId::new(2), WriteBehavior::AcceptAll);

    run_pty_writer(bus, sender, instructions);

    let written_2 = mock_clone.get_written_bytes(crate::TerminalId::new(2));
    assert_eq!(
        written_2, b"still alive",
        "writer thread should continue functioning after dropping a buffer"
    );
}

#[test]
fn write_error_clears_terminal_queue() {
    let mock = MockServerOsApi::new();
    mock.set_behavior(crate::TerminalId::new(1), WriteBehavior::Error);
    mock.set_behavior(crate::TerminalId::new(2), WriteBehavior::AcceptAll);
    let mock_clone = mock.clone();

    let (bus, sender) = make_test_bus(mock);
    run_pty_writer(
        bus,
        sender,
        vec![
            PtyWriteInstruction::Write(b"will fail".to_vec(), crate::TerminalId::new(1), None),
            PtyWriteInstruction::Write(b"also queued".to_vec(), crate::TerminalId::new(1), None),
            PtyWriteInstruction::Write(b"should work".to_vec(), crate::TerminalId::new(2), None),
        ],
    );

    // Terminal 1 should have nothing written (error cleared queue)
    let written_1 = mock_clone.get_written_bytes(crate::TerminalId::new(1));
    assert!(
        written_1.is_empty(),
        "errored terminal should have no written bytes"
    );

    // Terminal 2 should be unaffected
    let written_2 = mock_clone.get_written_bytes(crate::TerminalId::new(2));
    assert_eq!(written_2, b"should work");
}

#[test]
fn write_completion_reports_partial_write_failure_overflow_and_shutdown() {
    for (behavior, size, succeeds) in [
        (WriteBehavior::AcceptAtMost(2), 8, true),
        (WriteBehavior::Error, 8, false),
        (WriteBehavior::AcceptThenError(2), 8, false),
        (WriteBehavior::AcceptNone, MAX_PENDING_BYTES + 1, false),
        (WriteBehavior::AcceptNone, 8, false),
    ] {
        let mock = MockServerOsApi::new();
        let terminal = TerminalId::new(1);
        mock.set_behavior(terminal, behavior);
        let (bus, sender) = make_test_bus(mock);
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        run_pty_writer(
            bus,
            sender,
            vec![PtyWriteInstruction::Write(
                vec![b'a'; size],
                terminal,
                Some(NotificationEnd::new(tx)),
            )],
        );
        assert_eq!(rx.try_recv().unwrap().error_message.is_none(), succeeds);
    }
}

/// A client's route thread waits for the completion of each key before it reads the next message.
/// If it waited for the program to read its input, one stuck pane would hold up everything that
/// client does next. The bytes stay queued in order.
#[test]
fn client_input_completes_when_it_is_queued_even_if_the_terminal_accepts_nothing() {
    let mock = MockServerOsApi::new();
    let terminal = TerminalId::new(1);
    mock.set_behavior(terminal, WriteBehavior::AcceptNone);
    let (bus, sender) = make_test_bus(mock);
    let (typed, mut typed_result) = tokio::sync::oneshot::channel();
    let (requested, mut requested_result) = tokio::sync::oneshot::channel();
    run_pty_writer(
        bus,
        sender,
        vec![
            PtyWriteInstruction::Write(
                b"typed".to_vec(),
                terminal,
                Some(NotificationEnd::new_client_input(typed)),
            ),
            PtyWriteInstruction::Write(
                b"requested".to_vec(),
                terminal,
                Some(NotificationEnd::new(requested)),
            ),
        ],
    );
    // A write still queued when the writer stops fails its completion. The typed one was answered
    // before that; a program that asked for a write must learn that it was not delivered.
    assert!(requested_result.try_recv().unwrap().error_message.is_some());
    assert_eq!(
        typed_result.try_recv().unwrap().error_message,
        None,
        "the key was held until the terminal accepted it"
    );
}

#[test]
fn overflowing_a_new_paste_after_an_older_barrier_fails_both_barriers() {
    let terminal = TerminalId::new(1);
    let mock = MockServerOsApi::new();
    mock.set_behavior(terminal, WriteBehavior::AcceptNone);
    let (bus, sender) = make_test_bus(mock);
    let (first, mut first_result) = tokio::sync::oneshot::channel();
    let (last, mut last_result) = tokio::sync::oneshot::channel();
    run_pty_writer(
        bus,
        sender,
        vec![
            PtyWriteInstruction::Write(
                b"old".to_vec(),
                terminal,
                Some(NotificationEnd::new(first)),
            ),
            PtyWriteInstruction::Write(
                vec![b'x'; MAX_PENDING_BYTES],
                terminal,
                Some(NotificationEnd::new(last)),
            ),
        ],
    );
    assert!(first_result
        .try_recv()
        .unwrap()
        .error_message
        .unwrap()
        .contains("overflow"));
    assert!(last_result
        .try_recv()
        .unwrap()
        .error_message
        .unwrap()
        .contains("overflow"));
}

#[test]
fn unacknowledged_write_failure_does_not_poison_a_later_write() {
    for (behavior, size) in [
        (WriteBehavior::ErrorOnce, 8),
        (WriteBehavior::AcceptAll, MAX_PENDING_BYTES + 1),
    ] {
        let terminal = TerminalId::new(1);
        let mock = MockServerOsApi::new();
        mock.set_behavior(terminal, behavior);
        let (bus, sender) = make_test_bus(mock.clone());
        let (tx, mut result) = tokio::sync::oneshot::channel();
        run_pty_writer(
            bus,
            sender,
            vec![
                PtyWriteInstruction::Write(vec![b'x'; size], terminal, None),
                PtyWriteInstruction::Write(
                    b"healthy".to_vec(),
                    terminal,
                    Some(NotificationEnd::new(tx)),
                ),
            ],
        );
        assert!(result.try_recv().unwrap().error_message.is_none());
        assert_eq!(mock.get_written_bytes(terminal), b"healthy");
    }
}

#[test]
fn pty_writer_applies_direct_and_cached_resizes() {
    let mock = MockServerOsApi::new();
    let applied = mock.applied_resizes.clone();
    let terminal = TerminalId::new(1);
    let (bus, sender) = make_test_bus(mock);
    run_pty_writer(
        bus,
        sender,
        vec![
            PtyWriteInstruction::ResizePty(terminal, 80, 24, None, None),
            PtyWriteInstruction::StartCachingResizes,
            PtyWriteInstruction::ResizePty(terminal, 90, 25, None, None),
            PtyWriteInstruction::ResizePty(terminal, 100, 30, None, None),
            PtyWriteInstruction::ApplyCachedResizes,
        ],
    );
    assert_eq!(
        *applied.lock().unwrap(),
        vec![(terminal, 80, 24), (terminal, 100, 30)]
    );
}

#[test]
fn placement_is_acknowledged_only_after_the_resize_batch_is_applied() {
    let mock = MockServerOsApi::new();
    let applied = mock.applied_resizes.clone();
    let terminal_id = TerminalId::new(1);
    mock.set_behavior(terminal_id, WriteBehavior::AcceptAll);
    let (mut bus, sender) = make_test_bus(mock);
    let (pty_tx, pty_rx) = channels::unbounded();
    bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    sender
        .send(PtyWriteInstruction::StartCachingResizes)
        .unwrap();
    sender
        .send(PtyWriteInstruction::ResizePty(
            terminal_id,
            10,
            10,
            None,
            None,
        ))
        .unwrap();
    sender
        .send(PtyWriteInstruction::TerminalPlaced {
            terminal_id,
            generation: 42,
            placement: Some((
                yinz_types::pane_size::TerminalSize {
                    cols: 80,
                    rows: 24,
                    width_in_pixels: Some(800),
                    height_in_pixels: Some(480),
                },
                yinz_types::internal_ids::TabId::new(0),
            )),
        })
        .unwrap();
    // This resize is in the same Screen transaction, so it must precede the reply too.
    sender
        .send(PtyWriteInstruction::ResizePty(
            terminal_id,
            80,
            24,
            Some(800),
            Some(480),
        ))
        .unwrap();
    let (barrier_tx, barrier_rx) = tokio::sync::oneshot::channel();
    sender
        .send(PtyWriteInstruction::Write(
            b"barrier".to_vec(),
            terminal_id,
            Some(NotificationEnd::new(barrier_tx)),
        ))
        .unwrap();
    let worker = std::thread::spawn(move || pty_writer_main(bus).unwrap());
    assert!(barrier_rx.blocking_recv().unwrap().error_message.is_none());
    assert!(pty_rx.try_recv().is_err());
    assert!(applied.lock().unwrap().is_empty());
    sender
        .send(PtyWriteInstruction::ApplyCachedResizes)
        .unwrap();
    let (ack, _) = pty_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(matches!(
        ack,
        crate::pty::PtyInstruction::TerminalPlaced { generation: 42, .. }
    ));
    assert_eq!(*applied.lock().unwrap(), [(terminal_id, 80, 24)]);
    sender.send(PtyWriteInstruction::Exit).unwrap();
    worker.join().unwrap();
}

#[test]
fn cancelling_startup_writes_fails_waiters_before_ack_and_cannot_reach_a_retry() {
    let mock = MockServerOsApi::new();
    let id = TerminalId::new(1);
    let other = TerminalId::new(2);
    mock.set_behavior(id, WriteBehavior::AcceptNone);
    let (mut bus, sender) = make_test_bus(mock.clone());
    let (pty_tx, pty_rx) = channels::unbounded();
    bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let mut results = Vec::new();
    for bytes in [b"old input".to_vec(), b"more old input".to_vec()] {
        let (tx, result) = tokio::sync::oneshot::channel();
        sender
            .send(PtyWriteInstruction::Write(
                bytes,
                id,
                Some(NotificationEnd::new(tx)),
            ))
            .unwrap();
        results.push(result);
    }
    sender
        .send(PtyWriteInstruction::Write(
            b"other pane".to_vec(),
            other,
            None,
        ))
        .unwrap();
    sender
        .send(PtyWriteInstruction::CancelWrites {
            terminal_id: id,
            generation: 42,
        })
        .unwrap();
    let worker = std::thread::spawn(move || pty_writer_main(bus).unwrap());
    let (ack, _) = pty_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(
        matches!(ack, crate::pty::PtyInstruction::StartupWritesCancelled { terminal_id, generation: 42 } if terminal_id == id)
    );
    for mut result in results {
        assert!(result
            .try_recv()
            .unwrap()
            .error_message
            .unwrap()
            .contains("cancelled"));
    }
    // Only after acknowledgement can the replacement accept input.
    mock.set_behavior(id, WriteBehavior::AcceptAll);
    let (tx, mut result) = tokio::sync::oneshot::channel();
    sender
        .send(PtyWriteInstruction::Write(
            b"new input".to_vec(),
            id,
            Some(NotificationEnd::new(tx)),
        ))
        .unwrap();
    sender.send(PtyWriteInstruction::Exit).unwrap();
    worker.join().unwrap();
    assert!(result.try_recv().unwrap().error_message.is_none());
    assert_eq!(mock.get_written_bytes(id), b"new input");
    assert_eq!(mock.get_written_bytes(other), b"other pane");
}

#[test]
fn redraw_keeps_ordinary_and_managed_placements_until_final_sizes_and_forwards_direct_decisions() {
    use crate::pty::PtyInstruction;
    use crate::route::ManagedPlacementDecision;
    use yinz_types::agent::launch::LaunchReason;
    use PtyWriteInstruction::*;
    let terminal = TerminalId::new(1);
    let mock = MockServerOsApi::new();
    let applied = mock.applied_resizes.clone();
    let (mut bus, sender) = make_test_bus(mock);
    let (pty_tx, replies) = channels::unbounded();
    bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let ordinary = |generation| TerminalPlaced {
        terminal_id: terminal,
        generation,
        placement: None,
    };
    let managed = |generation| ManagedTerminalPlaced {
        terminal_id: terminal,
        generation,
        decision: ManagedPlacementDecision::Rejected {
            launch_id: "test".into(),
            reason: LaunchReason::PlacementRevoked,
        },
    };
    std::thread::scope(|scope| {
        scope.spawn(move || pty_writer_main(bus).unwrap());
        let check = |first| {
            assert!(
                matches!(replies.recv_timeout(Duration::from_secs(30)).unwrap().0, PtyInstruction::TerminalPlaced { terminal_id, generation, placement: None } if terminal_id == terminal && generation == first)
            );
            assert!(
                matches!(replies.recv_timeout(Duration::from_secs(30)).unwrap().0, PtyInstruction::ManagedTerminalPlaced { terminal_id, generation, decision: ManagedPlacementDecision::Rejected{reason: LaunchReason::PlacementRevoked, ..} } if terminal_id == terminal && generation == first + 1)
            );
        };
        sender.send(ordinary(1)).unwrap();
        sender.send(managed(2)).unwrap();
        check(1);
        sender.send(StartCachingResizes).unwrap();
        sender.send(ordinary(3)).unwrap();
        sender.send(managed(4)).unwrap();
        sender
            .send(ResizePty(terminal, 60, 40, None, None))
            .unwrap();
        sender
            .send(RedrawPty(terminal, 60, 40, Some(600), Some(800)))
            .unwrap();
        sender
            .send(ResizePty(terminal, 90, 50, None, None))
            .unwrap();
        let (completion, barrier) = tokio::sync::oneshot::channel();
        sender
            .send(Write(
                b"barrier".to_vec(),
                terminal,
                Some(NotificationEnd::new(completion)),
            ))
            .unwrap();
        assert!(barrier.blocking_recv().unwrap().error_message.is_none());
        assert!(replies.try_recv().is_err());
        assert_eq!(
            *applied.lock().unwrap(),
            [(terminal, 60, 40), (terminal, 59, 40), (terminal, 60, 40)]
        );
        sender.send(ApplyCachedResizes).unwrap();
        check(3);
        assert_eq!(applied.lock().unwrap().last(), Some(&(terminal, 90, 50)));
        sender.send(Exit).unwrap();
    });
    assert!(replies.try_recv().is_err());
}

#[test]
fn failed_screen_turn_closes_its_resize_scope_before_the_next_instruction() {
    use crate::{os_input_output::ResizeCache, thread_bus::ThreadSenders};
    use PtyWriteInstruction::*;
    let (tx, rx) = channels::unbounded();
    let senders = ThreadSenders {
        to_pty_writer: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    let clone = senders.clone();
    let resize = || ResizePty(TerminalId::new(3), 80, 24, None, None);
    let turn = || -> Result<()> {
        let _scope = ResizeCache::new(senders.clone());
        clone.send_to_pty_writer(resize())?;
        Err(anyhow!("layout failed after resize"))
    };
    assert!(turn().is_err());
    {
        let _scope = ResizeCache::new(senders.clone());
        clone.send_to_pty_writer(StartCachingResizes).unwrap();
    }
    clone.send_to_pty_writer(resize()).unwrap();
    let messages: Vec<_> = rx.try_iter().map(|(instruction, _)| instruction).collect();
    assert!(
        matches!(
            messages.as_slice(),
            [
                StartCachingResizes,
                ResizePty(..),
                ApplyCachedResizes,
                ResizePty(..)
            ]
        ),
        "{messages:?}"
    );
}

#[test]
fn layout_hint_outside_a_screen_turn_does_not_leave_the_writer_caching() {
    use crate::thread_bus::ThreadSenders;
    use PtyWriteInstruction::*;
    let (tx, rx) = channels::unbounded();
    let senders = ThreadSenders {
        to_pty_writer: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    // Nothing would send `ApplyCachedResizes` after this hint, so it must not reach the writer.
    senders.send_to_pty_writer(StartCachingResizes).unwrap();
    senders
        .send_to_pty_writer(ResizePty(TerminalId::new(4), 80, 24, None, None))
        .unwrap();
    let messages: Vec<_> = rx.try_iter().map(|(instruction, _)| instruction).collect();
    assert!(
        matches!(messages.as_slice(), [ResizePty(..)]),
        "{messages:?}"
    );
}

/// A running writer with one terminal whose program may use in-band resize.
struct InBandSession {
    mock: MockServerOsApi,
    sender: SenderWithContext<PtyWriteInstruction>,
    mode: yinz_types::in_band_resize::InBandResize,
    /// Kept open, because the writer acknowledges placements.
    _placements: channels::Receiver<(
        crate::pty::PtyInstruction,
        yinz_types::diagnostics::ErrorContext,
    )>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl InBandSession {
    const TERMINAL: TerminalId = TerminalId::new(1);

    fn start() -> Self {
        let mock = MockServerOsApi::new();
        let (mut bus, sender) = make_test_bus(mock.clone());
        let (pty_tx, placements) = channels::unbounded();
        bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        Self {
            mock,
            sender,
            _placements: placements,
            mode: Default::default(),
            worker: Some(std::thread::spawn(move || pty_writer_main(bus).unwrap())),
        }
    }

    fn size(cols: u16, rows: u16) -> TerminalSize {
        TerminalSize {
            cols,
            rows,
            width_in_pixels: Some(cols * 8),
            height_in_pixels: Some(rows * 20),
        }
    }

    fn send(&self, instruction: PtyWriteInstruction) {
        self.sender.send(instruction).unwrap();
    }

    fn report(&self, cols: u16, rows: u16) {
        self.send(PtyWriteInstruction::ReportPtySize {
            terminal_id: Self::TERMINAL,
            size: Self::size(cols, rows),
            in_band_resize: self.mode.downgrade(),
        });
    }

    /// What `resize_pty!` sends for a pane with the mode on.
    fn resize(&self, cols: u16, rows: u16) {
        let size = Self::size(cols, rows);
        self.send(PtyWriteInstruction::ResizePty(
            Self::TERMINAL,
            cols,
            rows,
            size.width_in_pixels,
            size.height_in_pixels,
        ));
        self.report(cols, rows);
    }

    fn redraw(&self, cols: u16, rows: u16) {
        let size = Self::size(cols, rows);
        self.send(PtyWriteInstruction::RedrawPty(
            Self::TERMINAL,
            cols,
            rows,
            size.width_in_pixels,
            size.height_in_pixels,
        ));
        self.report(cols, rows);
    }

    /// The reports since the last call, once the writer is done with all it was sent.
    fn reports(&self) -> String {
        let (completion, barrier) = tokio::sync::oneshot::channel();
        self.send(PtyWriteInstruction::Write(
            b"|".to_vec(),
            Self::TERMINAL,
            Some(NotificationEnd::new(completion)),
        ));
        assert!(barrier.blocking_recv().unwrap().error_message.is_none());
        let written = self.mock.get_written_bytes(Self::TERMINAL);
        self.mock.write_log.lock().unwrap().clear();
        let written = String::from_utf8(written).unwrap();
        written.strip_suffix('|').unwrap().to_owned()
    }

    fn fail_resizes(&self, fail: bool) {
        self.mock
            .resizes_fail
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for InBandSession {
    fn drop(&mut self) {
        let _ = self.sender.send(PtyWriteInstruction::Exit);
        let result = self.worker.take().unwrap().join();
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

#[test]
fn in_band_resize_batch_reports_only_its_last_size_after_applying_it() {
    let session = InBandSession::start();
    session.resize(80, 24);
    assert_eq!(session.reports(), "", "the mode is off");
    session.mode.enable();
    session.report(80, 24);
    assert_eq!(session.reports(), "\x1b[48;24;80;480;640t");

    session.send(PtyWriteInstruction::StartCachingResizes);
    session.resize(90, 25);
    session.resize(100, 30);
    assert_eq!(session.reports(), "", "the PTY does not have the size yet");
    session.send(PtyWriteInstruction::ApplyCachedResizes);
    assert_eq!(session.reports(), "\x1b[48;30;100;600;800t");

    // A batch that ends where it started changes nothing.
    session.send(PtyWriteInstruction::StartCachingResizes);
    session.resize(90, 25);
    session.resize(100, 30);
    session.send(PtyWriteInstruction::ApplyCachedResizes);
    assert_eq!(session.reports(), "");
}

#[test]
fn in_band_resize_request_during_a_batch_waits_for_it() {
    let session = InBandSession::start();
    session.send(PtyWriteInstruction::StartCachingResizes);
    session.resize(90, 25);
    session.mode.enable();
    session.report(90, 25);
    assert_eq!(session.reports(), "");
    session.send(PtyWriteInstruction::ApplyCachedResizes);
    assert_eq!(session.reports(), "\x1b[48;25;90;500;720t");
}

#[test]
fn in_band_resize_reset_or_closed_terminal_drops_the_waiting_report() {
    for closed in [false, true] {
        let mut session = InBandSession::start();
        session.mode.enable();
        session.resize(80, 24);
        assert_eq!(session.reports(), "\x1b[48;24;80;480;640t");
        session.send(PtyWriteInstruction::StartCachingResizes);
        session.resize(90, 25);
        assert_eq!(session.reports(), "");
        if closed {
            session.mode = Default::default();
        } else {
            session.mode.reset();
        }
        session.send(PtyWriteInstruction::ApplyCachedResizes);
        assert_eq!(session.reports(), "");
    }
}

#[test]
fn in_band_resize_never_reports_the_size_that_forces_a_redraw() {
    let session = InBandSession::start();
    session.mode.enable();
    session.resize(80, 24);
    assert_eq!(session.reports(), "\x1b[48;24;80;480;640t");
    session.redraw(80, 24);
    assert_eq!(session.reports(), "");

    session.send(PtyWriteInstruction::StartCachingResizes);
    session.resize(70, 20);
    session.redraw(70, 20);
    session.resize(60, 20);
    assert_eq!(session.reports(), "");
    session.send(PtyWriteInstruction::ApplyCachedResizes);
    assert_eq!(session.reports(), "\x1b[48;20;60;400;480t");
    assert_eq!(
        session.mock.applied_resizes.lock().unwrap()[1..],
        [(79, 24), (80, 24), (70, 20), (69, 20), (70, 20), (60, 20)].map(|(cols, rows)| (
            InBandSession::TERMINAL,
            cols,
            rows
        ))
    );
}

#[test]
fn in_band_resize_reports_only_sizes_that_reached_the_pty() {
    for batched in [false, true] {
        let session = InBandSession::start();
        session.mode.enable();
        session.resize(80, 24);
        assert_eq!(session.reports(), "\x1b[48;24;80;480;640t");
        let resize = |cols, rows| {
            if batched {
                session.send(PtyWriteInstruction::StartCachingResizes);
            }
            session.resize(cols, rows);
            if batched {
                session.send(PtyWriteInstruction::ApplyCachedResizes);
            }
            session.reports()
        };
        // A collapsed pane's PTY keeps its size, which answers a new request.
        assert_eq!(resize(80, 0), "");
        session.mode.enable();
        session.report(80, 0);
        assert_eq!(session.reports(), "\x1b[48;24;80;480;640t");

        session.fail_resizes(true);
        assert_eq!(resize(90, 25), "");
        session.fail_resizes(false);
        assert_eq!(resize(90, 25), "\x1b[48;25;90;500;720t");
    }
}

#[test]
fn in_band_resize_reports_the_size_a_new_terminal_was_placed_at() {
    let session = InBandSession::start();
    // A closed pane leaves its size behind, and the next one with its ID starts collapsed.
    session.resize(80, 24);
    session.send(PtyWriteInstruction::StartCachingResizes);
    session.send(PtyWriteInstruction::TerminalPlaced {
        terminal_id: InBandSession::TERMINAL,
        generation: 1,
        placement: Some((
            InBandSession::size(70, 1),
            yinz_types::internal_ids::TabId::new(0),
        )),
    });
    session.resize(70, 0);
    session.send(PtyWriteInstruction::ApplyCachedResizes);
    // The mode is shared with the writer, which must be done with the resizes before.
    assert_eq!(session.reports(), "");
    session.mode.enable();
    session.report(70, 0);
    assert_eq!(session.reports(), "\x1b[48;1;70;20;560t");
}
