//! IPC stuff for starting to split things into a client and server model.
use interprocess::local_socket::Stream as LocalSocketStream;
use log::warn;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt::{Display, Error, Formatter},
    io::{self, Read, Write},
    marker::PhantomData,
    sync::{Arc, OnceLock},
    time::Instant,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::ClientId;
use yinz_types::data::PaneId;
use yinz_types::data::SessionConnection;
use yinz_types::diagnostics::ErrorContext;
use yinz_types::input::actions::Action;
use yinz_types::input::cli_assets::CliAssets;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::TabNumber;
use yinz_types::keys::KeyModifier;
use yinz_types::keys::KeyWithModifier;
use yinz_types::pane_size::Size;
use yinz_types::pane_size::SizeInPixels;
use yinz_types::pointer::{PixelMotion, WantedMotion};
use yinz_types::render_negotiation::{
    AttachmentGeneration, Request, PANE_GRIDS, PANE_TEXT_SCALES, PANE_TITLES,
};
use yinz_types::style::HostTerminalThemeMode;
use yinz_types::style::Style;

// Protobuf imports
use crate::client_server_contract::client_server_contract::{
    ClientToServerMsg as ProtoClientToServerMsg, ServerToClientMsg as ProtoServerToClientMsg,
};
use prost::Message;

mod attachment_envelope;
use attachment_envelope::{Direction, Envelope};

mod enum_conversions;
mod protobuf_conversion;

#[cfg(test)]
mod tests;
#[cfg(test)]
#[path = "ipc/unit/write_deadline.rs"]
mod write_deadline_tests;

/// A bidirectional byte stream that supports cloning for simultaneous read/write.
pub trait IpcStream: Read + Write + Send + 'static {
    fn try_clone_stream(&self) -> io::Result<Box<dyn IpcStream>>;
    /// Wake a reader blocked on another clone when a client deliberately retires a connection.
    fn shutdown(&self) -> io::Result<()> {
        Ok(())
    }

    /// Bound every read with `timeout`, or remove the bound with `None`.
    ///
    /// A read that runs out of time fails with `WouldBlock` (Linux and macOS) or
    /// `TimedOut`, which `classify_read_error` reports as
    /// [`IpcRecv::Idle`]. Partial headers and payloads stay in the receiver and
    /// resume on the next read, including after the timeout is removed.
    fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()>;

    /// Bound every write with `timeout`, or remove the bound with `None`.
    fn set_write_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()>;
}

impl IpcStream for LocalSocketStream {
    fn shutdown(&self) -> io::Result<()> {
        use std::os::fd::{AsFd, AsRawFd};
        let LocalSocketStream::UdSocket(stream) = self;
        // SAFETY: `stream` owns a live socket descriptor for the duration of this call.
        if unsafe { libc::shutdown(stream.as_fd().as_raw_fd(), libc::SHUT_RDWR) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    fn try_clone_stream(&self) -> io::Result<Box<dyn IpcStream>> {
        use interprocess::TryClone;
        Ok(Box::new(self.try_clone()?))
    }

    fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        use interprocess::local_socket::traits::Stream as _;
        allow_closed_peer(self.set_recv_timeout(timeout))
    }

    fn set_write_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        use interprocess::local_socket::traits::Stream as _;
        allow_closed_peer(self.set_send_timeout(timeout))
    }
}

/// Accepts the refusal of a socket timeout that only means that the peer has closed.
///
/// macOS then answers every `SO_RCVTIMEO` and `SO_SNDTIMEO` with `EINVAL`, even while the peer's
/// last message is still queued. Passing that on would discard the message. No bound is needed any
/// more: a read returns what is queued and then the end, and a write fails with `EPIPE`.
///
/// This hides no invalid timeout. The standard library rejects a zero duration without an OS error
/// and clamps one that is too long.
fn allow_closed_peer(set: io::Result<()>) -> io::Result<()> {
    match set {
        Err(error)
            if cfg!(target_vendor = "apple") && error.raw_os_error() == Some(libc::EINVAL) =>
        {
            Ok(())
        },
        set => set,
    }
}

#[derive(Default, Serialize, Deserialize, Debug, Clone)]
pub struct ClientAttributes {
    pub size: Size,
    pub style: Style,
}

#[derive(Default, Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelDimensions {
    pub text_area_size: Option<SizeInPixels>,
    pub character_cell_size: Option<SizeInPixels>,
    /// The grid observed with this text-area report, independent of resize-message ordering.
    #[serde(default)]
    pub text_area_grid_size: Option<Size>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ColorRegister {
    pub index: usize,
    pub color: String,
}

impl PixelDimensions {
    pub fn merge(&mut self, other: PixelDimensions) {
        if let Some(text_area_size) = other.text_area_size {
            self.text_area_size = Some(text_area_size);
            self.text_area_grid_size = other.text_area_grid_size;
        }
        if let Some(character_cell_size) = other.character_cell_size {
            self.character_cell_size = Some(character_cell_size);
        }
    }
}

/// Filters for the explicitly selected normalized agent lifecycle stream.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSubscription {
    pub panes: Vec<String>,
    pub projects: Vec<String>,
    pub kinds: Vec<String>,
    pub lifecycle_types: Vec<String>,
    pub cursor: Option<String>,
}

