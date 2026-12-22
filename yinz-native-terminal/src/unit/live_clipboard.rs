//! Display-free graphical client for the clipboard publisher fixtures. It binds through the
//! same clipboard binding a window uses, from a real fixture connection, and drives the App's
//! real message, key and pointer handlers, which a headless seat cannot deliver to a window.
use super::*;
use crate::input::clipboard_publisher::fixture_clients::FixtureBinding;

pub struct LiveClipboard {
    app: App,
    wakes: mpsc::Receiver<u64>,
    exited: bool,
}

impl LiveClipboard {
    /// Attach to `session` through the configuration in `opts`, with the clipboard bound as
    /// `binding` and publishers served from `executable`. The window starts from the
    /// in-process system clipboard a real window opens when `system_clipboard` is set, and
    /// from an in-memory one otherwise.
    pub fn open(
        opts: CliArgs,
        session: &str,
        binding: &FixtureBinding,
        executable: &std::path::Path,
        system_clipboard: bool,
    ) -> Result<Self> {
        Self::open_with(opts, session, binding, executable, system_clipboard, false)
    }

    /// Attach as [`Self::open`] does, as a window carrying a publisher lease (#333): marked as
    /// awaiting adoption before it binds, so its copies are held and its pastes read nothing
    /// until it adopts the leased publisher.
    pub fn open_awaiting_adoption(
        opts: CliArgs,
        session: &str,
        binding: &FixtureBinding,
        executable: &std::path::Path,
    ) -> Result<Self> {
        Self::open_with(opts, session, binding, executable, false, true)
    }

