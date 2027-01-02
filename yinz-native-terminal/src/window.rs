mod bookmarks;
mod capture;
mod closing;
mod compact_panes;
mod focus_preview;
mod paste;
mod picker;
mod prediction;
mod tab_preview;
pub use picker::run_session_picker;
use tab_preview::TabDisplay;
pub(crate) mod restart;
mod splash;
pub(crate) mod successor;
use crate::emulation::color::Paints;
use crate::emulation::screen_buffer::CursorShape;
use crate::emulation::selection::LocalSelection;
use crate::emulation::terminal::{FrameApplied, FrameError, TerminalState};
use crate::input::clipboard::{Clipboard, ClipboardHandle, ClipboardTarget};
use crate::input::composition::{Composition, Preedit, Reaction};
use crate::input::momentum::{Momentum, Touch};
use crate::input::{keyboard, links};
use crate::platform::Platform;
use crate::render::atlas::GlyphCache;
use crate::render::bar_rows::FrameGrid;
use crate::render::cursor_trail::{CursorTrail, TrailMesh};
use crate::render::gl::Gl;
use crate::render::pacing::{usable_refresh, Decision, Pacer};
use crate::render::renderer::{Band, Frame, Renderer, SwipeSide};
use crate::render::retained::{blink_active, blink_damage, RetainedScene};
use crate::render::scene::{
    notice_scene, BlinkPhase, ButtonEdges, ContactNotice, CursorOptions, HeldOut, Margins,
    NamedSession, Notice, NoticeScroll, RecoveryNotice, RowContext, RowScene, SceneInputs,
};
use crate::render::scroll_animation::{ScrollAnimations, ScrollLayer, ScrollSettings};
use crate::resume;
use crate::session::{self, Recorder, Sender};
use crate::text::font::{points_to_pixels, CellChange, FontOptions, LabelFont};
use crate::Host;
use capture::PendingCapture;
use glutin::config::ConfigTemplateBuilder;
use glutin::context::PossiblyCurrentContext;
use glutin::display::GetGlDisplay;
use glutin::prelude::*;
use glutin::surface::{Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use glutin_winit::DisplayBuilder;
#[cfg(target_os = "linux")]
pub(crate) use paste::PasteJob;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize, Size as WindowSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey, PhysicalKey};
use winit::raw_window_handle::HasWindowHandle;
use winit::window::{Fullscreen, Window, WindowAttributes, WindowId};
use yinz_cli::args::{CliArgs, TerminalArgs};
use yinz_client::screensaver::Settings as ScreensaverSettings;
use yinz_client::update::Updates;
use yinz_config::config::Config;
use yinz_ipc::ipc::{ClientToServerMsg, ExitReason, PixelDimensions, ServerToClientMsg};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::SessionConnection;
use yinz_types::input::actions::Action;
use yinz_types::input::native_terminal::{
    ButtonFont, PaddingColor, StartupMode, TerminalConfig, DEFAULT_INITIAL_COLUMNS,
    DEFAULT_INITIAL_ROWS,
};
use yinz_types::input::options::Options;
use yinz_types::mouse::{MouseEvent, MouseEventType};
use yinz_types::pane_size::{Size, SizeInPixels};
use yinz_types::pointer::{PixelMotion, WantedMotion};
use yinz_types::position::Position;
use yinz_types::structured_render::{PaneTextSize, TextScale};
use yinz_types::update_client;

mod background;
mod blur;
use blur::BlurState;

#[cfg(target_os = "linux")]
mod app_keys;
#[cfg(target_os = "linux")]
mod app_pointer;
#[cfg(target_os = "linux")]
mod detached_apps;
mod notch;
#[cfg(target_os = "linux")]
mod output_scale;
#[cfg(target_os = "linux")]
mod pane_apps;
mod placement;
mod reader_queue;
pub(crate) mod reopen;
use reader_queue::{reader_queue, ReaderMessages, ReaderSender};

mod recovery;
mod swipe;
mod visibility;
use recovery::{Attempt, Recovery};

#[cfg(target_os = "linux")]
mod x11_fullscreen;

fn wheel_resizes_text(modifiers: ModifiersState) -> bool {
    // Alt+wheel takes precedence on the server for shell prompt navigation.
    modifiers.control_key() && !modifiers.alt_key()
}

/// The lines that a server scrolls for a wheel event without a count.
const NOTCH_LINES: i32 = 3;

#[derive(Default)]
struct ScrollAccumulator {
    x: f64,
    y: f64,
    /// Whole lines, fewer than a notch, that a server without `WHEEL_LINES` has yet to scroll.
    lines: i32,
    /// What the pointer was over when these were left.
    target: Option<ScrollTarget>,
}

/// The pane that the wheel scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollTarget {
    /// The server's token of a pane, which stays the same while the pane exists.
    Pane(u64),
    /// The supervisor of a pane without a token, if it is known, and the pane's place.
    Place(Option<[u8; 12]>, [u16; 4]),
}

/// Whether the window has to keep scrolling after a flick. macOS sends that as ordinary scrolling,
/// and X11 does not say when a swipe starts or ends.
fn momentum_is_ours(platform: Platform, x11: bool) -> bool {
    matches!(platform, Platform::Linux) && !x11
}

impl ScrollAccumulator {
    /// Start again if what is left was meant for something else.
    fn follow(&mut self, target: Option<ScrollTarget>) {
        if self.target != target {
            *self = Self {
                target,
                ..Self::default()
            };
        }
    }

    /// Add lines, and take the whole notches.
    fn notches(&mut self, lines: i32) -> i32 {
        let total = self.lines + lines;
        self.lines = total % NOTCH_LINES;
        total / NOTCH_LINES
    }

    fn steps(&mut self, delta: MouseScrollDelta, width: f64, height: f64) -> (i32, i32) {
        let (x, y) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (x as f64, y as f64),
            MouseScrollDelta::PixelDelta(position) => (position.x / width, position.y / height),
        };
        fn accumulate(remainder: &mut f64, delta: f64) -> i32 {
            if !delta.is_finite() {
                return 0;
            }
            let total = *remainder + delta;
            *remainder = total.fract();
            // Discard excess whole steps so a large event cannot create a deferred tail.
            total.trunc().clamp(-20.0, 20.0) as i32
        }
        let y = accumulate(&mut self.y, y);
        // Keep the per-event budget at 20, with the server's vertical priority.
        let budget = 20 - y.abs();
        let x = accumulate(&mut self.x, x).clamp(-budget, budget);
        (x, y)
    }
}

/// Whether a desktop notification message is one the user is to be told of. OSC 99 comes only
/// from a server that does not know this client to be a window, and it forwards every part of
/// the protocol: queries, close requests and the start of notifications it then suppresses.
fn tells_of_something(notification: &str) -> bool {
    !notification.starts_with("\x1b]99;")
}

fn open_link(uri: &str) {
    links::open(uri)
        .map_err(|error| anyhow!("{error}"))
        .context("open native terminal hyperlink")
        .non_fatal();
}

struct Surfaces {
    // Drop GPU resources while the context and window are still alive.
    renderer: Renderer,
    context: PossiblyCurrentContext,
    surface: Surface<WindowSurface>,
    window: Window,
}

impl Surfaces {
    fn size(&self) -> (u32, u32) {
        let size = self.window.inner_size();
        (size.width, size.height)
    }
}

enum ErrorScreen {
    Startup,
    ConnectionLost,
    RecoveryStopped {
        presented_at: Option<Instant>,
        scroll: NoticeScroll,
    },
}

pub(crate) mod session_requests;
const INVENTORY_WAKE: u64 = u64::MAX - 1;
/// The wake a finished off-thread paste read posts, see [`paste::PasteWorker`].
const PASTE_WAKE: u64 = u64::MAX - 2;

#[derive(Clone, Copy, PartialEq)]
enum ReloadSource {
    Local,
    Server,
}

struct App {
    config_registered: bool,
    last_reload: Option<(ReloadSource, Instant)>,
    /// A window reopened from a native record, until its promoted attachment renders.
    reopen: Option<reopen::Reopen>,
    normal_bounds: Option<crate::resume::Bounds>,
    configure_pending: bool,
    capture_pending: Option<PendingCapture>,
    capture_workers: capture::CaptureWorkers,
    /// The attached session's name before its latest rename on this attachment. An in-place
    /// update retires the source as `.retired-<operation>` before it restarts its clients, so
    /// a native restart targets this name, which the replacement now holds.
    renamed_from: Option<String>,
    /// A native restart this window is preparing or holding (#257).
    restart: Option<restart::Restart>,
    /// The bound record this window launched from, kept for a newer attempt after a failure.
    native_record: Option<yinz_client::update::resume::BoundRecord>,
    exec: restart::Exec,
    /// Every native restart failure the window recovered from, in order, for the root
    /// coordinator fixture to check: production code only logs them.
    #[cfg(feature = "attachment-test-support")]
    restart_failures: Vec<String>,
    /// A successor admitted from a bound record, until its record is retired (#257).
    successor: Option<successor::Successor>,
    requests: session_requests::Requests,
    inventory_source: session_requests::Source,
    inventory_env: Arc<yinz_types::envs::EnvironmentVariables>,
    updates: Option<Updates>,
    endpoint: session::Endpoint,
    handshake: session::Handshake,
    server_identity: String,
    surfaces: Option<Surfaces>,
    wake_reader: ReaderWake,
    paths: Arc<yinz_runtime::RuntimePaths>,
    args: TerminalArgs,
    opts: CliArgs,
    settings: TerminalConfig,
    paints: Paints,
    cache: GlyphCache,
    active_fonts: FontOptions,
    font_reload: Option<PendingFonts>,
    connection_geometry: ConnectionGeometry,
    last_measured_geometry: Option<Geometry>,
    retained: RetainedScene,
    state: TerminalState,
    sender: Option<AttachedSender>,
    messages: Option<ReaderMessages>,
    connection_id: u64,
    next_connection_id: u64,
    parked: Vec<bookmarks::Parked>,
    bookmark_checks: bookmarks::Checks,
    bookmark_renames: bookmarks::Renames,
    pending_switch: Option<PendingSwitch>,
    switch_notice: Option<String>,
    /// The switch that the loss of its source dropped, as its messages name it, until the window
    /// has reconnected or ended and says so.
    dropped_switch: Option<String>,
    canceled_switch_escape: bool,
    overlay_consumed_keys: HashSet<PhysicalKey>,
    pane_keys: HashSet<PhysicalKey>,
    empty_preedit: bool,
    discard_ime: bool,
    recorder: Recorder,
    modifiers: ModifiersState,
    alt_keys: keyboard::AltKeys,
    composition: Composition,
    /// Text typed on this connection that the program has not shown yet, see [`prediction`].
    prediction: RefCell<Option<prediction::ConnectionPrediction>>,
    focus_preview: RefCell<Option<focus_preview::Pending>>,
    tabs: tab_preview::Tabs,
    // The front buffer survives pending input changes and tab cache resets.
    preview_visible: bool,
    /// The prediction in the last draw.
    drawn_prediction: Option<prediction::Predicted>,
    clipboard: ClipboardHandle,
    /// The selection middle click pastes, see [`middle_click_target`].
    middle_click_target: ClipboardTarget,
    /// A paste read running off the window thread, see [`paste::PasteWorker`].
    paste_worker: paste::PasteWorker,
    /// The display variables winit saw, captured before the event loop was built; the
    /// clipboard binding cross-checks the window's own connection against them.
    #[cfg(target_os = "linux")]
    display_env: Option<crate::input::clipboard_context::DisplayEnv>,
    pointer: (f64, f64),
    scroll: ScrollAccumulator,
    momentum: Momentum,
    buttons: (bool, bool, bool),
    local_left_press: bool,
    buttons_pressed_before_repaint: HashSet<MouseButton>,
    /// The last mouse report sent to the session, while a same-cell motion repeating it can be
    /// dropped (#467). Cleared whenever the next motion must reach the session.
    last_mouse: Option<ReportedMouse>,
    selection: LocalSelection,
    scaled: compact_panes::ScaledPanes,
    mouse_mode: bool,
    /// The pointer motion that the session wants. Each attachment says so again.
    pixel_motion: WantedMotion,
    focused: bool,
    pacer: Pacer,
    refresh_millihertz: Option<u32>,
    #[cfg(target_os = "macos")]
    pacing_monitor: Option<winit::monitor::MonitorHandle>,
    splash: Option<splash::Splash>,
    screensaver: Option<splash::Screensaver>,
    saver_display: SaverDisplay,
    awaiting_live_presentation: bool,
    cursor_trail: CursorTrail,
    trail_mesh: TrailMesh,
    /// Smooth scrolls of panes whose scrollback offset the session reported.
    scroll_animations: ScrollAnimations,
    scroll_layer: ScrollLayer,
    /// The slide of a bookmarked session into the window.
    swipe: Option<swipe::Swipe>,
    blink: BlinkPhase,
    /// When the blink phase next flips; `None` while nothing on screen blinks, so an idle
    /// window does not wake for it (#463).
    next_blink: Option<Instant>,
    /// The recovery overlay as of the last draw. Its countdown and hints change with time
    /// alone, so the loop redraws when the current text differs from this.
    drawn_recovery: Option<RecoveryNotice>,
    /// The same for the notice of a tunnel without contact, whether or not another notice
    /// covered it.
    drawn_contact: Option<ContactNotice>,
    scale: f64,
    /// The built-in panel's notch as the device tree describes it, read once.
    detected_notch: notch::DetectedNotch,
    /// On Wayland, the scales of outputs that the window may not be on, as of the last turn of the
    /// event loop.
    #[cfg(target_os = "linux")]
    output_scales: output_scale::OutputScales,
    /// On X11, whether the window manager shows the window in fullscreen.
    #[cfg(target_os = "linux")]
    x11_fullscreen: x11_fullscreen::X11Fullscreen,
    /// The band the last published geometry was laid out with.
    published_band: Option<notch::NotchBand>,
    zoom: f32,
    startup_mode: StartupMode,
    opening: Option<OpeningGeometry>,
    recorded_window: Option<serde_json::Value>,
    started: Instant,
    error: Option<anyhow::Error>,
    /// Whether startup failures stay on screen in this window, see [`shows_startup_errors`].
    show_errors: bool,
    /// The text of the startup failure this window shows; set, the window only waits to be closed.
    startup_error: Option<String>,
    /// The name selected by index, kept through the initial attachment's first repaint.
    indexed_startup: Option<String>,
    opening_writes: session::OpeningWrites,
    /// The title shown with a startup failure, lost connection or stopped recovery.
    error_title: String,
    /// Which Esc presses may dismiss the current error screen.
    error_screen: ErrorScreen,
    /// Whether see-through pixels can reach the screen, see
    /// [`transparency_available`]. True until a window exists, so headless
    /// and test Apps draw the configured transparency.
    transparency_available: bool,
    /// What the chosen GL config reports about transparency; `None` until a
    /// window exists or when the config does not say.
    config_transparency: Option<bool>,
    window_visibility: visibility::WindowVisibility,
    /// Whether the window is on X11, where a compositing manager is checked.
    x11: bool,
    /// Whether an X11 compositing manager was running at the last check, see
    /// [`x11_compositing_manager`]. `None` when not checked or unknown.
    compositing: Option<bool>,
    /// Set once the opaque fallback has been reported, see `warn_if_opaque`.
    /// Cleared when transparency becomes available again.
    warned_opaque: bool,
    /// The window's blur support, applied value and last diagnostic, see
    /// `sync_blur`.
    blur: BlurState,
    /// The image behind a see-through fullscreen window.
    background: background::Background,
    #[cfg(target_os = "linux")]
    pane_apps: pane_apps::PaneApps,
    #[cfg(target_os = "linux")]
    app_pointer: app_pointer::AppPointer,
    #[cfg(target_os = "linux")]
    detached_apps: detached_apps::DetachedApps,
    #[cfg(target_os = "linux")]
    app_keys: app_keys::AppKeysHold,
    picker: Option<picker::Picker>,
    /// How this window reaches SSH hosts, as its launcher handed it over. `None` for an
    /// embedder's window and for one that only shows an error.
    hooks: Option<crate::RemoteHooks>,
    /// Join discovery or connection work before the CLI can exit.
    picker_worker: Option<std::thread::JoinHandle<()>>,
    /// A remote forward still being prepared off the window loop, see [`run_remote`].
    connecting: Option<Connecting>,
    /// The run's state, shared with its signal handler and a remote preparation's worker.
    attachment: Option<Arc<crate::remote::Attachment>>,
    /// The installed remote forward. Released after the sender, so the session hears the
    /// detach before the forward goes away.
    prepared: Option<yinz_client::remote_sessions::PreparedRemote>,
    /// How a cancelled remote run ends: 130 for a close or Esc, 128+N for a signal.
    cancelled: Option<i32>,
    /// The recovery of a lost forward to the host of the session on screen; `None` when a loss ends
    /// the window, as for every local session.
    recovery: Option<Recovery>,
    // Parked forwards outlive the active host's recovery state.
    suspend: recovery::SuspendDetector,
    /// The SSH environment and transport that the forward of the session on screen was prepared
    /// with: those a remote CLI window that takes part in updates read at launch, a remote
    /// successor's recorded ones (#260), or those of a switch to another host. The window's restart
    /// record carries them with the host, so the successor reattaches with them. A configuration
    /// reload never changes them; an adopted switch to another machine does, see
    /// [`App::adopt_machine`]. `None` for every other window, and on a local session.
    remote_updates: Option<Arc<std::sync::OnceLock<crate::remote::RemoteSettings>>>,
    /// What the next adopted recovery attempt shows until Esc: a remote successor's fallback
    /// explains the update it could not restore (#260).
    adopted_notice: Option<String>,
    /// A remote window's failed native restart (#260) while recovery reconnects it to the
    /// restart target: adoption shows its notice, and a recovery that stops shows its way back.
    restart_recovery: Option<restart::FailedRestart>,
    /// SSH connections that recovery or a staged switch gave up, or that an adopted switch left,
    /// still being released.
    teardowns: recovery::Teardowns,
    /// One attempt per displayed host. Each worker drops its sender when the write ends.
    host_saves: HashMap<String, Receiver<()>>,
    #[cfg(test)]
    recovery_observer: Option<recovery::RecoveryObserver>,
    /// The loss a failed write on a recoverable attachment recorded, acted on in the same loop
    /// turn. While set, nothing more is written.
    lost: RefCell<Option<anyhow::Error>>,
    /// The bound the active connection's writes keep, see [`session::Connection`].
    write_timeout: Option<Duration>,
    /// Set when recovery ends the run, which the loop's handlers then exit.
    exit_requested: bool,
}

/// A reload or session switch can reset the animation before the front buffer changes.
#[derive(PartialEq, Eq)]
enum SaverDisplay {
    Hidden,
    AwaitingWake,
    Waking,
}

/// What [`App::paint`] drew and the window still has to present.
struct Painted {
    tab_display: TabDisplay,
    size: (u32, u32),
    origin: (i32, i32),
    band: Option<Band>,
    splash: bool,
    notice: Option<RowScene>,
    pane_cursor: Option<compact_panes::CursorArea>,
    /// Whether a cursor trail or scroll animation needs another frame.
    moving: bool,
}

/// What [`App::refresh_rows`] rebuilt.
struct RefreshedRows {
    size: (u32, u32),
    /// The id and area of each pane drawn from its own cells, in paint order.
    panes: Vec<(u64, crate::render::scene::HeldOut)>,
    /// The text drawn at the cursor.
    preedit: Option<Preedit>,
}

struct TabPaint {
    bar_visible: bool,
    capture: bool,
}

/// The wake a remote run's worker and signal handler post; connection ids never reach it.
const REMOTE_WAKE: u64 = u64::MAX;

/// The wake posted when an app in a pane sent something. Only Linux has such apps.
const APPS_WAKE: u64 = u64::MAX - 7;

/// Wakes reserved above every connection id. `dispatch_user_event` routes each to its own
/// handler before treating an id as a connection, so two equal entries would leave one
/// handler unreachable.
const RESERVED_WAKES: [u64; 8] = [
    APPS_WAKE,
    CONFIG_WAKE,
    REMOTE_WAKE,
    INVENTORY_WAKE,
    PASTE_WAKE,
    reopen::REOPEN_WAKE,
    background::BACKGROUND_WAKE,
    FONT_WAKE,
];
const _: () = {
    let mut i = 0;
    while i < RESERVED_WAKES.len() {
        let mut j = i + 1;
        while j < RESERVED_WAKES.len() {
            assert!(
                RESERVED_WAKES[i] != RESERVED_WAKES[j],
                "reserved reader wakes collide"
            );
            j += 1;
        }
        i += 1;
    }
};

/// How long a closing window waits for its SSH host to be saved. Below
/// [`crate::remote::SIGNAL_GRACE`], so a signal still ends the run with its own status.
const REMEMBER_HOST_LIMIT: Duration = Duration::from_secs(1);

/// Add `host` to the remembered SSH hosts in `cache`. A failure is only logged.
fn save_host(cache: &std::path::Path, host: &str) {
    yinz_runtime::remote_hosts::remember(cache, host)
        .with_context(|| format!("remember the SSH host {host}"))
        .non_fatal();
}

type Prepared = Result<(
    yinz_client::remote_sessions::PreparedRemote,
    Result<session::Connection>,
)>;

/// A window waiting for its remote forward.
struct Connecting {
    host: String,
    notice: String,
    results: Receiver<Prepared>,
    /// The grid the attachment opens at, kept current as the window is measured.
    grid: Arc<Mutex<Size>>,
}

impl Connecting {
    fn title(&self) -> String {
        format!("Yinz: connecting to {}", self.host)
    }
}

const FIRST_FRAME_TIMEOUT: Duration = session::OPENING_TIMEOUT;
/// Half a cursor or text blink period: how long each blink phase lasts.
const BLINK_INTERVAL: Duration = Duration::from_millis(500);
const STARTUP_FAILED_TITLE: &str = "Yinz: startup failed";
const NO_DISPLAY: &str =
    "could not open a graphical display (DISPLAY/WAYLAND_DISPLAY); run from a \
     desktop session or use --headless";
/// A decoded server message or a local failure to read one.
type ReaderResult = Result<ServerToClientMsg>;
type ReaderWake = Arc<dyn Fn(u64) -> bool + Send + Sync>;

#[derive(Debug)]
struct MalformedAttachment;

impl std::fmt::Display for MalformedAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Malformed native attachment message")
    }
}

impl std::error::Error for MalformedAttachment {}

/// A sender, and whether to detach when this wrapper is dropped.
struct AttachedSender(Sender, bool);

impl AttachedSender {
    fn new(sender: Sender) -> Self {
        Self(sender, true)
    }

    /// The sender, without the detach this wrapper sends when dropped: the caller detaches.
    fn into_inner(mut self) -> Sender {
        self.1 = false;
        self.0.clone()
    }

    fn detach(connection: &Sender, deadline: Instant) {
        if let Ok(mut sender) = connection.lock() {
            if Instant::now() < deadline {
                sender
                    .send_client_msg_until(ClientToServerMsg::ClientExited, deadline)
                    .context("detach native client")
                    .non_fatal();
            }
            sender
                .shutdown()
                .context("close native connection")
                .non_fatal();
        }
    }

    fn dispose(self, end: Instant, remaining: usize) {
        let now = Instant::now();
        let share = end.saturating_duration_since(now) / (remaining as u32 + 1);
        Self::detach(&self.into_inner(), (now + share).min(end));
    }
}

impl Drop for AttachedSender {
    fn drop(&mut self) {
        if self.1 {
            Self::detach(&self.0, Instant::now() + restart::DETACH_WRITE_LIMIT);
        }
    }
}

fn read_session(
    reader: yinz_ipc::ipc::IpcReceiverWithContext<ServerToClientMsg>,
    tx: ReaderSender,
    wake: impl Fn() -> bool,
    recoverable: bool,
) {
    read_session_observed(reader, tx, wake, recoverable, || {});
}

fn read_session_observed(
    mut reader: yinz_ipc::ipc::IpcReceiverWithContext<ServerToClientMsg>,
    tx: ReaderSender,
    wake: impl Fn() -> bool,
    recoverable: bool,
    waiting_for_space: impl Fn(),
) {
    use yinz_ipc::ipc::IpcRecv;
    loop {
        let received = if recoverable {
            reader.recv_recoverable_native_server_msg()
        } else {
            Ok(reader.recv_native_server_msg(None))
        };
        let result = match received {
            Ok(IpcRecv::Msg(message, _)) => Ok(message),
            Ok(IpcRecv::Idle) => continue,
            Ok(IpcRecv::Eof) => break,
            Ok(IpcRecv::Malformed) => Err(MalformedAttachment.into()),
            Err(error) => Err(anyhow::Error::new(error).context(MalformedAttachment)),
        };
        let terminal = result.is_err();
        if tx.send_observed(result, &waiting_for_space).is_err() {
            return;
        }
        if terminal {
            break;
        }
        if !wake() {
            return;
        }
    }
    drop(tx);
    wake();
}

/// Apply queued renames up to the first terminal result before retiring an attachment.
/// Close admission before examining the bounded batch.
fn queued_attachment_end(
    messages: &ReaderMessages,
    session_name: &mut Option<String>,
) -> Option<Result<ExitReason>> {
    messages
        .retire()
        .into_iter()
        .find_map(|message| attachment_end(message, |name| *session_name = Some(name)))
}

/// The terminal result `message` carries, if any. A rename goes to `renamed`.
fn attachment_end(
    message: ReaderResult,
    renamed: impl FnOnce(String),
) -> Option<Result<ExitReason>> {
    match message {
        Ok(ServerToClientMsg::RenamedSession { name }) => renamed(name.as_str().to_owned()),
        Ok(ServerToClientMsg::Exit { exit_reason }) => return Some(Ok(exit_reason)),
        Err(error) if error.is::<MalformedAttachment>() => return Some(Err(error)),
        _ => {},
    }
    None
}

struct PendingSwitch {
    handshake: session::Handshake,
    server_identity: String,
    id: u64,
    deadline: Instant,
    destination: String,
    opening: Option<Receiver<Result<(String, AttachedSender)>>>,
    sender: Option<AttachedSender>,
    messages: ReaderMessages,
    mouse_mode: bool,
    /// The pointer motion that the session wants. Each attachment says so again.
    pixel_motion: WantedMotion,
    reload: bool,
    /// A notification of this session arrived in the background. The window passes it on.
    attention: bool,
    /// Set for the reconnect after a failed native restart (#257): Esc cannot cancel it, its
    /// failure opens an error window, and adoption leaves a recovery notice.
    restart: Option<restart::FailedRestart>,
    /// Set for a switch that a session request prepares: it holds its first frame instead of
    /// being adopted, shows no notice and leaves Esc to the session.
    prepare: Option<session_requests::Preparation>,
    /// Membership at preparation time survives a shared edit during the switch.
    bookmark: bool,
    /// The recovery attempt this stages; `None` for a switch. Declared after the sender, so
    /// the attempt's forward outlives the detach that sender sends when dropped.
    attempt: Option<Attempt>,
    /// The SSH opening of a switch to a session on an SSH host; `None` for a local session and
    /// a recovery attempt. Declared last, for the same reason.
    remote: Option<recovery::StagedRemote>,
}

enum StagedUpdate {
    Waiting,
    Frame(Box<SwitchFrame>),
    Exit(ExitReason),
    Renamed(String),
}

struct SwitchFrame {
    state: TerminalState,
    origin: FrameOrigin,
}

enum FrameOrigin {
    First(Vec<u8>, FrameApplied),
    Live {
        geometry: ConnectionGeometry,
        cell: crate::text::font::CellMetrics,
        prediction: Option<Box<prediction::ConnectionPrediction>>,
        input_ack: Option<u64>,
        inventory: Option<(String, Arc<session_requests::Outcome>)>,
        manager: session_requests::ParkedManager,
    },
}

impl SwitchFrame {
    fn needs_ack(&self) -> Option<u64> {
        match &self.origin {
            FrameOrigin::First(_, applied) => Some(applied.seq),
            FrameOrigin::Live { .. } => None,
        }
    }
}

fn reply_to_update(
    updates: Option<&mut Updates>,
    owner: u64,
    request: update_client::Request,
    sender: &Sender,
    deadline: Option<Instant>,
    write_timeout: Option<Duration>,
) -> Result<()> {
    let send = |reply| {
        let mut sender = sender
            .lock()
            .map_err(|_| anyhow!("native IPC sender lock poisoned"))?;
        let limit = Instant::now() + Duration::from_millis(250);
        sender
            .send_client_msg_until(
                ClientToServerMsg::UpdateReply(reply),
                deadline.map_or(limit, |end| limit.min(end)),
            )
            .map_err(session::mark_send_failure)
            .context("send native update reply")?;
        sender
            .set_send_timeout(write_timeout)
            .context("restore native IPC timeout")
    };
    match updates {
        Some(updates) => updates.reply_to(owner, request, send),
        None => send(update_client::Reply {
            token: request.token,
            result: Err("update participation is disabled for this attachment".into()),
        }),
    }
}

impl PendingSwitch {
    fn dispose(mut self, end: Instant, remaining: usize) {
        if let Some(sender) = self.sender.take() {
            sender.dispose(end, remaining);
        }
    }

    /// Open the local session `target` names, or create it.
    fn stage(app: &App, id: u64, target: SessionConnection, destination: String) -> Result<Self> {
        Self::stage_local(
            app,
            id,
            destination,
            move |paths, args, opts, size, deadline, participation| {
                session::connect_to(
                    paths,
                    args,
                    opts,
                    size,
                    Some(&target),
                    Some(deadline),
                    participation,
                )
            },
        )
    }

    /// Open the running local session `target` names, at the tab and pane it asks for. It only
    /// attaches, see [`session::attach_running`].
    fn stage_running(app: &App, id: u64, target: SessionConnection) -> Result<Self> {
        let destination = target
            .name
            .as_ref()
            .context("attaching to a running session needs its name")?
            .to_string();
        Self::stage_local(
            app,
            id,
            destination,
            move |paths, args, opts, size, deadline, participation| {
                session::attach_running(paths, args, opts, size, &target, deadline, participation)
            },
        )
    }

    /// Stage the local attachment that `connect` opens on the switch's reader thread. The whole
    /// switch, up to its first frame, gets [`FIRST_FRAME_TIMEOUT`].
    fn stage_local(
        app: &App,
        id: u64,
        destination: String,
        connect: impl FnOnce(
                &yinz_runtime::RuntimePaths,
                &TerminalArgs,
                &CliArgs,
                Size,
                Instant,
                session::Participation,
            ) -> Result<session::Connection>
            + Send
            + 'static,
    ) -> Result<Self> {
        let deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
        let (opened_tx, opened_rx) = mpsc::sync_channel(1);
        let (tx, messages) = reader_queue();
        let paths = app.paths.clone();
        let args = app.args.clone();
        let opts = app.opts.clone();
        let size = app.switch_grid(app.live_geometry()?);
        let wake_reader = app.wake_reader.clone();
        // A local switch, including the failed native restart's reconnect, keeps an
        // update-enabled window an update participant (#257).
        let participation =
            session::Participation::of(&app.opening_handshake(&session::Endpoint::Local));
        std::thread::Builder::new()
            .name("native-switch-reader".into())
            .spawn(move || {
                let wake = || wake_reader(id);
                match connect(&paths, &args, &opts, size, deadline, participation) {
                    Ok(connection) => {
                        let opened = Ok((connection.name, AttachedSender::new(connection.sender)));
                        if opened_tx.send(opened).is_ok() && wake() {
                            read_session(connection.receiver, tx, wake, false);
                        }
                    },
                    Err(error) => {
                        if opened_tx.send(Err(error)).is_ok() {
                            wake();
                        }
                    },
                }
            })
            .context("start native session switch")?;
        Ok(Self {
            handshake: app.opening_handshake(&session::Endpoint::Local),
            server_identity: String::new(),
            id,
            deadline,
            destination,
            opening: Some(opened_rx),
            sender: None,
            messages,
            mouse_mode: true,
            pixel_motion: WantedMotion::PerCell,
            reload: false,
            attention: false,
            restart: None,
            attempt: None,
            remote: None,
            prepare: None,
            bookmark: false,
        })
    }

    /// A local switch opens a local session; a recovery attempt or a switch on an SSH host, the
    /// forwarded one it prepared.
    fn endpoint(&self) -> session::Endpoint {
        match self.remote_opening() {
            None => session::Endpoint::Local,
            Some(opening) => session::Endpoint::Forwarded(Some(opening.host.clone())),
        }
    }

    /// The bound the destination's writes keep after the bounded opening exchange.
    fn write_timeout(&self) -> Option<Duration> {
        self.remote_opening()
            .map(|_| yinz_client::remote_recovery::WRITE_TIMEOUT)
    }

