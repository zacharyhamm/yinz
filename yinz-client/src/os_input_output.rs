use async_trait::async_trait;
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::SessionName;
use yinz_types::pane_size::Size;
use yinz_types::style::default_palette;

use crate::os_input_output_unix::{
    disable_mouse_support, enable_mouse_support, set_signal_keys, setup_ipc, AsyncSignalListener,
    BlockingSignalIterator,
};
use std::io::prelude::*;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::{io, thread, time};
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::IpcReceiverWithContext,
    yinz_ipc::ipc::IpcRecv, yinz_ipc::ipc::IpcSenderWithContext, yinz_ipc::ipc::ServerToClientMsg,
    yinz_types::data::Palette,
};

const SIGWINCH_CB_THROTTLE_DURATION: time::Duration = time::Duration::from_millis(50);

fn resize_delay(last: Option<time::Instant>, now: time::Instant) -> time::Duration {
    last.map(|sent| {
        SIGWINCH_CB_THROTTLE_DURATION.saturating_sub(now.saturating_duration_since(sent))
    })
    .unwrap_or_default()
}

pub(crate) const ENABLE_MOUSE_SUPPORT: &str =
    "\u{1b}[?1000h\u{1b}[?1002h\u{1b}[?1003h\u{1b}[?1015h\u{1b}[?1006h";
pub(crate) const DISABLE_MOUSE_SUPPORT: &str =
    "\u{1b}[?1006l\u{1b}[?1015l\u{1b}[?1003l\u{1b}[?1002l\u{1b}[?1000l";

/// Trait for async stdin reading, allowing for testable implementations
#[async_trait]
pub trait AsyncStdin: Send {
    async fn read(&mut self) -> io::Result<Vec<u8>>;
}

pub struct AsyncStdinReader {
    stdin: tokio::io::Stdin,
    buffer: Vec<u8>,
}

impl AsyncStdinReader {
    pub fn new() -> Self {
        Self {
            stdin: tokio::io::stdin(),
            buffer: vec![0u8; 10 * 1024],
        }
    }
}

impl Default for AsyncStdinReader {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AsyncStdin for AsyncStdinReader {
    async fn read(&mut self) -> io::Result<Vec<u8>> {
        use tokio::io::AsyncReadExt;
        let n = self.stdin.read(&mut self.buffer).await?;
        Ok(self.buffer[..n].to_vec())
    }
}

pub enum SignalEvent {
    Resize,
    Quit,
}

/// Trait for async signal listening, allowing for testable implementations
#[async_trait]
pub trait AsyncSignals: Send {
    async fn recv(&mut self) -> Option<SignalEvent>;
}

pub(crate) fn get_terminal_size() -> Size {
    terminal_size_or_default(crossterm::terminal::size())
}

fn terminal_size_or_default(reported: io::Result<(u16, u16)>) -> Size {
    // A terminal can report a zero size on either axis during startup.
    let (cols, rows) = reported.unwrap_or_default();
    Size {
        rows: if rows == 0 { 24 } else { usize::from(rows) },
        cols: if cols == 0 { 80 } else { usize::from(cols) },
    }
}

#[derive(Clone)]
pub struct ClientOsInputOutput {
    send_instructions_to_server: Arc<Mutex<Option<IpcSenderWithContext<ClientToServerMsg>>>>,
    receive_instructions_from_server: Arc<Mutex<Option<IpcReceiverWithContext<ServerToClientMsg>>>>,
    reading_from_stdin: Arc<Mutex<Option<Vec<u8>>>>,
    terminal_input: TerminalInput,
    stdin_stop: Option<Arc<std::io::PipeReader>>,
    connection_generation: Arc<std::sync::atomic::AtomicUsize>,
    generation: usize,
    // Pinned by the input handler for one event, so a racing replacement cannot receive it.
    input_generation: Option<u64>,
    orig_termios: Option<yinz_runtime::termios::WireTermios>,
    recovery: Arc<Mutex<Option<crate::remote_recovery::RecoveryControl>>>,
}

impl ClientOsInputOutput {
    fn is_current_connection(&self) -> bool {
        self.generation
            == self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire)
    }

    /// The caller holds the sender lock; recovery state is never locked across IPC.
    fn send_message(
        sender: &mut IpcSenderWithContext<ClientToServerMsg>,
        msg: ClientToServerMsg,
        control: Option<&crate::remote_recovery::RecoveryControl>,
        generation: Option<u64>,
    ) -> bool {
        let result = if control.is_some() {
            sender.send_client_msg_until(
                msg,
                time::Instant::now() + crate::remote_recovery::WRITE_TIMEOUT,
            )
        } else {
            sender.send_client_msg(msg)
        };
        if let Err(error) = result {
            log::warn!("failed to send message to server: {error:#}");
            if let (Some(control), Some(generation)) = (control, generation) {
                control.lost(
                    generation,
                    format!("Failed to write to the remote session: {error:#}"),
                );
            }
            false
        } else {
            true
        }
    }
}

impl std::fmt::Debug for ClientOsInputOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientOsInputOutput").finish()
    }
}

