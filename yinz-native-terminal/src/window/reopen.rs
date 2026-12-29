//! A graphical window reopened from a private native record (#256).
//!
//! The window opens where the record placed it (see [`super::placement`]), then attaches
//! through the destination's provisional socket (#332): it presents the recorded claim,
//! measures its restored content area, applies the fresh baseline before any ordinary
//! frame, and acknowledges it. A second, ordinary attachment carries the acknowledgement
//! as a promotion ticket. Once that attachment's first frame is applied, the provisional
//! socket is released, the window asks for focus, the recorded selection is restored if it
//! still matches, and the record is consumed.
//!
//! The claim is single use. Until the opening that presents it is written, a failure
//! keeps the record for another attempt. After that, every failure consumes it, because
//! the destination never admits the same claim twice.
//!
//! A successor admitted from #361's bound record (#257) follows the same opening under its
//! own budget, but never removes its record on failure. Before promotion it falls back to an
//! ordinary participant attachment of the recorded session and keeps launcher ownership of
//! the record. After promotion [`super::successor`] consumes the record and activates the
//! lease only on the destination's authorized decisions.
//!
//! A remote window's successor (#260) admits over a forward it prepares to the recorded host
//! with the recorded SSH environment and transport, attach-only, and promotes over the same
//! forward, which it then keeps as its own and replaces through recovery when it is lost. Its fallback reattaches
//! to the recorded host, never to a same-named local session.
use super::*;
use crate::emulation::selection::SourceSelection;
use crate::resume::{NativeResume, WindowState};
use interprocess::local_socket::Stream;
use std::path::PathBuf;
use yinz_client::update::native_attach::{Failure, Progress, ProvisionalAttachment};
use yinz_client::update::resume::{NativeClaim, NativeInput};
use yinz_types::update_client::NativeGrant;

/// The reader wake of the provisional socket; connection ids never reach it, and it
/// differs from every other reserved wake (see `RESERVED_WAKES` in the window module).
pub(super) const REOPEN_WAKE: u64 = u64::MAX - 3;
/// The destination's attempt lifetime counts from issuance, so waiting longer than it
/// can only end in a refusal.
const REOPEN_LIMIT: Duration = Duration::from_secs(30);
/// A bound successor's budget from its start: process and window start, provisional open,
/// measure, baseline, ack and promotion, within the at least 25 s its launcher leaves of the
/// destination's attempt.
pub(crate) const BOUND_ADMIT_LIMIT: Duration = Duration::from_secs(24);
/// How long promotion waits for a successor's lease claim, matching the publisher's
/// first-frame bound.
#[cfg(target_os = "linux")]
const CLAIM_LIMIT: Duration = Duration::from_secs(2);

/// How a reopening reaches the destination's sockets.
pub(crate) enum Transport {
    /// The live local session's socket, already connected.
    Local { stream: Stream, socket: PathBuf },
    /// A remote window's successor (#260).
    Remote(RemoteAdmission),
}

/// A remote successor's admission (#260): the forward prepared to the recorded host, connected
/// once, or why it could not be. `started` is when admission began, so its SSH preparation is
/// inside the successor's budget.
pub(crate) struct RemoteAdmission {
    pub(crate) host: String,
    pub(crate) admitted: Result<(yinz_client::remote_sessions::PreparedRemote, Stream)>,
    pub(crate) started: Instant,
    pub(crate) reattach: crate::remote::Reattach,
    pub(crate) settings: crate::remote::RemoteSettings,
}

/// A remote reopening's forward: held from admission until promotion opens over it, after
/// which it is the window's. `failure` is why admission could not prepare one.
struct RemoteReopen {
    host: String,
    forward: Option<yinz_client::remote_sessions::PreparedRemote>,
    failure: Option<anyhow::Error>,
}

/// What a reopening presents and finally consumes.
pub(crate) enum Record {
    /// #256's single-use v3 record.
    Claim(NativeClaim),
    /// #361's verified bound input (#257).
    Bound(NativeInput),
}