    fn poll(
        &mut self,
        size: Size,
        cell: crate::text::font::CellMetrics,
        paints: &Paints,
        updates: Option<&mut Updates>,
        shutdown: &Arc<session_requests::Shutdown>,
    ) -> Result<StagedUpdate> {
        if let Some(opening) = &self.opening {
            match opening.try_recv() {
                // Read on in the same call: a wake handled before the connection opened read
                // nothing, so a message it announced may already wait in the channel.
                Ok(opened) => {
                    let (name, sender) = opened?;
                    self.destination = name;
                    self.sender = Some(sender);
                    self.opening = None;
                },
                Err(mpsc::TryRecvError::Empty) => return Ok(StagedUpdate::Waiting),
                Err(mpsc::TryRecvError::Disconnected) => {
                    anyhow::bail!("the destination stopped opening its connection")
                },
            }
        }
        let Some(message) = receive_message(Some(&self.messages))? else {
            return Ok(StagedUpdate::Waiting);
        };
        let sender = &self
            .sender
            .as_ref()
            .context("missing destination sender")?
            .0;
        let _interrupt = matches!(
            message,
            ServerToClientMsg::Connected { .. }
                | ServerToClientMsg::UpdateRequest(_)
                | ServerToClientMsg::ForwardQueryToHost { .. }
        )
        .then(|| shutdown.stage(sender))
        .transpose()?;
        if self.handshake.control(
            &message,
            &self.endpoint(),
            &self.destination,
            sender,
            self.deadline,
            self.write_timeout(),
        )? {
            splash::record_server(&message, &mut self.server_identity);
            return Ok(StagedUpdate::Waiting);
        }
        match message {
            ServerToClientMsg::UpdateRequest(request) => {
                reply_to_update(
                    updates,
                    self.id,
                    request,
                    sender,
                    Some(self.deadline),
                    self.write_timeout(),
                )?;
                Ok(StagedUpdate::Waiting)
            },
            ServerToClientMsg::RenderFrame { frame } => {
                let mut state = TerminalState::new(size.rows, size.cols);
                state.set_cell_size(cell.width, cell.height);
                self.handshake.begin_frames(&mut state)?;
                let frame = self
                    .handshake
                    .render_frame(frame)
                    .context(MalformedAttachment)?;
                let decoded = yinz_types::structured_render::decode(&frame)
                    .map_err(FrameError::Undecodable)
                    .context("decode the destination's first frame")?;
                if !decoded.header().full_repaint() {
                    return Err(FrameError::Protocol(
                        decoded.header().seq,
                        "the destination did not send a full first frame".into(),
                    )
                    .into());
                }
                let applied = state
                    .apply_frame(&frame)
                    .context("apply the destination's first frame")?;
                Ok(StagedUpdate::Frame(Box::new(SwitchFrame {
                    state,
                    origin: FrameOrigin::First(frame, applied),
                })))
            },
            ServerToClientMsg::RenamedSession { name } => {
                Ok(StagedUpdate::Renamed(name.into_string()))
            },
            ServerToClientMsg::Exit { exit_reason } if self.attempt.is_some() => {
                Ok(StagedUpdate::Exit(exit_reason))
            },
            ServerToClientMsg::Exit { exit_reason } => Err(session::switch_exit_error(exit_reason)),
            ServerToClientMsg::SetMouseMode { enabled } => {
                self.mouse_mode = enabled;
                Ok(StagedUpdate::Waiting)
            },
            ServerToClientMsg::SetPixelMotion(wanted) => {
                self.pixel_motion = wanted;
                Ok(StagedUpdate::Waiting)
            },
            ServerToClientMsg::ConfigFileUpdated => {
                self.reload = true;
                Ok(StagedUpdate::Waiting)
            },
            ServerToClientMsg::ForwardQueryToHost {
                token, query_bytes, ..
            } => {
                let reply = window_host_reply(
                    token,
                    &query_bytes,
                    host_query_geometry(None, size, cell),
                    paints,
                );
                sender
                    .lock()
                    .map_err(|_| anyhow!("destination IPC sender lock poisoned"))?
                    .send_client_msg_until(
                        reply,
                        session::write_deadline(self.deadline, self.write_timeout()),
                    )
                    .context("answer destination host query")?;
                Ok(StagedUpdate::Waiting)
            },
            _ => Ok(StagedUpdate::Waiting),
        }
    }

    fn report_ready(
        &self,
        geometry: Option<Geometry>,
        focused: bool,
        seq: Option<u64>,
    ) -> Result<&Sender> {
        let connection = self
            .sender
            .as_ref()
            .context("destination connection is missing")?;
        let mut sender = connection
            .0
            .lock()
            .map_err(|_| anyhow!("destination IPC sender lock poisoned"))?;
        for message in std::iter::once(ClientToServerMsg::HostTerminalFocusChanged { focused })
            .chain(seq.map(|seq| ClientToServerMsg::RenderFrameAck { seq }))
            .chain(
                geometry
                    .into_iter()
                    .flat_map(|geometry| geometry.messages(None)),
            )
        {
            sender
                .send_client_msg_until(
                    message,
                    session::write_deadline(self.deadline, self.write_timeout()),
                )
                .context("confirm destination connection")?;
        }
        sender
            .set_send_timeout(self.write_timeout())
            .context("restore native sender timeout")?;
        Ok(&connection.0)
    }
}

fn switch_notice(destination: &str, error: &anyhow::Error) -> String {
    format!("Could not switch to {destination}. Esc dismisses.\n{error:#}")
}

fn load_native_config(
    opts: &CliArgs,
    paths: &yinz_runtime::RuntimePaths,
) -> Result<(Config, Options)> {
    yinz_cli::setup::Setup::native_window_config(opts, paths).map_err(native_config_error)
}

fn native_config_error(error: yinz_config::config::ConfigError) -> anyhow::Error {
    let detail = error.diagnostic_message();
    if matches!(error, yinz_config::config::ConfigError::IoPath(..)) {
        anyhow!("{detail}. Restore a readable regular file at the reported path.")
    } else {
        anyhow!("{detail}")
    }
}

/// Whether a graphical run shows its startup failures in a window: only an interactive one whose
/// stderr nobody may be reading, as from a desktop launcher. A terminal user reads stderr, and
/// bounded or headless runs, which scripts and tests use, must never wait on a window.
fn shows_startup_errors(args: &TerminalArgs, stderr_is_terminal: bool) -> bool {
    !args.headless && args.duration_secs.is_none() && !stderr_is_terminal
}

/// The first error of a startup that could not show its window: the earliest cause wins, and
/// the later failure is only logged.
fn root_cause(earlier: Option<anyhow::Error>, later: anyhow::Error) -> anyhow::Error {
    match earlier {
        Some(earlier) => {
            log::error!("could not open the startup error window: {later:#}");
            earlier
        },
        None => later,
    }
}

/// What a window starts from: its settings, and a failure that it shows instead of connecting.
struct Startup {
    config: (Config, Options),
    error: Option<anyhow::Error>,
    forwarded: Option<Result<session::Connection>>,
}

impl Startup {
    /// Load the settings and check the recording destination. A window that shows startup errors
    /// keeps the first failure, including a failed forward, and is drawn with default settings;
    /// otherwise the failure ends startup before any window or connection exists.
    fn prepare(
        paths: &yinz_runtime::RuntimePaths,
        args: &TerminalArgs,
        opts: &CliArgs,
        forwarded: Option<Result<session::Connection>>,
        show_errors: bool,
        validation: Result<()>,
    ) -> Result<Self> {
        let loaded = validation
            .and_then(|()| {
                if forwarded.is_none() && opts.remote.is_none() {
                    session::local_startup_name(paths, args, opts)?;
                }
                Ok(())
            })
            .and_then(|()| load_native_config(opts, paths).context("load native settings"))
            .and_then(|config| {
                if forwarded.is_none()
                    && let Some(path) = &args.record
                {
                    Recorder::check_destination(path).with_context(|| {
                        format!("cannot record native frames to {}", path.display())
                    })?;
                }
                Ok(config)
            });
        let (config, mut error) = match loaded {
            Ok(config) => (config, None),
            Err(error) if !show_errors => return Err(error),
            Err(error) => ((Config::default(), Options::default()), Some(error)),
        };
        let forwarded = match forwarded {
            Some(Err(failed)) if !show_errors => return Err(failed),
            Some(Err(failed)) => {
                match &error {
                    None => error = Some(failed),
                    Some(_) => {
                        log::error!("native forward failed after a startup error: {failed:#}")
                    },
                }
                None
            },
            forwarded => forwarded,
        };
        Ok(Self {
            config,
            error,
            forwarded,
        })
    }
}

/// What drives a window's `App`: winit's event loop on the desktop or, for the tests of the
/// graphical entries, the driver installed for this thread. An entry runs the same code before
/// and after [`Self::run`] in both forms, so a test sees the entry's own hooks, signal
/// subscription, release and outcome.
enum Runner {
    Desktop(EventLoop<u64>),
    /// Opens no display, desktop clipboard or session, and starts neither `ssh` nor a server.
    #[cfg(any(test, feature = "attachment-test-support"))]
    Observed(local_entry_test::Observed),
}

impl Runner {
    fn build() -> Result<Self> {
        #[cfg(any(test, feature = "attachment-test-support"))]
        if let Some(observed) = local_entry_test::Observed::take() {
            return Ok(Self::Observed(observed));
        }
        EventLoop::<u64>::with_user_event()
            .build()
            .map(Self::Desktop)
            .context("initialize native event loop")
            .context(NO_DISPLAY)
    }

    /// Posts an event to the window's thread.
    fn wake(&self) -> ReaderWake {
        match self {
            Self::Desktop(event_loop) => {
                let proxy = event_loop.create_proxy();
                Arc::new(move |id| proxy.send_event(id).is_ok())
            },
            #[cfg(any(test, feature = "attachment-test-support"))]
            Self::Observed(observed) => observed.wake(),
        }
    }

    fn clipboard(&self) -> fn() -> Clipboard {
        match self {
            Self::Desktop(_) => Clipboard::open,
            #[cfg(any(test, feature = "attachment-test-support"))]
            Self::Observed(_) => Clipboard::in_memory,
        }
    }

    /// Open the window's session through `start`, which connects as `host`, then run the loop
    /// until the window exits. The caller releases the window, whether this failed or not.
    fn run(
        self,
        app: &mut App,
        host: Host,
        start: impl FnOnce(&mut App, Host) -> Result<()>,
    ) -> Result<()> {
        #[cfg(target_os = "linux")]
        app.check_app_support();
        let _watch = if app.startup_error.is_none() {
            app.watch_config()
                .map_err(|error| log::error!("Cannot watch native configuration: {error}"))
                .ok()
        } else {
            None
        };
        match self {
            Self::Desktop(event_loop) => {
                start(app, host)?;
                event_loop.run_app(app).context("run native event loop")
            },
            #[cfg(any(test, feature = "attachment-test-support"))]
            Self::Observed(observed) => observed.run(app, host),
        }
    }
}

/// Open a native window. `forwarded` is the result of opening an established forward; without
/// one, the window connects to a local session itself. `hooks` are a launcher's: with them the
/// window can reach SSH hosts, and a signal closes it and ends the process through their exit.
/// Without them, as for an embedder, signals keep the host application's handling.
pub fn run(
    paths: Arc<yinz_runtime::RuntimePaths>,
    args: TerminalArgs,
    opts: CliArgs,
    forwarded: Option<Result<session::Connection>>,
    hooks: Option<crate::RemoteHooks>,
    host: Host,
    validation: Result<()>,
) -> Result<()> {
    run_with(
        paths,
        args,
        opts,
        forwarded,
        hooks,
        host,
        validation,
        None,
        |_| {},
    )
    .map(|_| ())
}

/// [`run`], choosing the session in a picker over the local sessions and those of `picker`'s
/// hosts if it is given, and with `prepare` adjusting the window before its session starts. Only
/// the real-process restart fixture (#428) passes anything but a no-op: it installs its exec
/// seam.
#[expect(
    clippy::too_many_arguments,
    reason = "run's inputs, passed through once, and the fixture's adjustment"
)]
fn run_with(
    paths: Arc<yinz_runtime::RuntimePaths>,
    args: TerminalArgs,
    opts: CliArgs,
    forwarded: Option<Result<session::Connection>>,
    hooks: Option<crate::RemoteHooks>,
    host: Host,
    validation: Result<()>,
    picker: Option<Vec<String>>,
    prepare: impl FnOnce(&mut App),
) -> Result<crate::Ended> {
    use std::io::IsTerminal;
    let show_errors = shows_startup_errors(&args, std::io::stderr().is_terminal());
    let Startup {
        config,
        error: startup_error,
        forwarded,
    } = Startup::prepare(&paths, &args, &opts, forwarded, show_errors, validation)?;
    #[cfg(target_os = "linux")]
    let display_env = crate::input::clipboard_context::DisplayEnv::capture();
    let runner = match Runner::build() {
        Ok(runner) => runner,
        Err(error) => return Err(root_cause(startup_error, error)),
    };
    let mut app = match App::new(paths, args, opts, config, runner.wake(), runner.clipboard()) {
        Ok(app) => app,
        Err(error) => return Err(root_cause(startup_error, error)),
    };
    #[cfg(target_os = "linux")]
    {
        app.display_env = Some(display_env);
    }
    app.hooks = hooks;
    let _signals = hooks
        .map(|hooks| app.route_signals(hooks.exit, picker.is_none()))
        .transpose()?;
    app.show_errors = show_errors;
    if let Some(error) = startup_error {
        app.enter_startup_error(error);
    }
    prepare(&mut app);
    // A bounded queue holds at most two messages between IPC and the window thread.
    // The event proxy only wakes the loop; frames remain in this bounded queue.
    let ran = runner.run(&mut app, host, |app, host| {
        let Some(hosts) = picker else {
            return app.start_session(forwarded, host);
        };
        if app.startup_error.is_none()
            && let Err(error) = app.start_picker(hosts)
        {
            if !app.show_errors {
                return Err(error);
            }
            app.enter_startup_error(error);
        }
        Ok(())
    });
    app.finish_run(ran)
}

/// Open a native window that prepares its remote forward off the window loop, showing that it
/// is connecting until the attachment opens. `start_signals` receives the hook that wakes the
/// loop, once one exists. `hooks` reach other hosts than the one `prepare` and `reattach` do.
#[expect(
    clippy::too_many_arguments,
    reason = "the launcher's inputs, passed through once"
)]
pub(crate) fn run_remote(
    paths: Arc<yinz_runtime::RuntimePaths>,
    args: TerminalArgs,
    opts: CliArgs,
    host: String,
    prepare: crate::remote::Prepare,
    reattach: crate::remote::Reattach,
    hooks: crate::RemoteHooks,
    attachment: Arc<crate::remote::Attachment>,
    limit: Option<Instant>,
    start_signals: crate::remote::StartSignals,
    updates: Option<crate::remote::RemoteUpdates>,
) -> Result<crate::remote::Ended> {
    use std::io::IsTerminal;
    let show_errors = shows_startup_errors(&args, std::io::stderr().is_terminal());
    let Startup {
        config,
        error: startup_error,
        ..
    } = Startup::prepare(&paths, &args, &opts, None, show_errors, Ok(()))?;
    #[cfg(target_os = "linux")]
    let display_env = crate::input::clipboard_context::DisplayEnv::capture();
    let runner = match Runner::build() {
        Ok(runner) => runner,
        Err(error) => return Err(root_cause(startup_error, error)),
    };
    let wake = runner.wake();
    let _signals = start_signals(Box::new(move || {
        wake(REMOTE_WAKE);
    }))?;
    let mut app = match App::new(paths, args, opts, config, runner.wake(), runner.clipboard()) {
        Ok(app) => app,
        Err(error) => return Err(root_cause(startup_error, error)),
    };
    #[cfg(target_os = "linux")]
    {
        app.display_env = Some(display_env);
    }
    app.hooks = Some(hooks);
    app.requests.shutdown = attachment.shutdown.clone();
    // Signals end the run while a startup error is shown too.
    app.attachment = Some(attachment.clone());
    app.show_errors = show_errors;
    app.remote_updates = updates.map(|updates| updates.settings);
    if let Some(error) = startup_error {
        app.enter_startup_error(error);
    }
    let ran = runner.run(&mut app, Host::YinzCli, |app, _| {
        if app.startup_error.is_none() {
            let worker = app.start_remote(host, prepare, attachment, limit, Some(reattach))?;
            app.picker_worker = Some(worker);
        }
        Ok(())
    });
    app.finish_run(ran)
}

impl App {
    /// Handle the run's signals: the first one closes the window, which ends the process through
    /// `exit` if closing outlasts the grace. `attached` is false while a picker still has to
    /// choose a session, so a signal then stops its discovery and connection.
    fn route_signals(
        &mut self,
        exit: crate::RemoteExit,
        attached: bool,
    ) -> Result<crate::remote::Subscription> {
        let attachment = Arc::new(crate::remote::Attachment::default());
        if attached {
            attachment.attach();
        }
        self.requests.shutdown = attachment.shutdown.clone();
        self.attachment = Some(attachment.clone());
        let wake = self.wake_reader.clone();
        crate::remote::graphical_signals(
            attachment,
            exit,
            Box::new(move || {
                wake(REMOTE_WAKE);
            }),
        )
    }

    /// After the loop, whether it `ran` or failed: release everything the window holds, then
    /// report how the run ended.
    fn finish_run(&mut self, ran: Result<()>) -> Result<crate::Ended> {
        let worker = self.picker_worker.take();
        match self.attachment.clone() {
            Some(attachment) => {
                self.finish_remote(&attachment, worker);
                // The loop can end on an error the signal caused before it reads the signal's
                // wake. The signal is still how the run ended.
                self.cancelled = self.cancelled.or(attachment.cancelled_status());
            },
            None => self.release_run(),
        }
        ran?;
        self.outcome()
    }

    fn outcome(&mut self) -> Result<crate::Ended> {
        match (self.cancelled, self.error.take()) {
            (Some(status), error) => {
                if let Some(error) = error {
                    log::info!("yinz terminal ended by cancellation: {error:#}");
                }
                Ok(crate::remote::Ended::Cancelled(status))
            },
            (None, Some(error)) => Err(error),
            (None, None) => Ok(crate::remote::Ended::Normally),
        }
    }
}

/// What the window of a remote connection lost after attach shows: the way out first, as in
/// [`startup_error_text`], then the session and how to reopen it. The session may outlive the
/// connection, but an ended stream cannot tell a dropped forward from a stopped server.
fn connection_lost_text(
    host: &str,
    session: &str,
    relaunch: &str,
    error: &anyhow::Error,
    log_file: &std::path::Path,
) -> String {
    format!(
        "Lost the connection to {host}. Press Esc or close this window to exit.\n\
         The session {session} on {host} may still be running. Reopen it with: {relaunch}\n\
         {error:#}\nDetails: {}",
        log_file.display()
    )
}

/// Whether `error` reports a lost connection: the stream closed, or a write failed on it.
fn connection_lost(error: &anyhow::Error) -> bool {
    error.is::<Lost>() || error.is::<session::SendFailed>()
}

/// What the startup error window shows: the way out first, so it survives a small window.
fn startup_error_text(error: &anyhow::Error, log_file: &std::path::Path) -> String {
    let detail = if let Some(indexed) = error.downcast_ref::<session::IndexedAttachmentContext>() {
        // The indexed context is outermost. Give the cause and its recovery action the
        // first visible rows in a compact window, ahead of the generic index guidance.
        let cause = error
            .chain()
            .skip(1)
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ");
        format!("{cause}\n{indexed}")
    } else {
        format!("{error:#}")
    };
    format!(
        "Yinz could not start. Press Esc or close this window to exit.\n{detail}\nDetails: {}",
        log_file.display()
    )
}

pub(crate) fn font_options(settings: &TerminalConfig, zoom: f32) -> FontOptions {
    fn named(family: &Option<String>) -> Option<String> {
        family.clone().filter(|value| !value.trim().is_empty())
    }
    let pixels = |points: f32| points_to_pixels(points) * zoom;
    let label = |font: ButtonFont<'_>| {
        (font != ButtonFont::default()).then(|| LabelFont {
            family: font.family.map(str::to_owned),
            weight: font.weight,
            italic: font.italic,
            size: font.size.map(pixels),
        })
    };
    FontOptions {
        buttons: label(settings.button_font()),
        titles: label(settings.title_font()),
        family: named(&settings.font_family),
        bold_family: named(&settings.font_bold),
        italic_family: named(&settings.font_italic),
        bold_italic_family: named(&settings.font_bold_italic),
        size: pixels(settings.font_size_points()),
        weight: settings.font_weight_or_default(),
        ligatures: settings.ligatures_enabled(),
        system_fonts: settings.system_fonts_enabled(),
        cell: crate::text::font::CellAdjust {
            line_height: settings.line_height_or_default(),
            cell_width: settings.cell_width_or_default(),
            baseline_offset: settings.baseline_offset.unwrap_or(0) as f32 * zoom,
            underline_offset: settings.underline_offset.unwrap_or(0) as f32 * zoom,
            underline_thickness: settings.underline_thickness.unwrap_or(0) as f32 * zoom,
        },
        features: font_features(settings),
    }
}

/// The configured OpenType features in list order, without deduplication, as
/// upstream passes them to the shaper. KDL validates every entry; an invalid one
/// from another constructor is reported, never silently dropped.
fn font_features(settings: &TerminalConfig) -> Vec<crate::text::font::FontFeature> {
    settings
        .font_features
        .iter()
        .flatten()
        .filter_map(|text| {
            let feature = crate::text::font::FontFeature::parse(text);
            if feature.is_none() {
                log::warn!(
                    "native terminal font_features: ignoring {text:?}, which is not a font feature"
                );
            }
            feature
        })
        .collect()
}

/// The raster size of a pane's text. The window's zoom applies on top of the pane's own size, so
/// panes keep their sizes relative to each other.
fn pane_raster_size(settings: &TerminalConfig, text: TextScale, zoom: f32, scale: f64) -> f32 {
    points_to_pixels(settings.font_size_points() * text.factor()) * zoom * scale as f32
}

// Store the physical options actually used by the cache, after all scaling.
pub(crate) fn effective_font_options(
    settings: &TerminalConfig,
    zoom: f32,
    scale: f64,
) -> FontOptions {
    let mut options = font_options(settings, zoom).scaled(scale);
    let bounded = options.size.clamp(
        crate::text::font::MIN_FONT_SIZE,
        crate::text::font::MAX_FONT_SIZE,
    );
    if bounded != options.size {
        log::warn!(
            "native font raster size {} adjusted to {bounded} pixels (zoom/monitor scale bounds)",
            options.size
        );
        options.size = bounded;
    }
    options
}

pub(crate) enum FontUpdate {
    Unchanged,
    /// Only the ligature setting or feature list changed: re-derive the shaper's
    /// features and drop shaped runs, keeping faces, rasters and atlases.
    ShapingOnly,
    CellOnly,
    Replacement(Box<GlyphCache>),
}

pub(crate) fn prepare_fonts(active: &FontOptions, requested: &FontOptions) -> Result<FontUpdate> {
    if active == requested {
        return Ok(FontUpdate::Unchanged);
    }
    let mut comparison = active.clone();
    comparison.ligatures = requested.ligatures;
    comparison.features.clone_from(&requested.features);
    if comparison == *requested {
        return Ok(FontUpdate::ShapingOnly);
    }
    comparison.cell = requested.cell;
    if comparison == *requested {
        return Ok(FontUpdate::CellOnly);
    }
    replace_fonts(requested)
}

fn replace_fonts(requested: &FontOptions) -> Result<FontUpdate> {
    Ok(FontUpdate::Replacement(Box::new(GlyphCache::new(
        requested
            .stack(1.0)
            .context("prepare replacement native fonts")?,
    ))))
}

pub(crate) fn apply_fonts(
    active: &mut FontOptions,
    cache: &mut GlyphCache,
    retained: &mut RetainedScene,
    requested: FontOptions,
    update: FontUpdate,
) {
    match update {
        FontUpdate::Unchanged => return,
        FontUpdate::ShapingOnly => cache.update_shaping(&requested),
        FontUpdate::CellOnly => {
            let changed = cache.update_cell(&requested);
            // A metric change alone keeps runs when the width is unchanged, so a
            // combined shaping change must still drop runs shaped with old features.
            let shaping_changed =
                active.ligatures != requested.ligatures || active.features != requested.features;
            if shaping_changed {
                cache.update_shaping(&requested);
            }
            if changed != CellChange::GlyphPlacement && !shaping_changed {
                *active = requested;
                return;
            }
        },
        FontUpdate::Replacement(replacement) => *cache = *replacement,
    }
    *active = requested;
    // The atlas identity stays valid for a shaping change, but retained row
    // vertices still contain the previous run's glyphs.
    retained.mark(&crate::emulation::damage::Damage::Everything);
}

/// Index of the GL config to draw with: one that reports transparency, then
/// one that does not say, then one that cannot, as in the pinned source's
/// `best_config`. Among equals Yinz keeps preferring more MSAA samples (the
/// pinned source prefers fewer); `max_by_key` keeps the last of equal
/// candidates, as the previous selection did.
pub(crate) fn best_config(candidates: impl Iterator<Item = (Option<bool>, u8)>) -> Option<usize> {
    candidates
        .enumerate()
        .max_by_key(|(_, (transparency, samples))| {
            let rank = match transparency {
                Some(true) => 2u8,
                None => 1,
                Some(false) => 0,
            };
            (rank, *samples)
        })
        .map(|(index, _)| index)
}

/// Whether config selection must ask for transparent configs. Without one a
/// macOS window is always opaque (pinned source). On Linux an X11 display
/// without a see-through visual would then offer no config at all, so EGL
/// reports transparency per config instead and [`best_config`] ranks it.
pub(crate) fn requires_transparent_configs(platform: Platform) -> bool {
    platform == Platform::MacOs
}

/// Whether see-through pixels can reach the screen. The chosen config must not
/// rule them out (pinned source, Linux and macOS), and on X11 a compositing
/// manager must be running. EGL on X11 reports only whether the visual has an
/// alpha channel and EGL on Wayland whether the config has alpha bits, so the
/// config alone counts compositor-less X11 with an ARGB visual as available;
/// `compositing` closes that gap. `None` in either argument means unknown and
/// keeps the configured transparency.
pub(crate) fn transparency_available(
    supports_transparency: Option<bool>,
    compositing: Option<bool>,
) -> bool {
    supports_transparency != Some(false) && compositing != Some(false)
}

/// The manager selection an X11 compositing manager owns for `screen`
/// (EWMH `_NET_WM_CM_Sn`). Only the Linux X11 check and the unit tests use it,
/// so other library builds leave it out instead of reporting dead code.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn compositing_manager_selection(screen: usize) -> String {
    format!("_NET_WM_CM_S{screen}")
}

/// The window's id on the X server, if it is an X11 window.
#[cfg(target_os = "linux")]
fn x11_window(window: &Window) -> Option<u32> {
    use winit::raw_window_handle::RawWindowHandle;
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    }
}

/// Whether an X11 compositing manager is running on the default screen of the
/// display winit uses (`DISPLAY`): whether anyone owns that screen's
/// [`compositing_manager_selection`]. `None` with a warning when the X server
/// cannot be asked, so a failed check keeps the configured transparency.
#[cfg(target_os = "linux")]
fn x11_compositing_manager() -> Option<bool> {
    use x11rb::protocol::xproto::ConnectionExt as _;
    let check = || -> Result<bool> {
        let (connection, screen) = x11rb::rust_connection::RustConnection::connect(None)
            .context("connect to the X server")?;
        let selection = compositing_manager_selection(screen);
        let atom = connection
            .intern_atom(true, selection.as_bytes())
            .context("send InternAtom")?
            .reply()
            .with_context(|| format!("look up {selection}"))?
            .atom;
        // A selection nobody ever named cannot have an owner.
        if atom == x11rb::NONE {
            return Ok(false);
        }
        let owner = connection
            .get_selection_owner(atom)
            .context("send GetSelectionOwner")?
            .reply()
            .with_context(|| format!("get the owner of {selection}"))?
            .owner;
        Ok(owner != x11rb::NONE)
    };
    match check() {
        Ok(running) => Some(running),
        Err(error) => {
            log::warn!("could not check for an X11 compositing manager: {error:#}");
            None
        },
    }
}

#[cfg(not(target_os = "linux"))]
fn x11_compositing_manager() -> Option<bool> {
    None
}

/// Makes a macOS window see-through or opaque to match the effective
/// transparency (pinned source `set_see_through`). Elsewhere the surface's
/// alpha decides, so this does nothing. It uses winit's own API, which also
/// gives the NSWindow a clear background, instead of the pinned source's
/// near-clear AppKit colour.
fn set_see_through(window: &Window, see_through: bool) {
    if Platform::current() == Platform::MacOs {
        window.set_transparent(see_through);
    }
}

pub(crate) fn apply_settings(
    settings: &mut TerminalConfig,
    paints: &mut Paints,
    retained: &mut RetainedScene,
    next_settings: TerminalConfig,
    next_paints: Paints,
) {
    // Font metrics determine baseline and underline damage, including clamping.
    // Keep other settings and queued font/terminal damage in the comparison.
    let mut comparison = settings.clone();
    comparison.baseline_offset = next_settings.baseline_offset;
    comparison.underline_offset = next_settings.underline_offset;
    comparison.underline_thickness = next_settings.underline_thickness;
    comparison.initial_columns = next_settings.initial_columns;
    comparison.initial_rows = next_settings.initial_rows;
    comparison.cursor_trail = next_settings.cursor_trail;
    // The App re-derives CursorOptions after a reload and marks only the
    // cursor row when they change (App::cursor_options_changed).
    comparison.cursor_unfocused_hollow = next_settings.cursor_unfocused_hollow;
    // The next draw compares the prediction itself and marks only its row.
    comparison.predictive_echo = next_settings.predictive_echo;
    // Padding is recomputed every frame; a mode change only needs the redraw
    // that every reload schedules.
    comparison.padding_color = next_settings.padding_color;
    // A contrast change marks everything inside set_contrast (every glyph colour
    // may move) without rebuilding fonts or geometry. Setting it here keeps the
    // reload-time cursor trail observation consistent before the next draw,
    // which also syncs it.
    comparison.minimum_contrast = next_settings.minimum_contrast;
    // The next draw passes this to set_buttons, which rebuilds rows on a change.
    comparison.button_depth = next_settings.button_depth;
    comparison.button_pressed_depth = next_settings.button_pressed_depth;
    comparison.button_edge = next_settings.button_edge;
    retained.set_contrast(next_settings.minimum_contrast_ratio());
    // The next draw passes the effective transparency to set_transparency,
    // which rebuilds every row once when it changed, and only then: marking
    // here would also rebuild when the effective value stays the same, such
    // as on a display without a transparent surface. Blur is applied by the
    // compositor and needs no redraw (pinned source: blur does not redraw).
    comparison.opacity = next_settings.opacity;
    comparison.opacity_mode = next_settings.opacity_mode;
    comparison.blur = next_settings.blur;
    // Drawn apart from the rows, which only change if it changes the effective transparency.
    comparison.background_image = next_settings.background_image.clone();
    comparison.remote_background_images = next_settings.remote_background_images.clone();
    if comparison != next_settings || *paints != next_paints {
        retained.mark_everything();
    }
    *settings = next_settings;
    *paints = next_paints;
}

const CONFIG_WAKE: u64 = u64::MAX - 6;
const FONT_WAKE: u64 = u64::MAX - 5;

enum FontRefresh {
    Skipped,
    Failed,
    Succeeded,
}

struct PendingFonts {
    config: Config,
    options: Options,
    ready: Receiver<bool>,
}

fn font_families(options: &FontOptions) -> [Option<&str>; 6] {
    [
        options.family.as_deref(),
        options.bold_family.as_deref(),
        options.italic_family.as_deref(),
        options.bold_italic_family.as_deref(),
        options
            .buttons
            .as_ref()
            .and_then(|label| label.family.as_deref()),
        options
            .titles
            .as_ref()
            .and_then(|label| label.family.as_deref()),
    ]
}

fn needs_font_refresh(active: &FontOptions, requested: &FontOptions, cache: &GlyphCache) -> bool {
    requested.system_fonts
        && (!active.system_fonts
            || cache.fonts().needs_discovery()
            || font_families(requested)
                .into_iter()
                .flatten()
                .any(|family| !font_families(active).contains(&Some(family))))
}

pub(crate) struct PreparedReload {
    env: yinz_types::envs::EnvironmentVariables,
    screensaver: Option<ScreensaverSettings>,
    middle_click_target: ClipboardTarget,
    settings: TerminalConfig,
    paints: Paints,
    requested: FontOptions,
    update: FontUpdate,
}

impl PreparedReload {
    #[cfg(test)]
    pub(crate) fn load(
        paths: &yinz_runtime::RuntimePaths,
        opts: &CliArgs,
        active: &FontOptions,
        zoom: f32,
        scale: f64,
    ) -> Result<Self> {
        let (config, options) =
            load_native_config(opts, paths).context("reload native terminal configuration")?;
        Self::prepare(config, options, active, zoom, scale, false)
    }

