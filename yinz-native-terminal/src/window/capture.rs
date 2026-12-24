//! Explicit source-window capture. The caller correlates the server's requesting_client
//! on the source connection, then polls for completion on the same window thread.
use super::*;
use crate::input::clipboard::{ClipboardRead, REAP_MARGIN};
use crate::resume::{ClipboardState, NativeResume, RemoteResumeTarget, WindowState};
#[cfg(test)]
use yinz_client::update::resume::NativeRecord;
use yinz_types::data::ClientId;

/// Who a capture is for. #256's v3 record carries the destination grant the reopened window
/// presents. #257's two-phase restart captures before any grant exists (`None`), and the
/// bound record's attempt entry carries each attempt's grant instead.
#[derive(Clone)]
pub(super) struct CaptureIdentity {
    pub connection: u64,
    pub operation: uuid::Uuid,
    pub original: ClientId,
    pub grant: Option<yinz_types::update_client::NativeGrant>,
    /// The session the record reopens, when it differs from the attached session's current
    /// name: a restart after the source was retired targets the replacement's name. `None`
    /// captures the attached session's name.
    pub target: Option<String>,
}

/// Live clipboard capture workers, each holding its capture deadline.
#[derive(Default)]
pub(super) struct CaptureWorkers(Vec<std::sync::Weak<Instant>>);

impl CaptureWorkers {
    /// At most this many workers may be alive, including wedged ones.
    const LIMIT: usize = 2;

    /// Register a new worker when none is alive, or when every live worker is past its
    /// deadline plus the reap margin. A worker that late can only be blocked in an
    /// unkillable kernel call, so it must not starve later captures.
    fn admit(&mut self, deadline: Instant, now: Instant) -> Option<Arc<Instant>> {
        self.0.retain(|worker| worker.strong_count() > 0);
        let wedged = self.0.iter().all(|worker| {
            worker
                .upgrade()
                .is_none_or(|late| now > *late + REAP_MARGIN)
        });
        if !wedged || self.0.len() >= Self::LIMIT {
            return None;
        }
        let active = Arc::new(deadline);
        self.0.push(Arc::downgrade(&active));
        Some(active)
    }

    #[cfg(test)]
    pub(super) fn alive(&self) -> usize {
        self.0
            .iter()
            .filter(|worker| worker.strong_count() > 0)
            .count()
    }
}

pub(super) struct PendingCapture {
    state: NativeResume,
    connection: u64,
    /// The attached session's name when the capture began.
    source: String,
    clipboard: Receiver<ClipboardRead>,
    deadline: Instant,
}

impl App {
    pub(super) fn capture_target(&self, connection: u64) -> Result<&str> {
        anyhow::ensure!(
            self.connection_id == connection
                && self.lost.borrow().is_none()
                && self.sender.is_some()
                && self.messages.is_some()
                && matches!(
                    self.opening_handshake(&self.endpoint),
                    session::Handshake::CaptureOpening { .. }
                )
                && self.connection_geometry.received_frame
                && self.opening.is_none()
                && self.pending_switch.is_none()
                && self.startup_error.is_none(),
            "capture requires the current attached graphical participant window"
        );
        self.args
            .session_name
            .as_deref()
            .context("missing active session name")
    }

    /// Where a remote window's successor reattaches (#260): the host this window's forward
    /// reaches and the settings it was prepared with, also after a switch to another machine. A
    /// window on a local session has none.
    pub(super) fn remote_target(&self) -> Result<Option<RemoteResumeTarget>> {
        match &self.endpoint {
            session::Endpoint::Local => Ok(None),
            session::Endpoint::Forwarded(Some(host)) => {
                let settings = self
                    .remote_updates
                    .as_ref()
                    .and_then(|settings| settings.get())
                    .context(
                        "the SSH configuration of this connection is unavailable to the \
                         restart record",
                    )?;
                Ok(Some(RemoteResumeTarget::new(
                    host.clone(),
                    settings.clone(),
                )))
            },
            session::Endpoint::Forwarded(None) => {
                bail!("a forward without a known host cannot be resumed")
            },
        }
    }