/// A bound successor's Linux publisher lease (#333): the claim runs alongside measure and
/// baseline, and promotion waits for it.
#[derive(Default)]
pub(super) struct LeaseAdmission {
    #[cfg(target_os = "linux")]
    pub(super) lease: Option<crate::input::clipboard_publisher::lease::PublisherLease>,
    #[cfg(target_os = "linux")]
    claim: Option<(
        mpsc::Receiver<Result<crate::input::clipboard_publisher::lease::Provisional>>,
        Instant,
    )>,
    #[cfg(target_os = "linux")]
    pub(super) provisional: Option<crate::input::clipboard_publisher::lease::Provisional>,
}

pub(super) struct Reopen {
    record: Option<Record>,
    grant: NativeGrant,
    lease: LeaseAdmission,
    pub(super) window: WindowState,
    selection: Option<SourceSelection>,
    stream: Option<Stream>,
    driver: Option<ProvisionalAttachment>,
    messages: Option<ReaderMessages>,
    socket: PathBuf,
    name: String,
    deadline: Instant,
    /// The opening carrying the claim was written, so the claim is spent.
    presented: bool,
    /// The ticketed ordinary opening was written.
    promoted: bool,
    /// The planned outer position and monitor, until the decorated frame is fitted.
    pub(super) frame: Option<placement::Frame>,
    /// A remote successor's forward (#260).
    remote: Option<RemoteReopen>,
}

impl Reopen {
    pub(super) fn deadline(&self) -> Option<Instant> {
        (!self.promoted).then_some(self.deadline)
    }

    fn bound(&self) -> bool {
        matches!(self.record, Some(Record::Bound(_)))
    }