    fn prepare(
        config: Config,
        options: Options,
        active: &FontOptions,
        zoom: f32,
        scale: f64,
        refreshed: bool,
    ) -> Result<Self> {
        let requested = effective_font_options(&config.terminal, zoom, scale);
        let update = if refreshed {
            replace_fonts(&requested)?
        } else {
            prepare_fonts(active, &requested)?
        };
        Ok(Self {
            paints: paints_for(&config, &options),
            screensaver: ScreensaverSettings::configured(&config, &options),
            middle_click_target: middle_click_target(&options),
            env: config.env,
            settings: config.terminal,
            requested,
            update,
        })
    }

    pub(crate) fn apply(
        self,
        active: &mut FontOptions,
        cache: &mut GlyphCache,
        retained: &mut RetainedScene,
        settings: &mut TerminalConfig,
        paints: &mut Paints,
    ) {
        apply_fonts(active, cache, retained, self.requested, self.update);
        apply_settings(settings, paints, retained, self.settings, self.paints);
    }
}

/// What middle click pastes: PRIMARY on Linux when copies are routed there
/// (`copy_clipboard primary`), so a copy and a paste in the same window still meet; otherwise,
/// and on every other platform, the regular clipboard as Ctrl+Shift+V does.
pub(crate) fn middle_click_target(options: &Options) -> ClipboardTarget {
    if cfg!(target_os = "linux")
        && options.copy_clipboard == Some(yinz_types::input::options::Clipboard::Primary)
    {
        ClipboardTarget::Primary
    } else {
        ClipboardTarget::Regular
    }
}

fn drawable_size(size: Option<(u32, u32)>) -> Option<(u32, u32)> {
    size.filter(|&(width, height)| width > 0 && height > 0)
}

pub(crate) fn refresh_drawable(
    size: Option<(u32, u32)>,
    retained: &mut RetainedScene,
    inputs: SceneInputs<'_>,
    cache: &mut GlyphCache,
) -> Option<(u32, u32)> {
    let size = drawable_size(size)?;
    retained.refresh(inputs, cache);
    Some(size)
}

fn redraw_decision(pacer: &Pacer, size: Option<(u32, u32)>, now: Instant) -> Decision {
    if drawable_size(size).is_some() {
        pacer.decide(now)
    } else {
        Decision::Idle
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    cell: SizeInPixels,
    grid: Size,
}

const STARTUP_CELL_LIMIT: usize = 1_048_576;
const STARTUP_PIXEL_LIMIT: usize = 33_177_600;
const STARTUP_AXIS_LIMIT: u32 = 16_384;

fn graphical_opening_size(args: &TerminalArgs) -> Size {
    fit_size(args.opening_size(), STARTUP_CELL_LIMIT)
}

fn fit_size(size: Size, limit: usize) -> Size {
    if size.rows as u64 * size.cols as u64 <= limit as u64 {
        return size;
    }
    let cols =
        ((limit as u64 * size.cols as u64 / size.rows as u64).isqrt() as usize).clamp(1, size.cols);
    Size {
        cols,
        rows: (limit / cols).clamp(1, size.rows),
    }
}

#[derive(Clone, Copy)]
enum StartupAxis {
    Cells(u16),
    Pixels(u32),
}

impl StartupAxis {
    fn resolve(
        cli: Option<u16>,
        remembered: Option<u32>,
        configured: Option<u16>,
        default: u16,
    ) -> Self {
        cli.map(Self::Cells)
            .or_else(|| remembered.map(Self::Pixels))
            .unwrap_or_else(|| Self::Cells(configured.unwrap_or(default)))
    }

    /// `padding` is the axis sum: left + right for width, top + bottom for height.
    fn extent(self, cell: u32, padding: u32) -> u32 {
        match self {
            Self::Cells(cells) => u32::from(cells)
                .saturating_mul(cell)
                .saturating_add(padding),
            Self::Pixels(pixels) => pixels,
        }
    }
}

struct StartupSize {
    width: StartupAxis,
    height: StartupAxis,
}

impl StartupSize {
    fn resolve(
        args: &TerminalArgs,
        settings: &TerminalConfig,
        remembered: Option<(u32, u32)>,
    ) -> Self {
        Self {
            width: StartupAxis::resolve(
                args.cols,
                remembered.map(|size| size.0),
                settings.initial_columns,
                DEFAULT_INITIAL_COLUMNS,
            ),
            height: StartupAxis::resolve(
                args.rows,
                remembered.map(|size| size.1),
                settings.initial_rows,
                DEFAULT_INITIAL_ROWS,
            ),
        }
    }

    fn has_pixel_axis(&self) -> bool {
        matches!(self.width, StartupAxis::Pixels(_))
            || matches!(self.height, StartupAxis::Pixels(_))
    }

    fn extent(
        &self,
        metrics: crate::text::font::CellMetrics,
        padding: PaddingLayout,
        ceiling: PhysicalSize<u32>,
    ) -> PhysicalSize<u32> {
        let width = self
            .width
            .extent(metrics.width, padding.horizontal())
            .clamp(1, ceiling.width);
        let height = self
            .height
            .extent(metrics.height, padding.vertical())
            .clamp(1, ceiling.height);
        let pixels = fit_size(
            Size {
                cols: width as usize,
                rows: height as usize,
            },
            STARTUP_PIXEL_LIMIT,
        );
        let width = pixels.cols as u32;
        let height = pixels.rows as u32;
        let Size { cols, rows } = Geometry::grid_size(width, height, padding, metrics);
        let fitted = fit_size(Size { cols, rows }, STARTUP_CELL_LIMIT);
        PhysicalSize::new(
            if fitted.cols == cols {
                width
            } else {
                width.min(fitted.cols as u32 * metrics.width + padding.horizontal())
            },
            if fitted.rows == rows {
                height
            } else {
                height.min(fitted.rows as u32 * metrics.height + padding.vertical())
            },
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowBackend {
    Wayland,
    X11,
    Mac,
}

struct StartupCorrection {
    target: StartupSize,
    hint: WindowSize,
    wayland_ceiling: Option<LogicalSize<u32>>,
}

impl StartupCorrection {
    fn observe_wayland_grant(&mut self, granted: PhysicalSize<u32>, scale: f64) {
        if granted.width == 0 || granted.height == 0 {
            return;
        }
        let logical = granted.to_logical::<u32>(scale);
        self.wayland_ceiling = Some(self.wayland_ceiling.map_or(logical, |previous| {
            LogicalSize::new(
                previous.width.min(logical.width),
                previous.height.min(logical.height),
            )
        }));
    }

    fn request(
        &self,
        granted: PhysicalSize<u32>,
        monitor: PhysicalSize<u32>,
        scale: f64,
        padding: PaddingLayout,
        metrics: crate::text::font::CellMetrics,
    ) -> Option<(WindowSize, PhysicalSize<u32>)> {
        let bounds = if let Some(ceiling) = self.wayland_ceiling {
            let ceiling = ceiling.to_physical::<u32>(scale);
            PhysicalSize::new(
                monitor
                    .width
                    .clamp(1, STARTUP_AXIS_LIMIT)
                    .min(ceiling.width),
                monitor
                    .height
                    .clamp(1, STARTUP_AXIS_LIMIT)
                    .min(ceiling.height),
            )
        } else {
            correction_bounds(granted, self.hint.to_physical(scale), monitor)
        };
        if bounds.width == 0 || bounds.height == 0 {
            return None;
        }
        let measured = self.target.extent(metrics, padding, bounds);
        let (request, expected) = if self.wayland_ceiling.is_some() {
            let logical =
                wayland_correction(&self.target, measured, bounds, padding, metrics, scale)?;
            (
                WindowSize::Logical(logical.cast()),
                logical.to_physical(scale),
            )
        } else {
            (WindowSize::Physical(measured), measured)
        };
        (expected != granted).then_some((request, expected))
    }
}

const OPENING_QUIET: Duration = Duration::from_millis(120);
const OPENING_PLACEMENT_LIMIT: Duration = Duration::from_millis(400);
const OPENING_GRANT_LIMIT: Duration = Duration::from_millis(250);

struct OpeningGeometry {
    backend: WindowBackend,
    phase: OpeningPhase,
}

enum OpeningPhase {
    Placement {
        correction: StartupCorrection,
        quiet_until: Instant,
        deadline: Instant,
    },
    Grant {
        expected: PhysicalSize<u32>,
        deadline: Instant,
    },
}

impl OpeningGeometry {
    fn new(backend: WindowBackend, correction: StartupCorrection, now: Instant) -> Self {
        Self {
            backend,
            phase: OpeningPhase::Placement {
                correction,
                quiet_until: now + OPENING_QUIET,
                deadline: now + OPENING_PLACEMENT_LIMIT,
            },
        }
    }

    fn placement_signal(&mut self, now: Instant) {
        if self.backend == WindowBackend::X11
            && let OpeningPhase::Placement {
                quiet_until,
                deadline,
                ..
            } = &mut self.phase
        {
            *quiet_until = (now + OPENING_QUIET).min(*deadline);
        }
    }

    fn deadline(&self) -> Instant {
        match self.phase {
            OpeningPhase::Placement { deadline, .. } | OpeningPhase::Grant { deadline, .. } => {
                deadline
            },
        }
    }

    fn wake_at(&self) -> Instant {
        match self.phase {
            OpeningPhase::Placement {
                quiet_until,
                deadline,
                ..
            } if self.backend == WindowBackend::X11 => quiet_until.min(deadline),
            OpeningPhase::Placement { deadline, .. } | OpeningPhase::Grant { deadline, .. } => {
                deadline
            },
        }
    }

    fn placement_ready(&self, now: Instant, output_ready: bool) -> bool {
        matches!(self.phase, OpeningPhase::Placement { .. })
            && (now >= self.wake_at()
                || self.backend == WindowBackend::Mac
                || (self.backend == WindowBackend::Wayland && output_ready))
    }

    fn validate(&self, extent: PhysicalSize<u32>, geometry: Geometry) -> Result<()> {
        check_startup_extent(extent, geometry.grid)
    }

    fn grant_settled(&self, now: Instant, actual: PhysicalSize<u32>) -> bool {
        matches!(self.phase, OpeningPhase::Grant { expected, deadline } if actual == expected || now >= deadline)
    }
}

struct ConnectionGeometry {
    /// Successful counted writes, retained with a live attachment across switches.
    sent: std::cell::Cell<u64>,
    /// Last key whose routing must be confirmed before predicting relative tabs.
    tab_routing_pending: Option<u64>,
    pane_metrics: Option<yinz_types::structured_render::PaneMetrics>,
    seed: Size,
    first_frame_deadline: Instant,
    received_frame: bool,
    reported: Option<Geometry>,
    /// The top-row cutout last sent on this connection; the server starts with none.
    cutout: Option<yinz_types::data::CutoutColumns>,
    /// Whether this connection was told about a cutout, or that there is none.
    cutout_reported: bool,
    /// Whether the session was last told that the window is hidden; it starts as visible.
    window_hidden: bool,
    /// Last sample sent during the current hover on this attachment.
    reported_quic_stats: Option<yinz_types::tab_bar::QuicStats>,
}

impl ConnectionGeometry {
    fn new(seed: Size, now: Instant) -> Self {
        Self {
            sent: Default::default(),
            tab_routing_pending: None,
            pane_metrics: None,
            seed,
            first_frame_deadline: now + FIRST_FRAME_TIMEOUT,
            received_frame: false,
            reported: None,
            cutout: None,
            cutout_reported: false,
            window_hidden: false,
            reported_quic_stats: None,
        }
    }

    fn switch_grid(&self, measured: Option<Geometry>) -> Size {
        measured
            .or(self.reported)
            .map_or(self.seed, |geometry| geometry.grid)
    }

    fn messages(&self, geometry: Geometry) -> Vec<ClientToServerMsg> {
        if self.received_frame {
            geometry.messages(self.reported)
        } else {
            vec![]
        }
    }
}

fn startup_mode(args: &TerminalArgs, settings: &TerminalConfig) -> StartupMode {
    args.startup_mode
        .or(settings.startup_mode)
        .unwrap_or_default()
}

fn remembered_size(mode: StartupMode, path: &std::path::Path) -> Option<(u32, u32)> {
    if mode != StartupMode::Remember {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let size: (u32, u32) = serde_json::from_slice(&bytes).ok()?;
    let valid = 100..=STARTUP_AXIS_LIMIT;
    (valid.contains(&size.0) && valid.contains(&size.1)).then_some(size)
}

/// Physical padding for one scale: each side resolved by
/// [`TerminalConfig::padding_sides`] and rounded on its own, plus balancing.
/// With a notch `band`, the band replaces the top margin: the rows that fit are
/// centred in it and the remaining rows start below it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PaddingLayout {
    margins: Margins,
    balance: bool,
    band: Option<notch::NotchBand>,
}

impl PaddingLayout {
    fn horizontal(self) -> u32 {
        self.margins.left.saturating_add(self.margins.right)
    }

    fn vertical(self) -> u32 {
        self.margins.top.saturating_add(self.margins.bottom)
    }

    /// The band's height for `metrics`, when notch mode is active.
    fn band_height(self, metrics: crate::text::font::CellMetrics) -> Option<u32> {
        self.band.map(|band| band.height(metrics.height))
    }

    /// How many rows are drawn in the band, or 0 without one.
    fn band_rows(self, metrics: crate::text::font::CellMetrics) -> u32 {
        self.band.map_or(0, |band| band.rows(metrics.height))
    }

    fn rows(self, height: u32, metrics: crate::text::font::CellMetrics) -> u32 {
        let cell = metrics.height.max(1);
        match self.band_height(metrics) {
            Some(band) => {
                self.band_rows(metrics)
                    + height
                        .saturating_sub(band)
                        .saturating_sub(self.margins.bottom)
                        / cell
            },
            None => height.saturating_sub(self.vertical()) / cell,
        }
    }

    /// Centre the columns and leave spare height for the status bar, unless
    /// vertical balancing is enabled. An odd pixel goes on the right or bottom.
    ///
    /// With a band this is the origin of every row below it: it puts the first
    /// of them at the band's bottom edge, and rows are not balanced
    /// vertically. That is above the window if the band's rows are closer
    /// together than cells. [`Self::band_origin`] places the band's own rows.
    fn origin(
        self,
        width: u32,
        height: u32,
        grid: Size,
        metrics: crate::text::font::CellMetrics,
    ) -> (i32, i32) {
        let room_x = width.saturating_sub(self.horizontal());
        let x = self.margins.left
            + room_x.saturating_sub((grid.cols as u32).saturating_mul(metrics.width.max(1))) / 2;
        let mut y = self.margins.top;
        if self.balance {
            let room_y = height.saturating_sub(self.vertical());
            y +=
                room_y.saturating_sub((grid.rows as u32).saturating_mul(metrics.height.max(1))) / 2;
        }
        match self.band {
            Some(band) => {
                let cells = band.rows(metrics.height) * metrics.height.max(1);
                (x as i32, band.height(metrics.height) as i32 - cells as i32)
            },
            None => (x as i32, y as i32),
        }
    }

    /// Where the band's rows are drawn in notch mode: [`Self::origin`]'s x, and
    /// the y that centres them in the band.
    fn band_origin(
        self,
        origin: (i32, i32),
        metrics: crate::text::font::CellMetrics,
    ) -> Option<crate::render::renderer::Band> {
        let band = self.band?;
        Some(crate::render::renderer::Band {
            origin: (origin.0, band.first_row_y(metrics.height) as i32),
            height: band.height(metrics.height),
            rows: band.rows(metrics.height),
            cell: metrics.height.max(1),
            pitch: band.row_pitch(metrics.height),
            crop: band.row_crop(metrics.height),
        })
    }

    /// A pointer's y as if every row were drawn from `origin`. In notch mode the whole
    /// band belongs to its rows: above them is the first one and below them the last.
    /// `origin` can be above the window then, but a pointer there is still past the grid.
    fn grid_y(self, y: f64, origin: (i32, i32), metrics: crate::text::font::CellMetrics) -> f64 {
        let Some(band) = self.band else {
            return y;
        };
        if y < 0.0 {
            return f64::from(origin.1) + y;
        }
        if y >= f64::from(band.height(metrics.height)) {
            return y;
        }
        let last = f64::from(band.rows_height(metrics.height) - 1);
        let first_row = f64::from(band.first_row_y(metrics.height));
        let y = (y - first_row).clamp(0.0, last);
        let pitch = f64::from(band.row_pitch(metrics.height));
        let row = (y / pitch).floor();
        let in_cell = y - row * pitch + f64::from(band.row_crop(metrics.height));
        f64::from(origin.1) + row * f64::from(metrics.height.max(1)) + in_cell
    }
}

fn padding_layout(settings: &TerminalConfig, scale: f64) -> PaddingLayout {
    let sides = settings.padding_sides();
    let physical = |logical: f32| (f64::from(logical) * scale).round().max(0.0) as u32;
    PaddingLayout {
        margins: Margins {
            left: physical(sides.left),
            top: physical(sides.top),
            right: physical(sides.right),
            bottom: physical(sides.bottom),
        },
        balance: settings.padding_balance_enabled(),
        band: None,
    }
}

/// Side fills only change a button if it touches that edge. Skip ordinary
/// terminal rows so a few spare pixels don't make each draw scan the whole grid.
fn margin_buttons(
    state: &TerminalState,
    first: usize,
    cell: crate::text::font::CellMetrics,
    margins: Margins,
) -> Vec<crate::render::scene::RowPlace> {
    let size = state.size();
    if margins == Margins::default() || size.cols == 0 {
        return Vec::new();
    }
    let mut places = crate::render::scene::margin_places(size, first, cell, margins);
    places.retain(|place| {
        let button = |col| state.screen().cell(place.row, col).button().is_some();
        place.span.len() != cell.height as usize
            || (place.left > 0 && button(0))
            || (place.right > 0 && button(size.cols - 1))
    });
    places
}

fn correction_bounds(
    granted: PhysicalSize<u32>,
    expected: PhysicalSize<u32>,
    monitor: PhysicalSize<u32>,
) -> PhysicalSize<u32> {
    let ceiling = |granted: u32, hint: u32, monitor: u32| {
        let limit = monitor.clamp(1, STARTUP_AXIS_LIMIT);
        if granted > 0 && granted.saturating_add(1) < hint {
            limit.min(granted)
        } else {
            limit
        }
    };
    PhysicalSize::new(
        ceiling(granted.width, expected.width, monitor.width),
        ceiling(granted.height, expected.height, monitor.height),
    )
}

// Winit uses whole logical pixels on Wayland. Prefer a cell-preserving
// representation for cell axes and the nearest physical match for saved axes.
fn wayland_correction(
    target: &StartupSize,
    size: PhysicalSize<u32>,
    bounds: PhysicalSize<u32>,
    padding: PaddingLayout,
    metrics: crate::text::font::CellMetrics,
    scale: f64,
) -> Option<LogicalSize<u32>> {
    let physical = |logical: u32| {
        LogicalSize::new(logical, logical)
            .to_physical::<u32>(scale)
            .width
    };
    let at_least = |pixels: u32| {
        let logical = ((f64::from(pixels) - 0.5) / scale).ceil().max(1.0) as u32;
        if physical(logical) < pixels {
            logical + 1
        } else {
            logical
        }
    };
    let at_most = |pixels: u32| {
        let next = at_least(pixels + 1);
        next - 1
    };
    let options = |axis, pixels, bound, cell: u32, cells: usize, padding: u32| {
        let lower = at_most(pixels);
        let preferred = match axis {
            StartupAxis::Cells(_) => at_least((cells as u32 * cell + padding).min(pixels)),
            StartupAxis::Pixels(_) => {
                let upper = at_least(pixels);
                if lower > 0 && pixels - physical(lower) <= physical(upper) - pixels {
                    lower
                } else {
                    upper
                }
            },
        };
        [preferred.min(at_most(bound)), lower]
    };
    let grid = Geometry::grid_size(size.width, size.height, padding, metrics);
    let widths = options(
        target.width,
        size.width,
        bounds.width,
        metrics.width,
        grid.cols,
        padding.horizontal(),
    );
    let heights = options(
        target.height,
        size.height,
        bounds.height,
        metrics.height,
        grid.rows,
        padding.vertical(),
    );
    widths
        .into_iter()
        .flat_map(|width| heights.map(|height| LogicalSize::new(width, height)))
        .find(|logical| {
            let rounded: PhysicalSize<u32> = logical.to_physical(scale);
            rounded.width <= bounds.width
                && rounded.height <= bounds.height
                && Geometry::calculate(rounded.width, rounded.height, padding, metrics)
                    .is_some_and(|geometry| check_startup_extent(rounded, geometry.grid).is_ok())
        })
}

fn client_sized(mode: StartupMode) -> bool {
    matches!(mode, StartupMode::Windowed | StartupMode::Remember)
}

fn check_startup_extent(size: PhysicalSize<u32>, grid: Size) -> Result<()> {
    if size.width > STARTUP_AXIS_LIMIT
        || size.height > STARTUP_AXIS_LIMIT
        || u64::from(size.width) * u64::from(size.height) > STARTUP_PIXEL_LIMIT as u64
        || grid.rows * grid.cols > STARTUP_CELL_LIMIT
    {
        return Err(anyhow!(
            "native startup window is {}×{} pixels ({}×{} cells), exceeding the supported startup extent",
            size.width, size.height, grid.cols, grid.rows
        ));
    }
    Ok(())
}

impl Geometry {
    fn calculate(
        width: u32,
        height: u32,
        padding: PaddingLayout,
        metrics: crate::text::font::CellMetrics,
    ) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            cell: SizeInPixels {
                width: metrics.width as usize,
                height: metrics.height as usize,
            },
            grid: Self::grid_size(width, height, padding, metrics),
        })
    }

    fn grid_size(
        width: u32,
        height: u32,
        padding: PaddingLayout,
        metrics: crate::text::font::CellMetrics,
    ) -> Size {
        Size {
            cols: (width.saturating_sub(padding.horizontal()) / metrics.width.max(1)).clamp(1, 4096)
                as usize,
            rows: padding.rows(height, metrics).clamp(1, 4096) as usize,
        }
    }

    fn messages(self, previous: Option<Self>) -> Vec<ClientToServerMsg> {
        let mut messages = Vec::new();
        if previous != Some(self) {
            messages.push(ClientToServerMsg::TerminalPixelDimensions {
                pixel_dimensions: PixelDimensions {
                    character_cell_size: Some(self.cell),
                    text_area_size: Some(SizeInPixels {
                        width: self.grid.cols * self.cell.width,
                        height: self.grid.rows * self.cell.height,
                    }),
                    text_area_grid_size: Some(self.grid),
                },
            });
        }
        if previous.is_none_or(|old| old.grid != self.grid) {
            messages.push(ClientToServerMsg::TerminalResize {
                new_size: self.grid,
            });
        }
        messages
    }
}

/// The fields of a session mouse report that a motion repeats: everything but the event type
/// and wheel directions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReportedMouse {
    epoch: u64,
    local: Option<(u16, u16)>,
    position: Position,
    left: bool,
    right: bool,
    middle: bool,
    shift: bool,
    alt: bool,
    ctrl: bool,
}

impl ReportedMouse {
    fn of(event: &MouseEvent) -> Self {
        Self {
            epoch: 0,
            local: None,
            position: event.position,
            left: event.left,
            right: event.right,
            middle: event.middle,
            shift: event.shift,
            alt: event.alt,
            ctrl: event.ctrl,
        }
    }
}

/// Maps a pointer position to a grid cell. `origin` is the grid's top-left
/// pixel ([`App::content_origin`]); positions in the padding clamp to the
/// nearest edge cell.
fn pointer_cell(
    pointer: (f64, f64),
    origin: (i32, i32),
    metrics: crate::text::font::CellMetrics,
    size: crate::emulation::screen_buffer::TermSize,
) -> (usize, usize) {
    let row = ((pointer.1 - f64::from(origin.1)).max(0.0) / metrics.height.max(1) as f64) as usize;
    let col = ((pointer.0 - f64::from(origin.0)).max(0.0) / metrics.width.max(1) as f64) as usize;
    (
        row.min(size.rows.saturating_sub(1)),
        col.min(size.cols.saturating_sub(1)),
    )
}

/// Whether [`pointer_cell`] clamps `pointer` to an edge cell: the pointer lies in the
/// padding or outside the window, not over a grid cell.
fn pointer_past_grid(
    pointer: (f64, f64),
    origin: (i32, i32),
    metrics: crate::text::font::CellMetrics,
    size: crate::emulation::screen_buffer::TermSize,
) -> bool {
    let x = pointer.0 - f64::from(origin.0);
    let y = pointer.1 - f64::from(origin.1);
    x < 0.0
        || y < 0.0
        || x >= size.cols as f64 * f64::from(metrics.width.max(1))
        || y >= size.rows as f64 * f64::from(metrics.height.max(1))
}

fn host_query_geometry(
    reported: Option<Geometry>,
    fallback: Size,
    metrics: crate::text::font::CellMetrics,
) -> session::Geometry {
    // A render frame can still carry the old grid while the server processes a
    // font/zoom/scale resize. Host replies must use the geometry just reported.
    let Geometry { grid, cell } = reported.unwrap_or(Geometry {
        grid: fallback,
        cell: SizeInPixels {
            width: metrics.width as usize,
            height: metrics.height as usize,
        },
    });
    session::Geometry {
        rows: grid.rows,
        cols: grid.cols,
        cell_width: cell.width,
        cell_height: cell.height,
    }
}

fn window_host_reply(
    token: u32,
    query: &[u8],
    geometry: session::Geometry,
    paints: &Paints,
) -> ClientToServerMsg {
    // Host queries use the window's metrics and colors without reading its clipboard.
    ClientToServerMsg::ForwardedReplyFromHost {
        token,
        reply_bytes: crate::host_reply::answer(query, geometry, paints, None),
    }
}

#[cfg(target_os = "macos")]
fn native_option_as_alt(
    setting: yinz_types::input::native_terminal::OptionAsAlt,
) -> winit::platform::macos::OptionAsAlt {
    use winit::platform::macos::OptionAsAlt as Native;
    use yinz_types::input::native_terminal::OptionAsAlt;
    match setting {
        OptionAsAlt::None => Native::None,
        OptionAsAlt::Left => Native::OnlyLeft,
        OptionAsAlt::Right => Native::OnlyRight,
        OptionAsAlt::Both => Native::Both,
    }
}

/// The reader's channel closed: the attachment's connection ended without an Exit. A window
/// that can recover its forward reconnects; everywhere else this stays a fatal error.
#[derive(Debug)]
struct Lost;

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the native session connection closed unexpectedly")
    }
}

impl std::error::Error for Lost {}

// Consume one message per wake, keeping recoverable diagnostics out of the
// window's fatal-error path while preserving connection and explicit exit errors.
fn receive_message(messages: Option<&ReaderMessages>) -> Result<Option<ServerToClientMsg>> {
    let message = match messages.map(ReaderMessages::try_recv) {
        Some(Ok(result)) => result?,
        Some(Err(mpsc::TryRecvError::Disconnected)) => return Err(Lost.into()),
        _ => return Ok(None),
    };
    if let ServerToClientMsg::LogError { lines } = message {
        for line in lines {
            log::error!("{line}");
        }
        return Ok(None);
    }
    Ok(Some(message))
}

impl App {
    fn new(
        paths: Arc<yinz_runtime::RuntimePaths>,
        args: TerminalArgs,
        opts: CliArgs,
        (config, options): (Config, Options),
        wake_reader: ReaderWake,
        clipboard: impl FnOnce() -> Clipboard,
    ) -> Result<Self> {
        let recorder = Recorder::new(args.record.as_deref());
        let active_fonts = effective_font_options(&config.terminal, 1.0, 1.0);
        let fonts = active_fonts
            .stack(1.0)
            .context("load native terminal fonts")?;
        fonts.report_missing(active_fonts.system_fonts);
        let now = Instant::now();
        let paints = paints_for(&config, &options);
        let middle_click_target = middle_click_target(&options);
        let opening_size = graphical_opening_size(&args);
        let startup_mode = startup_mode(&args, &config.terminal);
        let splash = if args.duration_secs.is_none() {
            splash::Splash::configured(&config, &options)
        } else {
            None
        };
        let mut retained = RetainedScene::new();
        retained.set_contrast(config.terminal.minimum_contrast_ratio());
        Ok(Self {
            config_registered: false,
            last_reload: None,
            requests: Default::default(),
            inventory_source: session_requests::Source::new(
                yinz_types::session_destination::Destination::Local,
            ),
            awaiting_live_presentation: splash.is_some(),
            splash,
            screensaver: ScreensaverSettings::configured(&config, &options)
                .map(splash::Screensaver::new),
            saver_display: SaverDisplay::Hidden,
            inventory_env: Arc::new(config.env),
            updates: None,
            reopen: None,
            normal_bounds: None,
            configure_pending: false,
            capture_pending: None,
            renamed_from: None,
            restart: None,
            native_record: None,
            exec: restart::exec,
            #[cfg(feature = "attachment-test-support")]
            restart_failures: Vec::new(),
            successor: None,
            capture_workers: Default::default(),
            surfaces: None,
            wake_reader,
            state: TerminalState::new(opening_size.rows, opening_size.cols),
            paths,
            args,
            opts,
            settings: config.terminal,
            paints,
            cache: GlyphCache::new(fonts),
            active_fonts,
            font_reload: None,
            handshake: Default::default(),
            server_identity: String::new(),
            endpoint: Default::default(),
            connection_geometry: ConnectionGeometry::new(opening_size, now),
            last_measured_geometry: None,
            retained,
            sender: None,
            messages: None,
            connection_id: 0,
            next_connection_id: 1,
            parked: Vec::new(),
            pending_switch: None,
            switch_notice: None,
            bookmark_checks: Default::default(),
            bookmark_renames: Default::default(),
            dropped_switch: None,
            canceled_switch_escape: false,
            overlay_consumed_keys: HashSet::new(),
            pane_keys: HashSet::new(),
            empty_preedit: false,
            discard_ime: false,
            recorder,
            clipboard: Arc::new(Mutex::new(clipboard())),
            middle_click_target,
            paste_worker: Default::default(),
            #[cfg(target_os = "linux")]
            display_env: None,
            modifiers: ModifiersState::empty(),
            alt_keys: keyboard::AltKeys::default(),
            composition: Composition::new(),
            prediction: RefCell::new(None),
            focus_preview: RefCell::default(),
            tabs: Default::default(),
            preview_visible: false,
            drawn_prediction: None,
            pointer: (0.0, 0.0),
            scroll: ScrollAccumulator::default(),
            momentum: Momentum::default(),
            buttons: (false, false, false),
            local_left_press: false,
            buttons_pressed_before_repaint: HashSet::new(),
            last_mouse: None,
            selection: LocalSelection::default(),
            scaled: compact_panes::ScaledPanes::default(),
            mouse_mode: true,
            pixel_motion: WantedMotion::PerCell,
            focused: true,
            pacer: Pacer::new(None),
            refresh_millihertz: None,
            #[cfg(target_os = "macos")]
            pacing_monitor: None,
            cursor_trail: CursorTrail::default(),
            trail_mesh: TrailMesh::default(),
            scroll_animations: ScrollAnimations::default(),
            swipe: None,
            scroll_layer: ScrollLayer::default(),
            blink: BlinkPhase::On,
            next_blink: None,
            drawn_recovery: None,
            drawn_contact: None,
            scale: 1.0,
            detected_notch: notch::DetectedNotch::detect(),
            #[cfg(target_os = "linux")]
            output_scales: Default::default(),
            #[cfg(target_os = "linux")]
            x11_fullscreen: Default::default(),
            published_band: None,
            zoom: 1.0,
            startup_mode,
            opening: None,
            recorded_window: None,
            started: now,
            error: None,
            show_errors: false,
            startup_error: None,
            indexed_startup: None,
            opening_writes: Default::default(),
            error_title: STARTUP_FAILED_TITLE.to_owned(),
            error_screen: ErrorScreen::Startup,
            transparency_available: true,
            config_transparency: None,
            window_visibility: Default::default(),
            x11: false,
            compositing: None,
            warned_opaque: false,
            blur: BlurState::default(),
            background: Default::default(),
            #[cfg(target_os = "linux")]
            pane_apps: Default::default(),
            #[cfg(target_os = "linux")]
            app_pointer: Default::default(),
            #[cfg(target_os = "linux")]
            detached_apps: Default::default(),
            #[cfg(target_os = "linux")]
            app_keys: Default::default(),
            picker: None,
            hooks: None,
            picker_worker: None,
            connecting: None,
            attachment: None,
            prepared: None,
            cancelled: None,
            recovery: None,
            suspend: recovery::SuspendDetector::default(),
            teardowns: Default::default(),
            host_saves: HashMap::new(),
            #[cfg(test)]
            recovery_observer: None,
            remote_updates: None,
            adopted_notice: None,
            restart_recovery: None,
            lost: RefCell::new(None),
            write_timeout: None,
            exit_requested: false,
        })
    }