// Types of messages sent from the client to the server
#[derive(
    Serialize,
    Deserialize,
    Debug,
    Clone,
    PartialEq,
    strum_macros::IntoStaticStr,
    strum_macros::VariantNames,
)]
pub enum ClientToServerMsg {
    /// A promoted native successor asks its destination to authorize a transition (#257).
    NativeTransition(yinz_types::update_client::NativeTransitionRequest),
    NativeUpdateControl(yinz_types::update_client::NativeControl),
    /// Ingress-only disposition. The socket must leave ordinary routing.
    RefusedNativeUpdate,
    NativeRenderRequest(yinz_types::render_negotiation::Request),
    StructuredRenderSupport {
        supported: bool,
    },
    RenderFrameAck {
        seq: u64,
    },
    UpdateReply(yinz_types::update_client::Reply),
    SessionUpdate(yinz_types::session_update::Request),
    SessionReply(yinz_types::session_destination::Reply),
    AgentControl(yinz_types::agent::control::AgentRequest),
    PluginRequest {
        request_id: String,
        request: yinz_types::cli::PluginRequest,
    },
    DataRequest {
        request_id: String,
        request: yinz_types::cli::DataRequest,
    },
    AgentReport(yinz_types::agent::report::AgentReport),
    DetachSession {
        client_ids: Vec<ClientId>,
    },
    TerminalPixelDimensions {
        pixel_dimensions: PixelDimensions,
    },
    PaneMetrics(yinz_types::structured_render::PaneMetrics),
    PaneMouse(yinz_types::structured_render::PaneMouse),
    /// A mouse event with the pointer's place in its cell. On the wire it is an
    /// `Action::MouseEvent` with one more field, so an older server handles it by cell.
    Mouse {
        event: yinz_types::mouse::MouseEvent,
        offset: yinz_types::pointer::PointerOffset,
    },
    /// Only while [`ServerToClientMsg::SetPixelMotion`] asks for it.
    PixelMotion(PixelMotion),
    /// The text size this window wants for the pane it has focused.
    PaneTextSize(yinz_types::structured_render::PaneTextSize),
    /// The top-row columns a native window's display cutout hides, or `None`
    /// if it covers none. Sent only to servers that select
    /// `render_negotiation::DISPLAY_CUTOUT`, and with more than one row only to
    /// those that also select `DISPLAY_CUTOUT_ROWS`. Those are told `None` as a first
    /// report too: they keep a new client's tab bar at its height until one arrives. The columns
    /// `0..0`, a tall tab bar without a notch, are only for those that select `TALL_TABS`.
    TopRowCutout {
        columns: Option<yinz_types::data::CutoutColumns>,
    },
    /// Whether this window draws typed text before the session shows it. Sent when that starts or
    /// ends on a connection, and only to servers that select `render_negotiation::ECHO_REPORTS`.
    PredictiveEcho {
        active: bool,
    },
    /// A sample for the connection tooltip. Only sent in response to a native
    /// navigation frame requesting it, so older servers never see this message.
    QuicStats(yinz_types::tab_bar::QuicStats),
    /// The pointer is no longer over this window, so nothing in it is hovered. Sent only to servers
    /// that select `render_negotiation::POINTER_LEAVE`.
    PointerLeft,
    /// Whether this client's window is on screen, as far as its host terminal or window system
    /// says. A client that never sends it counts as visible. Sent only to servers that set
    /// `ServerToClientMsg::Connected::window_visibility` or, from a native window, select
    /// `render_negotiation::WINDOW_VISIBILITY`.
    WindowVisibility {
        visible: bool,
    },
    BackgroundColor {
        color: String,
    },
    ForegroundColor {
        color: String,
    },
    ColorRegisters {
        color_registers: Vec<ColorRegister>,
    },
    RequestRepaint,
    TerminalResize {
        new_size: Size,
    },
    FirstClientConnected {
        cli_assets: CliAssets,
    },
    AttachClient {
        cli_assets: CliAssets,
        tab_number_to_focus: Option<TabNumber>,
        #[serde(default, with = "yinz_types::pane_id::legacy_reference")]
        pane_to_focus: Option<PaneId>,
    },
    AttachWatcherClient {
        terminal_size: Size,
    },
    /// A retired action recognized only on incoming IPC bytes.
    #[serde(skip)]
    RetiredArrangePanesByProject,
    RetiredPlugin(String),
    Action {
        action: Action,
        terminal_id: Option<yinz_types::internal_ids::TerminalId>,
        client_id: Option<ClientId>,
        is_cli_client: bool,
    },
    Key {
        key: KeyWithModifier,
        raw_bytes: Vec<u8>,
        is_kitty_keyboard_protocol: bool,
    },
    Paste(String),
    /// Committed text, resolved in the current input mode without paste markers or bindings.
    Text(String),
    ClientExited,
    SignalQuit,
    KillSession,
    KillSessionWithCompletion {
        #[serde(default)]
        report_progress: bool,
    },
    QuerySessionRun,
    ConnStatus,
    SubscribeToPaneRenders {
        pane_ids: Vec<PaneId>,
        scrollback: Option<usize>,
        ansi: bool,
    },
    /// `yinz events`: stream the session's state events, as plugins receive them. Event types
    /// travel by name (`EventType::from_cli_name`); an empty list is every streamable one.
    SubscribeToEvents {
        event_types: Vec<String>,
        #[serde(default)]
        options: EventSubscription,
    },
    DesktopNotificationResponse {
        raw_bytes: Vec<u8>,
    },
    ForwardedReplyFromHost {
        token: u32,
        reply_bytes: Vec<u8>,
    },
    HostTerminalThemeChanged {
        mode: HostTerminalThemeMode,
    },
    NestedSessionFrameFromHost {
        payload_bytes: Vec<u8>,
    },
    KittyGraphicsSupport {
        supported: bool,
    },
    /// The host terminal answered the keyboard query: whether the Kitty keyboard flags this
    /// client pushed took effect. A terminal that stays silent sends nothing.
    KittyKeyboardSupport {
        supported: bool,
    },
    SixelSupport {
        supported: bool,
    },
    /// Whether this client's host terminal presents a frame atomically (DECSET 2026
    /// synchronised output). The server uses it to decide whether the cursor has to be hidden
    /// while a frame paints: inside an atomic frame nothing intermediate is ever displayed, so
    /// the hide/show pair is churn that restarts the host's cursor blink phase on every frame.
    SynchronizedOutputSupport {
        supported: bool,
    },
    RequestSessionList,
    /// The host terminal gained or lost keyboard focus (DECSET 1004 report).
    HostTerminalFocusChanged {
        focused: bool,
    },
    /// Focus loss because the native window is now showing a different session.
    HostTerminalParked,
    /// The window adopted a fresh attachment or resumed a parked one.
    /// Older servers see the same focus state as during confirmation.
    HostTerminalShown {
        focused: bool,
    },
    /// Which modifier keys the host terminal says are physically down, sent when the set
    /// changes. The set is complete each time, so an empty one means everything came back up.
    ModifiersHeld {
        modifiers: BTreeSet<KeyModifier>,
    },
}

impl ClientToServerMsg {
    /// Whether this is one of the inputs that a client and the server both count on a
    /// connection, from 1, for `render_negotiation::INPUT_ACKS`.
    pub fn is_counted_input(&self) -> bool {
        matches!(self, Self::Key { .. } | Self::Text(_) | Self::Paste(_))
    }
}

/// How the error ends that tells the CLI that the outcome of an action is unknown. The CLI knows by
/// this text that the action did not fail, so a change to it stops a `send-keys` to a slow program
/// after its first key wherever client and server differ in version.
pub const UNCONFIRMED_ACTION: &str = "was not confirmed in time; it may still take effect";