    /// Begin capturing this window for a native restart: measure the live window, then read
    /// the clipboard off the window thread. [`Self::poll_capture_state`] finishes it.
    pub(super) fn begin_capture(&mut self, identity: CaptureIdentity) -> Result<()> {
        let window = &self
            .surfaces
            .as_ref()
            .context("capture requires a live window")?
            .window;
        #[cfg(target_os = "linux")]
        let wayland = !self.x11;
        #[cfg(not(target_os = "linux"))]
        let wayland = false;
        let current =
            resume::Bounds::observe(window, wayland).context("measure graphical window")?;
        let maximized = window.is_maximized();
        let fullscreen = window.fullscreen().is_some();
        self.begin_capture_observed(identity, current, maximized, fullscreen)
    }

    pub(super) fn begin_capture_observed(
        &mut self,
        identity: CaptureIdentity,
        current: resume::Bounds,
        maximized: bool,
        fullscreen: bool,
    ) -> Result<()> {
        let source = self.capture_target(identity.connection)?.to_owned();
        anyhow::ensure!(
            self.capture_pending.is_none(),
            "window capture already in progress"
        );
        let target = identity.target.unwrap_or_else(|| source.clone());
        let remote = self.remote_target()?;
        let state = NativeResume {
            operation: identity.operation,
            source_client: identity.original,
            grant: identity.grant,
            target: SessionConnection {
                name: Some(target.into()),
                ..Default::default()
            },
            settings: self.settings.clone(),
            paints: self.paints,
            fonts: self.active_fonts.clone(),
            zoom: self.zoom,
            scale: self.scale,
            window: WindowState {
                current,
                normal: self.normal_bounds.clone(),
                maximized,
                fullscreen,
            },
            clipboard: ClipboardState::unavailable(),
            selection: self.selection.source_selection(&self.state),
            clipboard_lease: None,
            remote,
        };
        state.validate()?;
        let read = self
            .clipboard
            .lock()
            .map_err(|_| anyhow!("clipboard lock poisoned"))?
            .snapshot()?;
        self.start_clipboard_capture(identity.connection, source, state, read)
    }

    pub(super) fn start_clipboard_capture(
        &mut self,
        connection: u64,
        source: String,
        mut state: NativeResume,
        read: impl FnOnce(Instant, &mut dyn FnMut(ClipboardRead)) + Send + 'static,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(4);
        state.clipboard = ClipboardState::unavailable();
        let (send, clipboard) = mpsc::sync_channel(2);
        // An expired or retired capture may still be in provider setup. Its replies
        // belong to its own channel. Until it is wedged past its deadline, hand back
        // this snapshot with unavailable offers.
        if let Some(active) = self.capture_workers.admit(deadline, Instant::now()) {
            std::thread::Builder::new()
                .name("native-clipboard-read".into())
                .spawn(move || {
                    read(deadline, &mut |value| {
                        let _ = send.send(value);
                    });
                    drop(active);
                })
                .context("start clipboard capture")?;
        }
        self.capture_pending = Some(PendingCapture {
            state,
            connection,
            source,
            clipboard,
            deadline,
        });
        Ok(())
    }

    /// Finish a v3 capture into #256's private record.
    #[cfg(test)]
    pub(super) fn poll_capture(&mut self, now: Instant) -> Result<Option<NativeRecord>> {
        match self.poll_capture_state(now)? {
            Some(state) => state.write(&self.paths).map(Some),
            None => Ok(None),
        }
    }

    /// The captured state once the clipboard read finished or its deadline passed.
    pub(super) fn poll_capture_state(&mut self, now: Instant) -> Result<Option<NativeResume>> {
        let mut pending = self
            .capture_pending
            .take()
            .context("no pending capture on this attachment")?;
        anyhow::ensure!(
            self.capture_target(pending.connection)? == pending.source,
            "capture source changed"
        );
        loop {
            match pending.clipboard.try_recv() {
                Ok(value) => value.apply(&mut pending.state.clipboard),
                Err(mpsc::TryRecvError::Empty) if now < pending.deadline => {
                    self.capture_pending = Some(pending);
                    return Ok(None);
                },
                Err(_) => break,
            }
        }
        Ok(Some(pending.state))
    }
}