/// Control over the controlling terminal's state.
pub trait TtyControl {
    /// Returns the size of the terminal.
    fn get_terminal_size(&self) -> Size;
    /// Set the terminal to
    /// [raw mode](https://en.wikipedia.org/wiki/Terminal_mode).
    fn set_raw_mode(&mut self);
    /// Raw mode, except that the signal keys (Ctrl-C and friends) keep working.
    ///
    /// Used for the startup window, where the terminal must stop echoing before we query the host
    /// but nothing is reading stdin yet, so Ctrl-C has to reach us as a signal or not at all. The
    /// default is plain raw mode, for the fake terminals under test that have no signals to keep.
    fn set_raw_mode_keeping_signals(&mut self) {
        self.set_raw_mode();
    }
    /// Set the terminal to
    /// [cooked mode](https://en.wikipedia.org/wiki/Terminal_mode).
    fn unset_raw_mode(&self) -> Result<(), std::io::Error>;
    fn load_palette(&self) -> Palette;
    fn enable_mouse(&self) -> Result<()>;
    fn disable_mouse(&self) -> Result<()>;
}

/// Terminal bytes and their transport generation/eligibility at consumption.
pub type StampedStdin = (Vec<u8>, Option<(u64, bool)>);

pub(crate) fn stamp_stdin_consumption<T>(
    recovery: Option<&crate::remote_recovery::RecoveryControl>,
    consume: impl FnOnce() -> T,
) -> (T, Option<(u64, bool)>) {
    let before = recovery.map(|control| control.stamp());
    let result = consume();
    let stamp = recovery.map(|control| {
        let after = control.stamp();
        (after.0, after.1 && before == Some(after))
    });
    (result, stamp)
}

fn read_stdin_buffer(
    reader: &mut impl io::BufRead,
    recovery: Option<&crate::remote_recovery::RecoveryControl>,
) -> Result<StampedStdin, &'static str> {
    // fill_buf may wait through an entire recovery on an idle terminal. Only
    // stamp once bytes are available, around copying them out of the buffer.
    let buffer = reader.fill_buf().map_err(|error| {
        Err::<(), _>(error)
            .context("read terminal stdin")
            .non_fatal();
        "Failed to read stdin"
    })?;
    let result = stamp_stdin_consumption(recovery, || buffer.to_vec());
    reader.consume(result.0.len());
    Ok(result)
}

/// Query state belongs to the physical terminal through successive session connections.
#[derive(Clone, Default, Debug)]
pub struct TerminalInput(Arc<Mutex<Option<crate::StdinAnsiParser>>>);

impl TerminalInput {
    pub(crate) fn attach(&self) -> Arc<Mutex<crate::StdinAnsiParser>> {
        Arc::new(Mutex::new(
            self.0
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(crate::StdinAnsiParser::new),
        ))
    }

    pub(crate) fn release(&self, parser: &Mutex<crate::StdinAnsiParser>) {
        *self.0.lock().unwrap() = Some(parser.lock().unwrap().take_for_next_attachment());
    }
}

/// Access to the process's standard streams.
pub trait StdioAccess {
    fn terminal_input(&self) -> TerminalInput {
        TerminalInput::default()
    }
    /// Blocking stdin readers supply a wakeup so a committed switch can finish
    /// parsing all consumed bytes before the next attachment takes the terminal.
    fn stdin_read_waker(&mut self) -> io::Result<Box<dyn FnOnce() + Send>> {
        Ok(Box::new(|| {}))
    }
    /// Returns the writer that allows writing to standard output.
    fn get_stdout_writer(&self) -> Box<dyn io::Write>;
    /// Returns a writer that bounds stalls during terminal restoration.
    fn get_stdout_writer_for_teardown(&self) -> Box<dyn io::Write> {
        self.get_stdout_writer()
    }
    /// Discard terminal input until none arrives for `quiet`, for at most `limit`, then
    /// flush what the terminal has queued. Called while the terminal is still raw, before
    /// it is handed back, so late bytes are neither echoed nor read by the next program.
    fn discard_terminal_input(&self, _quiet: time::Duration, _limit: time::Duration) -> Result<()> {
        Ok(())
    }
    /// Returns a BufReader that allows to read from STDIN line by line, also locks STDIN
    fn get_stdin_reader(&self) -> Box<dyn io::BufRead>;
    /// Returns the raw contents of standard input.
    fn read_from_stdin(&mut self) -> Result<Vec<u8>, &'static str>;
    /// Read bytes with recovery eligibility. Blocking readers must override this
    /// to exclude their idle wait from the consumption stamps.
    fn read_stamped_stdin(
        &mut self,
        recovery: Option<&crate::remote_recovery::RecoveryControl>,
    ) -> Result<StampedStdin, &'static str> {
        let (result, stamp) = stamp_stdin_consumption(recovery, || self.read_from_stdin());
        result.map(|bytes| (bytes, stamp))
    }
    fn stdin_is_terminal(&self) -> bool {
        true
    }
    fn stdout_is_terminal(&self) -> bool {
        true
    }
    /// Returns an async stdin reader that can be polled in tokio::select
    fn get_async_stdin_reader(&self) -> Box<dyn AsyncStdin> {
        Box::new(AsyncStdinReader::new())
    }
}