    /// A bound input's original path, operation and original client.
    pub(super) fn bound_identity(
        &self,
    ) -> Option<(PathBuf, uuid::Uuid, yinz_types::data::ClientId)> {
        match &self.record {
            Some(Record::Bound(input)) => Some((
                input.path(),
                input.binding().operation,
                input.binding().source_client,
            )),
            _ => None,
        }
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// The recorded host of a remote successor (#260).
    pub(super) fn remote_host(&self) -> Option<&str> {
        self.remote.as_ref().map(|remote| remote.host.as_str())
    }

    /// End the attempt: withdraw an unfinished provisional attachment, and consume a v3
    /// record once its claim was presented, since no later attempt can be admitted. A bound
    /// input is relinquished untouched and any provisional lease claim dropped, so the lease
    /// returns to released.
    pub(super) fn abandon(mut self) {
        if let Some(mut driver) = self.driver.take() {
            driver.cancel();
        }
        #[cfg(target_os = "linux")]
        {
            self.lease.claim = None;
            self.lease.provisional = None;
        }
        let claim = match self.record.take() {
            Some(Record::Claim(claim)) => Some(claim),
            Some(Record::Bound(input)) => {
                log::info!(
                    "relinquishing native resume input {} for another attempt",
                    input.binding().operation
                );
                input.relinquish();
                None
            },
            None => None,
        };
        if let Some(claim) = claim {
            if self.presented {
                claim
                    .consume()
                    .context("remove spent native resume record")
                    .non_fatal();
            } else {
                log::info!(
                    "keeping native resume record {} for another attempt",
                    claim.path().display()
                );
            }
        }
    }
}

/// How to reopen the session in an ordinary window after a failure. A remote window's session
/// is reopened through its host (#260), since `yinz terminal -- NAME` would attach a same-named
/// local session.
pub(crate) fn reattach_guidance(
    name: &str,
    endpoint: &session::Endpoint,
    opts: &CliArgs,
) -> String {
    match endpoint.native_attach(name, opts) {
        Some(command) => format!("Reattach with `{command}`."),
        None => format!(
            "Reattach with `yinz terminal -- {}`.",
            yinz_runtime::session_checkpoint::shell_argument(name)
        ),
    }
}

/// [`reattach_guidance`] for a recorded target: `host` is the remote host, if any.
pub(crate) fn recorded_guidance(name: &str, host: Option<&str>) -> String {
    let endpoint = match host {
        Some(host) => session::Endpoint::Forwarded(Some(host.to_owned())),
        None => session::Endpoint::Local,
    };
    reattach_guidance(name, &endpoint, &CliArgs::default())
}

impl App {
    /// Seed the window from the record instead of configuration: settings, paints and zoom,
    /// normal bounds and an in-memory clipboard. Fonts follow at window creation, from the
    /// restored zoom and the window's actual scale.
    pub(super) fn install_reopen(
        &mut self,
        state: NativeResume,
        grant: NativeGrant,
        record: Record,
        transport: Transport,
    ) {
        let limit = match record {
            Record::Claim(_) => REOPEN_LIMIT,
            Record::Bound(_) => BOUND_ADMIT_LIMIT,
        };
        #[cfg_attr(not(target_os = "linux"), expect(unused_mut, reason = "Linux leases"))]
        let mut lease = LeaseAdmission::default();
        #[cfg(target_os = "linux")]
        if matches!(record, Record::Bound(_)) && state.clipboard_lease.is_some() {
            lease.lease = state.clipboard_lease.clone();
            // Copies are held until the leased publisher is adopted or the lease abandoned.
            if let Ok(mut clipboard) = self.clipboard.lock() {
                clipboard.await_adoption();
            }
        }
        let name = state
            .target
            .name
            .as_ref()
            .map(|name| name.as_str().to_owned())
            .unwrap_or_default();
        self.splash = None;
        self.awaiting_live_presentation = false;
        self.settings = state.settings;
        self.paints = state.paints;
        self.zoom = state.zoom;
        self.retained
            .set_contrast(self.settings.minimum_contrast_ratio());
        self.normal_bounds = state.window.normal.clone().or_else(|| {
            (!state.window.maximized && !state.window.fullscreen)
                .then(|| state.window.current.clone())
        });
        if state.clipboard.memory
            && let Ok(mut clipboard) = self.clipboard.lock()
            && !clipboard.restore_memory(&state.clipboard)
        {
            log::info!("the reopened window has a system clipboard; its content is kept");
        }
        self.args.session_name = Some(name.clone());
        let (stream, socket, remote, deadline) = match transport {
            Transport::Local { stream, socket } => {
                (Some(stream), socket, None, Instant::now() + limit)
            },
            Transport::Remote(admission) => {
                // The successor keeps the recorded SSH environment and transport for its own
                // restart record and replaces a lost forward through the recorded host,
                // attach-only.
                self.recovery = Some(Recovery::new(admission.host.clone(), admission.reattach));
                self.remote_updates = Some(Arc::new(std::sync::OnceLock::from(admission.settings)));
                let (stream, socket, forward, failure) = match admission.admitted {
                    Ok((forward, stream)) => {
                        let socket = forward.socket().to_owned();
                        (Some(stream), socket, Some(forward), None)
                    },
                    Err(error) => (None, PathBuf::new(), None, Some(error)),
                };
                let remote = RemoteReopen {
                    host: admission.host,
                    forward,
                    failure,
                };
                (stream, socket, Some(remote), admission.started + limit)
            },
        };
        // The ordinary first-frame deadline starts once the promotion opens.
        self.connection_geometry.first_frame_deadline = deadline + FIRST_FRAME_TIMEOUT;
        self.reopen = Some(Reopen {
            record: Some(record),
            grant,
            lease,
            window: state.window,
            selection: state.selection,
            stream,
            driver: None,
            messages: None,
            socket,
            name,
            deadline,
            presented: false,
            promoted: false,
            frame: None,
            remote,
        });
    }