// Types of messages sent from the server to the client
#[derive(
    Serialize,
    Deserialize,
    Debug,
    Clone,
    PartialEq,
    strum_macros::IntoStaticStr,
    strum_macros::VariantNames,
)]
pub enum ServerToClientMsg {
    /// The destination's decision on a [`ClientToServerMsg::NativeTransition`].
    NativeTransitionDecision(yinz_types::update_client::NativeTransitionDecision),
    NativeUpdateGrant(yinz_types::update_client::NativeGrant),
    NativeUpdateBaseline {
        header: yinz_types::update_client::NativeBaselineHeader,
        frame: Vec<u8>,
    },
    NativeUpdateProjectionRefused(yinz_types::update_client::NativeProjectionRefusal),
    NativeRenderResult(yinz_types::render_negotiation::Decision),
    RenderFrame {
        frame: Vec<u8>,
    },
    UpdateRequest(yinz_types::update_client::Request),
    SessionUpdateReply(yinz_types::session_update::Reply),
    SessionRequest(yinz_types::session_destination::Request),
    AgentControl(yinz_types::agent::control::AgentResponse),
    PluginResponse {
        request_id: String,
        result: Result<yinz_types::cli::PluginResponse, String>,
    },
    DataResponse {
        request_id: String,
        result: Result<String, String>,
    },
    KillSessionComplete {
        error: Option<String>,
    },
    SessionRun(String),
    KillSessionProgress,
    AgentReportAccepted {
        report_id: String,
    },
    /// The session is handing its agent reports to a replacement server. The report was
    /// not queued; the reporter should reconnect and send it again.
    AgentReportRetry {
        report_id: String,
    },
    Render {
        content: String,
    },
    UnblockInputThread,
    Exit {
        exit_reason: ExitReason,
    },
    Connected {
        #[serde(default)]
        native_render_revision: Option<u32>,
        warp_companions: bool,
        #[serde(default)]
        warp_held_terminals: bool,
        #[serde(default)]
        warp_agent_tracking: bool,
        #[serde(default)]
        warp_pane_metadata: bool,
        /// Highest supported semantic terminal snapshot version (zero for legacy peers).
        #[serde(default)]
        warp_terminal_state: u32,
        #[serde(default)]
        signal_quit: bool,
        /// The server accepts `ClientToServerMsg::WindowVisibility` on this connection.
        #[serde(default)]
        window_visibility: bool,
        #[serde(default)]
        update_protocol: u32,
        #[serde(default)]
        server_version: String,
        #[serde(default)]
        server_host: String,
    },
    Log {
        lines: Vec<String>,
    },
    WarpAdoptionFailed(yinz_types::data::WarpAdoptionFailure),
    LogError {
        lines: Vec<String>,
    },
    SwitchSession {
        connect_to_session: SessionConnection,
    },
    UnblockCliPipeInput {
        pipe_name: String,
    },
    /// Built with [`ServerToClientMsg::cli_pipe_output`], which holds it to the frame limit.
    CliPipeOutput {
        pipe_name: String,
        output: String,
    },
    QueryTerminalSize,
    RenamedSession {
        name: SessionName,
    },
    ConfigFileUpdated,
    ClipboardUpdate {
        content: String,
    },
    /// Open a URL on the client's machine. Only for clients with `CliAssets::supports_open_url`.
    OpenUrl {
        url: String,
    },
    DesktopNotification {
        content: String,
    },
    RepaintComplete,
    SetMouseMode {
        enabled: bool,
    },
    /// `Pixels` while the pane under the pointer, or the one that holds its drag, wants motion
    /// inside a cell. `PastGrid` while a text selection at the top or bottom row can scroll by
    /// repeated motion past the grid. Only for clients with `CliAssets::supports_pixel_motion`.
    SetPixelMotion(WantedMotion),
    PaneRenderUpdate {
        pane_id: PaneId,
        viewport: Vec<String>,
        scrollback: Option<Vec<String>>,
        is_initial: bool,
    },
    SubscribedPaneClosed {
        pane_id: PaneId,
    },
    /// One event for a `SubscribeToEvents` client: its type by name, and the `Event` as JSON.
    /// JSON rather than a second protobuf mirror of `Event`, which already has one for plugins.
    EventUpdate {
        event_type: String,
        event_json: String,
    },
    ForwardQueryToHost {
        token: u32,
        query_bytes: Vec<u8>,
        resolve_async: bool,
    },
    EmitNestedSessionFrame {
        payload_bytes: Vec<u8>,
    },
}

// Small inputs and control messages pay for the largest inline variant.
// Bound the inline storage per 1,024 messages to 1.5 MiB in and 2 MiB out.
// This is independent of serialized frame limits and heap-backed payloads.
// Box large, infrequent additions such as new launch options.
const _: () = {
    assert!(
        size_of::<ClientToServerMsg>() <= 1536,
        "client messages exceed the inline size budget",
    );
    assert!(
        size_of::<ServerToClientMsg>() <= 2048,
        "server messages exceed the inline size budget",
    );
};

impl ServerToClientMsg {
    /// A CLI pipe's output, refused when its frame would be over [`MAX_IPC_FRAME_LEN`].
    ///
    /// [`IpcSenderWithContext::send_server_msg`] refuses that frame too, but on the thread that
    /// writes to the client, where the refusal can only be logged; a CLI then takes the unblock
    /// that follows for a reply with no output. Refused here, the server can answer the pipe.
    pub fn cli_pipe_output(pipe_name: String, output: String) -> Result<Self> {
        // Measured on the wire message itself, which takes both strings without copying them.
        let frame = ProtoServerToClientMsg::from(Self::CliPipeOutput { pipe_name, output });
        check_frame_len(frame.encoded_len())?;
        Self::try_from(frame)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum ExitReason {
    Normal,
    NormalDetached,
    ForceDetached,
    CannotAttach,
    Disconnect,
    KickedByHost,
    CustomExitStatus(i32),
    Error(String),
}

impl ExitReason {
    /// Format a client exit using the attachment's current identity.
    pub fn message(&self, session_name: Option<&str>) -> String {
        match self {
            Self::Normal => "Bye from Yinz!".into(),
            Self::NormalDetached => "Session detached".into(),
            Self::ForceDetached => {
                "Session was detached from this client (possibly because another client connected)"
                    .into()
            },
            Self::CannotAttach => {
                "Session attached to another client. Use --force flag to force connect.".into()
            },
            Self::Disconnect => {
                let session_tip = match session_name {
                    Some(name) => format!("`yinz attach {}`", name),
                    None => "see `yinz ls` and `yinz attach`".to_string(),
                };
                format!(
                    "
Your yinz client lost connection to the yinz server.

As a safety measure, you have been disconnected from the current yinz session.
However, the session should still exist and none of your data should be lost.

This usually means that your terminal didn't process server messages quick
enough. Maybe your system is currently under high load, or your terminal
isn't performant enough.

There are a few things you can try now:
    - Reattach to your previous session and see if it works out better this
      time: {session_tip}
    - Try using a faster (maybe GPU-accelerated) terminal emulator
    "
                )
            },
            Self::KickedByHost => "Disconnected by host".into(),
            Self::CustomExitStatus(exit_status) => format!("Exit {}", exit_status),
            Self::Error(e) => format!("Error occurred in server:\n{}", e),
        }
    }
}

impl Display for ExitReason {
    fn fmt(&self, f: &mut Formatter) -> Result<(), Error> {
        write!(f, "{}", self.message(None))
    }
}

#[derive(Debug)]
pub struct InvalidOfferEcho;

/// Negotiation metadata belongs to this socket and is shared only with its cloned halves.
/// The two directions cross the decision boundary in FIFO order independently.
#[derive(Default)]
struct SocketNegotiation {
    server_owner: OnceLock<AttachmentGeneration>,
    advertised: std::sync::atomic::AtomicBool,
    pane_grids: std::sync::atomic::AtomicBool,
    received_offer: OnceLock<bool>,
    viewer_advertisement: OnceLock<Option<AttachmentGeneration>>,
}

fn generation(bytes: Option<&[u8]>) -> Result<Option<AttachmentGeneration>> {
    bytes
        .map(|bytes| {
            bytes
                .try_into()
                .map(AttachmentGeneration)
                .context("attachment generation must be 16 bytes")
        })
        .transpose()
}

/// Sends messages on a stream socket, along with an [`ErrorContext`].
pub struct IpcSenderWithContext<T: Serialize> {
    sender: Box<dyn IpcStream>,
    closed: bool,
    negotiation: Arc<SocketNegotiation>,
    tags_required: bool,
    quic_viewer: bool,
    _phantom: PhantomData<T>,
}

impl<T: Serialize> IpcSenderWithContext<T> {
    /// Interrupt active I/O without acquiring the lock held by the writer.
    pub fn shutdown_handle(
        &self,
    ) -> io::Result<impl FnOnce() -> io::Result<()> + Send + 'static + use<T>> {
        let stream = self.sender.try_clone_stream()?;
        Ok(move || stream.shutdown())
    }

    pub fn shutdown(&self) -> io::Result<()> {
        self.sender.shutdown()
    }
    /// Returns a sender to the given [LocalSocketStream](interprocess::local_socket::LocalSocketStream).
    pub fn new(sender: LocalSocketStream) -> Self {
        Self::from_boxed(Box::new(sender))
    }

    fn from_boxed(sender: Box<dyn IpcStream>) -> Self {
        Self {
            sender,
            closed: false,
            negotiation: Arc::default(),
            tags_required: false,
            quic_viewer: false,
            _phantom: PhantomData,
        }
    }

    /// Bound every following write with `timeout`, or lift the bound with `None`.
    pub fn set_send_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.sender.set_write_timeout(timeout)
    }