/// How long a client waits for the server's socket to appear before giving up.
///
/// The wait is normally a few milliseconds — the server has usually just been
/// spawned by this same client and only has to bind. The margin is for a loaded
/// machine starting a debug build, not for a server that is in trouble: one that
/// has not bound in this long is not going to.
pub const CONNECT_TO_SERVER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
pub const CONNECT_TO_SERVER_RETRY_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(50);

/// The server socket never became connectable.
#[derive(Debug)]
pub struct ConnectToServerError {
    path: PathBuf,
    waited: std::time::Duration,
    attempts: usize,
    last_error: io::Error,
}

impl ConnectToServerError {
    /// The error the final connect attempt failed with.
    pub fn last_error(&self) -> &io::Error {
        &self.last_error
    }

    /// How long the client kept retrying before giving up.
    pub fn waited(&self) -> std::time::Duration {
        self.waited
    }

    /// How many connection attempts failed before the client gave up.
    pub fn attempts(&self) -> usize {
        self.attempts
    }
}

impl std::fmt::Display for ConnectToServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "could not connect to the yinz server at {} after {:?}: {}",
            self.path.display(),
            self.waited,
            self.last_error,
        )
    }
}

impl std::error::Error for ConnectToServerError {}

/// Connect to the server socket at `path`, retrying every `retry_interval`
/// until `timeout` has passed.
///
/// The one retry policy for every client, real or test double: the server is
/// usually spawned by the caller a moment earlier and only has to bind, so a
/// connect that keeps failing past the deadline means a server that is not
/// coming, and the caller gets an error naming the socket rather than a hang.
pub fn connect_with_deadline(
    path: &Path,
    timeout: std::time::Duration,
    retry_interval: std::time::Duration,
) -> Result<interprocess::local_socket::Stream, ConnectToServerError> {
    let started_at = std::time::Instant::now();
    let mut attempts = 0;
    log::info!(
        "attach trace: client pid={} IPC connect loop begin path={}",
        std::process::id(),
        path.display()
    );
    let deadline = std::time::Instant::now() + timeout;
    loop {
        attempts += 1;
        match yinz_ipc::consts::ipc_connect(path) {
            Ok(socket) => {
                log::info!(
                    "attach trace: client pid={} IPC connect succeeded after {:?} attempts={attempts}",
                    std::process::id(),
                    started_at.elapsed()
                );
                return Ok(socket);
            },
            Err(last_error) => {
                if std::time::Instant::now() >= deadline {
                    log::warn!(
                        "attach trace: client pid={} IPC connect timed out after {:?} attempts={attempts}: {last_error}",
                        std::process::id(),
                        started_at.elapsed()
                    );
                    return Err(ConnectToServerError {
                        path: path.to_path_buf(),
                        waited: timeout,
                        attempts,
                        last_error,
                    });
                }
                std::thread::sleep(retry_interval);
            },
        }
    }
}

/// The IPC link to the session's server process.
pub trait ServerConnection {
    #[doc(hidden)]
    fn pin_input_generation(&mut self, _generation: u64) {}
    #[doc(hidden)]
    fn set_remote_recovery(
        &self,
        _control: Option<crate::remote_recovery::RecoveryControl>,
    ) -> io::Result<()> {
        Ok(())
    }
    #[doc(hidden)]
    fn remote_recovery(&self) -> Option<crate::remote_recovery::RecoveryControl> {
        None
    }
    fn disconnect_session_connection(&self) {}
    fn recv_from_server_generation(&self, _generation: u64) -> IpcRecv<ServerToClientMsg> {
        self.recv_from_server()
    }
    /// Sends a message to the server.
    fn send_to_server(&self, msg: ClientToServerMsg);
    /// Replays cached terminal state. Real transports serialize this batch with live updates.
    #[doc(hidden)]
    fn replay_terminal_state(
        &self,
        control: &crate::remote_recovery::RecoveryControl,
        new_size: Size,
    ) {
        for message in control.replay_messages(new_size) {
            self.send_to_server(message);
        }
    }
    /// Receives a message on client-side IPC channel
    // This should be called from the client-side router thread only.
    ///
    /// Returns `IpcRecv` rather than an `Option` so that "the server hung up"
    /// is distinguishable from "that frame was garbage": the first is terminal
    /// and must not be retried, the second may be.
    fn recv_from_server(&self) -> IpcRecv<ServerToClientMsg>;
    fn recv_from_server_until(&self, _deadline: time::Instant) -> IpcRecv<ServerToClientMsg> {
        self.recv_from_server()
    }
    /// Establish a connection with the server socket.
    ///
    /// Fails rather than waiting forever: the server this is waiting on may
    /// never arrive (it failed to start, or it is wedged and never binds), and
    /// a client that spins on that gives the user a hang with nothing on screen
    /// to explain it.
    fn connect_to_server(&self, path: &Path) -> Result<(), ConnectToServerError>;
    fn install_session_connection(
        &self,
        _sender: IpcSenderWithContext<ClientToServerMsg>,
        _receiver: IpcReceiverWithContext<ServerToClientMsg>,
    ) -> io::Result<()> {
        Err(io::Error::other(
            "This client cannot switch destination connections",
        ))
    }
    fn update_session_name(&mut self, new_session_name: SessionName);
    fn spawn_server(
        &self,
        socket_path: &Path,
        debug: bool,
        session_name: &SessionName,
        env: &yinz_types::envs::EnvironmentVariables,
    ) -> Result<(), std::io::Error> {
        crate::spawn_server(socket_path, debug, session_name, env)
    }
}