    /// The assets of both reopening attachments, the provisional one and its promotion.
    fn reopen_assets(&self, size: Size) -> yinz_types::input::cli_assets::CliAssets {
        yinz_types::input::cli_assets::CliAssets {
            // How this window is connected now, not how the window it replaces was.
            over_ssh: self.reopen.as_ref().map(|reopen| reopen.remote.is_some()),
            over_quic: self
                .reopen
                .as_ref()
                .and_then(|reopen| reopen.remote.as_ref()?.forward.as_ref())
                .map(yinz_client::remote_sessions::PreparedRemote::over_quic),
            terminal_window_size: size,
            host_terminal_env: yinz_runtime::host_terminal_env::host_terminal_env_with_overrides(
                &Default::default(),
            ),
            timezone: yinz_runtime::client_time::capture_timezone(),
            retains_source_on_switch: true,
            supports_open_url: true,
            ..Default::default()
        }
    }

    /// Present the claim once the restored window can be measured.
    pub(super) fn start_reopen(&mut self) -> Result<()> {
        let geometry = self
            .live_geometry()?
            .or(self.last_measured_geometry)
            .context("the reopened window has no measurable content area")?;
        let assets = self.reopen_assets(geometry.grid);
        let wake = self.wake_reader.clone();
        let reopen = self.reopen.as_mut().context("no native reopening")?;
        if let Some(failure) = reopen
            .remote
            .as_mut()
            .and_then(|remote| remote.failure.take())
        {
            return Err(failure.context("prepare the forward to the recorded host"));
        }
        let stream = reopen
            .stream
            .take()
            .context("native reopening already started")?;
        let (driver, receiver) = ProvisionalAttachment::open(
            stream,
            reopen.grant.clone(),
            assets,
            Instant::now() + session::OPENING_TIMEOUT,
        )?;
        reopen.presented = true;
        let (tx, rx) = reader_queue();
        std::thread::Builder::new()
            .name("native-reopen-reader".into())
            .spawn(move || read_session(receiver, tx, || wake(REOPEN_WAKE), false))
            .context("spawn native reopen reader")?;
        reopen.driver = Some(driver);
        reopen.messages = Some(rx);
        self.start_lease_claim();
        Ok(())
    }

