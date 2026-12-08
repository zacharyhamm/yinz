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
use super::*;
use crate::emulation::selection::SourceSelection;
use crate::resume::{NativeResume, WindowState};
use interprocess::local_socket::Stream;
use std::path::PathBuf;
use yinz_client::update::native_attach::{Failure, Progress, ProvisionalAttachment};
use yinz_client::update::resume::NativeClaim;
use yinz_types::update_client::NativeGrant;

/// The reader wake of the provisional socket; connection ids never reach it, and it
/// differs from every other reserved wake (see `RESERVED_WAKES` in the window module).
pub(super) const REOPEN_WAKE: u64 = u64::MAX - 3;
/// The destination's attempt lifetime counts from issuance, so waiting longer than it
/// can only end in a refusal.
const REOPEN_LIMIT: Duration = Duration::from_secs(30);

pub(super) struct Reopen {
    claim: Option<NativeClaim>,
    grant: NativeGrant,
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
}

impl Reopen {
    pub(super) fn deadline(&self) -> Option<Instant> {
        (!self.promoted).then_some(self.deadline)
    }

    /// End the attempt: withdraw an unfinished provisional attachment, and consume the
    /// record once its claim was presented, since no later attempt can be admitted.
    fn abandon(mut self) {
        if let Some(mut driver) = self.driver.take() {
            driver.cancel();
        }
        if let Some(claim) = self.claim.take() {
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

/// How to reopen the session in an ordinary window after a failure.
pub(crate) fn reattach_guidance(name: &str) -> String {
    format!(
        "Reattach with `yinz terminal -- {}`.",
        yinz_runtime::session_checkpoint::shell_argument(name)
    )
}

impl App {
    /// Seed the window from the record instead of configuration: settings, paints and zoom,
    /// normal bounds and an in-memory clipboard. Fonts follow at window creation, from the
    /// restored zoom and the window's actual scale.
    pub(super) fn install_reopen(
        &mut self,
        state: NativeResume,
        claim: NativeClaim,
        stream: Stream,
        socket: PathBuf,
    ) {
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
        let deadline = Instant::now() + REOPEN_LIMIT;
        // The ordinary first-frame deadline starts once the promotion opens.
        self.connection_geometry.first_frame_deadline = deadline + FIRST_FRAME_TIMEOUT;
        self.reopen = Some(Reopen {
            claim: Some(claim),
            grant: state.grant,
            window: state.window,
            selection: state.selection,
            stream: Some(stream),
            driver: None,
            messages: None,
            socket,
            name,
            deadline,
            presented: false,
            promoted: false,
            frame: None,
        });
    }

    fn reopen_assets(&self, size: Size) -> yinz_types::input::cli_assets::CliAssets {
        yinz_types::input::cli_assets::CliAssets {
            terminal_window_size: size,
            host_terminal_env: yinz_runtime::host_terminal_env::host_terminal_env_with_overrides(
                &Default::default(),
            ),
            timezone: yinz_runtime::client_time::capture_timezone(),
            retains_source_on_switch: true,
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
        Ok(())
    }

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
        self.selection.clear();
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
        let assets = self.reopen_assets(size);
        let reopen = self.reopen.as_mut().context("no native reopening")?;
        let assets = reopen
            .driver
            .as_ref()
            .context("no provisional attachment")?
            .promotion_assets(assets)?;
        let stream = yinz_ipc::consts::ipc_connect(&socket)
            .map_err(|error| session::connect_error(&name, &socket, &error))?;
        let connection = session::promotion(stream, name, assets)?;
        reopen.promoted = true;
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
        if let Some(claim) = reopen.claim.take() {
            claim
                .consume()
                .context("remove consumed native resume record")
                .non_fatal();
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
        let guidance = format!(
            "could not reopen the native window on session {:?}. {}",
            reopen.name,
            reattach_guidance(&reopen.name)
        );
        reopen.abandon();
        // A promotion that opened its ordinary attachment releases it with the error.
        self.fail_with(error.context(guidance), exit);
    }

    /// Closing the window before promotion withdraws the claim.
    pub(super) fn cancel_reopen(&mut self) -> bool {
        match self.reopen.take() {
            Some(reopen) if !reopen.promoted || !self.connection_geometry.received_frame => {
                reopen.abandon();
                self.cancelled = Some(yinz_client::INTERRUPTED_EXIT_STATUS);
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
pub(crate) fn run_resume(
    paths: Arc<yinz_runtime::RuntimePaths>,
    state: NativeResume,
    claim: NativeClaim,
    stream: Stream,
    socket: PathBuf,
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
    let event_loop = EventLoop::<u64>::with_user_event()
        .build()
        .map_err(|error| anyhow::Error::from(error).context(NO_DISPLAY))?;
    let proxy = event_loop.create_proxy();
    let mut app = App::new(
        paths,
        args,
        opts,
        config,
        Arc::new(move |id| proxy.send_event(id).is_ok()),
        Clipboard::open,
    )?;
    app.show_errors = show_errors;
    app.install_reopen(state, claim, stream, socket);
    let ran = event_loop
        .run_app(&mut app)
        .context("run native event loop");
    if let Some(reopen) = app.reopen.take() {
        reopen.abandon();
    }
    ran?;
    match (app.error, app.cancelled) {
        (Some(error), _) => Err(error),
        (None, Some(status)) => Ok(status),
        (None, None) => Ok(0),
    }
}

#[cfg(test)]
#[path = "../unit/window_tests/reopen.rs"]
mod tests;