    pub fn send_client_msg(&mut self, msg: ClientToServerMsg) -> Result<()> {
        let proto_msg = self.client_envelope(msg)?;
        self.send_message(&proto_msg)
    }

    /// Bound the whole frame, including partial writes and flushing, by one deadline.
    /// Like `recv_server_msg_until`, this updates the socket's timeout.
    pub fn send_client_msg_until(
        &mut self,
        msg: ClientToServerMsg,
        deadline: Instant,
    ) -> Result<()> {
        let proto_msg = self.client_envelope(msg)?;
        self.send_message_with_deadline(&proto_msg, Some(deadline))
    }

    pub fn tagged_viewer(&self) -> bool {
        matches!(self.negotiation.viewer_advertisement.get(), Some(Some(_)))
    }
    /// Transport of this socket's opening, including a promoted or recovered viewer.
    pub fn quic_viewer(&self) -> bool {
        self.quic_viewer
    }

    fn client_envelope(&mut self, msg: ClientToServerMsg) -> Result<ProtoClientToServerMsg> {
        if let ClientToServerMsg::AttachClient { cli_assets, .. }
        | ClientToServerMsg::FirstClientConnected { cli_assets } = &msg
        {
            self.quic_viewer =
                cli_assets.over_ssh == Some(true) && cli_assets.over_quic == Some(true);
        }
        let offer = matches!(
            &msg,
            ClientToServerMsg::NativeRenderRequest(Request::Offer(_))
        );
        let mut envelope: ProtoClientToServerMsg = msg.try_into()?;
        if let Some(Some(owner)) = self.negotiation.viewer_advertisement.get() {
            self.tags_required |= offer;
            if self.tags_required {
                envelope.attachment_generation = Some(owner.0.to_vec());
            }
        }
        Ok(envelope)
    }

    fn server_envelope(&mut self, msg: ServerToClientMsg) -> ProtoServerToClientMsg {
        use crate::client_server_contract::client_server_contract::server_to_client_msg::Message;
        use yinz_types::render_negotiation::Decision;
        if let ServerToClientMsg::NativeRenderResult(decision) = &msg {
            let enabled = match decision {
                Decision::Selected(a) => Some(a.features & PANE_GRIDS != 0),
                Decision::Withdrawn(_) => Some(false),
                Decision::Rejected(_) => None,
            };
            if let Some(enabled) = enabled {
                self.negotiation
                    .pane_grids
                    .store(enabled, std::sync::atomic::Ordering::Release);
            }
        }
        let mut envelope: ProtoServerToClientMsg = msg.into();
        if let Some(owner) = self.negotiation.server_owner.get() {
            match &mut envelope.message {
                Some(Message::Connected(connected))
                    if connected.native_render_revision.is_some() =>
                {
                    connected.attachment_generation = Some(owner.0.to_vec());
                    self.negotiation
                        .advertised
                        .store(true, std::sync::atomic::Ordering::Release);
                },
                Some(Message::NativeRenderResult(_))
                    if self.negotiation.received_offer.get() == Some(&true) =>
                {
                    self.tags_required = true;
                },
                _ => {},
            }
            if self.tags_required {
                envelope.attachment_generation = Some(owner.0.to_vec());
            }
        }
        envelope
    }

    pub fn send_server_msg(&mut self, msg: ServerToClientMsg) -> Result<()> {
        let proto_msg = self.server_envelope(msg);
        self.send_message(&proto_msg)
    }

    pub fn send_server_msg_observing(
        &mut self,
        msg: ServerToClientMsg,
        limit: usize,
        prepared: impl FnOnce(),
        mut progress: impl FnMut(),
    ) -> Result<()> {
        if self.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "IPC sender is closed").into());
        }
        let limit = limit.min(MAX_IPC_FRAME_LEN);
        let one_shot_output = matches!(
            msg,
            ServerToClientMsg::Log { .. }
                | ServerToClientMsg::LogError { .. }
                | ServerToClientMsg::PaneRenderUpdate {
                    scrollback: Some(_),
                    ..
                }
        );
        let proto = self.server_envelope(msg);
        let length = proto.encoded_len();
        if length > limit {
            return Err(NativeEnvelopeTooLarge { length, limit }.into());
        }
        prepared();
        let mut writer = DeadlineWriter {
            stream: &mut *self.sender,
            deadline: None,
            progress: Some(&mut progress),
        };
        let release_pages = one_shot_output && length >= 1024 * 1024;
        let result = write_protobuf_message(&mut writer, &proto, release_pages)
            .and_then(|()| writer.flush().context("flush server IPC message"));
        if result.as_ref().is_err_and(|error| error.is::<io::Error>()) {
            self.closed = true;
        }
        result
    }

    /// Preflight the complete packet before the provisional writer's final gate.
    /// A false gate result guarantees no bytes were submitted to the stream.
    pub fn send_provisional_until(
        &mut self,
        msg: ServerToClientMsg,
        limit: usize,
        deadline: Instant,
        start: impl FnOnce() -> bool,
        prefix_written: Option<&mut dyn FnMut()>,
    ) -> Result<bool> {
        anyhow::ensure!(!self.closed, "IPC sender is closed");
        let proto = ProtoServerToClientMsg::from(msg);
        let length = proto.encoded_len();
        let limit = limit.min(MAX_IPC_FRAME_LEN);
        if length.saturating_add(4) > limit {
            return Err(NativeEnvelopeTooLarge {
                length: length + 4,
                limit,
            }
            .into());
        }
        let mut packet = Vec::with_capacity(length + 4);
        packet.extend_from_slice(&(length as u32).to_le_bytes());
        proto
            .encode(&mut packet)
            .context("encode provisional IPC message")?;
        if !start() {
            return Ok(false);
        }
        let mut writer = DeadlineWriter {
            stream: &mut *self.sender,
            deadline: Some(deadline),
            progress: None,
        };
        let result = (|| {
            if let Some(prefix_written) = prefix_written {
                writer.write_all(&packet[..4])?;
                prefix_written();
                writer.write_all(&packet[4..])
            } else {
                writer.write_all(&packet)
            }
        })()
        .and_then(|()| writer.flush())
        .and_then(|()| writer.bound());
        self.closed |= result.is_err();
        result
            .context("write complete provisional IPC message")
            .map(|()| true)
    }

    fn send_message(&mut self, msg: &impl Message) -> Result<()> {
        self.send_message_with_deadline(msg, None)
    }

    fn send_message_with_deadline(
        &mut self,
        msg: &impl Message,
        deadline: Option<Instant>,
    ) -> Result<()> {
        if self.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "IPC sender is closed").into());
        }
        let mut writer = DeadlineWriter {
            stream: &mut *self.sender,
            deadline,
            progress: None,
        };
        let result = write_protobuf_message(&mut writer, msg, false)
            .and_then(|()| writer.flush().map_err(Into::into));
        // A partial write loses the frame boundary. Retrying on this stream would
        // make the next message part of the failed one. Encoding/size errors occur
        // before any bytes are written, so those leave the sender usable.
        if result.as_ref().is_err_and(|error| error.is::<io::Error>()) {
            self.closed = true;
        }
        result
    }

    /// Returns an [`IpcReceiverWithContext`] with the same socket as this sender.
    pub fn get_receiver<F>(&self) -> io::Result<IpcReceiverWithContext<F>>
    where
        F: for<'de> Deserialize<'de> + Serialize,
    {
        let socket = self.sender.try_clone_stream()?;
        let mut receiver = IpcReceiverWithContext::from_boxed(socket);
        receiver.negotiation = self.negotiation.clone();
        Ok(receiver)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("native protobuf envelope of {length} bytes exceeds the IPC limit of {limit} bytes")]