    /// Claim a bound successor's lease off the window thread, alongside measure and baseline.
    #[cfg(target_os = "linux")]
    fn start_lease_claim(&mut self) {
        let desktop = self
            .clipboard
            .lock()
            .ok()
            .and_then(|clipboard| clipboard.desktop_identity());
        let Some(reopen) = self.reopen.as_mut() else {
            return;
        };
        let (Some(lease), Some(Record::Bound(input))) = (&reopen.lease.lease, &reopen.record)
        else {
            return;
        };
        let (lease, ticket) = (lease.clone(), input.attempt().clone());
        let (send, receive) = mpsc::channel();
        let claimed = std::thread::Builder::new()
            .name("native-lease-claim".into())
            .spawn(move || {
                let claim = desktop
                    .context("the window has no desktop identity for a lease claim")
                    .and_then(|desktop| {
                        crate::input::clipboard_publisher::lease::claim(&lease, &ticket, &desktop)
                    });
                let _ = send.send(claim);
            });
        match claimed {
            Ok(_) => reopen.lease.claim = Some((receive, Instant::now() + CLAIM_LIMIT)),
            Err(error) => log::warn!("continuing without the clipboard lease: {error:#}"),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn start_lease_claim(&mut self) {}

    /// Promotion waits for the lease claim. A refused or late claim abandons adoption, and
    /// the successor continues lease-free.
    #[cfg(target_os = "linux")]
    fn settle_lease_claim(&mut self) {
        let Some(reopen) = self.reopen.as_mut() else {
            return;
        };
        let leased = reopen.lease.lease.is_some();
        let claimed = reopen.lease.claim.take().and_then(|(claim, deadline)| {
            claim
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| anyhow!("the clipboard lease claim did not answer in time"))
                .and_then(|claim| claim)
                .context("claim the clipboard publisher lease")
                .to_log()
                .ok()
        });
        if let Some(claim) = &claimed {
            log::info!(
                "claimed the clipboard lease of publisher {} owning {:?}",
                claim.pid(),
                claim.owned()
            );
        }
        let adopting = claimed.is_some();
        reopen.lease.provisional = claimed;
        if leased && !adopting {
            log::info!("continuing the native successor without its clipboard lease");
            if let Ok(mut clipboard) = self.clipboard.lock() {
                clipboard.abandon_adoption();
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn settle_lease_claim(&mut self) {}

    pub(super) fn reopen_wake(&mut self, exit: impl FnOnce()) {
        let Some(reopen) = &mut self.reopen else {
            return;
        };
        let (Some(messages), Some(driver)) = (&reopen.messages, &mut reopen.driver) else {
            return;
        };
        let progress = match receive_message(Some(messages)) {
            Ok(None) => return,
            Ok(Some(message)) => driver.observe_message(message),
            Err(_) if reopen.promoted => {
                // After promotion the destination closes this socket.
                reopen.messages = None;
                return;
            },
            Err(_) => Err(Failure::Lost),
        };
        let result = match progress {
            Ok(Progress::Granted) => self.reopen_measure(),
            Ok(Progress::Baseline { header, frame }) => self.promote_reopen(&header, &frame),
            Ok(Progress::Ignored) => Ok(()),
            Err(failure) => Err(failure.into()),
        };
        if let Err(error) = result {
            self.reopen_failed(error, exit);
        }
    }

    /// Report the restored content area: whole cells, without padding, so the width over
    /// the column count is exactly the cell width.
    fn reopen_measure(&mut self) -> Result<()> {
        let Some(geometry) = self.live_geometry()?.or(self.last_measured_geometry) else {
            return Ok(());
        };
        self.reopen_remeasure(geometry)
    }

    pub(super) fn reopen_remeasure(&mut self, geometry: Geometry) -> Result<()> {
        let Some(driver) = self
            .reopen
            .as_mut()
            .and_then(|reopen| reopen.driver.as_mut())
            .filter(|driver| driver.granted() && !driver.acknowledged())
        else {
            return Ok(());
        };
        let cols = u32::try_from(geometry.grid.cols).context("restored column count")?;
        let rows = u32::try_from(geometry.grid.rows).context("restored row count")?;
        let cell = [
            u32::try_from(geometry.cell.width).context("restored cell width")?,
            u32::try_from(geometry.cell.height).context("restored cell height")?,
        ];
        driver.measure(
            cols,
            rows,
            Some([cols * cell[0], rows * cell[1]]),
            Some(cell),
        )?;
        Ok(())
    }

    /// Apply the fresh baseline with a reset decoder, acknowledge it, then open the
    /// ticketed ordinary attachment. No ordinary frame precedes the baseline.
    fn promote_reopen(
        &mut self,
        header: &yinz_types::update_client::NativeBaselineHeader,
        frame: &[u8],
    ) -> Result<()> {
        let measurement = header.measurement;
        let (cols, rows) = (measurement.cols as usize, measurement.rows as usize);
        let mut state = TerminalState::new(rows, cols);
        if let Some(geometry) = self.last_measured_geometry {
            state.set_cell_size(geometry.cell.width as u32, geometry.cell.height as u32);
        }
        let applied = state
            .apply_frame(frame)
            .map_err(|error| anyhow!("{error}"))
            .context("apply the native baseline")?;
        self.state = state;
        self.clear_selection();
        self.retained.mark_everything();
        self.present_frame(applied, Instant::now());

        let reopen = self.reopen.as_mut().context("no native reopening")?;
        let driver = reopen
            .driver
            .as_mut()
            .context("no provisional attachment")?;
        driver.acknowledge(header)?;
        let size = Size { cols, rows };
        let socket = reopen.socket.clone();
        let name = reopen.name.clone();
        self.settle_lease_claim();
        let assets = self.reopen_assets(size);
        let reopen = self.reopen.as_mut().context("no native reopening")?;
        let mut assets = reopen
            .driver
            .as_ref()
            .context("no provisional attachment")?
            .promotion_assets(assets)?;
        // The provisional attachment is not interactive. This one replaces it as the window's own.
        assets.supports_session_requests = session::interactive(&self.args);
        assets.supports_session_management = session::interactive(&self.args);
        assets.supports_bookmark_manager = session::interactive(&self.args);
        assets.supports_remote_session_listing = session::interactive(&self.args);
        assets.supports_reserved_local_bookmark = session::interactive(&self.args);
        // A fixture may interrupt a remote successor's forward here (#260).
        #[cfg(feature = "attachment-test-support")]
        super::successor::hooks::hold(super::successor::hooks::HoldPoint::BeforePromotion);
        let (endpoint, write_timeout) = match &reopen.remote {
            // A remote successor promotes over its admission forward and stays remote, so a
            // later update still sees a remote participant (#260).
            Some(remote) => {
                assets.native_remote = true;
                (
                    session::Endpoint::Forwarded(Some(remote.host.clone())),
                    Some(yinz_client::remote_recovery::WRITE_TIMEOUT),
                )
            },
            None => (session::Endpoint::Local, None),
        };
        let stream = yinz_ipc::consts::ipc_connect(&socket)
            .map_err(|error| session::connect_error(&name, &socket, &error))?;
        let connection = session::promotion(stream, name, assets, endpoint, write_timeout)?;
        reopen.promoted = true;
        if let Some(forward) = reopen
            .remote
            .as_mut()
            .and_then(|remote| remote.forward.take())
        {
            self.prepared = Some(forward);
            self.write_timeout = Some(yinz_client::remote_recovery::WRITE_TIMEOUT);
        }
        self.open_connection(Some(connection), Host::YinzCli)?;
        self.connection_geometry.first_frame_deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
        self.publish_palette()
    }

    /// After the promoted attachment's first frame: release the provisional socket, ask
    /// for focus, restore a still-valid selection and consume the record.
    pub(super) fn finish_reopen(&mut self) {
        if !self.connection_geometry.received_frame
            || !self.reopen.as_ref().is_some_and(|reopen| reopen.promoted)
        {
            return;
        }
        self.refit_reopened_frame();
        let Some(mut reopen) = self.reopen.take() else {
            return;
        };
        if let Some(driver) = reopen.driver.take() {
            driver.release();
        }
        if let Some(surfaces) = &self.surfaces {
            surfaces.window.focus_window();
        }
        if let Some(saved) = reopen.selection.take()
            && let Err(reason) = self.selection.restore(&self.state, &saved)
        {
            log::info!("not restoring the recorded selection: {reason}");
        }
        match reopen.record.take() {
            Some(Record::Claim(claim)) => claim
                .consume()
                .context("remove consumed native resume record")
                .non_fatal(),
            Some(Record::Bound(input)) => {
                let grant = reopen.grant.clone();
                self.start_successor(input, grant, std::mem::take(&mut reopen.lease));
            },
            None => {},
        }
    }

    /// Keep a reopened window's decorated frame inside its monitor. The plan fits only the
    /// recorded inner extent, and the frame is known once the window manager decorates
    /// the window. A window the window manager put elsewhere is left where it is.
    pub(super) fn refit_reopened_frame(&mut self) {
        let (Some(reopen), Some(surfaces)) = (self.reopen.as_mut(), self.surfaces.as_ref()) else {
            return;
        };
        let Some(frame) = reopen.frame.as_mut() else {
            return;
        };
        let window = &surfaces.window;
        if window.outer_position().ok() != Some(frame.position) {
            return;
        }
        let Some(refit) = placement::refit(frame, window.inner_size(), window.outer_size()) else {
            return;
        };
        log::info!("fitting the reopened window's frame inside its monitor: {refit:?}");
        if let Some(inner) = refit.inner {
            let _ = window.request_inner_size(inner);
        }
        window.set_outer_position(refit.position);
        frame.position = refit.position;
    }

    pub(super) fn reopen_failed(&mut self, error: anyhow::Error, exit: impl FnOnce()) {
        let Some(reopen) = self.reopen.take() else {
            self.fail_with(error, exit);
            return;
        };
        if reopen.bound() && !reopen.promoted {
            self.successor_fallback(reopen, error, exit);
            return;
        }
        let guidance = format!(
            "could not reopen the native window on session {:?}. {}",
            reopen.name,
            recorded_guidance(&reopen.name, reopen.remote_host())
        );
        reopen.abandon();
        // A promotion that opened its ordinary attachment releases it with the error.
        self.fail_with(error.context(guidance), exit);
    }

    /// Closing the window before promotion withdraws the claim and ends the run with 130,
    /// unless a signal or an error ended it already and says how.
    pub(super) fn cancel_reopen(&mut self) -> bool {
        match self.reopen.take() {
            Some(reopen) if !reopen.promoted || !self.connection_geometry.received_frame => {
                reopen.abandon();
                if self.cancelled.is_none() && self.error.is_none() {
                    self.cancelled = Some(yinz_client::INTERRUPTED_EXIT_STATUS);
                }
                true
            },
            Some(reopen) => {
                self.reopen = Some(reopen);
                false
            },
            None => false,
        }
    }

    pub(super) fn reopen_overdue(&self, now: Instant) -> bool {
        self.reopen
            .as_ref()
            .and_then(Reopen::deadline)
            .is_some_and(|deadline| now >= deadline)
    }
}

/// Open the reopened window and drive it until it closes. `stream` is already connected
/// to the live session's socket; nothing here can spawn, create or resurrect a session.
///
/// With the launcher's `hooks` a signal closes the window and ends the process, as for a launched
/// window, and the window can reach SSH hosts. A remote successor (#260) brings the route its
/// signals already have in `signals`, because it prepared its forward under it.
pub(crate) fn run_resume(
    paths: Arc<yinz_runtime::RuntimePaths>,
    state: NativeResume,
    grant: NativeGrant,
    record: Record,
    transport: Transport,
    signals: Option<(Arc<crate::remote::Attachment>, crate::remote::LateWake)>,
    hooks: Option<crate::RemoteHooks>,
) -> Result<i32> {
    use std::io::IsTerminal;
    let args = TerminalArgs {
        session_name: state
            .target
            .name
            .as_ref()
            .map(|name| name.as_str().to_owned()),
        ..Default::default()
    };
    let opts = CliArgs::default();
    let show_errors = shows_startup_errors(&args, std::io::stderr().is_terminal());
    // Settings come from the record. The file still supplies themes and environment.
    let mut config = load_native_config(&opts, &paths).unwrap_or_else(|error| {
        log::warn!("reopening with default configuration: {error:#}");
        Default::default()
    });
    config.0.terminal = state.settings.clone();
    // As `run` does: the clipboard binds to the environment from before the event loop, and a
    // successor claims its record's publisher lease with that binding's desktop identity
    // (#428). Without it the claim is refused and copies fall back to the in-process clipboard.
    #[cfg(target_os = "linux")]
    let display_env = crate::input::clipboard_context::DisplayEnv::capture();
    let runner = Runner::build()?;
    if let Some((_, late)) = &signals {
        let wake = runner.wake();
        late.install(Box::new(move || {
            wake(REMOTE_WAKE);
        }));
    }
    let mut app = App::new(paths, args, opts, config, runner.wake(), runner.clipboard())?;
    #[cfg(target_os = "linux")]
    {
        app.display_env = Some(display_env);
    }
    app.show_errors = show_errors;
    app.hooks = hooks;
    let _signals = match (&signals, hooks) {
        (Some((attachment, _)), _) => {
            app.requests.shutdown = attachment.shutdown.clone();
            app.attachment = Some(attachment.clone());
            None
        },
        (None, Some(hooks)) => Some(app.route_signals(hooks.exit, true)?),
        (None, None) => None,
    };
    app.install_reopen(state, grant, record, transport);
    // The loop opens the recorded session itself, once it has a window.
    let ran = runner.run(&mut app, Host::YinzCli, |_, _| Ok(()));
    if let Some(reopen) = app.reopen.take() {
        reopen.abandon();
    }
    Ok(match app.finish_run(ran)? {
        crate::Ended::Normally => 0,
        crate::Ended::Cancelled(status) => status,
    })
}

#[cfg(test)]
#[path = "../unit/window_tests/reopen.rs"]
mod tests;