    fn open_with(
        opts: CliArgs,
        session: &str,
        binding: &FixtureBinding,
        executable: &std::path::Path,
        system_clipboard: bool,
        awaiting_adoption: bool,
    ) -> Result<Self> {
        let args = TerminalArgs {
            session_name: Some(session.into()),
            rows: Some(24),
            cols: Some(80),
            ..Default::default()
        };
        let (wake, wakes) = mpsc::channel();
        let paths = std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process()?);
        let mut config = load_native_config(&opts, &paths)?;
        // This fixture drives input without presenting a graphical surface.
        config.1.disable_splash_screen = Some(true);
        let publisher = config.0.terminal.clipboard_publisher_enabled();
        let mut app = App::new(
            paths,
            args,
            opts,
            config,
            Arc::new(move |id| wake.send(id).is_ok()),
            if system_clipboard {
                Clipboard::open
            } else {
                Clipboard::in_memory
            },
        )?;
        {
            let mut clipboard = app
                .clipboard
                .lock()
                .map_err(|_| anyhow!("clipboard lock poisoned"))?;
            clipboard.serve_from(executable.to_owned());
            if awaiting_adoption {
                clipboard.await_adoption();
            }
            clipboard.bind(binding.0.clone(), binding.1, publisher);
        }
        live_window::open_running(&mut app, Host::Embedding)?;
        Ok(Self {
            app,
            wakes,
            exited: false,
        })
    }

    /// Handle wakes, including finished paste reads, until `done` holds or `timeout` passes.
    pub fn pump_until(
        &mut self,
        what: &str,
        timeout: Duration,
        done: impl Fn(&Self) -> bool,
    ) -> Result<()> {
        let limit = Instant::now() + timeout;
        while !done(self) {
            anyhow::ensure!(
                !self.exited,
                "the attachment exited while waiting for {what}"
            );
            let remaining = limit.saturating_duration_since(Instant::now());
            anyhow::ensure!(!remaining.is_zero(), "timed out waiting for {what}");
            // Short slices let `done` observe state outside the window, such as pane output.
            let id = match self
                .wakes
                .recv_timeout(remaining.min(Duration::from_millis(50)))
            {
                Ok(id) => id,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(error) => return Err(anyhow!("{error}").context(format!("waiting for {what}"))),
            };
            let mut exited = false;
            self.app.dispatch_user_event(id, || exited = true);
            self.exited |= exited;
            if let Some(error) = self.app.error.take() {
                return Err(error.context(format!("while waiting for {what}")));
            }
        }
        Ok(())
    }

    /// Whether the window's grid shows `marker`.
    pub fn shows(&self, marker: &str) -> bool {
        let size = self.app.state.size();
        (0..size.rows).any(|row| {
            (0..size.cols)
                .map(|col| self.app.state.screen().cell(row, col).character())
                .collect::<String>()
                .contains(marker)
        })
    }

    pub fn wait_for(&mut self, marker: &str, timeout: Duration) -> Result<()> {
        self.pump_until(marker, timeout, |live| live.shows(marker))
    }

    /// A copy as a server clipboard update applies it.
    pub fn copy(&mut self, target: ClipboardTarget, text: &str) {
        self.app.write_clipboard(target, text.to_owned());
    }

    /// Ctrl+Shift+V through the key handler.
    pub fn paste_shortcut(&mut self) -> Result<()> {
        self.app.key_pressed(
            &keyboard::Press::new(
                Key::Character("v".into()),
                ModifiersState::CONTROL | ModifiersState::SHIFT,
            ),
            false,
        )
    }

    fn button(&mut self, button: MouseButton, state: ElementState) -> Result<()> {
        self.app.event(
            WindowEvent::MouseInput {
                device_id: winit::event::DeviceId::dummy(),
                state,
                button,
            },
            || {},
        )
    }

    fn point_at(&mut self, row: usize, col: usize) -> Result<()> {
        let metrics = self.app.cache.metrics();
        let origin = self.app.content_origin((0, 0));
        let x = f64::from(origin.0) + (col as f64 + 0.5) * f64::from(metrics.width);
        let y = f64::from(origin.1) + (row as f64 + 0.5) * f64::from(metrics.height);
        self.app.event(
            WindowEvent::CursorMoved {
                device_id: winit::event::DeviceId::dummy(),
                position: winit::dpi::PhysicalPosition::new(x, y),
            },
            || {},
        )
    }

    /// Middle click through the pointer handler.
    pub fn middle_click(&mut self) -> Result<()> {
        self.button(MouseButton::Middle, ElementState::Pressed)?;
        self.button(MouseButton::Middle, ElementState::Released)
    }

    /// A left-button drag across one row, reported to the server as pane mouse events.
    pub fn drag(&mut self, row: usize, from: usize, to: usize) -> Result<()> {
        self.point_at(row, from)?;
        self.button(MouseButton::Left, ElementState::Pressed)?;
        for col in from..=to {
            self.point_at(row, col)?;
        }
        self.button(MouseButton::Left, ElementState::Released)
    }

    /// Whether a paste read is still running off the window thread.
    pub fn paste_busy(&self) -> bool {
        self.app.paste_worker.busy()
    }

    /// Whether the window copies and pastes through an in-memory clipboard.
    pub fn in_memory(&self) -> bool {
        self.app
            .clipboard
            .lock()
            .is_ok_and(|clipboard| clipboard.in_memory_mode())
    }

    fn clipboard(&self) -> Result<std::sync::MutexGuard<'_, Clipboard>> {
        self.app
            .clipboard
            .lock()
            .map_err(|_| anyhow!("clipboard lock poisoned"))
    }

    /// The identity this window presents to a lease claim, from its own display connection.
    pub fn desktop(&self) -> Option<crate::clipboard_fixture::DesktopIdentity> {
        self.clipboard().ok()?.desktop_identity()
    }

    /// Whether the window holds its copies for a lease it has not adopted yet.
    pub fn holding(&self) -> bool {
        self.clipboard().is_ok_and(|clipboard| clipboard.holding())
    }

    /// Activate `claim` and install the leased publisher in this window's clipboard.
    pub fn adopt(
        &mut self,
        claim: crate::clipboard_fixture::FixtureClaim,
        binding: &FixtureBinding,
    ) -> Result<()> {
        claim.adopt_into(&mut *self.clipboard()?, binding)
    }

    /// End the adopted lease, so ordinary Idle and Shutdown resume.
    pub fn close_recovery(&self) -> Result<()> {
        let clipboard = self.clipboard()?;
        clipboard
            .publisher()
            .context("the window has no adopted publisher")?
            .close_recovery(Instant::now() + Duration::from_secs(5))
    }

    /// The running publisher's process id, when this window publishes.
    pub fn publisher_pid(&self) -> Option<u32> {
        self.app
            .clipboard
            .lock()
            .ok()
            .and_then(|clipboard| clipboard.publisher().and_then(|handle| handle.pid()))
    }
}