pub struct NativeEnvelopeTooLarge {
    pub length: usize,
    pub limit: usize,
}

struct DeadlineWriter<'a> {
    progress: Option<&'a mut dyn FnMut()>,
    stream: &'a mut dyn IpcStream,
    deadline: Option<Instant>,
}

impl DeadlineWriter<'_> {
    fn bound(&self) -> io::Result<()> {
        if let Some(deadline) = self.deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.stream.set_write_timeout(Some(remaining))?;
        }
        Ok(())
    }
}

impl Write for DeadlineWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bound()?;
        if let Some(progress) = &mut self.progress {
            let written = loop {
                match self.stream.write(&bytes[..bytes.len().min(16 * 1024)]) {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue
                    },
                    other => break other?,
                }
            };
            if written != 0 {
                progress();
            }
            Ok(written)
        } else {
            self.stream.write(bytes)
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.bound()?;
        self.stream.flush()
    }
}

/// The outcome of one read on an IPC socket.
///
/// The distinction that matters is `Eof` versus `Malformed`. A malformed frame
/// is a single bad message on a stream that may well carry good ones after it,
/// so retrying is reasonable. `Eof` means the peer is gone: it is terminal, it
/// never blocks, and every subsequent read returns it immediately — so a caller
/// that retries `Eof` is a busy loop, not a recovery.
pub enum IpcRecv<T> {
    Msg(T, ErrorContext),
    /// The peer closed the socket, or framing is irrecoverably lost. Terminal.
    Eof,
    /// A frame arrived but could not be read as a message. Possibly survivable.
    Malformed,
    /// No complete frame has arrived yet; partial bytes are retained.
    /// A blocking socket with no deadline never says this — it waits — so this
    /// comes from non-blocking transports, test doubles, and sockets carrying
    /// a receive timeout (see `assert_socket` in
    /// `sessions.rs`, which probes a possibly-wedged server). Without a name for
    /// it "nothing yet" gets counted as "garbage", which is the conflation this
    /// enum exists to stop.
    Idle,
}

impl<T> IpcRecv<T> {
    /// The message, if this read produced one.
    pub fn msg(self) -> Option<(T, ErrorContext)> {
        match self {
            IpcRecv::Msg(msg, err_ctx) => Some((msg, err_ctx)),
            _ => None,
        }
    }

    pub fn is_eof(&self) -> bool {
        matches!(self, IpcRecv::Eof)
    }
}

/// A complete length prefix declared a frame larger than the receiver accepts.
#[derive(Debug)]
pub struct OversizedIpcFrame(usize);

impl std::fmt::Display for OversizedIpcFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "refusing a {} byte IPC frame, over the {MAX_IPC_FRAME_LEN} byte limit",
            self.0
        )
    }
}

impl std::error::Error for OversizedIpcFrame {}

/// Decide whether a failed read means "the peer hung up" or "that frame was bad".
///
/// Only a complete frame with an invalid protobuf can be skipped safely.
/// Timeouts preserve the partial frame; other transport and framing failures
/// are terminal.
fn classify_read_error<T>(e: anyhow::Error, msg_type: &str) -> IpcRecv<T> {
    if let Some(io_err) = e.downcast_ref::<io::Error>() {
        // Timeouts preserve partial frames. Sockets report `WouldBlock`, and an expired
        // deadline `TimedOut`.
        if matches!(
            io_err.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ) {
            return IpcRecv::Idle;
        }
        if io_err.kind() != io::ErrorKind::UnexpectedEof {
            warn!("Error reading {}: {:?}", msg_type, e);
        }
        return IpcRecv::Eof;
    }
    // Previously discarded outright, which is what made a desynchronised stream
    // impossible to tell apart from a hangup after the fact.
    warn!("Error reading {}: {:?}", msg_type, e);
    IpcRecv::Malformed
}

/// Receives messages on a stream socket, along with an [`ErrorContext`].
pub struct IpcReceiverWithContext<T> {
    receiver: io::BufReader<Box<dyn IpcStream>>,
    frame: IncomingFrame,
    closed: bool,
    negotiation: Arc<SocketNegotiation>,
    tags_required: bool,
    _phantom: PhantomData<T>,
}