/// Signals and other process-level environment the client reacts to.
pub trait SignalSource {
    /// Registers signals before returning; stopping or dropping the guard joins the listener.
    fn start_signal_listener(
        &self,
        sigwinch_cb: Box<dyn Fn() + Send>,
        quit_cb: Box<dyn Fn() + Send>,
    ) -> Result<SignalListener>;
    fn env_variable(&self, _name: &str) -> Option<String> {
        None
    }
    /// Returns an async signal listener that can be polled in tokio::select
    fn get_async_signal_listener(&self) -> io::Result<Box<dyn AsyncSignals>> {
        Ok(Box::new(AsyncSignalListener::new()?))
    }
}

/// Owns a signal worker and the operation that wakes it for shutdown.
pub struct SignalListener {
    stop: Option<Box<dyn FnOnce() + Send>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl SignalListener {
    /// `stop` must wake an idle `run` so it can return without another signal.
    pub fn spawn(
        stop: impl FnOnce() + Send + 'static,
        run: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        match thread::Builder::new()
            .name("signal_listener".to_string())
            .spawn(run)
        {
            Ok(thread) => Ok(Self {
                stop: Some(Box::new(stop)),
                thread: Some(thread),
            }),
            Err(error) => {
                stop();
                Err(error).context("failed to spawn the signal listener")
            },
        }
    }

    /// Cancel the listener and wait until its callbacks have been released.
    pub fn stop(mut self) -> Result<()> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> Result<()> {
        if let Some(stop) = self.stop.take() {
            stop();
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow!("signal listener panicked"))?;
        }
        Ok(())
    }
}

impl Drop for SignalListener {
    fn drop(&mut self) {
        self.stop_and_join().non_fatal();
    }
}

/// What the CLI client needs: a link to the server, the standard streams,
/// and the environment. It never touches the tty, so it does not ask for it.
pub trait CliClientOs: ServerConnection + StdioAccess + SignalSource {}
impl<T: ServerConnection + StdioAccess + SignalSource + ?Sized> CliClientOs for T {}

/// The `ClientOsApi` trait represents an abstract interface to the features of an operating system that
/// Yinz client requires.
///
/// It is the union of the four capability traits above. Code that needs the
/// whole client environment takes this; code that needs one slice of it should
/// take the narrower trait, which `dyn ClientOsApi` upcasts to.
pub trait ClientOsApi:
    TtyControl + StdioAccess + ServerConnection + SignalSource + Send + Sync + std::fmt::Debug
{
    /// Returns a [`Box`] pointer to this [`ClientOsApi`] struct.
    fn box_clone(&self) -> Box<dyn ClientOsApi>;
    /// Capture the host timezone for an attachment, including prepared session handoffs.
    fn capture_timezone(&self) -> Option<String> {
        yinz_runtime::client_time::capture_timezone()
    }
    /// Terminal settings captured before the client entered raw mode.
    fn original_termios(&self) -> Option<yinz_runtime::termios::WireTermios>;
    fn should_install_panic_hook(&self) -> bool {
        true
    }
}

impl TtyControl for ClientOsInputOutput {
    fn get_terminal_size(&self) -> Size {
        get_terminal_size()
    }
    fn set_raw_mode(&mut self) {
        crossterm::terminal::enable_raw_mode().expect("could not enable raw mode");
        // Explicitly, rather than leaning on `enable_raw_mode`: it early-returns once it has
        // stashed the terminal's original attributes, so the call above is a no-op when we are
        // being promoted from `set_raw_mode_keeping_signals` - which is exactly the case that
        // needs ISIG cleared.
        set_signal_keys(false);
    }
    fn set_raw_mode_keeping_signals(&mut self) {
        crossterm::terminal::enable_raw_mode().expect("could not enable raw mode");
        set_signal_keys(true);
    }
    fn unset_raw_mode(&self) -> Result<(), std::io::Error> {
        crossterm::terminal::disable_raw_mode()
    }
    fn load_palette(&self) -> Palette {
        // The terminal's own colours are not probed here: querying them over stdin
        // deadlocked some terminals (zellij-org/zellij#538). Light/dark detection now
        // happens through `theme_dark`/`theme_light` (see `yinz-cli/src/options.rs`).
        default_palette()
    }
    fn enable_mouse(&self) -> Result<()> {
        let mut stdout = self.get_stdout_writer();
        enable_mouse_support(&mut *stdout)
    }

    fn disable_mouse(&self) -> Result<()> {
        let mut stdout = self.get_stdout_writer();
        disable_mouse_support(&mut *stdout)
    }
}