    /// Connect the window to its session. When the window shows startup errors, a failure enters
    /// the error state instead of returning, and nothing connects after an earlier startup error.
    fn start_session(
        &mut self,
        forwarded: Option<Result<session::Connection>>,
        host: Host,
    ) -> Result<()> {
        if self.startup_error.is_some() {
            return Ok(());
        }
        match forwarded
            .transpose()
            .and_then(|connection| self.open_connection(connection, host))
        {
            Err(error) if self.show_errors => {
                self.enter_startup_error(error);
                Ok(())
            },
            result => result,
        }
    }

    /// Prepare the remote forward on a worker, then open the attachment through it at the
    /// window's measured grid. The window stays responsive, showing that it is connecting.
    /// With `reattach`, a forward lost after the first frame is replaced instead of ending the
    /// window, and writes are bounded so a stalled tunnel counts as a loss.
    fn start_remote(
        &mut self,
        host: String,
        prepare: crate::remote::Prepare,
        attachment: Arc<crate::remote::Attachment>,
        limit: Option<Instant>,
        reattach: Option<crate::remote::Reattach>,
    ) -> Result<std::thread::JoinHandle<()>> {
        let reattach = reattach.filter(|_| self.args.duration_secs.is_none());
        let limits = session::Limits {
            write_timeout: reattach
                .is_some()
                .then_some(yinz_client::remote_recovery::WRITE_TIMEOUT),
            staged_until: None,
        };
        self.recovery = reattach.map(|reattach| Recovery::new(host.clone(), reattach));
        let participation = self.remote_participation();
        let (tx, results) = mpsc::sync_channel(1);
        let grid = Arc::new(Mutex::new(self.connection_geometry.seed));
        let worker = {
            let grid = grid.clone();
            let attachment = attachment.clone();
            let args = self.args.clone();
            let wake = self.wake_reader.clone();
            std::thread::Builder::new()
                .name("native-remote-connect".into())
                .spawn(move || {
                    let prepared = prepare(&attachment.cancelled, limit).map(|prepared| {
                        let size = *grid.lock().unwrap_or_else(|error| error.into_inner());
                        let connection = prepared.connect().and_then(|stream| {
                            session::forwarded(
                                stream,
                                Some(prepared.host().to_owned()),
                                Some(prepared.over_quic()),
                                prepared.session().as_str().to_owned(),
                                &args,
                                &Default::default(),
                                size,
                                limits,
                                participation,
                            )
                        });
                        (prepared, connection)
                    });
                    // A window that already ended drops the result here, releasing its forward.
                    if tx.send(prepared).is_ok() {
                        wake(REMOTE_WAKE);
                    }
                })
                .context("start native remote connection")?
        };
        self.connecting = Some(Connecting {
            notice: format!(
                "Connecting to {host}\u{2026} Press Esc or close this window to cancel."
            ),
            host,
            results,
            grid,
        });
        self.attachment = Some(attachment);
        self.pacer.schedule();
        Ok(worker)
    }

    /// While connecting, Esc cancels and other keys reach no session.
    fn connecting_key(&mut self, key: &Key, exit: impl FnOnce()) {
        if *key == Key::Named(NamedKey::Escape) {
            self.cancel_connecting(exit);
        }
    }

    /// Close or Esc while connecting stops the preparation and ends the run.
    fn cancel_connecting(&mut self, exit: impl FnOnce()) {
        let status = yinz_client::INTERRUPTED_EXIT_STATUS;
        match &self.attachment {
            Some(attachment) => {
                attachment.cancel(status);
                self.cancelled = attachment.cancelled_status().or(Some(status));
            },
            None => self.cancelled = Some(status),
        }
        self.connecting = None;
        exit();
    }