impl<T> IpcReceiverWithContext<T>
where
    T: for<'de> Deserialize<'de> + Serialize,
{
    /// Returns a receiver to the given [LocalSocketStream](interprocess::local_socket::LocalSocketStream).
    pub fn new(receiver: LocalSocketStream) -> Self {
        Self::from_boxed(Box::new(receiver))
    }

    fn from_boxed(receiver: Box<dyn IpcStream>) -> Self {
        Self {
            receiver: io::BufReader::new(receiver),
            frame: IncomingFrame::default(),
            closed: false,
            negotiation: Arc::default(),
            tags_required: false,
            _phantom: PhantomData,
        }
    }

    /// Bound every following read with `timeout`, or lift the bound with `None`.
    ///
    /// See [`IpcStream::set_read_timeout`] for what a read that runs out of time
    /// returns, including when the deadline interrupts a frame.
    pub fn set_recv_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.receiver.get_ref().set_read_timeout(timeout)
    }

    /// Assign the immutable server-side socket identity before dispatching its first request.
    pub fn bind_server_attachment(&self, owner: AttachmentGeneration) -> Result<()> {
        self.negotiation
            .server_owner
            .set(owner)
            .map_err(|_| anyhow!("IPC attachment already bound"))
    }

    pub fn recv_client_msg(&mut self) -> IpcRecv<ClientToServerMsg> {
        self.receive(
            None,
            |bytes| convert_client_message(decode_protobuf(bytes)?, bytes).map(Some),
            "ClientToServerMsg",
        )
        .unwrap_or(IpcRecv::Eof)
    }

    /// The router handles an invalid Offer echo as a connection-local negotiation failure.
    pub fn recv_attachment_request(
        &mut self,
        deadline: Option<Instant>,
    ) -> Result<IpcRecv<ClientToServerMsg>, InvalidOfferEcho> {
        let negotiation = self.negotiation.clone();
        let mut invalid_echo = false;
        let received = self.receive(
            deadline,
            |bytes| {
                if let Some(unambiguous) = attachment_envelope::native_update_intent(bytes) {
                    let decoded = (|| {
                        anyhow::ensure!(unambiguous, "ambiguous provisional request");
                        let envelope = Envelope::inspect(bytes, Direction::Client)?;
                        anyhow::ensure!(envelope.owner.is_none(), "tagged provisional request");
                        let message = convert_client_message(decode_protobuf(bytes)?, bytes)?;
                        match &message {
                            ClientToServerMsg::FirstClientConnected { cli_assets }
                            | ClientToServerMsg::AttachClient { cli_assets, .. } => {
                                anyhow::ensure!(
                                    cli_assets.native_update
                                        == Some(yinz_types::update_client::NATIVE_RESUME_REVISION)
                                        && cli_assets.native_resume.is_some()
                                        && cli_assets.update_resume.is_some(),
                                    "incomplete provisional opening"
                                );
                                // A promotion ticket belongs only on an ordinary opening.
                                anyhow::ensure!(
                                    cli_assets.native_promotion.is_none(),
                                    "promotion ticket on a provisional opening"
                                );
                            },
                            ClientToServerMsg::NativeUpdateControl(_) => {},
                            _ => bail!("invalid provisional request"),
                        }
                        Ok(message)
                    })();
                    return Ok(Some(
                        decoded.unwrap_or(ClientToServerMsg::RefusedNativeUpdate),
                    ));
                }
                let Some(owner) = negotiation.server_owner.get() else {
                    let mut msg = convert_client_message(decode_protobuf(bytes)?, bytes)?;
                    match &mut msg {
                        ClientToServerMsg::PaneMetrics(_)
                        | ClientToServerMsg::PaneMouse(_)
                        | ClientToServerMsg::PixelMotion(PixelMotion::Pane(_))
                        | ClientToServerMsg::QuicStats(_)
                        | ClientToServerMsg::PaneTextSize(_) => return Ok(None),
                        ClientToServerMsg::NativeRenderRequest(Request::Offer(o)) => {
                            o.features &= !(PANE_GRIDS | PANE_TEXT_SCALES | PANE_TITLES)
                        },
                        _ => {},
                    }
                    return Ok(Some(msg));
                };
                let envelope = Envelope::inspect(bytes, Direction::Client)?;
                let tag = match generation(envelope.owner) {
                    Ok(tag) => tag,
                    Err(error) => {
                        invalid_echo =
                            negotiation.received_offer.get().is_none() && envelope.is_offer()?;
                        return Err(error);
                    },
                };
                if tag.is_some_and(|tag| tag != *owner)
                    || (tag.is_none() && negotiation.received_offer.get() == Some(&true))
                    || (tag.is_some()
                        && !negotiation
                            .advertised
                            .load(std::sync::atomic::Ordering::Acquire))
                {
                    return Ok(None);
                }
                let mut msg = convert_client_message(decode_protobuf(bytes)?, bytes)?;
                if let ClientToServerMsg::NativeRenderRequest(Request::Offer(offer)) = &mut msg
                    && (!*negotiation.received_offer.get_or_init(|| tag.is_some()) || tag.is_none())
                {
                    offer.features &= !(PANE_GRIDS | PANE_TEXT_SCALES | PANE_TITLES);
                }
                let grids = negotiation
                    .pane_grids
                    .load(std::sync::atomic::Ordering::Acquire);
                if grids
                    && matches!(
                        msg,
                        ClientToServerMsg::Action {
                            action: yinz_types::input::actions::Action::MouseEvent { .. },
                            ..
                        } | ClientToServerMsg::Mouse { .. }
                            | ClientToServerMsg::PixelMotion(PixelMotion::Cell { .. })
                    )
                {
                    return Ok(None);
                }
                if matches!(
                    msg,
                    ClientToServerMsg::PaneMetrics(_)
                        | ClientToServerMsg::PaneMouse(_)
                        | ClientToServerMsg::PixelMotion(PixelMotion::Pane(_))
                        | ClientToServerMsg::QuicStats(_)
                        | ClientToServerMsg::PaneTextSize(_)
                ) && (!grids || tag.is_none() || negotiation.received_offer.get() != Some(&true))
                {
                    return Ok(None);
                }
                Ok(Some(msg))
            },
            "ClientToServerMsg",
        );
        if invalid_echo {
            Err(InvalidOfferEcho)
        } else {
            Ok(received.unwrap_or(IpcRecv::Eof))
        }
    }

    pub fn recv_server_msg(&mut self) -> IpcRecv<ServerToClientMsg> {
        self.recv_server_msg_with_deadline(None, false)
            .unwrap_or(IpcRecv::Eof)
    }

    /// Receive until an absolute deadline, retaining any partial frame on expiry.
    /// This replaces the socket's read timeout; call `set_recv_timeout` to reset it afterwards.
    pub fn recv_server_msg_until(&mut self, deadline: Instant) -> IpcRecv<ServerToClientMsg> {
        self.recv_server_msg_with_deadline(Some(deadline), false)
            .unwrap_or(IpcRecv::Eof)
    }

    /// Read messages for one native viewer. This reader alone establishes its advertised
    /// owner and consumes the decision boundary, even if it reads ahead of the window.
    pub fn recv_native_server_msg(
        &mut self,
        deadline: Option<Instant>,
    ) -> IpcRecv<ServerToClientMsg> {
        self.recv_server_msg_with_deadline(deadline, true)
            .unwrap_or(IpcRecv::Eof)
    }

    /// Receive for a recoverable native window that needs to distinguish a rejected length
    /// from transport loss. A rejected length closes the receiver; later reads return EOF.
    pub fn recv_recoverable_native_server_msg(
        &mut self,
    ) -> Result<IpcRecv<ServerToClientMsg>, OversizedIpcFrame> {
        self.recv_server_msg_with_deadline(None, true)
    }

    fn recv_server_msg_with_deadline(
        &mut self,
        deadline: Option<Instant>,
        native: bool,
    ) -> Result<IpcRecv<ServerToClientMsg>, OversizedIpcFrame> {
        let negotiation = self.negotiation.clone();
        let mut required = self.tags_required;
        let received = self.receive(
            deadline,
            |bytes| {
                if !native {
                    return ProtoServerToClientMsg::decode(bytes)?.try_into().map(Some);
                }
                let envelope = Envelope::inspect(bytes, Direction::Server)?;
                let expected = negotiation.viewer_advertisement.get().copied();
                let owner = expected.flatten();
                let tag = generation(envelope.owner)?;
                let decision = envelope.kind == 36;
                if tag.is_some() && tag != owner
                    || tag.is_none() && (required || owner.is_some() && decision)
                {
                    return Ok(None);
                }
                let announcement = if envelope.kind == 4 {
                    let advertised = envelope.advertised_generation()?;
                    if expected.is_some() && advertised.is_some() && advertised != owner {
                        return Ok(None);
                    }
                    Some(advertised)
                } else {
                    None
                };
                let msg = ProtoServerToClientMsg::decode(bytes)?.try_into()?;
                if let Some(advertised) = announcement {
                    negotiation.viewer_advertisement.get_or_init(|| advertised);
                }
                required |= decision && tag.is_some();
                Ok(Some(msg))
            },
            "ServerToClientMsg",
        );
        self.tags_required = required;
        received
    }

    fn receive<M>(
        &mut self,
        deadline: Option<Instant>,
        mut decode: impl FnMut(&[u8]) -> Result<Option<M>>,
        kind: &str,
    ) -> Result<IpcRecv<M>, OversizedIpcFrame> {
        if self.closed {
            return Ok(IpcRecv::Eof);
        }
        loop {
            let result = self.frame.read_message(
                |bytes| {
                    if let Some(deadline) = deadline {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            return Err(io::ErrorKind::TimedOut.into());
                        }
                        self.receiver.get_ref().set_read_timeout(Some(remaining))?;
                    }
                    self.receiver.read(bytes)
                },
                &mut decode,
            );
            match result {
                Ok(Some(message)) => return Ok(IpcRecv::Msg(message, ErrorContext::default())),
                Ok(None) => continue,
                Err(error) => match error.downcast::<OversizedIpcFrame>() {
                    Ok(error) => {
                        self.closed = true;
                        warn!("Error reading {kind}: {error}");
                        return Err(error);
                    },
                    Err(error) => {
                        let received = classify_read_error(error, kind);
                        self.closed = received.is_eof();
                        return Ok(received);
                    },
                },
            }
        }
    }

    /// Returns an [`IpcSenderWithContext`] with the same socket as this receiver.
    pub fn get_sender<F: Serialize>(&self) -> io::Result<IpcSenderWithContext<F>> {
        let socket = self.receiver.get_ref().try_clone_stream()?;
        let mut sender = IpcSenderWithContext::from_boxed(socket);
        sender.negotiation = self.negotiation.clone();
        Ok(sender)
    }
}