impl StdioAccess for ClientOsInputOutput {
    fn terminal_input(&self) -> TerminalInput {
        self.terminal_input.clone()
    }
    fn stdin_read_waker(&mut self) -> io::Result<Box<dyn FnOnce() + Send>> {
        let (reader, writer) = std::io::pipe()?;
        self.stdin_stop = Some(Arc::new(reader));
        Ok(Box::new(move || drop(writer)))
    }
    fn read_from_stdin(&mut self) -> Result<Vec<u8>, &'static str> {
        self.read_stamped_stdin(None).map(|(bytes, _)| bytes)
    }
    fn read_stamped_stdin(
        &mut self,
        recovery: Option<&crate::remote_recovery::RecoveryControl>,
    ) -> Result<StampedStdin, &'static str> {
        // Readers from an old connection leave bytes for the new reader, even for equal names.
        let mut buffered_bytes = self.reading_from_stdin.lock().unwrap();
        if !self.is_current_connection() {
            return Err("Session ended");
        }
        match buffered_bytes.take() {
            Some(buffered_bytes) => Ok(stamp_stdin_consumption(recovery, || buffered_bytes)),
            None => {
                let stdin = std::io::stdin();
                if let Some(stop) = &self.stdin_stop
                    && !wait_for_stdin(&stdin, stop.as_ref()).map_err(|error| {
                        Err::<(), _>(error)
                            .context("wait for terminal stdin")
                            .non_fatal();
                        "Failed to wait for stdin"
                    })?
                {
                    return Err("Session ended");
                }
                let mut stdin = stdin.lock();
                let (read_bytes, stamp) = read_stdin_buffer(&mut stdin, recovery)?;

                if !self.is_current_connection() {
                    *buffered_bytes = Some(read_bytes);
                    Err("Session ended")
                } else {
                    Ok((read_bytes, stamp))
                }
            },
        }
    }
    fn get_stdout_writer(&self) -> Box<dyn io::Write> {
        stdout_writer(false)
    }

    fn get_stdout_writer_for_teardown(&self) -> Box<dyn io::Write> {
        stdout_writer(true)
    }

    fn discard_terminal_input(&self, quiet: time::Duration, limit: time::Duration) -> Result<()> {
        // Bytes a stopped reader left behind belong to the same stream.
        drop(self.reading_from_stdin.lock().unwrap().take());
        discard_terminal_input(quiet, limit)
    }

    fn get_stdin_reader(&self) -> Box<dyn io::BufRead> {
        let stdin = ::std::io::stdin();
        Box::new(stdin.lock())
    }

    fn stdin_is_terminal(&self) -> bool {
        let stdin = ::std::io::stdin();
        stdin.is_terminal()
    }

    fn stdout_is_terminal(&self) -> bool {
        let stdout = ::std::io::stdout();
        stdout.is_terminal()
    }
}

impl ServerConnection for ClientOsInputOutput {
    fn pin_input_generation(&mut self, generation: u64) {
        self.input_generation = Some(generation);
    }
    fn set_remote_recovery(
        &self,
        control: Option<crate::remote_recovery::RecoveryControl>,
    ) -> io::Result<()> {
        if control.is_some() {
            if let Some(sender) = self.send_instructions_to_server.lock().unwrap().as_ref() {
                sender.set_send_timeout(Some(crate::remote_recovery::WRITE_TIMEOUT))?;
            }
            if let Some(receiver) = self
                .receive_instructions_from_server
                .lock()
                .unwrap()
                .as_ref()
            {
                receiver.set_recv_timeout(Some(crate::remote_recovery::READ_POLL))?;
            }
        }
        *self.recovery.lock().unwrap() = control;
        Ok(())
    }
    fn remote_recovery(&self) -> Option<crate::remote_recovery::RecoveryControl> {
        if !self.is_current_connection() {
            return None;
        }
        self.recovery.lock().unwrap().clone()
    }
    fn disconnect_session_connection(&self) {
        if let Some(sender) = self.send_instructions_to_server.lock().unwrap().take() {
            sender
                .shutdown()
                .context("interrupt retired session reader")
                .non_fatal();
        }
        self.receive_instructions_from_server.lock().unwrap().take();
    }
    fn recv_from_server_generation(&self, generation: u64) -> IpcRecv<ServerToClientMsg> {
        let mut receiver = self.receive_instructions_from_server.lock().unwrap();
        if !self.is_current_connection() {
            return IpcRecv::Eof;
        }
        let control = self.remote_recovery();
        if control
            .as_ref()
            .is_some_and(|control| !control.can_read(generation))
        {
            return IpcRecv::Eof;
        }
        receiver
            .as_mut()
            .map(|receiver| {
                if control.is_some() {
                    receiver.recv_server_msg_until(
                        time::Instant::now() + crate::remote_recovery::READ_POLL,
                    )
                } else {
                    receiver.recv_server_msg()
                }
            })
            .unwrap_or(IpcRecv::Eof)
    }
    fn spawn_server(
        &self,
        socket_path: &Path,
        debug: bool,
        session_name: &SessionName,
        env: &yinz_types::envs::EnvironmentVariables,
    ) -> io::Result<()> {
        crate::spawn_server_with_termios(
            socket_path,
            debug,
            session_name,
            env,
            Some(&self.orig_termios),
        )
    }

    fn update_session_name(&mut self, _new_session_name: SessionName) {
        self.generation = self
            .connection_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1;
    }