    /// A remote run's worker finished, or a signal cancelled the run.
    fn remote_wake(&mut self, exit: impl FnOnce()) {
        if let Some(status) = self
            .attachment
            .as_ref()
            .and_then(|attachment| attachment.cancelled_status())
        {
            self.cancelled = Some(status);
            exit();
            return;
        }
        if self.picker.is_some() {
            if let Err(error) = self.update_picker() {
                self.fail_with(error, exit);
            } else if self.exit_requested {
                exit();
            }
            return;
        }
        let (Some(connecting), Some(attachment)) = (&self.connecting, self.attachment.clone())
        else {
            return;
        };
        let result = match connecting.results.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow!("the remote connection worker stopped"))
            },
        };
        self.install_remote(result, &attachment, exit);
    }

    /// Install a prepared attachment, or show why there is none.
    fn install_remote(
        &mut self,
        result: Prepared,
        attachment: &crate::remote::Attachment,
        exit: impl FnOnce(),
    ) {
        self.connecting = None;
        // A failed open releases the forward it was given.
        let (prepared, connection) =
            match result.and_then(|(prepared, connection)| Ok((prepared, connection?))) {
                Ok(installed) => installed,
                Err(error) => {
                    self.restore_title();
                    self.fail_with(error, exit);
                    return;
                },
            };
        // A signal that arrived after preparation finished wins over the attachment.
        if !attachment.attach() {
            drop(connection);
            drop(prepared);
            self.cancelled = attachment.cancelled_status();
            exit();
            return;
        }
        self.prepared = Some(prepared);
        // A remote CLI window's own forward takes part in updates (#260); an embedder's never.
        let host = if self.remote_participation().participant() {
            Host::YinzCli
        } else {
            Host::Embedding
        };
        let opened = self
            .open_connection(Some(connection), host)
            .and_then(|()| self.publish_palette());
        // The session's first repaint is due from now, not from when the window opened.
        self.connection_geometry.first_frame_deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
        self.restore_title();
        if let Err(error) = opened {
            self.fail_with(error, exit);
        }
    }

    /// After the loop: stop a preparation still running, wait for it, and drop a late result
    /// with its forward, then release the rest of the run.
    fn finish_remote(
        &mut self,
        attachment: &crate::remote::Attachment,
        worker: Option<std::thread::JoinHandle<()>>,
    ) {
        attachment
            .cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        self.connecting = None;
        self.release_run();
    }

    /// Release what the run still holds, in order: a reopen before its promotion, an unlaunched
    /// restart's record, the attachments with their forwards, and the connections still being
    /// torn down. Waiting for the host save comes last. Every step takes what it releases, so a
    /// second call does nothing. winit's `exiting` and the end of every entry call this.
    ///
    /// A signal interrupts both writers. The longest remaining operation is a 250 ms restart
    /// reply (otherwise a 150 ms hidden reply, 100 ms check/detach or 10 ms poll). All remaining
    /// detaches share 100 ms. Departures hurry within 10 ms and the 1.5 s tunnel closes overlap,
    /// leaving about 140 ms of SIGNAL_GRACE for scheduling, reaping and unlinking.
    ///
    /// A staged recovery attempt is not part of that. It has no [`recovery::StagedRemote`], so
    /// [`Self::release_attachment`] drops its [`recovery::RemoteOpening`] on this thread, before the
    /// attached session's forward: that closes its tunnel, up to 1.5 s, and joins its worker. After
    /// a failed update such an attempt can be staged beside an attached source, whose tunnel then
    /// closes after it. The two together can exceed the grace.
    ///
    /// An unlaunched restart's record is removed after them. Its files are unlinked before its
    /// directory is synced, which a busy disk can hold up past the grace.
    ///
    /// All host saves together get up to [`REMEMBER_HOST_LIMIT`] (1 s). Each began at its first frame, so
    /// only another process holding the list's lock or a slow disk uses that up. A run that overruns
    /// the grace with no attempt staged has released every forward, socket and worker by then and
    /// loses only the save, and perhaps the removal of that empty directory. With one staged, it may
    /// still hold some of them, and the `atexit` hook of [`yinz_client::remote_sessions`] ends the
    /// forwards that are registered.
    fn release_run(&mut self) {
        self.teardowns.end_run();
        self.release_attachment();
        self.teardowns.join();
        self.cancel_reopen();
        self.discard_native_record();
        self.finish_remembering_host();
        #[cfg(target_os = "linux")]
        self.finish_app_check();
    }

    /// Save the SSH host of the session on screen, for the lists that offer remembered hosts.
    /// Called for every presented session frame; one window saves each host once. The write takes
    /// a file lock and syncs, so it runs on its own thread.
    fn remember_host(&mut self) {
        if !self.connection_geometry.received_frame
            || self.sender.is_none()
            || self.args.duration_secs.is_some()
        {
            return;
        }
        let session::Endpoint::Forwarded(Some(host)) = &self.endpoint else {
            return;
        };
        if self.host_saves.contains_key(host) {
            return;
        }
        let yinz_types::session_destination::Destination::Remote(host) = self.endpoint.machine()
        else {
            return;
        };
        let (done, remembering) = mpsc::channel();
        // Set even if the thread does not start, so a failure is not retried on every redraw.
        self.host_saves.insert(host.clone(), remembering);
        let cache = self.paths.cache_dir().to_owned();
        std::thread::Builder::new()
            .name("native-remember-host".into())
            .spawn(move || {
                save_host(&cache, &host);
                drop(done);
            })
            .context("save the SSH host off the window thread")
            .map(drop)
            .non_fatal();
    }

    /// Let a window that closes right after its first frame still save its host: the process
    /// exits without waiting for threads. Bounded, because another process can hold the lock.
    fn finish_remembering_host(&mut self) {
        let deadline = Instant::now() + REMEMBER_HOST_LIMIT;
        for (_, save) in self.host_saves.drain() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if save.recv_timeout(remaining) == Err(mpsc::RecvTimeoutError::Timeout) {
                log::warn!(
                    "closing before the SSH host was saved: its list is still locked or slow"
                );
                break;
            }
        }
    }

    /// Detach, then release the forward: the session hears the detach before it goes away.
    fn release_attachment(&mut self) {
        self.tabs = Default::default();
        self.bookmark_checks.invalidate_remote();
        self.requests.detach();
        let end = Instant::now() + restart::DETACH_WRITE_LIMIT;
        let active = usize::from(self.sender.is_some());
        self.evict_bookmarks(
            |_| true,
            end,
            active + usize::from(self.pending_switch.is_some()),
        );
        if let Some(mut pending) = self.pending_switch.take() {
            if let Some(sender) = pending.sender.take() {
                sender.dispose(end, active);
            }
            if pending.attempt.is_some() && self.prepared.is_none() && self.sender.is_none() {
                // A lone recovery attempt owns the window's last forward. Close joins it here.
                self.retire_updates(pending.id);
                drop(pending);
            } else {
                self.tear_down_switch(pending);
            }
        }
        self.retire_updates(self.connection_id);
        self.messages.take();
        if let Some(sender) = self.sender.take() {
            sender.dispose(end, 0);
        }
        // The staged helpers are already closing in parallel. Callers expect this one reaped.
        self.prepared.take();
    }

    fn switch_cancelled(&self) -> bool {
        self.recovery_cancelled_status().is_some() || self.requests.shutdown.sealed()
    }

    fn stop_if_cancelled(&mut self) -> bool {
        if !self.switch_cancelled() {
            return false;
        }
        self.cancelled = self.recovery_cancelled_status();
        self.exit_requested = true;
        self.teardowns.end_run();
        self.release_attachment();
        self.teardowns.join();
        true
    }

    fn restore_title(&mut self) {
        if let Some(surfaces) = &self.surfaces {
            surfaces.window.set_title(if self.startup_error.is_some() {
                &self.error_title
            } else {
                "Yinz"
            });
            surfaces.window.request_redraw();
        }
        self.pacer.schedule();
    }

    /// Show `error` until the window is closed, dropping any connection.
    fn enter_startup_error(&mut self, error: anyhow::Error) {
        log::error!("yinz terminal startup failed: {error:#}");
        self.startup_error = Some(startup_error_text(&error, self.paths.log_file()));
        self.error_title = STARTUP_FAILED_TITLE.to_owned();
        self.error_screen = ErrorScreen::Startup;
        self.error = Some(error);
        self.release_error_window_state();
        self.show_error_window();
    }

    /// Show that the remote connection to `host` was lost after attach, with `relaunch` to
    /// reopen the session, until the window is closed. Like a startup error, it releases the
    /// attachment and its forward, and the run still fails with `error`.
    fn enter_connection_lost(&mut self, error: anyhow::Error, host: &str, relaunch: &str) {
        log::error!("yinz terminal lost its connection to {host}: {error:#}");
        self.startup_error = Some(connection_lost_text(
            host,
            self.session_label(),
            relaunch,
            &error,
            self.paths.log_file(),
        ));
        self.error_title = format!("Yinz: lost connection to {host}");
        self.error_screen = ErrorScreen::ConnectionLost;
        self.error = Some(error);
        self.release_error_window_state();
        self.show_error_window();
    }

    /// Drop what an error window no longer uses: the connection, its forward and its notices.
    fn release_error_window_state(&mut self) {
        self.release_attachment();
        self.capture_pending = None;
        self.updates = None;
        self.connecting = None;
        self.picker = None;
        self.switch_notice = None;
        self.opening = None;
    }

    fn show_error_window(&mut self) {
        if let Some(surfaces) = &self.surfaces {
            surfaces.window.set_title(&self.error_title);
            surfaces.window.request_redraw();
        }
        self.pacer.schedule();
    }

    fn open_connection(
        &mut self,
        connection: Option<session::Connection>,
        host: Host,
    ) -> Result<()> {
        let connection = match connection {
            Some(connection) => connection,
            None => session::connect_to(
                &self.paths,
                &self.args,
                &self.opts,
                self.connection_geometry.seed,
                None,
                None,
                self.local_participation(host),
            )?,
        };
        self.opening_writes = session::OpeningWrites::named(connection.named_startup);
        self.endpoint = connection.endpoint;
        self.write_timeout = connection.write_timeout;
        // A remote window serves updates through its own client installation, like a local
        // one: `--remote` refuses `--data-dir`, so it is this host's data directory (#260).
        let participates = match (host, &self.endpoint) {
            (Host::YinzCli, session::Endpoint::Local) => true,
            (Host::YinzCli, session::Endpoint::Forwarded(Some(_))) => {
                self.remote_participation().participant()
            },
            _ => false,
        };
        self.updates = participates.then(|| {
            let data_dir = self
                .opts
                .data_dir
                .as_deref()
                .unwrap_or(self.paths.data_dir());
            Updates::new(Some(data_dir.to_owned()))
        });
        self.handshake = self.opening_handshake(&self.endpoint);
        let (tx, rx) = reader_queue();
        let sender = AttachedSender::new(connection.sender);
        self.requests.shutdown.install(&sender.0)?;
        let wake_reader = self.wake_reader.clone();
        let id = self.connection_id;
        let recoverable = self.recovery.is_some();
        std::thread::Builder::new()
            .name("native-session-reader".into())
            .spawn(move || {
                read_session(connection.receiver, tx, || wake_reader(id), recoverable);
            })
            .context("spawn native session reader")
            .map_err(|error| {
                if connection.indexed {
                    session::indexed_attachment_error(&connection.name, error)
                } else {
                    error
                }
            })?;
        self.inventory_source = session_requests::Source::new(self.endpoint.machine());
        self.sender = Some(sender);
        self.indexed_startup = connection.indexed.then(|| connection.name.clone());
        self.renamed_from = None;
        self.args.session_name = Some(connection.name);
        self.messages = Some(rx);
        Ok(())
    }
    /// Write to the active attachment. Without one, as while recovering, the message is
    /// dropped; it is never queued or resent. A failed write on a recoverable attachment is a
    /// loss, not an error, and nothing more is written until the loop acts on it.
    fn send(&self, message: ClientToServerMsg) -> Result<()> {
        self.write_message(message, false).map(|_| ())
    }

    fn write_message(&self, message: ClientToServerMsg, tab_navigation: bool) -> Result<bool> {
        if self.lost.borrow().is_some() || self.opening_writes.pending() {
            return Ok(false);
        }
        let deadline = if self.opening_writes.is_named() {
            Some(session::write_deadline(
                self.connection_geometry.first_frame_deadline,
                self.write_timeout,
            ))
        } else {
            self.write_timeout.map(|bound| Instant::now() + bound)
        };
        let Some(sender) = &self.sender else {
            return Ok(false);
        };
        let counted = message.is_counted_input();
        let focus = self.focus_input(&message);
        let written = self.input_to_predict(&message);
        if let Err(error) = session::send(&sender.0, message, deadline) {
            if self.connection_geometry.received_frame {
                return self.write_failed(error).map(|_| false);
            }
            return self
                .opening_writes
                .retain(error, self.session_label())
                .or_else(|error| self.write_failed(error))
                .map(|_| false);
        }
        // Dropped, held and failed messages are not counted, by the server or here.
        if counted {
            let sent = &self.connection_geometry.sent;
            sent.set(sent.get() + 1);
        }
        let navigation = focus.is_some_and(|input| self.focus_written(input));
        self.input_written(written, navigation || tab_navigation);
        Ok(true)
    }
    fn action(&mut self, action: Action) -> Result<()> {
        self.send_input(ClientToServerMsg::Action {
            action,
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        })
    }
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let metrics = self.cache.metrics();
        let startup = self.startup_mode;
        let remembered = remembered_size(startup, &window_state_path(&self.paths));
        let target = StartupSize::resolve(&self.args, &self.settings, remembered);
        #[cfg(target_os = "linux")]
        let backend = if winit::platform::x11::ActiveEventLoopExtX11::is_x11(event_loop) {
            WindowBackend::X11
        } else {
            WindowBackend::Wayland
        };
        #[cfg(not(target_os = "linux"))]
        let backend = WindowBackend::Mac;
        // winit binds the compositor's blur protocol only at startup, so its
        // capability is checked once per window.
        #[cfg(target_os = "linux")]
        let wayland_interfaces = (backend == WindowBackend::Wayland).then(|| {
            use winit::raw_window_handle::HasDisplayHandle;
            let display = event_loop
                .display_handle()
                .context("get the Wayland display handle")?;
            blur::probe_wayland_interfaces(display)
        });
        #[cfg(not(target_os = "linux"))]
        let wayland_interfaces: Option<Result<Vec<String>>> = None;
        self.blur.support = blur::blur_support(backend, wayland_interfaces);
        self.bind_clipboard(event_loop);
        let physical_hint = backend == WindowBackend::X11 || target.has_pixel_axis();
        let hint_limit = if physical_hint {
            STARTUP_AXIS_LIMIT
        } else {
            4096
        };
        let hint = target.extent(
            metrics,
            self.padding_layout(),
            PhysicalSize::new(hint_limit, hint_limit),
        );
        let title = if self.startup_error.is_some() {
            self.error_title.clone()
        } else if let Some(connecting) = &self.connecting {
            connecting.title()
        } else {
            "Yinz".to_owned()
        };
        let mut attrs = WindowAttributes::default()
            .with_title(title)
            .with_transparent(true);
        let hint = if physical_hint {
            WindowSize::Physical(hint)
        } else {
            WindowSize::Logical(LogicalSize::new(
                f64::from(hint.width),
                f64::from(hint.height),
            ))
        };
        if let Some(reopen) = &mut self.reopen {
            let (reopened, placed, frame) =
                reopen_attributes(attrs, &reopen.window, event_loop, backend);
            log::info!("reopening native window at {placed:?}");
            attrs = reopened;
            reopen.frame = frame;
        } else {
            attrs = attrs.with_inner_size(hint);
            if startup == StartupMode::Maximized {
                attrs = attrs.with_maximized(true);
            }
            if startup == StartupMode::Fullscreen {
                attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }
        #[cfg(target_os = "linux")]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs = attrs.with_name("yinz", "Yinz");
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs = attrs.with_option_as_alt(native_option_as_alt(
                self.settings.macos_option_as_alt.unwrap_or_default(),
            ));
        }
        let (window, config) = DisplayBuilder::new()
            .with_window_attributes(Some(attrs))
            .build(
                event_loop,
                ConfigTemplateBuilder::new()
                    .with_alpha_size(8)
                    .with_transparency(requires_transparent_configs(Platform::current())),
                |configs| {
                    let configs: Vec<_> = configs.collect();
                    let best = best_config(
                        configs
                            .iter()
                            .map(|config| (config.supports_transparency(), config.num_samples())),
                    )
                    .expect("display returned no OpenGL configurations");
                    configs
                        .into_iter()
                        .nth(best)
                        .expect("the chosen config is one of those offered")
                },
            )
            .map_err(|error| anyhow!("create native terminal window: {error}"))?;
        self.config_transparency = config.supports_transparency();
        self.x11 = backend == WindowBackend::X11;
        // A window can open minimized, and then never has the focus to lose.
        self.window_visibility
            .focused(false, self.x11, Instant::now());
        self.refresh_transparency_available(x11_compositing_manager);
        self.warn_if_opaque();
        let window = window.context("windowing system did not create a native window")?;
        set_see_through(&window, self.see_through());
        window.set_ime_allowed(self.startup_allows_input());
        self.update_fonts(self.zoom, window.scale_factor());
        let extent = window.inner_size();
        if client_sized(startup) && self.startup_error.is_none() && self.reopen.is_none() {
            let mut correction = StartupCorrection {
                target,
                hint,
                wayland_ceiling: None,
            };
            if backend == WindowBackend::Wayland {
                correction.observe_wayland_grant(extent, window.scale_factor());
            }
            self.opening = Some(OpeningGeometry::new(backend, correction, Instant::now()));
            self.last_measured_geometry = self.measure_geometry(extent)?;
        }
        let handle = window.window_handle().context("get native window handle")?;
        let display = config.display();
        let context =
            crate::render::graphics::create_context(&display, &config, handle, Platform::current())
                .context("create GPU context")?;
        let width =
            NonZeroU32::new(extent.width).context("zero native window width at creation")?;
        let height =
            NonZeroU32::new(extent.height).context("zero native window height at creation")?;
        let attrs =
            SurfaceAttributesBuilder::<WindowSurface>::new().build(handle.as_raw(), width, height);
        #[expect(
            unsafe_code,
            reason = "glutin leaves the validity of a window handle to its caller"
        )]
        // SAFETY: the handle borrows the window. `Surfaces` takes both and drops the surface
        // first.
        let surface = unsafe { display.create_window_surface(&config, &attrs) }
            .context("create GPU surface")?;
        let context = context
            .make_current(&surface)
            .context("activate GPU context")?;
        surface
            .set_swap_interval(&context, SwapInterval::DontWait)
            .context("set GPU swap interval")
            .non_fatal();
        #[expect(unsafe_code, reason = "glow cannot check the functions it is given")]
        // SAFETY: this display created the context that is now current, so these are the
        // addresses of its functions.
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|symbol| display.get_proc_address(symbol))
        };
        #[expect(unsafe_code, reason = "no type shows that a context is current")]
        // SAFETY: nothing has used the new context yet, and only the renderer draws with it.
        // The app makes no other context current on this thread. `Surfaces` drops the renderer
        // before the context.
        let gl = unsafe { Gl::new(gl) };
        let renderer = Renderer::new(gl).context("initialize GPU renderer")?;
        self.configure_pending = true;
        self.surfaces = Some(Surfaces {
            renderer,
            context,
            surface,
            window,
        });
        self.follow_monitor_refresh();
        self.refit_reopened_frame();
        // Before the first present, which commits Wayland's blur object.
        self.sync_blur();
        Ok(())
    }

    /// Bind the clipboard to this window's desktop context, once per window.
    fn bind_clipboard(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "linux")]
        {
            let binding = match &self.display_env {
                Some(env) => crate::input::clipboard_context::bind_window(event_loop, env),
                None => crate::input::clipboard_context::Binding::Refused(
                    "no display environment was captured before the event loop".into(),
                ),
            };
            if let Ok(mut clipboard) = self.clipboard.lock() {
                clipboard.bind(binding);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = event_loop;
    }

    fn publish_initial_attachment_state(&mut self, exit: impl FnOnce()) {
        if let Err(error) = self
            .refresh_geometry()
            .and_then(|()| self.publish_palette())
        {
            if self.indexed_startup.is_some() {
                self.fail_with(error, exit);
            } else {
                self.open_failed(error, exit);
            }
        }
    }

    fn publish_palette(&self) -> Result<()> {
        for message in crate::emulation::palette::seed_messages(&self.paints) {
            self.send(message)?;
        }
        Ok(())
    }
    fn change_scale(&mut self, zoom: f32, scale: f64) -> Result<()> {
        self.update_fonts(zoom, scale);
        self.refresh_geometry()
    }
    fn update_fonts(&mut self, zoom: f32, scale: f64) {
        self.tabs = Default::default();
        let requested = effective_font_options(&self.settings, zoom, scale);
        let replacement = match prepare_fonts(&self.active_fonts, &requested) {
            Ok(replacement) => replacement,
            Err(error) => {
                log::error!("retaining working native fonts: {error:#}");
                return;
            },
        };
        let previous_metrics = self.cache.metrics();
        let fonts_replaced = !matches!(replacement, FontUpdate::Unchanged);
        if fonts_replaced {
            self.invalidate_artwork();
        }
        apply_fonts(
            &mut self.active_fonts,
            &mut self.cache,
            &mut self.retained,
            requested,
            replacement,
        );
        if fonts_replaced || self.zoom != zoom || self.scale != scale {
            self.momentum.stop();
            self.forget_pane_glyphs();
        }
        if self.cache.metrics() != previous_metrics {
            self.cursor_trail.reset();
            if self.connection_geometry.received_frame {
                self.observe_cursor_trail(Instant::now(), self.shown_preedit().as_ref());
            }
        }
        self.zoom = zoom;
        self.scale = scale;
    }
    fn settle_opening(&mut self, now: Instant) -> Result<()> {
        let (Some(opening), Some(surfaces)) = (&self.opening, &self.surfaces) else {
            return Ok(());
        };
        let window = &surfaces.window;
        let size = window.inner_size();
        let scale = window.scale_factor();
        let monitor = window.current_monitor();
        if size.width == 0 || size.height == 0 {
            // A hidden/minimized window can lack a usable new extent. The last
            // validated sample is sufficient for the bounded opening fallback.
            if now >= opening.deadline() && self.last_measured_geometry.is_some() {
                self.opening = None;
            }
            return Ok(());
        }
        // Read the actual window after the event batch, including X11's monitor
        // update and any backend-generated resize. Event payloads can be stale.
        let scale_changed = self.scale != scale;
        if scale_changed {
            self.update_fonts(self.zoom, scale);
        }
        let padding = self.padding_layout();
        let metrics = self.cache.metrics();
        self.measure_geometry(size)?;
        let Some(opening) = &mut self.opening else {
            return Ok(());
        };
        let Some(surfaces) = &self.surfaces else {
            return Ok(());
        };
        let window = &surfaces.window;
        let placement_ready = opening.placement_ready(now, monitor.is_some());
        if let OpeningPhase::Placement { correction, .. } = &mut opening.phase {
            if opening.backend == WindowBackend::Wayland {
                correction.observe_wayland_grant(size, scale);
            }
            if !placement_ready {
                return Ok(());
            }
            let monitor = monitor
                .map(|monitor| monitor.size())
                .unwrap_or(PhysicalSize::new(STARTUP_AXIS_LIMIT, STARTUP_AXIS_LIMIT));
            if let Some((request, expected)) =
                correction.request(size, monitor, scale, padding, metrics)
            {
                opening.phase = OpeningPhase::Grant {
                    expected,
                    deadline: now + OPENING_GRANT_LIMIT,
                };
                let _ = window.request_inner_size(request);
                // Some backends grant synchronously. Use the observed extent
                // even when they do not send a separate resize callback.
                let granted = window.inner_size();
                // Even a synchronous size can be followed by another backend
                // configure. Keep the guard through the next event-loop batch.
                return self.resize_to(granted);
            }
        } else if !opening.grant_settled(now, size) {
            return Ok(());
        }
        self.resize_to(size)?;
        self.opening = None;
        Ok(())
    }

    fn record_window_observation(&mut self) {
        if self.args.record.is_none()
            || self.opening.is_some()
            || !self.connection_geometry.received_frame
        {
            return;
        }
        let Some(surfaces) = &self.surfaces else {
            return;
        };
        let window = &surfaces.window;
        let extent = window.inner_size();
        let metrics = self.cache.metrics();
        let padding = self.padding_layout();
        let Some(geometry) = Geometry::calculate(extent.width, extent.height, padding, metrics)
        else {
            return;
        };
        let origin = self.content_origin((extent.width, extent.height));
        let Ok(handle) = window.window_handle() else {
            return;
        };
        use winit::raw_window_handle::RawWindowHandle;
        let (backend, x11_id) = match handle.as_raw() {
            RawWindowHandle::Wayland(_) => ("wayland", None),
            RawWindowHandle::Xlib(handle) => ("x11", Some(format!("{:#x}", handle.window))),
            RawWindowHandle::Xcb(handle) => ("x11", Some(format!("{:#x}", handle.window.get()))),
            RawWindowHandle::AppKit(_) => ("macos", None),
            _ => return,
        };
        let monitor = window.current_monitor();
        let observation = serde_json::json!({
            "backend": backend,
            "x11_id": x11_id,
            "output": monitor.is_some(),
            "wayland_refresh_millihertz": monitor.filter(|_| backend == "wayland")
                .and_then(|monitor| monitor.refresh_rate_millihertz()),
            "pacer_interval_ns": self.pacer.interval().as_nanos(),
            "scale": window.scale_factor(),
            "width": extent.width,
            "height": extent.height,
            "cell_width": metrics.width,
            "cell_height": metrics.height,
            "padding_left": padding.margins.left,
            "padding_top": padding.margins.top,
            "padding_right": padding.margins.right,
            "padding_bottom": padding.margins.bottom,
            "padding_balance": padding.balance,
            "origin_x": origin.0,
            "origin_y": origin.1,
            "cols": geometry.grid.cols,
            "rows": geometry.grid.rows,
            // Winit's Wayland getters read the compositor's last configure.
            // The fixture queries the applied EWMH properties separately on X11.
            "maximized": backend == "wayland" && window.is_maximized(),
            "fullscreen": backend == "wayland" && window.fullscreen().is_some(),
        });
        if self.recorded_window.as_ref() != Some(&observation) {
            log::info!("native window observation {observation}");
            self.recorded_window = Some(observation);
        }
    }

    fn resize(&mut self) -> Result<()> {
        if let Some(surfaces) = &self.surfaces {
            self.resize_to(surfaces.window.inner_size())?;
        }
        Ok(())
    }

    /// Whether a local opening for `host` takes part in in-place update: the CLI window's own
    /// interactive opening, as [`Self::opening_handshake`] decides once it is attached.
    fn local_participation(&self, host: Host) -> session::Participation {
        if matches!(host, Host::YinzCli) && session::interactive(&self.args) {
            session::Participation::Participant
        } else {
            session::Participation::Declined
        }
    }

    /// Whether a remote window's openings take part in in-place update (#260): only the
    /// `yinz terminal --remote` window, which owns its forward and can replace it, while it is
    /// interactive. Recording, duration-limited and headless runs decline, as do embedders,
    /// which never pass [`crate::remote::RemoteUpdates`].
    fn remote_participation(&self) -> session::Participation {
        if self.remote_updates.is_some()
            && self.recovery.is_some()
            && session::interactive(&self.args)
        {
            session::Participation::Participant
        } else {
            session::Participation::Declined
        }
    }

    /// How an attachment to `destination` opens. That endpoint is not always this window's:
    /// a switch opens a local session, and a recovery a forwarded one.
    fn opening_handshake(&self, destination: &session::Endpoint) -> session::Handshake {
        let input_acks = self.settings.predictive_echo_enabled()
            && matches!(destination, session::Endpoint::Forwarded(_));
        if self.updates.is_some()
            && self.args.record.is_none()
            && self.args.duration_secs.is_none()
            && matches!(
                self.endpoint,
                session::Endpoint::Local | session::Endpoint::Forwarded(Some(_))
            )
        {
            session::Handshake::CaptureOpening { input_acks }
        } else if self.args.record.is_none() && self.args.duration_secs.is_none() {
            session::Handshake::GraphicalOpening { input_acks }
        } else {
            session::Handshake::GridlessOpening
        }
    }
    fn sample_normal_bounds(&mut self) {
        if self.opening.is_some() || !std::mem::take(&mut self.configure_pending) {
            return;
        }
        let Some(surfaces) = &self.surfaces else {
            return;
        };
        let window = &surfaces.window;
        #[cfg(target_os = "linux")]
        let wayland = !self.x11;
        #[cfg(not(target_os = "linux"))]
        let wayland = false;
        let windowed = !window.is_maximized() && window.fullscreen().is_none();
        if windowed {
            resume::sample_normal(
                &mut self.normal_bounds,
                resume::Bounds::observe(window, wayland),
                windowed,
                window.is_minimized(),
                window.has_focus(),
            );
        }
    }

    fn resize_to(&mut self, size: PhysicalSize<u32>) -> Result<()> {
        self.hide_focus_outline();
        self.tabs = Default::default();
        self.read_x11_fullscreen();
        if let (Some(surfaces), Some(width), Some(height)) = (
            &self.surfaces,
            NonZeroU32::new(size.width),
            NonZeroU32::new(size.height),
        ) && let Some(geometry) = self.measure_geometry(size)?
        {
            surfaces.surface.resize(&surfaces.context, width, height);
            self.publish_geometry(geometry)?;
        }
        Ok(())
    }

    fn measure_geometry(&self, size: PhysicalSize<u32>) -> Result<Option<Geometry>> {
        let geometry = Geometry::calculate(
            size.width,
            size.height,
            self.padding_layout(),
            self.cache.metrics(),
        );
        if let (Some(opening), Some(geometry)) = (&self.opening, geometry) {
            opening.validate(size, geometry)?;
        }
        Ok(geometry)
    }

    fn refresh_geometry(&mut self) -> Result<()> {
        self.read_x11_fullscreen();
        let Some(geometry) = self.live_geometry()? else {
            return Ok(());
        };
        self.publish_geometry(geometry)
    }

    /// Lays the window out again when the panel under it changed which band applies. A
    /// Wayland window learns its output only after its first frame, and moving a fullscreen
    /// window between outputs of one size and scale sends no resize.
    fn follow_notch_band(&mut self) -> Result<()> {
        self.follow_output_scales();
        if self.top_band() == self.published_band {
            // The output can also turn out to have no notch.
            return if self.connection_geometry.cutout_reported {
                Ok(())
            } else {
                self.sync_cutout()
            };
        }
        self.refresh_geometry()
    }

    /// Whether the window is fullscreen. winit does not know on X11 when the window manager
    /// changed that.
    fn is_fullscreen(&self, window: &Window) -> bool {
        let requested = window.fullscreen().is_some();
        #[cfg(target_os = "linux")]
        if self.x11 {
            return self.x11_fullscreen.is_on(requested);
        }
        requested
    }

    /// Whether anything in the window depends on whether it is fullscreen.
    #[cfg(target_os = "linux")]
    fn depends_on_fullscreen(&self) -> bool {
        self.has_fullscreen_band() || self.background_image().is_some()
    }

    /// Before every layout, and while anything else depends on the state.
    fn read_x11_fullscreen(&mut self) {
        #[cfg(target_os = "linux")]
        if self.x11
            && self.depends_on_fullscreen()
            && let Some(window) = self.surfaces.as_ref().and_then(|it| x11_window(&it.window))
        {
            self.x11_fullscreen
                .refresh(window, self.connection_geometry.received_frame);
        }
    }

    /// Lays the window out for its new size. With a band on X11 that waits a moment for the window
    /// manager to say whether the window is fullscreen now.
    fn window_resized(&mut self, now: Instant) -> Result<()> {
        #[cfg(target_os = "linux")]
        if self.x11 && self.has_fullscreen_band() && self.opening.is_none() {
            self.x11_fullscreen.resized(now);
            return Ok(());
        }
        let _ = now;
        self.resize()
    }

    fn follow_monitor_refresh(&mut self) {
        let Some(surfaces) = &self.surfaces else {
            return;
        };
        let monitor = surfaces.window.current_monitor();
        #[cfg(target_os = "macos")]
        {
            // Winit copies the display mode and may create a display link to read the rate.
            if self.pacing_monitor == monitor {
                return;
            }
            self.pacing_monitor = monitor.clone();
        }
        self.apply_monitor_refresh(monitor.and_then(|monitor| monitor.refresh_rate_millihertz()));
    }

    fn apply_monitor_refresh(&mut self, millihertz: Option<u32>) {
        // Wayland can lose its output while hidden. Keep the last interval until a usable report.
        if let Some(rate) = usable_refresh(millihertz)
            && self.refresh_millihertz != Some(rate)
        {
            self.refresh_millihertz = Some(rate);
            self.pacer.follow_refresh(Some(rate));
        }
    }

    /// Follows the band and the background image at the end of a turn of the event loop.
    fn follow_window(&mut self, now: Instant) -> Result<()> {
        #[cfg(target_os = "linux")]
        if !self.x11 || !self.depends_on_fullscreen() {
            self.x11_fullscreen.pause();
        } else if self.x11_fullscreen.is_due(now) {
            if self.x11_fullscreen.take_resized() {
                self.resize()?;
            } else {
                self.read_x11_fullscreen();
            }
        } else if self.x11_fullscreen.is_resized() {
            return Ok(());
        }
        let _ = now;
        self.follow_background();
        self.follow_notch_band()
    }

    fn x11_fullscreen_due(&self) -> Option<Instant> {
        #[cfg(target_os = "linux")]
        return self.x11_fullscreen.due();
        #[cfg(not(target_os = "linux"))]
        None
    }

    /// Whether the settings ask for a band at the top of a fullscreen window.
    fn has_fullscreen_band(&self) -> bool {
        self.settings.notch_mode_enabled() || self.settings.tall_tabs_enabled()
    }

    /// Only here, so that a layout and the band published with it have the same scale.
    fn follow_output_scales(&mut self) {
        #[cfg(target_os = "linux")]
        if !self.x11
            && self.settings.tall_tabs_enabled()
            && self.measures_built_in_panel()
            && let Some(surfaces) = &self.surfaces
            && surfaces.window.fullscreen().is_some()
        {
            self.output_scales.refresh();
        }
    }

    fn publish_geometry(&mut self, geometry: Geometry) -> Result<()> {
        self.last_measured_geometry = Some(geometry);
        self.published_band = self.top_band();
        // Before its baseline is acknowledged, a reopened window reports each resize.
        self.reopen_remeasure(geometry)?;
        self.state
            .set_cell_size(geometry.cell.width as u32, geometry.cell.height as u32);
        for message in self.connection_geometry.messages(geometry) {
            if let ClientToServerMsg::TerminalResize { new_size } = &message {
                self.selection
                    .resizing(&self.state, new_size.rows, new_size.cols);
            }
            self.send_after_mouse(message)?;
        }
        if self.connection_geometry.received_frame {
            self.connection_geometry.reported = Some(geometry);
        }
        self.sync_cutout()?;
        self.sync_pane_metrics()?;
        self.pacer.schedule();
        Ok(())
    }

    fn cancel_forwarded_buttons(&mut self) {
        for (held, button) in [
            (&mut self.buttons.0, MouseButton::Left),
            (&mut self.buttons.1, MouseButton::Right),
            (&mut self.buttons.2, MouseButton::Middle),
        ] {
            if *held && !(button == MouseButton::Left && self.local_left_press) {
                *held = false;
                self.buttons_pressed_before_repaint.insert(button);
                self.last_mouse = None;
            }
        }
    }

    fn sync_pane_metrics(&mut self) -> Result<()> {
        let Some(grids) = &self.state.pane_grids else {
            if self
                .state
                .negotiated(yinz_types::render_negotiation::PANE_GRIDS)
            {
                self.last_mouse = None;
                self.local_left_press = false;
                self.cancel_forwarded_buttons();
                self.cancel_selection_drag();
            }
            self.sync_pane_surfaces();
            return Ok(());
        };
        let echo = grids.metrics;
        self.sync_pane_surfaces();
        // Before measuring, because a text size without usable glyphs measures as normal text.
        self.prepare_pane_glyphs();
        let measured = self.measured_metrics();
        let last = self.connection_geometry.pane_metrics.unwrap_or_default();
        let mut m = yinz_types::structured_render::PaneMetrics {
            epoch: echo.epoch,
            revision: last.revision.max(echo.revision),
            ..measured
        };
        // Screen releases every captured button on a normal cell-size change.
        if last.revision != 0 && last.normal != m.normal {
            self.cancel_forwarded_buttons();
        }
        if m == echo || m == last {
            return Ok(());
        }
        m.revision = m
            .revision
            .checked_add(1)
            .context("pane metric revision exhausted")?;
        self.send_after_mouse(ClientToServerMsg::PaneMetrics(m))?;
        if self.lost.borrow().is_none() && !self.opening_writes.pending() && self.sender.is_some() {
            self.connection_geometry.pane_metrics = Some(m);
        }
        Ok(())
    }
    /// Tells the session which top-row columns the notch hides, once it has
    /// rendered and when the answer changes. Servers that did not select
    /// `DISPLAY_CUTOUT` are never told. One that lays its tab bar out over several rows is told
    /// even that there is none: it keeps the bar's height for a new client until it knows.
    fn sync_cutout(&mut self) -> Result<()> {
        if !self.connection_geometry.received_frame
            || !self
                .state
                .negotiated(yinz_types::render_negotiation::DISPLAY_CUTOUT)
        {
            return Ok(());
        }
        if !self.cutout_report_due() {
            return Ok(());
        }
        let columns = self.top_row_cutout();
        self.send_after_mouse(ClientToServerMsg::TopRowCutout { columns })?;
        self.connection_geometry.cutout = columns;
        self.connection_geometry.cutout_reported = true;
        Ok(())
    }

    fn cutout_report_due(&self) -> bool {
        let columns = self.top_row_cutout();
        if columns.is_some() || self.connection_geometry.cutout_reported {
            return self.connection_geometry.cutout != columns;
        }
        self.state
            .negotiated(yinz_types::render_negotiation::DISPLAY_CUTOUT_ROWS)
            && !self.notch_undecided()
    }

    fn notch_undecided(&self) -> bool {
        self.surfaces.as_ref().is_some_and(|surfaces| {
            notch::undecided(
                self.has_fullscreen_band(),
                self.is_fullscreen(&surfaces.window),
                surfaces.window.current_monitor().is_some(),
            )
        })
    }

    /// The top-row columns the notch covers in the current window, if notch mode is active. A tall
    /// tab bar without a notch has only rows.
    fn top_row_cutout(&self) -> Option<yinz_types::data::CutoutColumns> {
        let window = self.surfaces.as_ref()?.size();
        let layout = self.padding_layout();
        let band = layout.band?;
        let metrics = self.cache.metrics();
        let geometry = Geometry::calculate(window.0, window.1, layout, metrics)?;
        let origin = layout.origin(window.0, window.1, geometry.grid, metrics);
        let rows = band.rows(metrics.height) as usize;
        if band.notch.width == 0 {
            return Some(yinz_types::data::CutoutColumns::tall(rows));
        }
        let (start, end) = band.cutout(origin.0, metrics.width, geometry.grid.cols)?;
        Some(yinz_types::data::CutoutColumns { start, end, rows })
    }
    fn live_geometry(&self) -> Result<Option<Geometry>> {
        match &self.surfaces {
            Some(surfaces) => self.measure_geometry(surfaces.window.inner_size()),
            None => Ok(None),
        }
    }
    fn padding_layout(&self) -> PaddingLayout {
        PaddingLayout {
            band: self.top_band(),
            ..padding_layout(&self.settings, self.scale)
        }
    }

    /// The band at the top of a fullscreen window: beside the notch in notch mode, or else that
    /// of a tall tab bar.
    fn top_band(&self) -> Option<notch::NotchBand> {
        if !self.has_fullscreen_band() {
            return None;
        }
        let window = &self.surfaces.as_ref()?.window;
        if !self.is_fullscreen(window) {
            return None;
        }
        let monitor = window.current_monitor()?;
        let size = window.inner_size();
        if let Some(notch) = self.notch_on(&monitor, size) {
            return Some(self.band(notch, size.width));
        }
        let tall = self.settings.tall_tabs_enabled()
            && (!self.connection_geometry.received_frame
                || self
                    .state
                    .negotiated(yinz_types::render_negotiation::TALL_TABS));
        tall.then(|| {
            let height = self.detected_notch.tall_height(
                &self.settings,
                self.scale,
                self.notch_panel(window, &monitor, size),
            );
            self.tall_band(height, size.width)
        })
    }

    /// The band of a tall tab bar as high as the notch, or as two rows if that is unknown.
    fn tall_band(&self, height: Option<u32>, window_width: u32) -> notch::NotchBand {
        let two_rows = 2 * self.cache.metrics().height.max(1);
        notch::NotchBand {
            most_rows: if height.is_some() { u32::MAX } else { 2 },
            group_row: self
                .state
                .pane_grids
                .as_ref()
                .is_some_and(|grids| grids.panes.iter().any(|pane| pane.tab_groups)),
            ..self.band(
                notch::NotchBand::tall(height.unwrap_or(two_rows)),
                window_width,
            )
        }
    }

    fn notch_panel(
        &self,
        window: &Window,
        monitor: &winit::monitor::MonitorHandle,
        size: PhysicalSize<u32>,
    ) -> notch::Panel {
        if notch::builtin_panel(monitor.name().as_deref()) {
            return notch::Panel::BuiltIn {
                pixel_ratio: f64::from(size.width) / f64::from(monitor.size().width.max(1)),
            };
        }
        notch::Panel::Other {
            built_in_scale: self
                .measures_built_in_panel()
                .then(|| {
                    window.available_monitors().find(|monitor| {
                        let name = monitor.name();
                        name.is_some() && notch::builtin_panel(name.as_deref())
                    })
                })
                .flatten()
                .and_then(|monitor| self.output_scale(&monitor)),
        }
    }

    /// Whether the notch's height is in the pixels of the built-in panel, as a detected one is.
    fn measures_built_in_panel(&self) -> bool {
        self.detected_notch.height.is_some() && self.settings.notch_height.is_none()
    }

    /// The scale of a monitor that the window need not be on. winit has only a whole number for it
    /// on Wayland.
    fn output_scale(&self, monitor: &winit::monitor::MonitorHandle) -> Option<f64> {
        #[cfg(target_os = "linux")]
        if !self.x11 {
            return self.output_scales.of(&monitor.name()?);
        }
        Some(monitor.scale_factor())
    }

    /// The notch, while notch mode is on and the fullscreen window covers a whole panel that has a
    /// known one.
    fn notch_on(
        &self,
        monitor: &winit::monitor::MonitorHandle,
        size: PhysicalSize<u32>,
    ) -> Option<notch::NotchGeometry> {
        if !self.settings.notch_mode_enabled() || !notch::builtin_panel(monitor.name().as_deref()) {
            return None;
        }
        let monitor = monitor.size();
        // Fractional scales round the fullscreen size to logical pixels, which can
        // leave the window a physical pixel short of the panel.
        let slack = self.scale.ceil().max(1.0) as u32;
        if size.width.saturating_add(slack) < monitor.width
            || size.height.saturating_add(slack) < monitor.height
        {
            return None;
        }
        // Without fractional scaling, a Wayland compositor has the window draw at the next
        // whole scale and shrinks it onto the panel.
        let pixel_ratio = f64::from(size.width) / f64::from(monitor.width.max(1));
        self.detected_notch
            .geometry(&self.settings, self.scale, pixel_ratio)
    }

    fn band(&self, notch: notch::NotchGeometry, window_width: u32) -> notch::NotchBand {
        let compact = !self.connection_geometry.received_frame
            || self
                .state
                .negotiated(yinz_types::render_negotiation::COMPACT_TAB_BAR);
        notch::NotchBand {
            notch,
            compact: compact.then(|| self.compact_row()).flatten(),
            window_width,
            // Until its first frame a session is taken to be a current one, so that the usual
            // attach does not resize it twice.
            multirow: !self.connection_geometry.received_frame
                || self
                    .state
                    .negotiated(yinz_types::render_negotiation::DISPLAY_CUTOUT_ROWS),
            text: self.cache.text_span(),
            gap: self.cache.metrics().stroke,
            most_rows: u32::MAX,
            group_row: false,
        }
    }
    /// The configured `opacity` and `opacity_mode`.
    fn configured_transparency(&self) -> crate::render::scene::Transparency {
        crate::render::scene::Transparency {
            opacity: self.settings.opacity_value(),
            mode: self.settings.opacity_mode_or_default(),
        }
    }
    /// The transparency the grid is drawn with: the configured value, or
    /// opaque when the display offers no transparent surface (pinned source
    /// `effective_transparency`) and no background image shows instead.
    /// Padding uses the same value so the two agree.
    fn effective_transparency(&self) -> crate::render::scene::Transparency {
        if self.transparency_available || self.background.shown() {
            self.configured_transparency()
        } else {
            crate::render::scene::Transparency::OPAQUE
        }
    }
    /// Whether the desktop can show through the window.
    fn see_through(&self) -> bool {
        self.transparency_available && self.configured_transparency().opacity < 1.0
    }
    /// Recomputes [`transparency_available`] from the chosen config and, on
    /// X11 while the configured opacity is below 1, a fresh compositing
    /// manager check from `check_compositing` (at window creation and on each
    /// reload, so a compositor started later applies on the next reload).
    fn refresh_transparency_available(&mut self, check_compositing: impl FnOnce() -> Option<bool>) {
        self.compositing = if self.x11 && self.settings.opacity_value() < 1.0 {
            check_compositing()
        } else {
            None
        };
        self.transparency_available =
            transparency_available(self.config_transparency, self.compositing);
        if self.transparency_available {
            self.warned_opaque = false;
        }
    }
    /// Reports once, until transparency becomes available again, that a
    /// requested opacity cannot be shown, so the window draws opaque instead
    /// of silently ignoring it. Returns the reported message.
    fn warn_if_opaque(&mut self) -> Option<String> {
        let opacity = self.settings.opacity_value();
        if self.transparency_available || self.warned_opaque || opacity >= 1.0 {
            return None;
        }
        self.warned_opaque = true;
        let message = if self.compositing == Some(false) {
            format!(
                "terminal opacity {opacity} was requested, but no X11 compositing manager is \
                 running (no _NET_WM_CM_S<screen> selection owner), so the window stays opaque; start a \
                 compositor and save the configuration again to apply it"
            )
        } else {
            format!(
                "terminal opacity {opacity} was requested, but the display offers no transparent \
                 surface (is a compositor running?), so the window stays opaque"
            )
        };
        log::warn!("{message}");
        Some(message)
    }
    /// Applies the configured blur to the window, if one exists, and reports
    /// a changed outcome, see [`BlurState::sync`]. Without a window nothing is
    /// applied or recorded, so `open` applies the configured value.
    fn sync_blur(&mut self) -> Option<(log::Level, String)> {
        let Self {
            blur,
            settings,
            transparency_available,
            surfaces,
            ..
        } = self;
        blur.sync(
            settings,
            *transparency_available,
            surfaces
                .as_ref()
                .map(|surfaces| move |enabled| surfaces.window.set_blur(enabled)),
        )
    }
    /// Notch mode's band fill for one frame: its rows' colours across the
    /// whole band, so the bar reads as one strip beside the notch.
    fn band_fill(
        &self,
        band: Band,
        target: (u32, u32),
        origin: (i32, i32),
    ) -> Vec<crate::render::scene::Rect> {
        let metrics = self.cache.metrics();
        let grid_width = metrics.width.saturating_mul(self.state.size().cols as u32);
        let left = origin.0.max(0) as u32;
        crate::render::scene::band_rects(
            &self.state,
            &self.paints,
            metrics,
            self.effective_transparency(),
            0..band.rows as usize,
            band.origin.1 - origin.1,
            band.pitch,
            -origin.1..band.height as i32 - origin.1,
            (
                left,
                target.0.saturating_sub(left.saturating_add(grid_width)),
            ),
            true,
        )
    }

    /// Where notch mode's rows are and what [`Self::band_fill`] colours for each.
    fn band_places(
        &self,
        band: Band,
        target: (u32, u32),
        origin: (i32, i32),
    ) -> Vec<crate::render::scene::RowPlace> {
        let size = self.state.size();
        let grid_width = self.cache.metrics().width.saturating_mul(size.cols as u32);
        let left = origin.0.max(0) as u32;
        let places = crate::render::scene::row_places(
            0..(band.rows as usize).min(size.rows),
            band.origin.1 - origin.1,
            (band.pitch, band.crop),
            -origin.1..band.height as i32 - origin.1,
            (
                left,
                target.0.saturating_sub(left.saturating_add(grid_width)) as i32,
            ),
        );
        crate::render::scene::centred(places, (band.pitch, band.crop), band.cell)
    }

    /// Where the rows are whose colours reach beyond their cells: notch mode's, and those that
    /// [`Self::padding_margins`] continues.
    fn button_places(
        &self,
        band: Option<Band>,
        target: (u32, u32),
        origin: (i32, i32),
    ) -> Vec<crate::render::scene::RowPlace> {
        let mut places = band.map_or_else(Vec::new, |band| self.band_places(band, target, origin));
        let (margins, extra) = self.grid_margins(target, origin);
        let first = band.map_or(0, |band| band.rows as usize);
        let mut padded = margin_buttons(&self.state, first, self.cache.metrics(), margins);
        if extra >= 2
            && let Some(last) = padded.last_mut()
        {
            last.bottom_bar = self.base_bottom_bar().map(|bar| (bar, (extra / 2) as i32));
        }
        places.extend(padded);
        places
    }

    /// A normal-size bar has no separate grid or bar flag. Find the full-width
    /// UI at the bottom and exclude any panes painted over it.
    fn base_bottom_bar(&self) -> Option<HeldOut> {
        let size = self.state.size();
        let geometry = self.state.geometry();
        let index = geometry.panes.iter().rposition(|pane| {
            usize::from(pane.y) + usize::from(pane.rows) == size.rows
                && pane.plugin_ui()
                && !pane.selectable()
                && !pane.floating()
                && !pane.popup()
                && !pane.framed()
                && pane.y > 0
                && pane.content_x() == 0
                && usize::from(pane.content_cols()) == size.cols
        })?;
        HeldOut::of(geometry, index)
    }

    /// The edges of buttons, or `None` if they have none. They grow with the text.
    fn button_edges(&self) -> Option<ButtonEdges> {
        ButtonEdges::new(&self.settings, f64::from(self.zoom) * self.scale)
    }

    /// The button edges around the grid's cells, over the colours that continue there.
    fn button_margins(
        &self,
        band: Option<Band>,
        target: (u32, u32),
        origin: (i32, i32),
    ) -> Vec<crate::render::scene::Rect> {
        let Some(edges) = self.button_edges() else {
            return Vec::new();
        };
        let (size, metrics) = (self.state.size(), self.cache.metrics());
        let edges = |places: &[_]| {
            crate::render::scene::placed_edges(&self.state, &self.paints, metrics, edges, places)
        };
        let mut in_band = self.button_places(band, target, origin);
        let padded = in_band.split_off(band.map_or(0, |band| band.rows as usize).min(size.rows));
        // The rows draw the edges over their own cells, unless a pane surface replaces those.
        let outside = |places: &[_], top: i32, height: u32| {
            let mut rects = edges(places);
            let cells = crate::render::scene::PixelRect {
                left: 0,
                top,
                right: (size.cols as u32 * metrics.width) as i32,
                bottom: top + height as i32,
            };
            crate::render::scene::cut_out(&mut rects, &cells);
            rects
        };
        let mut rects = outside(&padded, 0, size.rows as u32 * metrics.height);
        if let Some(band) = band {
            let height = in_band.len() as u32 * band.pitch;
            rects.extend(outside(&in_band, band.origin.1 - origin.1, height));
        }
        rects
    }

    /// How far the drawn grid's edge colours continue, and how much of the
    /// bottom margin can enlarge a bar. Partial cells inside the configured
    /// padding always take the edge colours. Only `extend` fills the padding too.
    fn grid_margins(&self, target: (u32, u32), origin: (i32, i32)) -> (Margins, u32) {
        let extend = self.settings.padding_color_mode() == PaddingColor::Extend;
        let grid = self.state.size();
        let metrics = self.cache.metrics();
        let grid_width = metrics.width.saturating_mul(grid.cols as u32);
        let grid_height = metrics.height.saturating_mul(grid.rows as u32);
        let (left, top) = (origin.0.max(0) as u32, origin.1.max(0) as u32);
        // The grid can start above the window in notch mode.
        let grid_bottom = i64::from(origin.1) + i64::from(grid_height);
        let margins = Margins {
            left,
            top,
            right: target.0.saturating_sub(left.saturating_add(grid_width)),
            bottom: (i64::from(target.1) - grid_bottom).max(0) as u32,
        };
        let padding = padding_layout(&self.settings, self.scale).margins;
        // A frame can still have the previous grid during resize. Don't grow
        // its edge cells by whole rows or columns while waiting for the server.
        let spare = |margin: u32, inset: u32, cell: u32| {
            let pixels = margin.saturating_sub(inset);
            if pixels < cell {
                pixels
            } else {
                0
            }
        };
        let spare = Margins {
            left: spare(margins.left, padding.left, metrics.width),
            right: spare(margins.right, padding.right, metrics.width),
            top: spare(margins.top, padding.top, metrics.height),
            bottom: spare(margins.bottom, padding.bottom, metrics.height),
        };
        (if extend { margins } else { spare }, spare.bottom)
    }

    /// Bars and their hit targets share the grid's edges, even while the
    /// window is borrowed for drawing. Only spare pixels enlarge the last row.
    fn frame_grid(&self, target: (u32, u32), origin: (i32, i32), band: Option<Band>) -> FrameGrid {
        let (margins, bottom_extra) = self.grid_margins(target, origin);
        FrameGrid {
            normal: self.cache.metrics(),
            grid: self.state.size(),
            window_width: target.0,
            origin,
            band,
            margins,
            bottom_extra,
        }
    }

    /// Continue the current frame's edge colours into partial cells and,
    /// when configured, the padding beyond them.
    fn padding_margins(
        &self,
        target: (u32, u32),
        origin: (i32, i32),
    ) -> Vec<crate::render::scene::Rect> {
        let (margins, _) = self.grid_margins(target, origin);
        if margins == Margins::default() {
            return Vec::new();
        }
        let metrics = self.cache.metrics();
        let mut rects = crate::render::scene::padding_rects(
            &self.state,
            &self.paints,
            metrics,
            self.effective_transparency(),
            margins,
        );
        // The band's rows are not where a whole grid has them. `band_fill` colours it.
        if let Some(band) = self.padding_layout().band_height(metrics) {
            crate::render::scene::keep_below(&mut rects, band as i32 - origin.1);
        }
        rects
    }
    /// The grid's top-left pixel in a `window`-sized drawable. Drawing, the
    /// IME area, the window observation and pointer conversion all use this,
    /// so they cannot disagree. It derives the grid the same way
    /// `measure_geometry` does, so it follows reload, scale and resize on the
    /// next call.
    fn content_origin(&self, window: (u32, u32)) -> (i32, i32) {
        let layout = self.padding_layout();
        let metrics = self.cache.metrics();
        match Geometry::calculate(window.0, window.1, layout, metrics) {
            Some(geometry) => layout.origin(window.0, window.1, geometry.grid, metrics),
            None => (layout.margins.left as i32, layout.margins.top as i32),
        }
    }
    /// The pointer relative to a grid drawn whole at `origin`; see [`PaddingLayout::grid_y`].
    fn whole_grid_pointer(&self, origin: (i32, i32)) -> (f64, f64) {
        let (x, y) = self.pointer;
        let metrics = self.cache.metrics();
        (x, self.padding_layout().grid_y(y, origin, metrics))
    }
    /// The same, but over the tab bar where the bar's rows have it; see [`App::bar_pointer`] and
    /// [`App::to_line`].
    fn grid_pointer(&self, window: (u32, u32), origin: (i32, i32)) -> (f64, f64) {
        let (x, y) = self.whole_grid_pointer(origin);
        self.bar_pointer((x, y), origin, window).unwrap_or_else(|| {
            let metrics = self.cache.metrics();
            let cell = pointer_cell((x, y), origin, metrics, self.state.size());
            (x, y + self.to_line(None, cell, metrics))
        })
    }
    fn cell_at(&self, window: (u32, u32)) -> (usize, usize) {
        let origin = self.content_origin(window);
        pointer_cell(
            self.grid_pointer(window, origin),
            origin,
            self.cache.metrics(),
            self.state.size(),
        )
    }
    fn cell(&self) -> (usize, usize) {
        // Without a window there are no pointer events to convert.
        let window = self.surfaces.as_ref().map_or((0, 0), Surfaces::size);
        self.cell_at(window)
    }
    /// Whether [`App::cell`] clamped the pointer to an edge cell.
    fn pointer_past_grid(&self) -> bool {
        let window = self.surfaces.as_ref().map_or((0, 0), Surfaces::size);
        let origin = self.content_origin(window);
        let metrics = self.cache.metrics();
        let pointer = self.whole_grid_pointer(origin);
        pointer_past_grid(pointer, origin, metrics, self.state.size())
    }

    /// Sends a session mouse event. Pointer events arrive per pixel, but the session takes
    /// reports per cell, like the TTY client and xterm: a motion repeating the last report's
    /// cell, buttons and modifiers is dropped (#467), unless the session wants motion in pixels.
    /// Then it is sent as [`PixelMotion`], which is no mouse event. Held-button motion past the
    /// grid is always sent.
    fn mouse(&mut self, kind: MouseEventType, wheel: (bool, bool, bool, bool)) -> Result<()> {
        let window = self.surfaces.as_ref().map_or((0, 0), Surfaces::size);
        self.mouse_at(kind, wheel, 0, window).map(|_| ())
    }

    /// Scroll up by the lines that a trackpad moved, or down if they are negative. Returns whether
    /// that took an event.
    fn scroll_lines(&mut self, lines: i32) -> Result<bool> {
        let wheel = (lines > 0, lines < 0, false, false);
        if self
            .state
            .negotiated(yinz_types::render_negotiation::WHEEL_LINES)
        {
            let count = u8::try_from(lines.unsigned_abs()).context("count scrolled lines")?;
            if count == 0 {
                return Ok(false);
            }
            let window = self.surfaces.as_ref().map_or((0, 0), Surfaces::size);
            return self.mouse_at(MouseEventType::Press, wheel, count, window);
        }
        // This server scrolls a notch for every event.
        let notches = self.scroll.notches(lines);
        let window = self.surfaces.as_ref().map_or((0, 0), Surfaces::size);
        let wheel = (notches > 0, notches < 0, false, false);
        let mut sent = false;
        for _ in 0..notches.abs() {
            sent |= self.mouse_at(MouseEventType::Press, wheel, 0, window)?;
        }
        Ok(sent)
    }

    /// What the wheel scrolls where the pointer is now.
    fn scroll_target(&self) -> Option<ScrollTarget> {
        let (row, col) = self.cell();
        let (x, y) = (u16::try_from(col).ok()?, u16::try_from(row).ok()?);
        let panes = &self.state.geometry().panes;
        self.pane_scroll_target(panes.iter().rposition(|pane| pane.contains(x, y))?)
    }

    /// What the wheel scrolls over the pane with this place in the geometry.
    fn pane_scroll_target(&self, index: usize) -> Option<ScrollTarget> {
        let pane = self.state.geometry().panes.get(index)?;
        if let Some(grids) = &self.state.pane_grids
            && let Some(grid) = grids.panes.get(index)
            && grid.token != 0
        {
            return Some(ScrollTarget::Pane(grid.token));
        }
        let mut sources = self.state.pane_associations().iter();
        let source = sources.find(|source| usize::from(source.pane) == index);
        Some(ScrollTarget::Place(
            source.map(|source| source.supervisor),
            [pane.x, pane.y, pane.cols, pane.rows],
        ))
    }

    fn generates_momentum(&self) -> bool {
        momentum_is_ours(Platform::current(), self.x11) && self.settings.scroll_momentum_enabled()
    }

    /// Stop scrolling after a flick if this event ends that, whoever gets the event.
    fn interrupt_momentum(&mut self, event: &WindowEvent) {
        let stops = match event {
            WindowEvent::MouseInput { state, .. } => *state == ElementState::Pressed,
            WindowEvent::MouseWheel { delta, .. } => {
                matches!(delta, MouseScrollDelta::LineDelta(..))
            },
            WindowEvent::ModifiersChanged(held) => {
                let held = held.state();
                held.control_key() || held.alt_key()
            },
            WindowEvent::Ime(winit::event::Ime::Commit(_)) => true,
            // winit sends empty ones on its own.
            WindowEvent::Ime(winit::event::Ime::Preedit(text, _)) => !text.is_empty(),
            WindowEvent::Focused(focused) => !focused,
            WindowEvent::CursorLeft { .. }
            | WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. } => true,
            _ => false,
        };
        if stops {
            self.momentum.stop();
        }
    }

    /// Whether a scroll that no event asks for can go to the session.
    fn session_takes_scrolling(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.pointer_over_app() {
            return false;
        }
        self.pane_ready()
            && self.startup_error.is_none()
            && self.picker.is_none()
            && self.connecting.is_none()
            && self.saver_display == SaverDisplay::Hidden
    }

    /// Take the step of a glide that is due.
    fn advance_momentum(&mut self, now: Instant) -> Result<()> {
        if self.momentum.wake().is_none_or(|at| at > now) {
            return Ok(());
        }
        if !self.session_takes_scrolling() {
            self.momentum.stop();
            return Ok(());
        }
        let target = self.scroll_target();
        self.momentum.follow(target);
        let Some(lines) = self.momentum.step(now, self.pacer.interval()) else {
            return Ok(());
        };
        self.scroll.follow(target);
        // The step is in lines already, as if a cell were one pixel high.
        let (_, lines) =
            self.scroll
                .steps(MouseScrollDelta::PixelDelta((0.0, lines).into()), 1.0, 1.0);
        if self.scroll_lines(lines)? {
            self.momentum.sent(now);
        }
        Ok(())
    }

    /// Returns whether there was an event to send.
    fn mouse_at(
        &mut self,
        kind: MouseEventType,
        wheel: (bool, bool, bool, bool),
        wheel_lines: u8,
        window: (u32, u32),
    ) -> Result<bool> {
        let origin = self.content_origin(window);
        let pointer = self.grid_pointer(window, origin);
        let (row, col) = pointer_cell(pointer, origin, self.cache.metrics(), self.state.size());
        let event = MouseEvent {
            event_type: kind,
            left: self.buttons.0 && !self.local_left_press,
            right: self.buttons.1,
            middle: self.buttons.2,
            wheel_up: wheel.0,
            wheel_down: wheel.1,
            wheel_left: wheel.2,
            wheel_right: wheel.3,
            wheel_lines,
            shift: self.modifiers.shift_key(),
            alt: self.modifiers.alt_key(),
            ctrl: self.modifiers.control_key(),
            position: Position::new(row as i32, col as u16),
        };
        let mut reported = ReportedMouse::of(&event);
        let precise = if self
            .state
            .negotiated(yinz_types::render_negotiation::PANE_GRIDS)
        {
            let Some(g) = &self.state.pane_grids else {
                self.last_mouse = None;
                return Ok(false);
            };
            let Some(m) = self.measured_pointer_at(event, origin, pointer) else {
                return Ok(false);
            };
            // The padding past a pane's last whole cell has no cell to hover, but a press there
            // still focuses the pane and the wheel scrolls it. A release has to end the server's
            // capture, and a drag moves with the pointer.
            let held = event.left || event.right || event.middle;
            reported.local = match g.local(self.state.geometry(), m) {
                Some(hit) => hit,
                None if kind == MouseEventType::Motion && !held => return Ok(false),
                None => None,
            };
            reported.epoch = m.epoch;
            Some(m)
        } else {
            None
        };
        // Every position past the grid clamps to an edge cell, but the server auto-scrolls a
        // drag selection one step per held-button motion beyond the pane, with no timer of its
        // own. Dropping those motions as repeats would stall the scroll after one step.
        let edge_drag = (event.left || event.right || event.middle) && self.pointer_past_grid();
        // Past the grid the pointer is in no cell.
        let offset = (!self.pointer_past_grid())
            .then(|| self.pointer_offset(pointer, origin, (row, col)))
            .flatten();
        if kind == MouseEventType::Motion && !edge_drag && self.last_mouse == Some(reported) {
            // Behind other input that waits it could only crowd out input that matters.
            if self.pixel_motion != WantedMotion::Pixels || self.input_waits() {
                return Ok(false);
            }
            let Some(offset) = offset else {
                return Ok(false);
            };
            let motion = match precise {
                Some(m) => PixelMotion::Pane(m),
                None => PixelMotion::Cell { event, offset },
            };
            return self
                .send_input(ClientToServerMsg::PixelMotion(motion))
                .map(|()| true);
        }
        if let Some(m) = precise {
            let previewing = self.focus_expiry().is_some();
            self.send_input(ClientToServerMsg::PaneMouse(m))?;
            if previewing || self.focus_expiry().is_some() {
                self.pacer.schedule();
            }
        } else if let Some(offset) = offset {
            self.send_input(ClientToServerMsg::Mouse { event, offset })?;
        } else {
            self.action(Action::MouseEvent { event })?;
        }
        // A press holds its cell until the pointer leaves it, as in xterm. The server clears
        // hover on presses and pane-consumed scrolls and restores it only from a later motion,
        // so a release or wheel step lets the next motion through even in the same cell.
        // Success does not prove delivery: a lost attachment or held opening drops writes, so a
        // dropped report is not recorded. Recovery also adopts an attachment or blocks the
        // pane, and both clear this state.
        let dropped = self.lost.borrow().is_some() || self.opening_writes.pending();
        let wheel = wheel.0 || wheel.1 || wheel.2 || wheel.3;
        self.last_mouse = match kind {
            _ if dropped => None,
            MouseEventType::Motion => Some(reported),
            MouseEventType::Press if !wheel => Some(reported),
            _ => None,
        };
        Ok(true)
    }
    fn watch_config(&self) -> std::io::Result<impl Drop + use<>> {
        let wake = self.wake_reader.clone();
        yinz_config::config::watch_window_config(
            self.opts.config.clone(),
            self.opts.config_dir.clone(),
            self.paths.config().clone(),
            move || wake(CONFIG_WAKE),
        )
    }

    fn reload(&mut self) -> Result<()> {
        self.reload_with(
            ReloadSource::Server,
            crate::text::discovery::Discovery::refresh,
        )
    }

    fn reload_with(
        &mut self,
        source: ReloadSource,
        refresh: impl FnOnce() -> bool + Send + 'static,
    ) -> Result<()> {
        let registration =
            source == ReloadSource::Local && !std::mem::replace(&mut self.config_registered, true);
        let (config, options) =
            match yinz_cli::setup::Setup::reload_native_window_config(&self.opts, &self.paths) {
                Ok(loaded) => loaded,
                Err(error) => {
                    self.font_reload = None;
                    self.last_reload = None;
                    log::error!(
                        "retaining working native configuration: {:#}",
                        native_config_error(error)
                    );
                    return Ok(());
                },
            };
        // Only local servers watch the same files. Allow two one-second polls for delivery.
        let duplicate = self.last_reload.take().is_some_and(|(previous, at)| {
            matches!(self.endpoint, session::Endpoint::Local)
                && previous != source
                && at.elapsed() <= Duration::from_secs(2)
        });
        if self
            .font_reload
            .as_ref()
            .is_some_and(|pending| pending.config == config && pending.options == options)
        {
            return Ok(());
        }
        self.font_reload = None;
        if (duplicate || registration)
            && self.settings == config.terminal
            && *self.inventory_env == config.env
            && self.middle_click_target == middle_click_target(&options)
            && self.screensaver.as_ref().map(splash::Screensaver::settings)
                == ScreensaverSettings::configured(&config, &options)
            && self.paints == paints_for(&config, &options)
        {
            return Ok(());
        }
        self.last_reload = Some((source, Instant::now()));
        let requested = font_options(&config.terminal, 1.0);
        if !needs_font_refresh(&self.active_fonts, &requested, &self.cache) {
            return self.apply_reload(config, options, FontRefresh::Skipped);
        }
        let (result, ready) = mpsc::channel();
        let wake = self.wake_reader.clone();
        match std::thread::Builder::new()
            .name("native-fonts".into())
            .spawn(move || {
                if result.send(refresh()).is_ok() {
                    wake(FONT_WAKE);
                }
            }) {
            Ok(_) => {
                self.font_reload = Some(PendingFonts {
                    config,
                    options,
                    ready,
                })
            },
            Err(error) => {
                log::error!("cannot start font discovery: {error}");
                return self.failed_font_reload(config, options);
            },
        }
        Ok(())
    }

    fn finish_font_reload(&mut self) -> Result<()> {
        let Some(pending) = self.font_reload.take() else {
            return Ok(());
        };
        match pending.ready.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                self.font_reload = Some(pending);
                Ok(())
            },
            Ok(true) => self.apply_reload(pending.config, pending.options, FontRefresh::Succeeded),
            Ok(false) | Err(mpsc::TryRecvError::Disconnected) => {
                self.failed_font_reload(pending.config, pending.options)
            },
        }
    }

    fn failed_font_reload(&mut self, mut config: Config, options: Options) -> Result<()> {
        log::warn!("font rescan failed; retaining working fonts");
        let requested = font_options(&config.terminal, 1.0);
        let active = font_families(&self.active_fonts);
        let mut reported: Vec<&str> = Vec::new();
        for family in font_families(&requested).into_iter().flatten() {
            if self.active_fonts.system_fonts
                && active.contains(&Some(family))
                && !self.cache.fonts().is_missing(family)
            {
                continue;
            }
            if !reported
                .iter()
                .any(|name| name.eq_ignore_ascii_case(family))
            {
                log::warn!("font family {family:?} could not be resolved: font rescan failed; retaining working fonts");
                reported.push(family);
            }
        }

        // Keep later zoom and pane builds on the same families as the live cache.
        let next = &mut config.terminal;
        next.system_fonts = self.settings.system_fonts;
        next.font_size = self.settings.font_size;
        next.font_weight = self.settings.font_weight;
        next.button_font_size = self.settings.button_font_size;
        next.button_font_weight = self.settings.button_font_weight;
        next.button_font_italic = self.settings.button_font_italic;
        next.title_font_size = self.settings.title_font_size;
        next.title_font_weight = self.settings.title_font_weight;
        next.title_font_italic = self.settings.title_font_italic;
        next.font_family.clone_from(&self.settings.font_family);
        next.font_bold.clone_from(&self.settings.font_bold);
        next.font_italic.clone_from(&self.settings.font_italic);
        next.font_bold_italic
            .clone_from(&self.settings.font_bold_italic);
        next.button_font.clone_from(&self.settings.button_font);
        next.title_font.clone_from(&self.settings.title_font);
        self.apply_reload(config, options, FontRefresh::Failed)
    }

    fn apply_reload(
        &mut self,
        config: Config,
        options: Options,
        refresh: FontRefresh,
    ) -> Result<()> {
        let reload = match PreparedReload::prepare(
            config,
            options,
            &self.active_fonts,
            self.zoom,
            self.scale,
            matches!(refresh, FontRefresh::Succeeded),
        ) {
            Ok(reload) => reload,
            Err(error) => {
                self.last_reload = None;
                log::error!("retaining working native configuration: {error:#}");
                return Ok(());
            },
        };
        let previous_metrics = self.cache.metrics();
        let seeded = self.paints;
        let had_trail = self.cursor_trail.is_active();
        let previous_cursor = self.cursor_options();
        let previous_scroll = self.scroll_settings();
        let previous_momentum = self.momentum_settings();
        if *self.inventory_env != reload.env {
            self.bookmark_checks.invalidate_remote();
            self.inventory_env = Arc::new(reload.env.clone());
        }
        self.middle_click_target = reload.middle_click_target;
        if self.screensaver.as_ref().map(splash::Screensaver::settings) != reload.screensaver {
            match (&mut self.screensaver, reload.screensaver) {
                (Some(saver), Some(settings)) => saver.reload(settings),
                (_, next) => self.screensaver = next.map(splash::Screensaver::new),
            }
            self.pacer.schedule();
        }
        self.tabs = Default::default();
        if matches!(reload.update, FontUpdate::Unchanged) {
            self.mark_pane_scenes();
        } else {
            self.momentum.stop();
            self.invalidate_artwork();
            self.forget_pane_glyphs();
        }
        reload.apply(
            &mut self.active_fonts,
            &mut self.cache,
            &mut self.retained,
            &mut self.settings,
            &mut self.paints,
        );
        if !matches!(refresh, FontRefresh::Failed) {
            self.cache
                .fonts()
                .report_missing(self.active_fonts.system_fonts);
        }
        self.sync_prediction_setting()?;
        self.cursor_options_changed(previous_cursor);
        if self.cache.metrics() != previous_metrics || self.scroll_settings() != previous_scroll {
            self.cancel_scroll_animations();
        }
        if self.momentum_settings() != previous_momentum {
            self.momentum.stop();
        }
        if !self.settings.bookmark_swipe_enabled() {
            self.end_swipe();
        }
        if self.cache.metrics() != previous_metrics || !self.cursor_trail_enabled() {
            self.cursor_trail.reset();
            if had_trail {
                self.pacer.schedule();
            }
        }
        if self.connection_geometry.received_frame && self.cursor_trail_enabled() {
            self.observe_cursor_trail(Instant::now(), self.shown_preedit().as_ref());
        }
        self.refresh_transparency_available(x11_compositing_manager);
        self.warn_if_opaque();
        self.sync_blur();
        self.reload_background();
        if let Some(surfaces) = &self.surfaces {
            set_see_through(&surfaces.window, self.see_through());
            #[cfg(target_os = "macos")]
            {
                use winit::platform::macos::WindowExtMacOS;
                surfaces.window.set_option_as_alt(native_option_as_alt(
                    self.settings.macos_option_as_alt.unwrap_or_default(),
                ));
            }
        }
        self.refresh_geometry()?;
        // The replacement seeded its palette at open. A reload on either side of adoption
        // must update those colors while the replacement is waiting for its first swap.
        if self.recovery_blocks_input()
            && (self.paints.foreground != seeded.foreground
                || self.paints.background != seeded.background
                || self.paints.ansi != seeded.ansi)
        {
            self.publish_palette()?;
        }
        Ok(())
    }
    fn finish_attachment(&self, reason: ExitReason) -> Result<()> {
        if let ExitReason::Error(message) = reason {
            return Err(session::exit_error(message));
        }
        let reason = self.endpoint.attachment_end(self.session_label(), &reason);
        // An indexed startup requires a repaint even when no window shows the error.
        if (self.show_errors || self.indexed_startup.is_some())
            && !self.connection_geometry.received_frame
        {
            return Err(self.recorder.before_first_repaint(&reason));
        }
        self.recorder.finish(&reason)
    }

    fn handle_message(&mut self, message: ServerToClientMsg, exit: impl FnOnce()) -> Result<()> {
        if self.opening_writes.pending() {
            return self.opening_writes.terminal(&message);
        }
        match self.handshake.control(
            &message,
            &self.endpoint,
            self.args.session_name.as_deref().unwrap_or("session"),
            &self.sender.as_ref().context("missing active sender")?.0,
            self.connection_geometry.first_frame_deadline,
            self.write_timeout,
        ) {
            Ok(true) => {
                splash::record_server(&message, &mut self.server_identity);
                return Ok(());
            },
            Ok(false) => {},
            Err(error) => return self.opening_writes.retain(error, self.session_label()),
        }
        match message {
            ServerToClientMsg::SessionRequest(request) => self.handle_session_request(request)?,
            ServerToClientMsg::UpdateRequest(request) => {
                if let Some(request) = self.route_native_update(request)? {
                    reply_to_update(
                        self.updates.as_mut(),
                        self.connection_id,
                        request,
                        &self.sender.as_ref().context("missing active sender")?.0,
                        None,
                        self.write_timeout,
                    )?;
                }
            },
            ServerToClientMsg::RenderFrame { frame } => {
                let frame = self
                    .handshake
                    .render_frame(frame)
                    .context(MalformedAttachment)?;
                self.handle_frame(&frame, Instant::now)?;
            },
            ServerToClientMsg::Exit { exit_reason } => {
                let ended = Ok(exit_reason);
                #[cfg(target_os = "linux")]
                self.close_apps_of_ended_session(&ended);
                if self.resume_after_disconnect(Some(&ended)) {
                    return Ok(());
                }
                if self.recovery.is_some() && self.connection_geometry.received_frame {
                    self.finish_recovery_end(ended);
                    return Ok(());
                }
                self.finish_attachment(ended?)?;
                exit();
            },
            ServerToClientMsg::SwitchSession { connect_to_session } => {
                let mut marked = false;
                if self.pending_switch.is_none() {
                    if self.awaiting_transition() {
                        self.show_switch_notice(
                            "another session",
                            &anyhow!(bookmarks::RESTART_PENDING),
                        );
                        return Ok(());
                    }
                    if let SessionConnection {
                        name: Some(name),
                        tab_position: None,
                        pane_id: None,
                        layout: None,
                        cwd: None,
                    } = &connect_to_session
                        && self.parked_match(name.as_str())
                    {
                        if self.refuse_bookmark(name.as_str())
                            || self.resume_parked(&self.endpoint.machine(), name.as_str(), None)?
                        {
                            return Ok(());
                        }
                        marked = true;
                    }
                }
                if self.stop_if_cancelled() {
                    return Ok(());
                }
                self.begin_switch(connect_to_session, PendingSwitch::stage);
                if marked && let Some(pending) = &mut self.pending_switch {
                    pending.bookmark = true;
                }
            },
            ServerToClientMsg::NativeTransitionDecision(decision) => {
                self.successor_decision(decision);
            },
            ServerToClientMsg::ClipboardUpdate { content } => {
                for (target, text) in crate::emulation::kitty::clipboard_update(&content) {
                    self.write_clipboard(target, text);
                }
            },
            // The session shows the text as a toast. An older server shows a window nothing.
            ServerToClientMsg::DesktopNotification { content } => {
                if tells_of_something(&content) {
                    self.request_attention();
                }
            },
            // Chosen from a menu, so `open_links`, which is about clicks on the link, does not apply.
            ServerToClientMsg::OpenUrl { url } => open_link(&url),
            ServerToClientMsg::ConfigFileUpdated => self.reload()?,
            ServerToClientMsg::SetMouseMode { enabled } => {
                self.mouse_mode = enabled;
                self.last_mouse = None;
            },
            ServerToClientMsg::SetPixelMotion(wanted) => self.pixel_motion = wanted,
            ServerToClientMsg::ForwardQueryToHost {
                token, query_bytes, ..
            } => {
                let metrics = self.cache.metrics();
                let reply = window_host_reply(
                    token,
                    &query_bytes,
                    host_query_geometry(
                        self.connection_geometry.reported,
                        Size {
                            rows: self.state.size().rows,
                            cols: self.state.size().cols,
                        },
                        metrics,
                    ),
                    &self.paints,
                );
                self.send(reply)?;
            },
            ServerToClientMsg::QueryTerminalSize => {
                self.connection_geometry.reported = None;
                self.refresh_geometry()?;
            },
            // Recovery reattaches to the session's current name.
            ServerToClientMsg::RenamedSession { name } => {
                self.session_renamed(name.as_str().to_owned());
            },
            // An initial ANSI repaint may already be queued before capability negotiation.
            ServerToClientMsg::Render { .. } => {},
            _ => {},
        }
        Ok(())
    }

    fn session_renamed(&mut self, name: String) {
        let machine = self.endpoint.machine();
        if let Some(old) = &self.args.session_name {
            self.bookmark_renames
                .follow(&self.paths, &machine, old, &name);
        }
        self.bookmark_checks
            .observe_running(|b| b.destination == machine && b.name == name);
        self.capture_pending = None;
        self.renamed_from = self.args.session_name.replace(name);
    }

    fn handle_frame(&mut self, frame: &[u8], now: impl Fn() -> Instant) -> Result<()> {
        if !self.connection_geometry.received_frame {
            self.handshake.begin_frames(&mut self.state)?;
            self.cancel_scroll_animations();
        }
        let settings = self.scroll_settings();
        let cell_height = self.cache.metrics().height;
        let received_at = now();
        let animations = &mut self.scroll_animations;
        let gliding = self.momentum.is_active();
        let mut scrolled = None;
        let applied =
            match self
                .selection
                .apply_frame_observed(&mut self.state, frame, |before, view| {
                    if gliding {
                        scrolled = Some(view.scroll());
                    }
                    animations.note_frame(before, view, settings, cell_height, received_at)
                }) {
                Ok(applied) => applied,
                Err(error) => {
                    self.cancel_scroll_animations();
                    return Err(error).context("apply native render frame");
                },
            };
        if let Some(scrolled) = scrolled {
            let target = self.scroll_target();
            let moved = target.is_some()
                && scrolled
                    .entries
                    .iter()
                    .any(|entry| self.pane_scroll_target(entry.pane.into()) == target);
            self.momentum.note_frame(target, moved);
        }
        #[cfg(target_os = "linux")]
        self.hide_app_text();
        self.recorder.frame(frame)?;
        let had_frame = std::mem::replace(&mut self.connection_geometry.received_frame, true);
        // A failed first ACK can now trigger recovery with the applied frame visible.
        // Keep the existing startup-error path when the ACK failure is fatal.
        if let Err(error) = self.send(ClientToServerMsg::RenderFrameAck { seq: applied.seq }) {
            // A server that detached the window once this frame was sent ended a working
            // attachment, not a startup.
            if let Some(ended) = self.server_end_after(&error) {
                return self.finish_server_end(ended);
            }
            self.connection_geometry.received_frame = had_frame;
            return Err(error);
        }
        if !had_frame {
            self.cursor_trail.reset();
            self.refresh_geometry()?;
            if self.opening_writes.is_named() {
                self.sender
                    .as_ref()
                    .context("missing active sender")?
                    .0
                    .lock()
                    .map_err(|_| anyhow!("native IPC sender lock poisoned"))?
                    .set_send_timeout(self.write_timeout)
                    .context("restore native IPC timeout after first repaint")?;
                self.opening_writes = Default::default();
            }
        }
        if !had_frame {
            self.start_prediction()?;
            self.sync_window_visibility()?;
        }
        self.reconcile_focus();
        self.predict_frame(applied.input_ack, received_at);
        // Recording and the ACK can block. Start the sweep when the frame is ready.
        self.sync_pane_metrics()?;
        self.present_frame(applied, now());
        self.indexed_startup = None;
        if !had_frame {
            self.initialize_local_bookmark();
        }
        #[cfg(target_os = "linux")]
        self.follow_app_keys()?;
        Ok(())
    }

    fn cursor_trail_enabled(&self) -> bool {
        self.settings.cursor_trail_enabled()
    }

    fn scroll_settings(&self) -> ScrollSettings {
        ScrollSettings {
            enabled: self.settings.smooth_scrolling_enabled(),
            duration: Duration::from_millis(u64::from(
                self.settings.scroll_animation_duration_ms(),
            )),
        }
    }

    fn momentum_settings(&self) -> (bool, f32) {
        (
            self.settings.scroll_momentum_enabled(),
            self.settings.scroll_momentum_friction_or_default(),
        )
    }

    /// Stops every scroll animation; the next draw releases the rows they held out.
    fn cancel_scroll_animations(&mut self) {
        if self.scroll_animations.is_active() {
            self.scroll_animations.cancel();
            self.pacer.schedule();
        }
    }

    fn configured_cursor_shape(&self) -> Option<CursorShape> {
        self.settings.cursor_style.map(|style| match style {
            yinz_types::input::native_terminal::CursorStyle::Block => CursorShape::Block,
            yinz_types::input::native_terminal::CursorStyle::Bar => CursorShape::Beam,
            yinz_types::input::native_terminal::CursorStyle::Underline => CursorShape::Underline,
        })
    }

    fn cursor_options(&self) -> CursorOptions {
        CursorOptions {
            shape: self.configured_cursor_shape(),
            blink: self.settings.cursor_blink,
            hollow: self.settings.cursor_unfocused_hollow_enabled() && !self.focused,
        }
    }

    /// Rebuilds only the cursor row when the effective cursor options moved
    /// away from `previous`. The scene draws the cursor, including its preedit
    /// position and hollow-under-selection colour, only on the cursor row, and
    /// nothing at all while the cursor is hidden.
    fn cursor_options_changed(&mut self, previous: CursorOptions) {
        if self.cursor_options() == previous {
            return;
        }
        if self.mark_pane_cursor() {
            self.pacer.schedule();
        }
        if self.state.cursor_is_visible() {
            self.retained.mark_row(self.state.cursor_position().0);
            self.pacer.schedule();
        }
    }

    /// Applies a window focus change (pinned source pointer.rs set_focused):
    /// a repeated value does nothing, otherwise focus is reported and only the
    /// cursor row is repainted when its options change.
    fn set_focused(&mut self, focused: bool) -> Result<()> {
        if self.focused == focused {
            return Ok(());
        }
        let previous = self.cursor_options();
        self.focused = focused;
        if focused {
            // Wayland cannot report minimization. Focus can make an earlier resize observable.
            self.configure_pending = true;
        } else {
            self.cancel_selection_drag();
        }
        if self.connection_geometry.received_frame {
            self.observe_cursor_trail(Instant::now(), self.shown_preedit().as_ref());
        }
        self.send(ClientToServerMsg::HostTerminalFocusChanged { focused })?;
        self.cursor_options_changed(previous);
        Ok(())
    }

    fn observe_cursor_trail(&mut self, now: Instant, preedit: Option<&Preedit>) -> bool {
        if !self.cursor_trail_enabled() {
            self.cursor_trail.reset();
            return false;
        }
        let Some(cursor) = self.cursor_grid() else {
            self.cursor_trail.reset();
            return false;
        };
        let selection = cursor.selection.and_then(LocalSelection::range);
        let context = RowContext::new(
            SceneInputs {
                state: cursor.state,
                phase: self.blink,
                paints: &self.paints,
                cursor: self.cursor_options(),
                hovered_link: None,
                preedit,
            },
            cursor.cache,
        )
        .with_contrast(self.retained.contrast())
        .with_selection(selection.as_ref());
        let (mut snapshot, draw_cursor) = context.cursor_trail_state();
        let grid = cursor.grid;
        // Use the effective cursor (including preedit) and the pane's paint clip.
        if snapshot.visible
            && let Some(area) = &cursor.pane_area
            && !area.covers.is_empty()
        {
            snapshot.visible = snapshot.visible_in_pane(grid, area, self.cache.metrics());
        }
        self.cursor_trail.observe_in_grid(snapshot, grid, true, now);
        draw_cursor && snapshot.visible
    }

    fn sample_cursor_trail(&mut self, now: Instant, preedit: Option<&Preedit>) -> bool {
        if self.connection_geometry.received_frame && self.observe_cursor_trail(now, preedit) {
            self.cursor_trail.sample(now, &mut self.trail_mesh)
        } else {
            self.trail_mesh.clear();
            false
        }
    }

    fn present_frame(&mut self, applied: FrameApplied, now: Instant) {
        self.reconcile_tabs(now);
        self.retained.mark(&applied.damage);
        if applied.cleared {
            self.cursor_trail.reset();
        }
        self.observe_cursor_trail(now, self.shown_preedit().as_ref());
        if let Some(title) = self.state.take_title()
            && let Some(surfaces) = &self.surfaces
        {
            surfaces
                .window
                .set_title(title.as_deref().unwrap_or("Yinz"));
        }
        if self.state.take_bells() > 0 {
            self.request_attention();
        }
        for (target, text) in self.state.take_copied_text() {
            self.write_clipboard(target, text);
        }
        self.pacer.schedule();
    }

    /// Mark the window for whoever is looking at another one. It does nothing while focused.
    fn request_attention(&mut self) {
        #[cfg(test)]
        {
            self.requests.hooks.attention += 1;
        }
        if let Some(surfaces) = &self.surfaces {
            surfaces
                .window
                .request_user_attention(Some(winit::window::UserAttentionType::Informational));
        }
    }

    /// Open the session `target` asks for beside the current one: a local one through `stage`, or
    /// one on the window's own SSH host. A forwarded window never calls `stage`, so it cannot open
    /// a local session of the same name.
    fn begin_switch(
        &mut self,
        target: SessionConnection,
        stage: impl FnOnce(&Self, u64, SessionConnection, String) -> Result<PendingSwitch>,
    ) {
        let on_host = match &self.endpoint {
            session::Endpoint::Forwarded(Some(host)) if self.hooks.is_some() => Some(host.clone()),
            _ => None,
        };
        let destination = match (&target.name, &on_host) {
            (Some(name), Some(host)) => format!("{host} / {name}"),
            (Some(name), None) => name.to_string(),
            (None, Some(host)) => format!("a new session on {host}"),
            (None, None) => "a new session".to_owned(),
        };
        if let Some(pending) = &self.pending_switch {
            // A prepared switch shows no notice, so only the log can say why nothing happened.
            log::warn!(
                "ignoring a switch to {destination}: one to {} is pending",
                pending.label()
            );
            return;
        }
        let id = self.next_connection_id;
        self.next_connection_id += 1;
        let staged = match (&self.endpoint, on_host) {
            (_, Some(host)) => PendingSwitch::stage_on_host(self, id, host, target),
            (session::Endpoint::Local, None) => stage(self, id, target, destination.clone()),
            // Without the host or a way to reach it, this window cannot prepare another forward.
            (session::Endpoint::Forwarded(_), None) => Err(match &target.name {
                Some(name) => anyhow!(
                    "Open a fresh forward to the destination on the same remote host, or use {}.",
                    self.endpoint.ansi_attach(name.as_str())
                ),
                None => anyhow!(
                    "Create a new session on the same remote host and open a fresh forward to it."
                ),
            }),
        };
        match staged {
            Ok(pending) => {
                self.switch_notice = None;
                self.capture_pending = None;
                self.pending_switch = Some(pending);
                self.pacer.schedule();
            },
            Err(error) => self.show_switch_notice(&destination, &error),
        }
    }

    /// The grid a staged attachment opens at: `measured`, or the last one measured.
    fn switch_grid(&self, measured: Option<Geometry>) -> Size {
        self.connection_geometry
            .switch_grid(measured.or(self.last_measured_geometry))
    }

    fn show_switch_notice(&mut self, destination: &str, error: &anyhow::Error) {
        log::error!("could not switch native window to {destination}: {error:#}");
        self.bookmark_checks.notice = None;
        self.switch_notice = Some(switch_notice(destination, error));
        self.pacer.schedule();
    }

    fn can_show_cleanup_notice(&self) -> bool {
        self.pending_switch.is_none() && self.connection_geometry.received_frame
    }

    fn dismiss_switch_notice(&mut self) -> bool {
        let had_notice = self.switch_notice.take().is_some();
        if had_notice {
            self.pacer.schedule();
        }
        had_notice
    }

    fn retire_updates(&mut self, id: u64) {
        if let Some(updates) = &mut self.updates {
            updates.retire(id);
        }
    }

    fn receive_switch(&mut self, id: u64, now: Instant) -> Result<()> {
        let Some(recovering) = self
            .pending_switch
            .as_ref()
            .filter(|pending| pending.id == id)
            .map(|pending| pending.attempt.is_some())
        else {
            return Ok(());
        };
        // A switch can deliver the window's first repaint before the timer is checked.
        if self.indexed_startup.is_some() {
            self.duration_elapsed(now)?;
        }
        if self.stop_if_cancelled() || self.expire_pending(now) {
            return Ok(());
        }
        // A fresh first frame waits for commit. A live bookmark keeps processing background traffic.
        if let Some(pending) = &mut self.pending_switch
            && let Some(mut preparation) = pending.prepare.take_if(|p| p.ready())
        {
            let result = match &mut preparation.first {
                Some(first) if first.needs_ack().is_none() => first.receive_background(
                    pending,
                    &self.paints,
                    &self.paths,
                    &mut self.bookmark_renames,
                    None,
                ),
                _ => Ok(None),
            };
            pending.prepare = Some(preparation);
            let attention = std::mem::take(&mut pending.attention);
            match result {
                Ok(Some(list)) => self.retain_bookmarks(&list),
                Ok(None) => {},
                Err(error) => self.pending_failed(error, now),
            }
            if attention {
                self.request_attention();
            }
            return Ok(());
        }
        let geometry = match self.live_geometry()? {
            // A recovery reports the geometry last measured when no surface can be measured,
            // so the session always learns the window's grid and cell size.
            None if recovering => self.last_measured_geometry,
            geometry => geometry,
        };
        let size = self.switch_grid(geometry);
        let cell = self.cache.metrics();
        let pending = self
            .pending_switch
            .as_mut()
            .context("poll pending native switch")?;
        let was_opening = pending.opening.is_some();
        let polled = pending.poll(
            size,
            cell,
            &self.paints,
            self.updates.as_mut(),
            &self.requests.shutdown,
        );
        if self.stop_if_cancelled() {
            return Ok(());
        }
        let pending = self
            .pending_switch
            .as_mut()
            .context("poll pending native switch")?;
        let mut first = match polled {
            // The destination hears nothing of a held frame: no acknowledgement, focus or geometry.
            Ok(StagedUpdate::Frame(first)) => match &mut pending.prepare {
                Some(preparation) => {
                    preparation.hold(first);
                    return Ok(());
                },
                None => *first,
            },
            Ok(StagedUpdate::Renamed(name)) => {
                self.bookmark_renames.follow(
                    &self.paths,
                    &pending.endpoint().machine(),
                    &pending.destination,
                    &name,
                );
                pending.destination.clone_from(&name);
                if pending.attempt.is_some() {
                    self.args.session_name = Some(name);
                    self.pacer.schedule();
                }
                return Ok(());
            },
            Ok(StagedUpdate::Exit(reason)) => {
                // Keep the attempt for release_attachment so parked tunnels close alongside it.
                self.finish_recovery_end(Ok(reason));
                return Ok(());
            },
            Ok(StagedUpdate::Waiting) => {
                if was_opening && pending.opening.is_none() {
                    self.pacer.schedule();
                }
                return Ok(());
            },
            Err(error) => {
                self.pending_failed(error, now);
                return Ok(());
            },
        };
        let mut pending = self
            .pending_switch
            .take()
            .context("finish pending native switch")?;
        let suppress_keys = match self.check_switch_input(&pending) {
            Ok(suppress) => suppress,
            Err(reason) => {
                self.pending_switch = Some(pending);
                self.pending_failed(anyhow!(reason), now);
                return Ok(());
            },
        };
        let _interrupt = match self.confirm_switch(
            &mut pending,
            &mut first,
            geometry,
            session_requests::Confirmation::Opening,
        ) {
            Ok(guard) => guard,
            Err(error) => {
                self.pending_switch = Some(pending);
                self.pending_failed(error, now);
                return Ok(());
            },
        };
        self.adopt_pending(pending, first, geometry, size, now, suppress_keys)
    }

    fn finish_recovery_end(&mut self, outcome: Result<ExitReason>) {
        if self.stop_if_recovery_cancelled() {
            return;
        }
        let reason = match outcome {
            Ok(ExitReason::Error(message)) => {
                self.stop_recovery(session::exit_error(message));
                return;
            },
            Err(error) => {
                self.stop_recovery(error);
                return;
            },
            Ok(reason) => reason,
        };
        self.recovery = None;
        self.error = self.finish_attachment(reason).err();
        self.release_error_window_state();
        self.exit_requested = true;
    }

    /// Make a staged destination, a switch or a recovery attempt, the active attachment
    /// once its full first frame was applied and confirmed.
    fn adopt_pending(
        &mut self,
        mut pending: PendingSwitch,
        first: SwitchFrame,
        geometry: Option<Geometry>,
        size: Size,
        now: Instant,
        suppress_keys: bool,
    ) -> Result<()> {
        if self.switch_cancelled() {
            self.pending_switch = Some(pending);
            self.stop_if_cancelled();
            return Ok(());
        }
        if let FrameOrigin::First(bytes, _) = &first.origin
            && let Err(error) = self.recorder.frame(bytes)
        {
            self.retire_updates(pending.id);
            return Err(error);
        }
        let previous = std::mem::replace(&mut self.state, first.state);
        let parked = pending.attempt.is_none()
            && pending.restart.is_none()
            && self.park_source(&pending, previous, now);
        if pending.remote.is_some() {
            self.bookmark_checks.invalidate_remote();
        }
        if self.switch_cancelled() {
            self.pending_switch = Some(pending);
            self.stop_if_cancelled();
            return Ok(());
        }
        self.abandon_restart();
        if !parked {
            self.retire_updates(self.connection_id);
        }
        if parked || suppress_keys {
            self.overlay_consumed_keys.extend(self.pane_keys.drain());
        }
        if pending.attempt.is_some() {
            // A recovery attempt brings its own forward. A source still attached beside it,
            // after a failed restart (#260), is detached and its forward released only once
            // the session closed the attachment, so the forward carries the detach rather
            // than ending with it unsent.
            self.pending_switch = Some(pending);
            self.release_source(Instant::now() + restart::FORWARD_RELEASE_LIMIT);
            if self.exit_requested {
                return Ok(());
            }
            pending = self
                .pending_switch
                .take()
                .context("recover the staged attachment")?;
        } else {
            self.adopt_machine(&mut pending, now);
        }
        self.requests.cancel();
        self.connection_id = pending.id;
        self.tabs = Default::default();
        self.endpoint = pending.endpoint();
        self.inventory_source = session_requests::Source::new(self.endpoint.machine());
        self.write_timeout = pending.write_timeout();
        self.opening_writes = Default::default();
        self.messages = Some(pending.messages);
        self.sender = pending.sender;
        self.handshake = pending.handshake;
        self.server_identity = pending.server_identity;
        if let Some(saver) = &mut self.screensaver {
            saver.reset();
        }
        self.indexed_startup = None;
        self.renamed_from = None;
        let machine = self.endpoint.machine();
        self.bookmark_checks
            .observe_running(|b| b.destination == machine && b.name == pending.destination);
        self.args.session_name = Some(pending.destination);
        if let Some(attempt) = &pending.attempt {
            self.adopted_recovery(attempt, now);
        }
        self.clear_selection();
        self.composition = Composition::new();
        self.empty_preedit = false;
        self.mouse_mode = pending.mouse_mode;
        self.pixel_motion = pending.pixel_motion;
        // The adopted attachment holds no pointer state for this client.
        self.last_mouse = None;
        // A failed restart's reconnect says the window was not updated and how to recover, as
        // does a remote successor's fallback once its recovery attempt lands (#260). A recovery
        // also names the switch that the loss dropped, and leaves a notice nobody dismissed yet.
        let (restarted, adopted, dropped, undismissed) = match pending.attempt {
            Some(_) => (
                self.restart_recovery.take(),
                self.adopted_notice.take(),
                self.take_dropped_switch_notice(),
                self.switch_notice.take(),
            ),
            None => (None, None, None, None),
        };
        let explained = pending
            .restart
            .as_ref()
            .or(restarted.as_ref())
            .map(restart::FailedRestart::notice)
            .or(adopted);
        self.switch_notice = match (explained, dropped) {
            (Some(explained), Some(dropped)) => Some(format!("{explained}\n{dropped}")),
            (explained, dropped) => explained.or(dropped).or(undismissed),
        };
        self.retained = RetainedScene::new();
        self.retained
            .set_contrast(self.settings.minimum_contrast_ratio());
        self.focus_preview.take();
        self.drawn_prediction = None;
        let applied = match first.origin {
            FrameOrigin::First(_, applied) => {
                self.connection_geometry = ConnectionGeometry::new(size, now);
                self.connection_geometry.reported = geometry;
                // From here on a failed write is a loss to recover from.
                self.connection_geometry.received_frame = true;
                self.start_prediction()?;
                self.predict_frame(applied.input_ack, now);
                Some(applied)
            },
            FrameOrigin::Live {
                geometry,
                prediction,
                input_ack,
                ..
            } => {
                self.connection_geometry = geometry;
                self.prediction.replace(prediction.map(|p| *p));
                self.sync_prediction_setting()?;
                self.predict_frame(input_ack, now);
                None
            },
        };
        self.connection_geometry.received_frame = true;
        if let Some(geometry) = geometry {
            self.last_measured_geometry = Some(geometry);
        }
        self.cursor_trail.reset();
        self.momentum.stop();
        self.scroll_animations.cancel();
        self.scroll_layer.clear();
        // One that this adoption begins is set once it is over.
        self.swipe = None;
        if let Some(surfaces) = &mut self.surfaces {
            surfaces.renderer.clear_images();
            surfaces.window.set_title(self.state.restore_title());
        }
        if let Some(applied) = applied {
            self.present_frame(applied, Instant::now());
        } else {
            self.reconcile_tabs(Instant::now());
            self.pacer.schedule();
        }
        // Only after promotion can a live reader handle a CLI switch as foreground input.
        let shown = ClientToServerMsg::HostTerminalShown {
            focused: self.focused,
        };
        let sender = &self.sender.as_ref().context("missing active sender")?.0;
        session::send_reply(sender, shown, self.write_timeout)
            .or_else(|error| self.write_failed(error))?;
        self.sync_cutout()?;
        self.sync_window_visibility()?;
        self.sync_pane_metrics()?;
        if pending.reload {
            self.reload()?;
        }
        if pending.attention {
            self.request_attention();
        }
        self.initialize_local_bookmark();
        Ok(())
    }

    fn switch_overlay(&mut self, size: (u32, u32), origin: (i32, i32)) -> Option<RowScene> {
        let margins = self.padding_layout().margins;
        let now = Instant::now();
        let recovery = self.recovery_overlay(now);
        self.drawn_recovery.clone_from(&recovery);
        let contact = self.contact_overlay(now);
        self.drawn_contact.clone_from(&contact);
        self.requests.reset_prompt_frame();
        let notice = if let Some(text) = self.startup_error.as_deref() {
            match &mut self.error_screen {
                ErrorScreen::RecoveryStopped { scroll, .. } => Notice::Stopped(text, scroll),
                _ => Notice::Startup(text),
            }
        } else if let Some(recovery) = recovery {
            // A staged recovery attempt never reads as a switch.
            Notice::Recovery(recovery)
        } else if let Some(picker) = &mut self.picker {
            picker.notice()
        } else if let Some(connecting) = &self.connecting {
            Notice::Text(&connecting.notice)
        } else if let Some(contact) = contact {
            let bookmark = self
                .switch_notice
                .as_deref()
                .and_then(|text| text.strip_suffix(bookmarks::DISMISS_HINT));
            Notice::Contact(contact, bookmark)
        } else if let Some(prompt) = self.requests.ssh_prompt() {
            prompt
        } else if let Some((text, _)) = &self.bookmark_checks.notice
            && self.can_show_cleanup_notice()
        {
            Notice::Text(text)
        } else if let Some(text) = self.switch_notice.as_deref() {
            Notice::Text(text)
        } else if let Some(failed) = self
            .pending_switch
            .as_ref()
            .and_then(|pending| pending.restart.as_ref())
            .or_else(|| {
                // A remote failed restart's reconnect beside its source (#260), borrowed by
                // field so the scene can use the cache.
                let staged = self
                    .pending_switch
                    .as_ref()
                    .is_some_and(|pending| pending.attempt.is_some());
                self.restart_recovery
                    .as_ref()
                    .filter(|_| staged && self.sender.is_some())
            })
        {
            Notice::Text(&failed.overlay)
        } else if let Some(pending) = self
            .pending_switch
            .as_ref()
            .filter(|pending| pending.prepare.is_none())
        {
            Notice::Pending {
                destination: pending.named(),
                input_source: self
                    .connection_geometry
                    .received_frame
                    .then_some(NamedSession {
                        host: match &self.endpoint {
                            session::Endpoint::Local => None,
                            session::Endpoint::Forwarded(host) => host.as_deref(),
                        },
                        session: self
                            .args
                            .session_name
                            .as_deref()
                            .unwrap_or("current session"),
                    }),
            }
        } else if !self.connection_geometry.received_frame {
            Notice::Text(
                "Waiting for the first repaint. Input will be available when the session appears.",
            )
        } else {
            return None;
        };
        Some(notice_scene(notice, &mut self.cache, size, origin, margins))
    }

    /// Rebuild the changed rows of the grid, and of the panes drawn from their own cells, for a
    /// window of this size. `None` if it has no pixels: it draws nothing and keeps its damage.
    fn refresh_rows(&mut self, size: Option<(u32, u32)>) -> Result<Option<RefreshedRows>> {
        self.mark_prediction();
        let preedit = self.shown_preedit();
        self.retained.set_selection(self.selection.range());
        // Synced every frame: a fresh RetainedScene (startup, session switch)
        // starts opaque, and set_transparency rebuilds rows only on a change.
        self.retained
            .set_transparency(self.effective_transparency());
        // Synced every frame (pinned source draw.rs) because a fresh
        // RetainedScene, at startup or after a session switch, starts off.
        self.retained
            .set_contrast(self.settings.minimum_contrast_ratio());
        let cursor = self.cursor_options();
        // Rows an animation or a pane surface draws in its own layer stay out of the retained
        // scene meanwhile.
        let panes = if let Some(size) = drawable_size(size) {
            let origin = self.content_origin(size);
            let band = self
                .padding_layout()
                .band_origin(origin, self.cache.metrics());
            let edges = self.button_edges();
            let places = self.button_places(band, size, origin);
            self.retained.set_buttons(edges, places);
            let measured = self.measured_metrics();
            let panes =
                self.refresh_pane_surfaces(preedit.as_ref(), size, origin, band, Instant::now());
            if self.measured_metrics() != measured {
                self.sync_pane_metrics()?;
            }
            panes
        } else {
            Vec::new()
        };
        // Preparing the panes can drop the one with the cursor, and its prediction with it.
        self.mark_prediction();
        let preedit = self.shown_preedit();
        let base_preedit = preedit.as_ref().filter(|_| self.cursor_surface().is_none());
        let size = refresh_drawable(
            size,
            &mut self.retained,
            SceneInputs {
                state: &self.state,
                phase: self.blink,
                paints: &self.paints,
                cursor,
                hovered_link: None,
                preedit: base_preedit,
            },
            &mut self.cache,
        );
        Ok(size.map(|size| RefreshedRows {
            size,
            panes,
            preedit,
        }))
    }

    // Pane overlays and animations stay on the live frame. They prevent saving
    // it, but leave the bar clickable and can be covered by a warm preview.
    fn tab_paint(&self, obscured: bool, preedit: Option<&Preedit>, animated: bool) -> TabPaint {
        TabPaint {
            bar_visible: !obscured,
            capture: !obscured
                && !animated
                && preedit.is_none()
                && self.drawn_prediction.is_none()
                && !self.has_local_selection()
                && !self.state.geometry().panes.iter().any(|pane| pane.popup()),
        }
    }

    /// Draw the session into the window's back buffer, or into one side of a swipe. `None` if there
    /// is nothing to draw on.
    fn paint(&mut self, side: Option<SwipeSide>) -> Result<Option<Painted>> {
        self.place_background();
        let geometry = self.live_geometry()?;
        let size = self.surfaces.as_ref().map(Surfaces::size);
        let Some(RefreshedRows {
            size,
            panes,
            preedit,
        }) = self.refresh_rows(size)?
        else {
            return Ok(None);
        };
        let base_preedit = preedit.as_ref().filter(|_| self.cursor_surface().is_none());
        let scrolling = self.build_scroll_layer(Instant::now(), base_preedit);
        let origin = self.content_origin(size);
        let band = self
            .padding_layout()
            .band_origin(origin, self.cache.metrics());
        let mut margins = self.padding_margins(size, origin);
        if let Some(band) = band {
            margins.extend(self.band_fill(band, size, origin));
        }
        margins.extend(self.button_margins(band, size, origin));
        let now = Instant::now();
        let grid = geometry.map(|geometry| geometry.grid);
        let splash = self.splash_scene(now, grid, size, origin);
        let notice = if splash.is_none() {
            self.switch_overlay(size, band.map_or(origin, Band::notice_origin))
        } else {
            None
        };
        let splash = splash.or_else(|| {
            self.screensaver_scene(now, grid, size, origin, side.is_some() || notice.is_some())
        });
        let focus = if splash.is_none() && notice.is_none() {
            self.focus_outline(Instant::now())
        } else {
            self.hide_focus_outline();
            None
        };
        let trail_active = self.sample_cursor_trail(Instant::now(), preedit.as_ref());
        let pane_cursor = self.pane_cursor_area();
        let tab = self.tab_paint(
            side.is_some() || splash.is_some() || notice.is_some(),
            preedit.as_ref(),
            scrolling || trail_active || focus.is_some(),
        );
        let capture = self.tabs.prepare(&self.state, size, tab.capture).is_some()
            && self.prepare_tab_capture(size, origin, band);
        let mut tab_display = TabDisplay::Obscured;
        // The pass borrows the window's state, so the surfaces leave it for the draw.
        let mut surfaces = self.surfaces.take();
        let pane_pass = self.pane_pass(&panes, size, origin, band);
        if let Some(pass) = &pane_pass {
            self.cut_out_panes(pass, &mut margins, origin);
        }
        #[cfg(target_os = "linux")]
        let pictures = self.app_pictures();
        #[cfg(not(target_os = "linux"))]
        let pictures = Vec::new();
        if let Some(surfaces) = &mut surfaces {
            self.tabs.retain(&mut surfaces.renderer, size);
            let snapshot = self
                .state
                .navigation()
                .filter(|nav| capture && surfaces.renderer.begin_tab(&nav.active, size));
            if snapshot.is_none() {
                surfaces.renderer.draw_into(side);
            }
            surfaces.renderer.draw_retained(
                &self.retained,
                self.cache.atlases(),
                size,
                Frame {
                    origin,
                    background: self.background.shown(),
                    band,
                    margins: &margins,
                    trail: trail_active.then_some(&self.trail_mesh),
                    focus: focus.as_ref(),
                    notice: notice.as_ref(),
                    splash: splash.as_deref(),
                    layer: scrolling.then_some(&self.scroll_layer),
                    panes: pane_pass.as_ref(),
                    pictures: &pictures,
                },
            );
            surfaces.renderer.draw_into(None);
            if tab.bar_visible {
                let preview = self
                    .tabs
                    .preview()
                    .filter(|id| surfaces.renderer.has_tab(id));
                tab_display = TabDisplay::visible(preview);
                self.tabs.copy_tab(
                    preview,
                    snapshot.map(|nav| nav.active.as_str()),
                    &self.paints,
                    |id, indicator| surfaces.renderer.show_tab(id, indicator),
                );
            }
        }
        drop((pane_pass, pictures));
        self.surfaces = surfaces;
        Ok(Some(Painted {
            tab_display,
            size,
            origin,
            band,
            splash: splash.is_some(),
            notice,
            pane_cursor,
            moving: trail_active || scrolling,
        }))
    }

    fn draw(&mut self) -> Result<()> {
        self.retire_swipe(Instant::now());
        let side = self.swipe.is_some().then_some(SwipeSide::Incoming);
        let Some(Painted {
            tab_display,
            size,
            origin,
            band,
            splash,
            notice,
            pane_cursor,
            moving,
        }) = self.paint(side)?
        else {
            return Ok(());
        };
        if let (Some(swipe), Some(surfaces)) = (&mut self.swipe, &mut self.surfaces) {
            let (outgoing, incoming) = swipe.columns(Instant::now(), self.pacer.interval(), size.0);
            surfaces.renderer.draw_swipe(outgoing, incoming);
        }
        if let Some(surfaces) = &mut self.surfaces {
            let metrics = self.cache.metrics();
            let area = pane_cursor.unwrap_or_else(|| {
                let (row, col) = self.state.cursor_position();
                compact_panes::CursorArea {
                    place: (
                        (col as u32 * metrics.width) as i32,
                        (row as u32 * metrics.height) as i32,
                    ),
                    cell: (metrics.width, metrics.height),
                    row,
                }
            });
            let grid_y = match band {
                Some(band) if area.row < band.rows as usize => band.grid_y(area.row as u32),
                _ => origin.1,
            };
            surfaces.window.set_ime_cursor_area(
                winit::dpi::PhysicalPosition::new(origin.0 + area.place.0, grid_y + area.place.1),
                winit::dpi::PhysicalSize::new(area.cell.0, area.cell.1),
            );
            surfaces.window.pre_present_notify();
            surfaces
                .surface
                .swap_buffers(&surfaces.context)
                .context("present native terminal frame")?;
            let presented = Instant::now();
            self.present_tab(tab_display);
            self.pacer.drawn(presented);
            self.frame_presented(presented, splash, notice.as_ref())?;
            if moving || self.swipe.is_some() {
                self.pacer.schedule();
            }
        }
        Ok(())
    }
    /// Draws the moving rows of every running scroll animation into the scroll layer; returns
    /// whether one is running.
    fn build_scroll_layer(&mut self, now: Instant, preedit: Option<&Preedit>) -> bool {
        if !self.scroll_animations.is_active() {
            self.scroll_layer.clear();
            return false;
        }
        let cursor = self.cursor_options();
        let edges = self.button_edges();
        self.scroll_animations.build_layer(
            &mut self.scroll_layer,
            SceneInputs {
                state: &self.state,
                phase: self.blink,
                paints: &self.paints,
                cursor,
                hovered_link: None,
                preedit,
            },
            &mut self.cache,
            self.retained.transparency(),
            self.retained.contrast(),
            edges,
            self.retained.all_images(),
            now,
        );
        true
    }

    /// Retires finished scroll animations; a running one keeps the window redrawing.
    fn advance_scroll_animations(&mut self, now: Instant) {
        if !self.scroll_animations.is_active() {
            return;
        }
        self.scroll_animations.retire(now);
        self.pacer.schedule();
    }

    /// Close an established window, saving its current physical size for the next launch.
    fn close_window(&mut self, size: Option<(u32, u32)>) -> Result<()> {
        if self.recovery_blocks_input() {
            self.cancel_recovery();
        }
        if let Some(size) = size {
            let path = window_state_path(&self.paths);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .context("create native window state directory")
                    .non_fatal();
            }
            let bytes = serde_json::to_vec(&size).context("encode native window size")?;
            std::fs::write(path, bytes)
                .context("remember native window size")
                .non_fatal();
        }
        Ok(())
    }

    fn event(&mut self, event: WindowEvent, exit: impl FnOnce()) -> Result<()> {
        self.event_at(event, Instant::now(), exit)
    }

    #[cfg(target_os = "linux")]
    fn event_at(&mut self, event: WindowEvent, now: Instant, exit: impl FnOnce()) -> Result<()> {
        self.interrupt_momentum(&event);
        let moved = match self.route_to_app(&event, now)? {
            app_pointer::Route::Taken => {
                // The pointer is over an app, or has left it.
                self.momentum.stop();
                self.scroll = ScrollAccumulator::default();
                return Ok(());
            },
            app_pointer::Route::Session => None,
            app_pointer::Route::SessionAt(at) => Some(std::mem::replace(&mut self.pointer, at)),
        };
        let result = self.session_event(event, now, exit);
        if let Some(pointer) = moved {
            self.pointer = pointer;
        }
        result?;
        self.settle_app_pointer()
    }

    #[cfg(not(target_os = "linux"))]
    fn event_at(&mut self, event: WindowEvent, now: Instant, exit: impl FnOnce()) -> Result<()> {
        self.interrupt_momentum(&event);
        self.session_event(event, now, exit)
    }

    /// An event that no app in a pane takes.
    fn session_event(
        &mut self,
        event: WindowEvent,
        now: Instant,
        exit: impl FnOnce(),
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
        ) {
            self.pacing_monitor = None;
        }
        if let WindowEvent::ModifiersChanged(modifiers) = event {
            // A partial trackpad scroll must not count toward a text size step or vice versa.
            if wheel_resizes_text(self.modifiers) != wheel_resizes_text(modifiers.state()) {
                self.scroll.y = 0.0;
            }
            self.modifiers = modifiers.state();
            self.alt_keys = keyboard::AltKeys::of(&modifiers);
            return self.send_modifiers_if_ready();
        }
        // Followed without a session too, for the one that attaches next.
        match &event {
            WindowEvent::Occluded(occluded) => {
                self.window_visibility.occluded(*occluded);
                return self.sync_window_visibility();
            },
            WindowEvent::Focused(focused) => {
                self.window_visibility.focused(*focused, self.x11, now);
                self.sync_window_visibility()?;
            },
            _ => {},
        }
        if self.startup_error.is_some() {
            return self.startup_error_event(event, exit);
        }
        let pane_ready = self.pane_ready();
        let saver_visible = self.saver_display != SaverDisplay::Hidden;
        match event {
            WindowEvent::CloseRequested if self.picker.is_some() || self.connecting.is_some() => {
                self.cancel_connecting(exit);
            },
            WindowEvent::CloseRequested => {
                if !self.cancel_reopen() {
                    self.close_window(self.surfaces.as_ref().map(Surfaces::size))?;
                }
                exit();
            },
            WindowEvent::Resized(_) => {
                self.configure_pending = true;
                if let Some(opening) = &mut self.opening {
                    opening.placement_signal(Instant::now());
                    if opening.backend == WindowBackend::Wayland
                        && let OpeningPhase::Placement { correction, .. } = &mut opening.phase
                        && let Some(surfaces) = &self.surfaces
                    {
                        correction.observe_wayland_grant(
                            surfaces.window.inner_size(),
                            surfaces.window.scale_factor(),
                        );
                    }
                }
                self.window_resized(Instant::now())?;
            },
            WindowEvent::Moved(_) => {
                self.configure_pending = true;
                if let Some(opening) = &mut self.opening {
                    opening.placement_signal(Instant::now());
                }
            },
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                mut inner_size_writer,
            } => {
                self.configure_pending = true;
                if let Some(opening) = &mut self.opening {
                    opening.placement_signal(Instant::now());
                    if opening.backend == WindowBackend::X11
                        && let Some(surfaces) = &self.surfaces
                    {
                        let size = surfaces.window.inner_size();
                        if size.width > 0 && size.height > 0 {
                            inner_size_writer
                                .request_inner_size(size)
                                .context("keep the opening X11 extent through monitor placement")?;
                        }
                    }
                    self.update_fonts(self.zoom, scale_factor);
                } else {
                    self.change_scale(self.zoom, scale_factor)?;
                }
            },
            WindowEvent::RedrawRequested => self.draw()?,
            WindowEvent::Focused(focused) => {
                // Window focus says nothing about moves still in flight on this attachment.
                if self.focus_expiry().is_some() {
                    self.hide_focus_outline();
                    self.pacer.schedule();
                }
                // Focus, tabs or hover may change on the server while the window is unfocused.
                self.last_mouse = None;
                if !focused {
                    self.scroll = ScrollAccumulator::default();
                }
                self.set_focused(focused)?;
            },
            // The session's state may change while the pointer is outside.
            WindowEvent::CursorEntered { .. } => self.last_mouse = None,
            WindowEvent::CursorLeft { .. } => {
                self.last_mouse = None;
                self.scroll = ScrollAccumulator::default();
                // Otherwise what the pointer was on stays hovered, like the tooltip in a tab bar.
                if self
                    .state
                    .negotiated(yinz_types::render_negotiation::POINTER_LEAVE)
                {
                    self.send_after_mouse(ClientToServerMsg::PointerLeft)?;
                }
            },
            WindowEvent::Ime(event)
                if self.discard_ime
                    || (self.awaiting_live_presentation && self.picker.is_none()) =>
            {
                // An empty preedit can precede the old commit, even across a buffer swap.
                self.discard_ime = matches!(event, winit::event::Ime::Preedit(..));
            },
            WindowEvent::Ime(event) if pane_ready => {
                if matches!(&event, winit::event::Ime::Preedit(text, _) if !text.is_empty()) {
                    self.record_activity(now, false);
                }
                // winit can send an empty preedit immediately before a commit in this batch.
                self.empty_preedit =
                    matches!(&event,winit::event::Ime::Preedit(text,_) if text.is_empty());
                match self.composition.ime(event) {
                    Reaction::Commit(chars) => {
                        if !chars.is_empty() && !self.record_activity(now, true) {
                            self.type_text(chars)?;
                        }
                        self.composition_changed(now);
                    },
                    Reaction::Redraw => self.composition_changed(now),
                    Reaction::Nothing => {},
                }
            },
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => self.picker_text(&text),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                let press = keyboard::Press::of(
                    &event,
                    self.modifiers,
                    keyboard::option_acts_as_alt(
                        Platform::current(),
                        self.settings.macos_option_as_alt.unwrap_or_default(),
                        self.alt_keys,
                    ),
                );
                self.dispatch_key(
                    event.physical_key,
                    event.state,
                    is_synthetic,
                    event.repeat,
                    &press,
                    now,
                )?;
            },
            WindowEvent::CursorMoved { position, .. } => {
                self.record_activity(now, false);
                self.pointer = (position.x, position.y);
                let target = self.scroll_target();
                self.scroll.follow(target);
                self.momentum.follow(target);
                if !pane_ready || saver_visible {
                    self.last_mouse = None;
                    return Ok(());
                }
                if self.buttons.0 && self.local_left_press {
                    if self.selection_dragging() {
                        self.extend_selection();
                    }
                } else if self.mouse_mode {
                    self.mouse(MouseEventType::Motion, (false, false, false, false))?;
                }
            },
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                let middle_paste = button == MouseButton::Middle
                    && pressed
                    && self.settings.middle_click_paste_enabled();
                let was_local =
                    button == MouseButton::Left && std::mem::take(&mut self.local_left_press);
                if button == MouseButton::Left && !pressed {
                    self.buttons.0 = false;
                }
                if button == MouseButton::Left && (pressed || !pane_ready) {
                    self.cancel_selection_drag();
                }
                let pane_ready = pane_ready
                    && (!self
                        .state
                        .negotiated(yinz_types::render_negotiation::PANE_GRIDS)
                        || self.state.pane_grids.is_some());
                self.record_activity(now, middle_paste && pane_ready);
                if (!pane_ready || saver_visible) && pressed {
                    self.buttons_pressed_before_repaint.insert(button);
                    return Ok(());
                }
                let pressed_before_repaint = self.buttons_pressed_before_repaint.remove(&button);
                if !pane_ready || (!pressed && pressed_before_repaint) {
                    return Ok(());
                }
                match button {
                    MouseButton::Left => self.buttons.0 = pressed,
                    MouseButton::Right => self.buttons.1 = pressed,
                    MouseButton::Middle => self.buttons.2 = pressed,
                    _ => {},
                }
                let left_press = button == MouseButton::Left && pressed;
                let link = if left_press
                    && self.modifiers.control_key()
                    && self.settings.open_links_enabled()
                {
                    self.link_under_pointer()
                } else {
                    None
                };
                let select = left_press && (self.modifiers.shift_key() || !self.mouse_mode);
                if link.is_some() || select {
                    self.local_left_press = true;
                    self.last_mouse = None;
                    if self.preview_visible {
                        // Only a fresh press after presentation may act on live cells.
                        self.dismiss_tab_preview();
                    } else if let Some(link) = link {
                        open_link(&link.uri);
                    } else {
                        self.start_selection();
                    }
                } else if !pressed && was_local {
                    self.last_mouse = None;
                    if self.selection_dragging() {
                        self.finish_selection();
                    }
                } else if middle_paste {
                    self.paste_from(self.middle_click_target)?;
                } else if self.mouse_mode {
                    if left_press {
                        self.tie_copy_to_highlight();
                    }
                    // Grid transitions identify one button. Motion still reports all held buttons.
                    let held = self.buttons;
                    if !pressed
                        || self
                            .state
                            .negotiated(yinz_types::render_negotiation::PANE_GRIDS)
                    {
                        self.buttons = (
                            button == MouseButton::Left,
                            button == MouseButton::Right,
                            button == MouseButton::Middle,
                        );
                    }
                    let result = self.mouse(
                        if pressed {
                            MouseEventType::Press
                        } else {
                            MouseEventType::Release
                        },
                        (false, false, false, false),
                    );
                    self.buttons = held;
                    result?;
                }
            },
            WindowEvent::MouseWheel { delta, phase, .. } if pane_ready && !saver_visible => {
                self.record_activity(now, false);
                // A frame can put another pane under a pointer that stands still.
                let target = self.scroll_target();
                self.scroll.follow(target);
                let metrics = self.cache.metrics();
                if let MouseScrollDelta::PixelDelta(by) = delta
                    && self.generates_momentum()
                {
                    // Alt goes from prompt to prompt, and Ctrl resizes the text.
                    if self.modifiers.control_key() || self.modifiers.alt_key() {
                        self.momentum.stop();
                    } else {
                        let touch = Touch {
                            phase,
                            lines: by.y / f64::from(metrics.height),
                            at: now,
                            target,
                            friction: f64::from(
                                self.settings.scroll_momentum_friction_or_default(),
                            ),
                        };
                        self.momentum.touch(touch, self.pacer.interval());
                    }
                }
                let (x, y) = self
                    .scroll
                    .steps(delta, metrics.width as f64, metrics.height as f64);
                // Wheel directions are separate events: the server handles only one
                // direction per event, so combining axes would lose horizontal steps.
                let counted = matches!(delta, MouseScrollDelta::PixelDelta(_))
                    && !self.modifiers.control_key()
                    && !self.modifiers.alt_key();
                let steps = if counted {
                    self.scroll_lines(y)?;
                    0
                } else {
                    y.abs()
                };
                for _ in 0..steps {
                    if wheel_resizes_text(self.modifiers) {
                        // Never pass Ctrl+wheel through as a layout resize, even on a popup.
                        self.last_mouse = None;
                        self.change_pane_text_size(if y > 0 {
                            PaneTextSize::Larger
                        } else {
                            PaneTextSize::Smaller
                        })?;
                    } else {
                        self.mouse(MouseEventType::Press, (y > 0, y < 0, false, false))?;
                    }
                }
                for _ in 0..x.abs() {
                    self.mouse(MouseEventType::Press, (false, false, x < 0, x > 0))?;
                }
            },
            WindowEvent::MouseWheel { .. } => self.momentum.stop(),
            _ => {},
        }
        Ok(())
    }
    /// Error windows can be dismissed with Esc or close. A stopped recovery also scrolls.
    fn startup_error_event(&mut self, event: WindowEvent, exit: impl FnOnce()) -> Result<()> {
        match event {
            WindowEvent::CloseRequested => exit(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed => {
                self.startup_error_key(&event.logical_key, event.repeat, Instant::now(), exit)
            },
            WindowEvent::Resized(_) => self.resize()?,
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.change_scale(self.zoom, scale_factor)?
            },
            WindowEvent::RedrawRequested => self.draw()?,
            _ => {},
        }
        Ok(())
    }

    /// Error screens appearing mid-typing require a fresh Esc. A recovery's stop screen also
    /// ignores an early press so the diagnostic remains visible.
    fn startup_error_key(&mut self, key: &Key, repeat: bool, now: Instant, exit: impl FnOnce()) {
        let armed = match &mut self.error_screen {
            ErrorScreen::Startup => true,
            ErrorScreen::ConnectionLost => !repeat,
            ErrorScreen::RecoveryStopped {
                scroll,
                presented_at,
            } => {
                let first = match key {
                    Key::Named(NamedKey::ArrowUp) => scroll.first.saturating_sub(1),
                    Key::Named(NamedKey::ArrowDown) => {
                        scroll.first.saturating_add(1).min(scroll.max)
                    },
                    Key::Named(NamedKey::Home) => 0,
                    Key::Named(NamedKey::End) => scroll.max,
                    _ => scroll.first,
                };
                if scroll.first != first {
                    scroll.first = first;
                    self.pacer.schedule();
                }
                !repeat
                    && presented_at.is_some_and(|at| now >= at + recovery::RECOVERY_CANCEL_ARMING)
            },
        };
        if *key == Key::Named(NamedKey::Escape) && armed {
            exit();
        }
    }

    #[cfg(any(test, feature = "attachment-test-support"))]
    fn key_pressed(&mut self, press: &keyboard::Press, repeat: bool) -> Result<()> {
        self.key_pressed_at(press, repeat, Instant::now())
    }

    fn dispatch_key(
        &mut self,
        physical: PhysicalKey,
        state: ElementState,
        synthetic: bool,
        repeat: bool,
        press: &keyboard::Press,
        now: Instant,
    ) -> Result<()> {
        if synthetic {
            return Ok(());
        }
        if state == ElementState::Released || !repeat {
            self.overlay_consumed_keys.remove(&physical);
            self.pane_keys.remove(&physical);
        }
        if state == ElementState::Released {
            return Ok(());
        }
        self.momentum.stop();
        if self.picker.is_some() || self.connecting.is_some() {
            self.overlay_consumed_keys.insert(physical);
            let mut exit = false;
            self.picker_key(&press.logical, || exit = true)?;
            self.exit_requested |= exit;
            return Ok(());
        }
        if self.ssh_prompt_key(press, repeat, now) {
            self.overlay_consumed_keys.insert(physical);
            return Ok(());
        }
        // A held key whose press or repeat was discarded stays local across the swap.
        if self.recovery_blocks_input() || !self.startup_allows_input() {
            self.overlay_consumed_keys.insert(physical);
        } else if self.overlay_consumed_keys.contains(&physical) {
            return Ok(());
        }
        if !self.overlay_consumed_keys.contains(&physical) {
            self.pane_keys.insert(physical);
        }
        self.pane_press(press, repeat, now, Some(physical))
    }

    #[cfg(any(test, feature = "attachment-test-support"))]
    fn key_pressed_at(
        &mut self,
        press: &keyboard::Press,
        repeat: bool,
        now: Instant,
    ) -> Result<()> {
        self.pane_press(press, repeat, now, None)
    }

    fn pane_press(
        &mut self,
        press: &keyboard::Press,
        repeat: bool,
        now: Instant,
        physical: Option<PhysicalKey>,
    ) -> Result<()> {
        if self.recovery_blocks_input() {
            self.recovery_key(press, repeat, now);
            return Ok(());
        }
        // Wait for the complete shortcut so the wake event cannot paste into a pane.
        if self.record_activity(now, !keyboard::is_modifier(press)) {
            if let Some(key) = physical {
                self.pane_keys.remove(&key);
                self.overlay_consumed_keys.insert(key);
            }
            return Ok(());
        }
        let escape = press.logical == Key::Named(NamedKey::Escape);
        if escape {
            // A retry can begin while the key that canceled the last switch is still held.
            if repeat && self.canceled_switch_escape {
                return Ok(());
            }
            if !repeat {
                self.canceled_switch_escape = false;
                // A failed restart's reconnect is the window's only way back to a live
                // attachment, so Esc never cancels it. A prepared switch shows no notice and leaves
                // Esc to the session. Under a contact notice all input is for the silent session,
                // Esc too, although the notice says that a switch is opening. Esc cancels it once
                // contact returns and the opening notice shows again.
                if press.modifiers.is_empty()
                    && self.contact_overlay(now).is_none()
                    && self.pending_switch.as_ref().is_some_and(|pending| {
                        pending.restart.is_none() && pending.prepare.is_none()
                    })
                    && self.reconnecting_beside_source().is_none()
                    && let Some(pending) = self.pending_switch.take()
                {
                    self.retire_updates(pending.id);
                    self.canceled_switch_escape = true;
                    self.pacer.schedule();
                    return Ok(());
                }
            }
            // Esc stays with the pane while the contact warning is visible.
            if !self.awaiting_live_presentation && self.contact_overlay(now).is_none() {
                if self.can_show_cleanup_notice() && self.bookmark_checks.notice.take().is_some() {
                    self.pacer.schedule();
                    return Ok(());
                }
                if self.dismiss_switch_notice() {
                    return Ok(());
                }
            }
        }
        #[cfg(target_os = "linux")]
        if self.pane_ready() && !keyboard::is_modifier(press) && self.attends_to_apps() {
            return self.type_press(press, repeat, now, physical);
        }
        self.press_in_turn(press, repeat, physical, Some(now))
    }

    /// Handle a key once all input before it is done. `composes` is when it was pressed, if it can
    /// still be a part of composed text.
    fn press_in_turn(
        &mut self,
        press: &keyboard::Press,
        repeat: bool,
        physical: Option<PhysicalKey>,
        composes: Option<Instant>,
    ) -> Result<()> {
        let pane_ready = self.pane_ready();
        // An app gets the window's shortcuts in Locked mode. Only keys that compose text stay here.
        let for_app = self.app_gets_shortcuts();
        if !for_app && press.logical == Key::Named(NamedKey::Insert) && press.modifiers.shift_key()
        {
            return self.paste();
        }
        let own = if for_app {
            None
        } else {
            self.window_key(press)
        };
        if let Some(key @ WindowKey::Bookmark) = own {
            return self.run_window_key(key, press, repeat, physical);
        }
        if pane_ready
            && let Some(now) = composes
            && self.compose_key(press, now)?
        {
            return Ok(());
        }
        if !for_app && pane_ready && self.text_size_key(press)? {
            return Ok(());
        }
        if let Some(key) = own {
            return self.run_window_key(key, press, repeat, physical);
        }
        if !for_app && window_shortcut(press).is_some_and(|key| key == "v") {
            return self.paste();
        }
        if !pane_ready {
            return Ok(());
        }
        if press.logical == Key::Named(NamedKey::Escape) {
            self.clear_selection();
        }
        self.send_press(press)
    }

    /// What this key does as a shortcut that concerns only the window.
    fn window_key(&self, press: &keyboard::Press) -> Option<WindowKey> {
        let pane_ready = self.pane_ready();
        if pane_ready && bookmarks::chord(press).is_some() {
            return Some(WindowKey::Bookmark);
        }
        if pane_ready && self.sizes_pane_text(press) {
            return None;
        }
        match window_shortcut(press)?.as_str() {
            "c" if pane_ready => self.selected_text().map(WindowKey::Copy),
            "+" | "=" => Some(WindowKey::Zoom((self.zoom * 1.1).min(4.0))),
            "-" | "_" => Some(WindowKey::Zoom((self.zoom / 1.1).max(0.25))),
            "0" | ")" => Some(WindowKey::Zoom(1.0)),
            _ => None,
        }
    }

    fn run_window_key(
        &mut self,
        key: WindowKey,
        press: &keyboard::Press,
        repeat: bool,
        physical: Option<PhysicalKey>,
    ) -> Result<()> {
        match key {
            WindowKey::Bookmark => {
                self.bookmark_key(press, repeat)?;
                if let Some(key) = physical {
                    self.overlay_consumed_keys.insert(key);
                }
            },
            WindowKey::Copy(text) => self.set_clipboard(text),
            WindowKey::Zoom(zoom) => self.change_scale(zoom, self.scale)?,
        }
        Ok(())
    }

    /// Send what this key types, in its turn.
    fn send_press(&mut self, press: &keyboard::Press) -> Result<()> {
        let Some(message) = keyboard::key_message(press) else {
            return Ok(());
        };
        self.clear_selection();
        self.pacer.schedule();
        #[cfg(target_os = "linux")]
        if self.gives_app_keys() {
            return self.send_typed(press, message);
        }
        self.send_input(message)
    }

    /// Type a key that is no shortcut of the window, whatever it is.
    fn type_key(&mut self, press: keyboard::Press) -> Result<()> {
        #[cfg(target_os = "linux")]
        if self.attends_to_apps() {
            return self.type_in_turn(paste::WaitingPress {
                press,
                repeat: false,
                physical: None,
                shortcut: false,
            });
        }
        self.send_press(&press)
    }

    /// Whether the window leaves its own shortcuts to an app. While the palette is open the client
    /// is in Locked mode too, but then the palette has the focus.
    fn app_gets_shortcuts(&self) -> bool {
        #[cfg(target_os = "linux")]
        let app = || self.shows_focused_app();
        // Only Linux has apps in panes.
        #[cfg(not(target_os = "linux"))]
        let app = || false;
        self.state.locked() && app()
    }

    fn type_text(&mut self, text: String) -> Result<()> {
        self.type_key(keyboard::typed_text(&text))
    }
    fn composition_changed(&mut self, now: Instant) {
        self.observe_cursor_trail(now, self.shown_preedit().as_ref());
        self.retained.mark_everything();
        self.mark_pane_scenes();
        self.pacer.schedule();
    }

    fn compose_key(&mut self, press: &keyboard::Press, now: Instant) -> Result<bool> {
        use crate::input::composition::Gate;
        let gate = self.composition.gate();
        if gate == Gate::Composing {
            return Ok(true);
        }
        if let Key::Dead(accent) = press.logical {
            match keyboard::dead_key_press(press) {
                keyboard::DeadKeyOutcome::Wait => {
                    self.composition.dead_key(accent);
                },
                keyboard::DeadKeyOutcome::Type(text) => {
                    self.composition.resolve();
                    self.type_text(text)?;
                },
            }
            self.composition_changed(now);
            return Ok(true);
        }
        if gate == Gate::Resolving {
            if keyboard::leaves_the_accent_pending(press) {
                return Ok(true);
            }
            self.composition.resolve();
            self.composition_changed(now);
            match keyboard::resolve_pending_accent(press) {
                keyboard::Resolution::Key => self.type_key(press.clone())?,
                keyboard::Resolution::Type(text) => self.type_text(text)?,
                keyboard::Resolution::TypeThenKey(text) => {
                    self.type_text(text)?;
                    self.type_key(press.clone())?;
                },
                keyboard::Resolution::Nothing => {},
            }
            return Ok(true);
        }
        if let Some(text) =
            keyboard::unidentified_text(press).or_else(|| keyboard::leftover_accent(press))
        {
            self.type_text(text)?;
            return Ok(true);
        }
        Ok(false)
    }
    // The first frame can be received while the splash is still on screen.
    // IME, physical keys and held modifiers all follow its presentation.
    fn startup_allows_input(&self) -> bool {
        !self.awaiting_live_presentation
    }

    fn pane_ready(&self) -> bool {
        self.connection_geometry.received_frame
            && self.startup_allows_input()
            && !self.recovery_blocks_input()
    }

    fn send_modifiers_if_ready(&self) -> Result<()> {
        if !self.startup_allows_input() || self.recovery_blocks_input() {
            return Ok(());
        }
        use yinz_types::keys::KeyModifier;
        let modifiers = [
            (self.modifiers.shift_key(), KeyModifier::Shift),
            (self.modifiers.control_key(), KeyModifier::Ctrl),
            (self.modifiers.alt_key(), KeyModifier::Alt),
            (self.modifiers.super_key(), KeyModifier::Super),
        ]
        .into_iter()
        .filter_map(|(held, modifier)| held.then_some(modifier))
        .collect();
        self.send(ClientToServerMsg::ModifiersHeld { modifiers })
    }

    /// Ctrl+Shift+V, Command+V and Shift+Insert: the regular clipboard.
    fn paste(&mut self) -> Result<()> {
        self.paste_from(ClipboardTarget::Regular)
    }
    fn paste_from(&mut self, target: ClipboardTarget) -> Result<()> {
        if !self.pane_ready() || self.record_activity(Instant::now(), true) {
            return Ok(());
        }
        if self.paste_waits() {
            self.paste_worker.hold_paste(self.connection_id, target);
            return Ok(());
        }
        self.read_paste(target, self.paste_worker.selection)
    }
    fn read_paste(&mut self, target: ClipboardTarget, selection: u64) -> Result<()> {
        #[cfg(target_os = "linux")]
        if self.keeps_paste_from_session() {
            return Ok(());
        }
        let read = match self.clipboard.lock() {
            Ok(mut clipboard) => clipboard.paste(target),
            Err(_) => return Ok(()),
        };
        match read {
            crate::input::clipboard::PasteRead::Now(Some(chars)) => {
                self.send_paste(chars, selection)
            },
            crate::input::clipboard::PasteRead::Now(None) => Ok(()),
            #[cfg(target_os = "linux")]
            crate::input::clipboard::PasteRead::Later(read) => {
                self.paste_worker
                    .start(self.connection_id, read, &self.wake_reader, selection);
                Ok(())
            },
        }
    }
    #[cfg(any(test, feature = "attachment-test-support"))]
    fn get_clipboard(&self) -> Option<String> {
        self.clipboard
            .lock()
            .ok()
            .and_then(|mut clipboard| clipboard.get())
    }
    fn set_clipboard(&mut self, text: String) {
        self.write_clipboard(ClipboardTarget::Regular, text);
    }
    fn write_clipboard(&mut self, target: ClipboardTarget, text: String) {
        if let Ok(mut clipboard) = self.clipboard.lock() {
            #[cfg(target_os = "linux")]
            if self.paste_worker.pending() {
                let written = clipboard.write_window_copy(target, &text);
                self.paste_worker
                    .copied(self.connection_id, target, written.then_some(text));
                return;
            }
            clipboard.write(target, &text);
        }
    }
    fn fail(&mut self, error: anyhow::Error, event_loop: &ActiveEventLoop) {
        self.fail_with(error, || event_loop.exit());
    }

    /// After attach, a window recovers a lost connection when it can. A remote desktop window
    /// without a replacement forward explains the loss. A signal keeps its exit status even
    /// when the forward closes before the signal's wake arrives. A write that failed because
    /// the server was ending the attachment is not a failure: the server's reason decides. A loss
    /// that ends the window names the switch it dropped, if one was staged.
    fn fail_with(&mut self, mut error: anyhow::Error, exit: impl FnOnce()) {
        if let Some(ended) = self.server_end_after(&error) {
            match self.finish_server_end(ended) {
                Ok(()) => {
                    if self.exit_requested {
                        exit();
                    }
                    return;
                },
                Err(reason) => error = reason,
            }
        }
        // Before the indexed context, which has to stay outermost for the startup error window.
        if connection_lost(&error)
            && self.recovery_cancelled_status().is_none()
            && !self.recoverable()
        {
            if self.resume_after_disconnect(None) {
                if self.exit_requested {
                    exit();
                }
                return;
            }
            error = self.with_dropped_switch(error);
        }
        let indexed_startup = self.indexed_startup.take();
        let error = if let Some(name) = &indexed_startup {
            session::indexed_attachment_error(name, error)
        } else {
            error
        };
        if self.startup_error.is_some() {
            log::error!("native window error after a startup failure: {error:#}");
            return;
        }
        if self.recovery.is_some() && self.connection_geometry.received_frame {
            if self.stop_if_recovery_cancelled() {
                exit();
                return;
            }
            if recovery::definitive_native_fault(&error) {
                self.stop_recovery(error);
                return;
            }
        }
        if connection_lost(&error) {
            if let Some(status) = self
                .attachment
                .as_ref()
                .and_then(|attachment| attachment.cancelled_status())
            {
                self.cancelled = Some(status);
                self.error = Some(error);
                exit();
                return;
            }
            if self.recoverable() {
                self.lose_connection(format!("{error:#}"), Instant::now());
                return;
            }
            if let Some((host, relaunch)) = self.lost_remote() {
                self.enter_connection_lost(error, &host, &relaunch);
                return;
            }
        }
        if self.show_errors
            && (indexed_startup.is_some() || !self.connection_geometry.received_frame)
        {
            self.enter_startup_error(error);
        } else {
            self.error = Some(error);
            exit();
        }
    }

    /// The host and relaunch command of a lost connection this window explains: only a remote
    /// run's own attachment, which owns its forward, in a window that shows errors after its
    /// first repaint. Library windows over a forward owned elsewhere still exit.
    fn lost_remote(&self) -> Option<(String, String)> {
        if !(self.show_errors
            && self.connection_geometry.received_frame
            && self.attachment.is_some())
        {
            return None;
        }
        let session::Endpoint::Forwarded(Some(host)) = &self.endpoint else {
            return None;
        };
        let relaunch = self
            .endpoint
            .native_attach(self.session_label(), &self.opts)?;
        Some((host.clone(), relaunch))
    }

    fn session_label(&self) -> &str {
        self.args.session_name.as_deref().unwrap_or("session")
    }

    /// A window that could not be created has nothing to show an error in, so it always exits.
    /// An earlier startup error stays the reported one.
    fn open_failed(&mut self, error: anyhow::Error, exit: impl FnOnce()) {
        if self.startup_error.is_some() {
            log::error!("could not open the startup error window: {error:#}");
        } else {
            self.error = Some(error);
        }
        exit();
    }

    /// Whether the session missed its first repaint; the error window has no such deadline.
    fn first_frame_overdue(&self, now: Instant) -> bool {
        self.startup_error.is_none()
            && self.picker.is_none()
            && self.connecting.is_none()
            && !self.connection_geometry.received_frame
            && now >= self.connection_geometry.first_frame_deadline
    }

    /// The error window has no deadlines: it redraws when asked and otherwise sleeps.
    fn wait_in_startup_error(&mut self, event_loop: &ActiveEventLoop, now: Instant) {
        let flow =
            match redraw_decision(&self.pacer, self.surfaces.as_ref().map(Surfaces::size), now) {
                Decision::Now => {
                    if let Some(surfaces) = &self.surfaces {
                        surfaces.window.request_redraw();
                    }
                    ControlFlow::Wait
                },
                Decision::At(deadline) => ControlFlow::WaitUntil(deadline),
                Decision::Idle => ControlFlow::Wait,
            };
        event_loop.set_control_flow(flow);
    }

    /// Flips the blink phase every [`BLINK_INTERVAL`] while something on screen blinks,
    /// repainting only the rows that blink. While nothing blinks the timer stays idle and
    /// the phase rests at On, which the scene then ignores; every change that stops a
    /// blink damages its own rows. The loop calls this after every event batch, so frames,
    /// focus changes and settings reloads that start a blink arm the timer at once.
    fn blink_tick(&mut self, now: Instant) {
        let cursor = self.cursor_options();
        if !self.anything_blinks(cursor) {
            self.next_blink = None;
            self.blink = BlinkPhase::On;
            return;
        }
        let Some(deadline) = self.next_blink else {
            // The phase is already On: blinking starts with a full visible half-period.
            self.next_blink = Some(now + BLINK_INTERVAL);
            return;
        };
        if now < deadline {
            return;
        }
        self.blink = match self.blink {
            BlinkPhase::On => BlinkPhase::Off,
            BlinkPhase::Off => BlinkPhase::On,
        };
        self.next_blink = Some(now + BLINK_INTERVAL);
        self.retained.mark(&blink_damage(&self.state, cursor));
        self.mark_blinking_panes(cursor);
        self.pacer.schedule();
    }

    /// Schedules the draws whose time has come without a frame or event behind them: the
    /// next startup or idle frame, a retry of a glyph atlas overflow, unanswered predictive text,
    /// and a recovery overlay or contact notice whose text has changed since the last draw.
    fn schedule_due_redraws(&mut self, now: Instant) {
        let artwork = self.artwork_wake();
        let recovery_stale = self.recovery_overlay(now) != self.drawn_recovery;
        let contact_stale = self.contact_overlay(now) != self.drawn_contact;
        let prediction_overdue = self.mark_overdue_prediction(now);
        if self.focus_expiry().is_some_and(|at| at <= now) {
            self.focus_preview.take();
            self.pacer.schedule();
        }
        if self.tabs.deadline().is_some_and(|at| at <= now) {
            self.reconcile_tabs(now);
            self.pacer.schedule();
        }
        if recovery_stale
            || contact_stale
            || prediction_overdue
            || [artwork, self.cache.retry_at(), self.pane_glyphs_retry_at()]
                .into_iter()
                .flatten()
                .any(|at| at <= now)
        {
            self.pacer.schedule();
        }
    }

    /// The loop's next wake: the earliest pending deadline, or `None` when nothing is due
    /// and the window may sleep until an event arrives. `redraw` is the pacer's decision
    /// for `now`, made after [`Self::schedule_due_redraws`].
    fn next_wake(&self, now: Instant, redraw: Decision) -> Option<Instant> {
        let future = |at: Option<Instant>| at.filter(|at| *at > now);
        let first_frame = (self.picker.is_none()
            && self.connecting.is_none()
            && !self.connection_geometry.received_frame)
            .then_some(self.connection_geometry.first_frame_deadline);
        let redraw = match redraw {
            Decision::At(deadline) => Some(deadline),
            Decision::Now | Decision::Idle => None,
        };
        [
            self.next_blink,
            self.bookmark_wake(),
            future(self.momentum.wake()),
            future(self.artwork_wake()),
            future(self.cache.retry_at()),
            future(self.pane_glyphs_retry_at()),
            future(self.focus_expiry()),
            future(self.prediction_overdue_at()),
            #[cfg(target_os = "linux")]
            future(self.app_keys_wake()),
            future(self.tabs.deadline()),
            future(self.opening.as_ref().map(OpeningGeometry::wake_at)),
            future(self.x11_fullscreen_due()),
            future(self.window_visibility.due()),
            first_frame,
            self.capture_deadline(),
            self.pending_switch.as_ref().map(|pending| pending.deadline),
            self.recovery_wake(now),
            self.suspend_wake(now),
            self.reopen.as_ref().and_then(reopen::Reopen::deadline),
            self.restart.as_ref().map(|restart| restart.wake(now)),
            self.successor_wake(),
            redraw,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn capture_deadline(&self) -> Option<Instant> {
        self.args
            .duration_secs
            .and_then(|seconds| self.started.checked_add(Duration::from_secs(seconds)))
    }

    fn duration_elapsed(&self, now: Instant) -> Result<bool> {
        let duration_elapsed = self.capture_deadline().is_some_and(|end| now >= end);
        if duration_elapsed {
            if let Some(error) = self.opening_writes.take() {
                return Err(error);
            }
            if self.indexed_startup.is_some() {
                return Err(self
                    .recorder
                    .before_first_repaint("Capture duration elapsed"));
            }
            self.recorder.finish("Capture duration elapsed")?;
        }
        Ok(duration_elapsed)
    }

    fn receive_active_message(&mut self, now: Instant, mut exit: impl FnMut()) {
        let result = match receive_message(self.messages.as_ref()) {
            // A queued frame can be dispatched before about_to_wait checks the deadline.
            Ok(Some(ServerToClientMsg::RenderFrame { .. }))
                if self.indexed_startup.is_some() && self.finish_capture_if_due(now, &mut exit) =>
            {
                return;
            },
            Ok(Some(message)) => self.handle_message(message, &mut exit).map(|()| {
                self.finish_reopen();
            }),
            Err(error) if error.is::<Lost>() => Err(self.opening_writes.take().unwrap_or(error)),
            Err(error) => Err(error),
            Ok(None) => return,
        };
        if let Err(error) = result {
            self.fail_with(error, exit);
        }
    }

    fn finish_capture_if_due(&mut self, now: Instant, exit: impl FnOnce()) -> bool {
        match self.duration_elapsed(now) {
            Ok(false) => false,
            Ok(true) => {
                exit();
                true
            },
            Err(error) => {
                self.fail_with(error, exit);
                true
            },
        }
    }

    fn dispatch_window_event(&mut self, event: WindowEvent, mut exit: impl FnMut()) {
        if self.stop_if_recovery_cancelled() {
            exit();
            return;
        }
        self.sample_suspend(Instant::now(), SystemTime::now());
        if self.exit_requested {
            exit();
            return;
        }
        if let Err(error) = self.event(event, &mut exit) {
            self.fail_with(error, &mut exit);
        }
        self.take_write_loss(Instant::now());
        if self.exit_requested {
            exit();
        }
    }
    fn dispatch_user_event(&mut self, id: u64, mut exit: impl FnMut()) {
        // A local foreground can have parked tunnels and queued replies ahead of REMOTE_WAKE.
        if self.stop_if_recovery_cancelled()
            || (!self.parked.is_empty() && self.stop_if_cancelled())
        {
            exit();
            return;
        }
        if id == INVENTORY_WAKE {
            self.requests.advance(&self.wake_reader);
            self.receive_bookmark_checks(Instant::now());
            return;
        }
        if id == PASTE_WAKE {
            if let Err(error) = self.finish_paste() {
                self.fail_with(error, &mut exit);
            }
            self.take_write_loss(Instant::now());
            if self.exit_requested {
                exit();
            }
            return;
        }
        if id == CONFIG_WAKE {
            if let Err(error) = self.reload_with(
                ReloadSource::Local,
                crate::text::discovery::Discovery::refresh,
            ) {
                self.fail_with(error, exit);
            }
            return;
        }
        if id == FONT_WAKE {
            if let Err(error) = self.finish_font_reload() {
                self.fail_with(error, exit);
            }
            return;
        }
        if id == background::BACKGROUND_WAKE {
            self.finish_background();
            return;
        }
        if id == APPS_WAKE {
            #[cfg(target_os = "linux")]
            self.receive_pane_apps();
            return;
        }
        if id == REMOTE_WAKE {
            self.remote_wake(exit);
            return;
        }
        if id == reopen::REOPEN_WAKE {
            self.reopen_wake(exit);
            return;
        }
        let now = Instant::now();
        // A wake after a sleep must not apply anything from an SSH forward the sleep made stale.
        self.sample_suspend(now, SystemTime::now());
        if self.exit_requested {
            exit();
            return;
        }
        if id != self.connection_id {
            if self.receive_parked(id) {
                return;
            }
            if let Err(error) = self.receive_switch(id, now) {
                self.fail_with(error, &mut exit);
            }
        } else {
            // The reader posts one wake for each bounded-queue message. Handle one
            // per event so continuous output cannot grow a backlog of stale wakes
            // while an unbounded drain loop keeps the window from drawing.
            self.receive_active_message(Instant::now(), &mut exit);
        }
        self.take_write_loss(Instant::now());
        if self.exit_requested {
            exit();
        }
    }
}
impl ApplicationHandler<u64> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.surfaces.is_some() {
            return;
        }
        if let Err(error) = self.open(event_loop) {
            self.open_failed(error, || event_loop.exit());
        } else if self.reopen.is_some() {
            if let Err(error) = self.start_reopen() {
                self.reopen_failed(error, || event_loop.exit());
            }
        } else {
            self.publish_initial_attachment_state(|| event_loop.exit());
        }
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        self.dispatch_window_event(event, || event_loop.exit());
    }
    fn user_event(&mut self, event_loop: &ActiveEventLoop, id: u64) {
        if !event_loop.exiting() {
            self.dispatch_user_event(id, || event_loop.exit());
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.empty_preedit = false;
        if event_loop.exiting() {
            return;
        }
        self.follow_monitor_refresh();
        #[cfg(target_os = "linux")]
        {
            self.follow_pane_apps();
            self.show_app_cursor(event_loop);
        }
        let now = Instant::now();
        if self.startup_error.is_some() {
            self.wait_in_startup_error(event_loop, now);
            return;
        }
        if let Err(error) = self.settle_opening(now) {
            self.fail(error, event_loop);
            return;
        }
        if let Err(error) = self.follow_window(now) {
            self.fail(error, event_loop);
            return;
        }
        if let Err(error) = self.check_minimized(now) {
            self.fail(error, event_loop);
            return;
        }
        self.sample_normal_bounds();
        self.record_window_observation();
        if self.reopen_overdue(now) {
            self.reopen_failed(
                yinz_client::update::native_attach::Failure::Expired.into(),
                || event_loop.exit(),
            );
            return;
        }
        if self.first_frame_overdue(now) {
            self.fail(
                self.opening_writes.take().unwrap_or_else(|| {
                    self.handshake.timeout(
                        &self.endpoint,
                        self.args.session_name.as_deref().unwrap_or("session"),
                    )
                }),
                event_loop,
            );
            return;
        }
        self.restart_tick(now);
        self.successor_tick(now);
        // Also fails a staged switch or recovery attempt whose deadline passed.
        self.recovery_tick(now, SystemTime::now());
        if self.exit_requested {
            event_loop.exit();
            return;
        }
        if self.startup_error.is_some() {
            self.wait_in_startup_error(event_loop, now);
            return;
        }
        if self.finish_capture_if_due(now, || event_loop.exit()) {
            return;
        }
        if let Err(error) = self.advance_momentum(now) {
            self.fail(error, event_loop);
            return;
        }
        self.advance_scroll_animations(now);
        self.bookmark_tick(now);
        self.blink_tick(now);
        self.schedule_due_redraws(now);
        if let Some(connecting) = &self.connecting {
            let grid = self.switch_grid(self.last_measured_geometry);
            *connecting
                .grid
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = grid;
        }
        let redraw = redraw_decision(&self.pacer, self.surfaces.as_ref().map(Surfaces::size), now);
        if redraw == Decision::Now
            && let Some(surfaces) = &self.surfaces
        {
            surfaces.window.request_redraw();
        }
        event_loop.set_control_flow(match self.next_wake(now, redraw) {
            Some(wake) => ControlFlow::WaitUntil(wake),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.release_run();
    }
}

/// What a shortcut does that concerns only the window, and not the session.
enum WindowKey {
    Bookmark,
    Copy(String),
    Zoom(f32),
}

/// The character of a shortcut with the modifiers of the window, in lower case.
fn window_shortcut(press: &keyboard::Press) -> Option<String> {
    let modifiers = press.modifiers;
    let held = (modifiers.control_key() && modifiers.shift_key()) || modifiers.super_key();
    match &press.logical {
        Key::Character(key) if held => Some(key.to_lowercase()),
        _ => None,
    }
}

/// Attributes that restore a reopened window from its record, the plan behind them, and
/// where its decorated frame must stay. The record replaces the configured startup mode
/// and exact-grid correction.
fn reopen_attributes(
    attrs: WindowAttributes,
    window: &crate::resume::WindowState,
    event_loop: &ActiveEventLoop,
    backend: WindowBackend,
) -> (
    WindowAttributes,
    placement::Placement,
    Option<placement::Frame>,
) {
    let monitors: Vec<_> = event_loop.available_monitors().collect();
    let available: Vec<_> = monitors
        .iter()
        .map(|monitor| placement::Available {
            monitor: crate::resume::Monitor::from_handle(monitor.clone()),
            scale: monitor.scale_factor(),
        })
        .collect();
    let primary = event_loop
        .primary_monitor()
        .and_then(|primary| monitors.iter().position(|monitor| *monitor == primary));
    let placed = placement::plan(
        window,
        &available,
        primary,
        match backend {
            WindowBackend::Wayland => placement::Backend::Wayland,
            WindowBackend::X11 => placement::Backend::X11,
            WindowBackend::Mac => placement::Backend::MacOs,
        },
    );
    let mut attrs = attrs
        .with_inner_size(WindowSize::Logical(placed.inner))
        .with_maximized(placed.maximized);
    if let Some(position) = placed.position {
        attrs = attrs.with_position(position);
    }
    if placed.fullscreen {
        let monitor = placed
            .monitor
            .and_then(|index| monitors.get(index).cloned());
        attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(monitor)));
    }
    // Maximized and fullscreen frames belong to the window manager.
    let frame = placed
        .position
        .filter(|_| !placed.maximized && !placed.fullscreen)
        .zip(placed.monitor.and_then(|index| available.get(index)))
        .map(|(position, target)| placement::Frame {
            position,
            monitor: target.monitor.clone(),
        });
    (attrs, placed, frame)
}