/// Refuse absurd frames rather than allocating whatever a peer claims.
///
/// The length prefix below is read straight off the wire and used as an
/// allocation size, so without this a peer — or a corrupted stream — asking for
/// 4 GiB gets it. Generous rather than tight, because real messages can be large:
/// moving a pane between sessions carries its whole scrollback as an ANSI dump.
/// The same guard exists on the pty-host's own wire format, which sizes it far
/// smaller because it only ever carries control messages.
pub use crate::MAX_IPC_FRAME_LEN;

// Protobuf wire format utilities
/// The frame reader, reachable from the tests in this crate so the length guard
/// can be exercised without standing up a socket pair.
#[cfg(test)]
pub(crate) fn read_protobuf_message_for_test(
    reader: &mut impl Read,
) -> Result<ProtoClientToServerMsg> {
    IncomingFrame::default().read_message(|bytes| reader.read(bytes), decode_protobuf)
}

fn decode_protobuf<T: Message + Default>(bytes: &[u8]) -> Result<T> {
    T::decode(bytes).context("decode IPC frame")
}

fn convert_client_message(
    message: ProtoClientToServerMsg,
    bytes: &[u8],
) -> Result<ClientToServerMsg> {
    use crate::client_server_contract::client_server_contract::client_to_server_msg::Message::Action;

    if matches!(&message.message, Some(Action(envelope))
        if envelope.action.as_ref().is_some_and(|action| action.action_type.is_none()))
        && is_retired_arrange_request(bytes)
    {
        return Ok(ClientToServerMsg::RetiredArrangePanesByProject);
    }
    let action = matches!(message.message, Some(Action(_)));
    match ClientToServerMsg::try_from(message) {
        Err(error)
            if action
                && matches!(
                    error.downcast_ref(),
                    Some(
                        yinz_types::input::plugins::PluginsConfigError::UnsupportedSchemePlugin(_)
                    )
                ) =>
        {
            Ok(ClientToServerMsg::RetiredPlugin(format!("{error:#}")))
        },
        result => result.context("convert IPC client message"),
    }
}

/// Match one historical field-9 envelope and one exact field-164 Action. The stock frame fits
/// in 21 bytes even with both optional uint32 IDs and the CLI flag. Checking the outer length
/// against the whole frame rules out other envelope members that Prost's oneof would discard.
fn is_retired_arrange_request(bytes: &[u8]) -> bool {
    #[derive(Message)]
    struct LegacyActionEnvelope {
        #[prost(bytes = "vec", repeated, tag = "1")]
        actions: Vec<Vec<u8>>,
    }

    let [0x4a, len, envelope @ ..] = bytes else {
        return false;
    };
    bytes.len() <= 21
        && usize::from(*len) == envelope.len()
        && LegacyActionEnvelope::decode(envelope)
            .is_ok_and(|envelope| matches!(envelope.actions.as_slice(), [action] if action == &[0xa2, 0x0a, 0x00]))
}

#[derive(Default)]
struct IncomingFrame {
    length: [u8; 4],
    length_read: usize,
    payload: Vec<u8>,
    payload_read: usize,
}

impl IncomingFrame {
    fn read_message<T>(
        &mut self,
        mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
        decode: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        read_partial(&mut read, &mut self.length, &mut self.length_read)
            .context("read IPC frame length")?;
        let len = u32::from_le_bytes(self.length) as usize;
        if len > MAX_IPC_FRAME_LEN {
            return Err(OversizedIpcFrame(len).into());
        }
        self.payload.resize(len, 0);
        read_partial(&mut read, &mut self.payload, &mut self.payload_read)
            .context("read IPC frame payload")?;
        let message = decode(&self.payload);
        *self = Self::default();
        message
    }
}