    fn send_to_server(&self, msg: ClientToServerMsg) {
        if !self.is_current_connection() {
            return;
        }
        let startup_message = match &msg {
            ClientToServerMsg::AttachClient { .. } => Some("AttachClient"),
            ClientToServerMsg::FirstClientConnected { .. } => Some("FirstClientConnected"),
            _ => None,
        };
        let started_at = std::time::Instant::now();
        if let Some(kind) = startup_message {
            log::info!(
                "startup trace: client pid={} message={kind} waiting for IPC sender lock",
                std::process::id()
            );
        }
        let control = self.remote_recovery();
        let generation = self
            .input_generation
            .or_else(|| control.as_ref().map(|control| control.stamp().0));
        let mut sender = self.send_instructions_to_server.lock().unwrap();
        if !self.is_current_connection() {
            return;
        }
        // Observations and replay snapshots share the sender lock. Cache even while
        // offline, but never let a live update be overwritten by an older replay.
        if let Some(control) = &control {
            control.cache(&msg);
        }
        if control
            .as_ref()
            .is_some_and(|control| !control.can_write() || Some(control.stamp().0) != generation)
        {
            return;
        }
        if let Some(kind) = startup_message {
            log::info!(
                "startup trace: client pid={} message={kind} acquired IPC sender lock after {:?}",
                std::process::id(),
                started_at.elapsed()
            );
        }
        match sender.as_mut() {
            Some(sender) => {
                let sent = Self::send_message(sender, msg, control.as_ref(), generation);
                if let Some(kind) = startup_message {
                    log::info!(
                        "startup trace: client pid={} IPC {kind} write finished after {:?} ({})",
                        std::process::id(),
                        started_at.elapsed(),
                        if sent { "ok" } else { "error" }
                    );
                }
            },
            None => {
                log::warn!("Server not ready, dropping message.");
            },
        }
    }
    fn replay_terminal_state(
        &self,
        control: &crate::remote_recovery::RecoveryControl,
        new_size: Size,
    ) {
        let mut sender = self.send_instructions_to_server.lock().unwrap();
        if !self.is_current_connection() || !control.can_write() {
            return;
        }
        let Some(sender) = sender.as_mut() else {
            return;
        };
        let generation = control.stamp().0;
        for message in control.replay_messages(new_size) {
            if !control.can_write()
                || !Self::send_message(sender, message, Some(control), Some(generation))
            {
                break;
            }
        }
    }
    fn recv_from_server(&self) -> IpcRecv<ServerToClientMsg> {
        let Ok(mut receiver) = self.receive_instructions_from_server.lock() else {
            log::error!("client receiver lock poisoned");
            return IpcRecv::Eof;
        };
        if !self.is_current_connection() {
            return IpcRecv::Eof;
        }
        match receiver.as_mut() {
            Some(receiver) => receiver.recv_server_msg(),
            None => IpcRecv::Eof,
        }
    }
    fn recv_from_server_until(&self, deadline: time::Instant) -> IpcRecv<ServerToClientMsg> {
        let Ok(mut receiver) = self.receive_instructions_from_server.lock() else {
            return IpcRecv::Eof;
        };
        if !self.is_current_connection() {
            return IpcRecv::Eof;
        }
        match receiver.as_mut() {
            Some(receiver) => receiver.recv_server_msg_until(deadline),
            None => IpcRecv::Eof,
        }
    }
    fn install_session_connection(
        &self,
        sender: IpcSenderWithContext<ClientToServerMsg>,
        receiver: IpcReceiverWithContext<ServerToClientMsg>,
    ) -> io::Result<()> {
        *self
            .send_instructions_to_server
            .lock()
            .map_err(|_| io::Error::other("client sender lock poisoned"))? = Some(sender);
        *self
            .receive_instructions_from_server
            .lock()
            .map_err(|_| io::Error::other("client receiver lock poisoned"))? = Some(receiver);
        Ok(())
    }
    fn connect_to_server(&self, path: &Path) -> Result<(), ConnectToServerError> {
        let socket = connect_with_deadline(
            path,
            CONNECT_TO_SERVER_TIMEOUT,
            CONNECT_TO_SERVER_RETRY_INTERVAL,
        )?;
        let (sender, receiver) =
            setup_ipc(socket, path).map_err(|last_error| ConnectToServerError {
                path: path.to_owned(),
                waited: std::time::Duration::ZERO,
                attempts: 1,
                last_error,
            })?;
        *self.send_instructions_to_server.lock().unwrap() = Some(sender);
        *self.receive_instructions_from_server.lock().unwrap() = Some(receiver);
        Ok(())
    }
}

impl SignalSource for ClientOsInputOutput {
    fn start_signal_listener(
        &self,
        sigwinch_cb: Box<dyn Fn() + Send>,
        quit_cb: Box<dyn Fn() + Send>,
    ) -> Result<SignalListener> {
        let signals = BlockingSignalIterator::new().context("failed to register client signals")?;
        let handle = signals.handle();
        let stopped = signals.handle();
        let connection = self.clone();
        SignalListener::spawn(
            move || handle.close(),
            move || {
                let mut last_resize = None;
                for event in signals {
                    if !connection.is_current_connection() {
                        break;
                    }
                    match event {
                        SignalEvent::Resize => {
                            // Signal delivery coalesces bursts while the listener
                            // waits. Report the first resize immediately.
                            let delay = resize_delay(last_resize, time::Instant::now());
                            if !delay.is_zero() {
                                thread::sleep(delay);
                                if stopped.is_closed() || !connection.is_current_connection() {
                                    break;
                                }
                            }
                            last_resize = Some(time::Instant::now());
                            sigwinch_cb();
                        },
                        SignalEvent::Quit => {
                            quit_cb();
                            break;
                        },
                    }
                }
            },
        )
    }