fn window_state_path(paths: &yinz_runtime::RuntimePaths) -> std::path::PathBuf {
    paths.cache_dir().join("native-terminal-window.json")
}
fn paints_for(config: &Config, options: &Options) -> Paints {
    options
        .theme
        .as_deref()
        .and_then(|name| config.themes.get_theme(name))
        .and_then(|theme| theme.terminal.as_ref())
        .map_or_else(Paints::default, |theme| Paints {
            foreground: theme.foreground.into(),
            background: theme.background.into(),
            ansi: theme.ansi.map(Into::into),
            cursor: None,
        })
}

#[cfg(test)]
#[path = "unit/window_tests.rs"]
mod tests;

#[cfg(any(test, feature = "attachment-test-support"))]
#[path = "unit/local_entry.rs"]
pub(crate) mod local_entry_test;

#[cfg(all(test, target_os = "linux"))]
#[path = "unit/resume_desktop.rs"]
mod resume_desktop;

#[cfg(feature = "attachment-test-support")]
#[path = "unit/live_window.rs"]
pub(crate) mod live_window;

#[cfg(feature = "attachment-test-support")]
#[path = "unit/live_forward.rs"]
pub(crate) mod live_forward;

#[cfg(feature = "attachment-test-support")]
#[path = "unit/live_restart.rs"]
pub(crate) mod live_restart;

#[cfg(all(target_os = "linux", feature = "attachment-test-support"))]
#[path = "unit/live_clipboard.rs"]
pub(crate) mod live_clipboard;