fn read_partial(
    reader: &mut impl FnMut(&mut [u8]) -> io::Result<usize>,
    bytes: &mut [u8],
    read: &mut usize,
) -> io::Result<()> {
    while *read < bytes.len() {
        match reader(&mut bytes[*read..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => *read += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Refuse a frame over [`MAX_IPC_FRAME_LEN`] before any of it is written.
fn check_frame_len(len: usize) -> Result<()> {
    if len > MAX_IPC_FRAME_LEN {
        return Err(anyhow!(
            "refusing to send a {len} byte IPC frame, over the {MAX_IPC_FRAME_LEN} byte limit"
        ));
    }
    Ok(())
}

fn write_protobuf_message<T: Message>(
    writer: &mut impl Write,
    msg: &T,
    release_pages: bool,
) -> Result<()> {
    let len = msg.encoded_len();
    check_frame_len(len)?;
    // Build one complete frame before touching the socket. There is no buffered
    // writer to retry an undelivered tail when it is dropped after a write error.
    let mut frame = Vec::with_capacity(4 + len);
    frame.extend_from_slice(&(len as u32).to_le_bytes());
    msg.encode(&mut frame)?;
    let result = writer.write_all(&frame);
    if release_pages {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        discard_frame(frame);
    }
    result.context("write IPC frame")
}

/// A short-lived CLI writer can leave a full screen dump resident in each glibc arena.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn discard_frame(mut frame: Vec<u8>) {
    // SAFETY: sysconf reads a constant system limit.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page <= 0 {
        return;
    }
    let page = page as usize;
    let start = frame.as_ptr().align_offset(page);
    let len = frame.len().saturating_sub(start) / page * page;
    if len > 0 {
        // SAFETY: only whole pages inside this exclusively owned byte buffer are discarded.
        // The write has finished. If the kernel declines, the Vec is freed as usual.
        unsafe { libc::madvise(frame[start..].as_mut_ptr().cast(), len, libc::MADV_DONTNEED) };
    }
}

// Protobuf helper functions
pub fn send_protobuf_client_to_server(
    sender: &mut IpcSenderWithContext<ClientToServerMsg>,
    msg: ClientToServerMsg,
) -> Result<()> {
    sender.send_client_msg(msg)
}

pub fn send_protobuf_server_to_client(
    sender: &mut IpcSenderWithContext<ServerToClientMsg>,
    msg: ServerToClientMsg,
) -> Result<()> {
    sender.send_server_msg(msg)
}

pub fn recv_protobuf_client_to_server(
    receiver: &mut IpcReceiverWithContext<ClientToServerMsg>,
) -> Option<(ClientToServerMsg, ErrorContext)> {
    receiver.recv_client_msg().msg()
}

/// Asynchronously send `ClientToServerMsg::KillSession` to the peer at `path`
/// and wait until the peer's existing shutdown path replies (or its socket
/// closes). Either of those outcomes confirms the kill landed; the caller
/// wraps this in `tokio::time::timeout` to bound the wait against a wedged
/// peer.
///
/// The local socket is bidirectional, so the same async stream is used for
/// both send and receive.
#[cfg(unix)]
pub async fn async_send_kill_and_await(path: &std::path::Path) -> io::Result<()> {
    use interprocess::local_socket::traits::tokio::Stream as _;
    use interprocess::local_socket::{prelude::*, GenericFilePath};
    let stream =
        interprocess::local_socket::tokio::Stream::connect(path.to_fs_name::<GenericFilePath>()?)
            .await?;
    kill_connected(stream).await
}

/// A run query and any subsequent kill must use the very same peer connection.
pub async fn session_run(path: &std::path::Path, kill_if: Option<&str>) -> io::Result<String> {
    use interprocess::local_socket::traits::tokio::Stream as _;
    use interprocess::local_socket::{prelude::*, GenericFilePath};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream =
        interprocess::local_socket::tokio::Stream::connect(path.to_fs_name::<GenericFilePath>()?)
            .await?;
    let query: ProtoClientToServerMsg = ClientToServerMsg::QuerySessionRun
        .try_into()
        .map_err(io::Error::other)?;
    let body = query.encode_to_vec();
    stream.write_all(&(body.len() as u32).to_le_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await?;
    let len = stream.read_u32_le().await? as usize;
    if len > MAX_IPC_FRAME_LEN {
        return Err(io::Error::other("oversized session run response"));
    }
    let mut body = vec![0; len];
    stream.read_exact(&mut body).await?;
    let response = ProtoServerToClientMsg::decode(body.as_slice())?;
    let ServerToClientMsg::SessionRun(run) =
        ServerToClientMsg::try_from(response).map_err(io::Error::other)?
    else {
        return Err(io::Error::other("peer did not identify its run"));
    };
    if run.is_empty() {
        return Err(io::Error::other("empty session run"));
    }
    if let Some(expected) = kill_if {
        if expected != run {
            return Err(io::Error::other("Session changed — confirm again"));
        }
        kill_connected(stream).await?;
    }
    Ok(run)
}

async fn kill_connected(mut stream: interprocess::local_socket::tokio::Stream) -> io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let proto_msg: ProtoClientToServerMsg =
        crate::ipc::ClientToServerMsg::KillSession
            .try_into()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let encoded = proto_msg.encode_to_vec();
    let len_bytes = (encoded.len() as u32).to_le_bytes();

    stream.write_all(&len_bytes).await?;
    stream.write_all(&encoded).await?;
    // Best-effort flush; failing here doesn't mean the kill failed.
    let _ = stream.flush().await;

    // The peer's shutdown path sends `ServerToClientMsg::Exit { Normal }`
    // (yinz-server/src/lib.rs ServerInstruction::KillSession) over this
    // same socket before exiting; if it dies without ACKing, the stream
    // closes. Either outcome -- a successful 4-byte length-prefix read or a
    // read error/EOF -- confirms the kill is no longer in flight.
    let mut len_buf = [0u8; 4];
    let _ = stream.read_exact(&mut len_buf).await;
    Ok(())
}

#[cfg(unix)]
const KILL_PROGRESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Wait for confirmed server teardown, allowing ten seconds between progress replies.
#[cfg(unix)]
pub fn kill_session_with_completion(path: &std::path::Path) -> io::Result<()> {
    kill_session_with_completion_timeout(path, KILL_PROGRESS_TIMEOUT)
}

/// Wait for confirmed teardown with a caller-supplied progress deadline.
#[cfg(unix)]
pub fn kill_session_with_completion_timeout(
    path: &std::path::Path,
    timeout: std::time::Duration,
) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(confirmed_kill(path, timeout))
}

/// Unlike the legacy kill, only a post-teardown reply confirms completion.
#[cfg(unix)]
pub async fn async_kill_session_with_completion(path: &std::path::Path) -> io::Result<()> {
    confirmed_kill(path, KILL_PROGRESS_TIMEOUT).await
}

#[cfg(unix)]
async fn confirmed_kill(path: &std::path::Path, timeout: std::time::Duration) -> io::Result<()> {
    use interprocess::local_socket::traits::tokio::Stream as _;
    use interprocess::local_socket::{prelude::*, GenericFilePath};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut deadline = tokio::time::Instant::now() + timeout;
    let timed_out = |_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "waiting for shutdown progress or completion",
        )
    };
    let mut stream = tokio::time::timeout_at(deadline, async {
        let mut stream: interprocess::local_socket::tokio::Stream =
            interprocess::local_socket::tokio::Stream::connect(
                path.to_fs_name::<GenericFilePath>()?,
            )
            .await?;
        let request: ProtoClientToServerMsg = ClientToServerMsg::KillSessionWithCompletion {
            report_progress: true,
        }
        .try_into()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let body = request.encode_to_vec();
        stream.write_all(&(body.len() as u32).to_le_bytes()).await?;
        stream.write_all(&body).await?;
        stream.flush().await?;
        Ok::<_, io::Error>(stream)
    })
    .await
    .map_err(timed_out)??;
    loop {
        // A partial frame or an unrelated broadcast must not renew the deadline.
        let response = tokio::time::timeout_at(deadline, async {
            let len = stream.read_u32_le().await? as usize;
            if len > MAX_IPC_FRAME_LEN {
                return Err(io::Error::other("oversized kill completion response"));
            }
            let mut body = vec![0; len];
            stream.read_exact(&mut body).await?;
            let response = ProtoServerToClientMsg::decode(body.as_slice())?;
            ServerToClientMsg::try_from(response).map_err(io::Error::other)
        })
        .await
        .map_err(timed_out)??;
        match response {
            ServerToClientMsg::KillSessionProgress => {
                deadline = tokio::time::Instant::now() + timeout;
            },
            ServerToClientMsg::KillSessionComplete { error: None } => return Ok(()),
            ServerToClientMsg::KillSessionComplete { error: Some(error) } => {
                return Err(io::Error::other(error))
            },
            ServerToClientMsg::Exit { .. } => {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "server exited without confirming shutdown completion",
                ))
            },
            // Broadcasts queued before the kill can still arrive on this socket.
            _ => {},
        }
    }
}