    fn env_variable(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

impl ClientOsApi for ClientOsInputOutput {
    fn box_clone(&self) -> Box<dyn ClientOsApi> {
        Box::new((*self).clone())
    }
    fn original_termios(&self) -> Option<yinz_runtime::termios::WireTermios> {
        self.orig_termios.clone()
    }
}

impl Clone for Box<dyn ClientOsApi> {
    fn clone(&self) -> Box<dyn ClientOsApi> {
        self.box_clone()
    }
}

pub fn get_client_os_input() -> Result<ClientOsInputOutput, std::io::Error> {
    Ok(ClientOsInputOutput {
        orig_termios: nix::sys::termios::tcgetattr(io::stdin())
            .ok()
            .as_ref()
            .map(yinz_runtime::termios::WireTermios::from_termios),
        ..get_cli_client_os_input()?
    })
}

/// A one-shot command only needs the IPC connection. Its stdin may be a
/// terminal, a redirected file or a pipe carrying the command payload.
pub fn get_cli_client_os_input() -> Result<ClientOsInputOutput, std::io::Error> {
    let reading_from_stdin = Arc::new(Mutex::new(None));
    Ok(ClientOsInputOutput {
        send_instructions_to_server: Arc::new(Mutex::new(None)),
        receive_instructions_from_server: Arc::new(Mutex::new(None)),
        reading_from_stdin,
        terminal_input: Default::default(),
        stdin_stop: None,
        recovery: Arc::new(Mutex::new(None)),
        connection_generation: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        generation: 0,
        input_generation: None,
        orig_termios: None,
    })
}

pub const DEFAULT_STDIN_POLL_TIMEOUT_MS: u64 = 10;

/// A serialized stdout writer that waits out transient terminal backpressure.
pub(crate) fn stdout_writer(for_teardown: bool) -> Box<dyn io::Write> {
    // Hold the lock for the writer's whole life, including its waits on a full
    // terminal, so another thread cannot write into the middle of a frame.
    let stdout = ::std::io::stdout().lock();
    // Reopen the tty instead of changing stdout's shared file description: stdin
    // and the invoking shell can share it, and must retain their blocking mode.
    let tty = STDOUT_TTY
        .get_or_init(|| {
            if !stdout.is_terminal() {
                return None;
            }
            reopen_stdout_tty(&stdout)
                .context("writing frames through the shared, possibly blocking, stdout")
                .to_log()
                .ok()
        })
        .as_ref();
    let writer = StdoutWriter { stdout, tty };
    let wait = |writer: &StdoutWriter| match &writer.tty {
        Some(tty) => wait_until_stdout_is_writable(tty),
        _ => wait_until_stdout_is_writable(&writer.stdout),
    };
    if for_teardown {
        Box::new(crate::terminal_escapes::HostWriter::with_stall_policy(
            writer,
            wait,
            || true,
            crate::terminal_escapes::STALLED_OUTPUT_LIMIT,
        ))
    } else {
        Box::new(crate::terminal_escapes::HostWriter::new(writer, wait))
    }
}

/// A private, non-blocking file description for the terminal behind stdout.
fn reopen_stdout_tty(stdout: &io::StdoutLock<'_>) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = nix::unistd::ttyname(stdout).context("failed to name stdout's terminal")?;
    std::fs::OpenOptions::new()
        .write(true)
        .custom_flags((nix::fcntl::OFlag::O_NONBLOCK | nix::fcntl::OFlag::O_NOCTTY).bits())
        .open(&path)
        .with_context(|| {
            format!(
                "failed to reopen {} for non-blocking writes",
                path.display()
            )
        })
}

// Cache both success and failure across startup, frames, and teardown.
static STDOUT_TTY: OnceLock<Option<std::fs::File>> = OnceLock::new();

struct StdoutWriter {
    stdout: io::StdoutLock<'static>,
    tty: Option<&'static std::fs::File>,
}

impl StdoutWriter {
    fn writer(&mut self) -> io::Result<&mut dyn Write> {
        match &mut self.tty {
            Some(tty) => {
                // Standard stdout may hold newline-free text written before this frame.
                self.stdout.flush()?;
                Ok(tty)
            },
            None => Ok(&mut self.stdout),
        }
    }
}

impl Write for StdoutWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writer()?.write(bytes)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        self.writer()?.write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stdout.flush()
    }
}

/// A closed stop pipe wakes an idle tty reader. Give it priority when both
/// descriptors are readable so the next attachment can consume the input.
fn wait_for_stdin(
    stdin: &impl std::os::fd::AsFd,
    stop: &impl std::os::fd::AsFd,
) -> io::Result<bool> {
    use rustix::event::{fd_set_insert, fd_set_num_elements, select, FdSetElement, FdSetIter};
    use std::os::fd::AsRawFd;
    let stdin_fd = stdin.as_fd().as_raw_fd();
    let stop_fd = stop.as_fd().as_raw_fd();
    // macOS ttys support select. Size the set for the actual stop pipe, which may
    // have a high descriptor number in a client with many inherited descriptors.
    let nfds = stdin_fd.max(stop_fd) + 1;
    let mut readable = vec![FdSetElement::default(); fd_set_num_elements(2, nfds)];
    loop {
        readable.fill(FdSetElement::default());
        fd_set_insert(&mut readable, stdin_fd);
        fd_set_insert(&mut readable, stop_fd);
        // SAFETY: stdin and stop keep both descriptors in the set open during select.
        match unsafe { select(nfds, Some(&mut readable), None, None, None) } {
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(_) if FdSetIter::new(&readable).any(|fd| fd == stop_fd) => return Ok(false),
            Ok(_) if FdSetIter::new(&readable).any(|fd| fd == stdin_fd) => return Ok(true),
            Ok(_) => continue,
        }
    }
}

/// Read and drop terminal input until it has been quiet for `quiet` or `limit` has passed,
/// then flush the terminal's input queue.
///
/// Reads through a private non-blocking description of the tty, so a reader that stopped
/// mid-read on the shared stdin cannot leave this one waiting for input that never comes.
fn discard_terminal_input(quiet: time::Duration, limit: time::Duration) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return Ok(());
    }
    let path = nix::unistd::ttyname(&stdin).context("failed to name stdin's terminal")?;
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NONBLOCK | nix::fcntl::OFlag::O_NOCTTY).bits())
        .open(&path)
        .with_context(|| format!("failed to reopen {} to discard input", path.display()))?;
    let deadline = time::Instant::now() + limit;
    let mut discarded = 0usize;
    let mut buf = [0u8; 4096];
    while let Some(left) = deadline
        .checked_duration_since(time::Instant::now())
        .filter(|left| !left.is_zero())
    {
        if !wait_until_readable(&tty, quiet.min(left))
            .context("failed to wait for terminal input")?
        {
            break;
        }
        match tty.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => discarded += n,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {},
            Err(error) => return Err(error).context("failed to discard terminal input"),
        }
    }
    nix::sys::termios::tcflush(&tty, nix::sys::termios::FlushArg::TCIFLUSH)
        .context("failed to flush terminal input")?;
    log::info!("discarded {discarded} bytes of terminal input before restoring the terminal");
    Ok(())
}

/// Wait until `fd` has input, returning false if `timeout` passes. `select` supports macOS ttys.
pub(crate) fn wait_until_readable(
    fd: &impl std::os::fd::AsFd,
    timeout: time::Duration,
) -> io::Result<bool> {
    use rustix::event::{fd_set_insert, fd_set_num_elements, select, FdSetElement, Timespec};
    use std::os::fd::AsRawFd;
    let raw = fd.as_fd().as_raw_fd();
    let nfds = raw + 1;
    let mut readable = vec![FdSetElement::default(); fd_set_num_elements(1, nfds)];
    let deadline = time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(time::Instant::now());
        let timeout = Timespec::try_from(left).map_err(io::Error::other)?;
        readable.fill(FdSetElement::default());
        fd_set_insert(&mut readable, raw);
        // SAFETY: `fd` keeps its descriptor open for the duration of select.
        match unsafe { select(nfds, Some(&mut readable), None, None, Some(&timeout)) } {
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(ready) => return Ok(ready > 0),
        }
    }
}

/// Pause while the terminal is full, then let HostWriter retry. A timeout is temporary
/// backpressure, not an error.
fn wait_until_stdout_is_writable(stdout: &impl std::os::fd::AsFd) -> io::Result<()> {
    wait_until_writable(stdout, time::Duration::from_millis(100)).map(|_| ())
}

#[must_use = "a completed wait may have timed out without making the terminal writable"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteReadiness {
    Writable,
    TimedOut,
}

/// Wait until `fd` can take output or the timeout expires.
///
/// `select`, not `poll`: macOS `poll` does not support ttys and answers `POLLNVAL`, which
/// would turn ordinary backpressure into a failed write. tmux waits on ttys the same way.
/// A closed terminal still reports ready, and the retried write then returns its error.
fn wait_until_writable(
    fd: &impl std::os::fd::AsFd,
    timeout: time::Duration,
) -> io::Result<WriteReadiness> {
    use nix::sys::select::{select, FdSet};
    use nix::sys::time::{TimeVal, TimeValLike};
    use std::os::fd::AsRawFd;
    if fd.as_fd().as_raw_fd() as usize >= nix::libc::FD_SETSIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "terminal descriptor exceeds select's FD_SETSIZE limit",
        ));
    }
    let mut writable = FdSet::new();
    writable.insert(fd.as_fd());
    let micros = i64::try_from(timeout.as_micros()).unwrap_or(i64::MAX);
    let mut timeout = TimeVal::microseconds(micros);
    select(None, None, Some(&mut writable), None, Some(&mut timeout))
        .map(|ready| {
            if ready > 0 {
                WriteReadiness::Writable
            } else {
                WriteReadiness::TimedOut
            }
        })
        .map_err(io::Error::from)
}

#[cfg(test)]
#[path = "unit/os_input_output_tests.rs"]
mod tests;
