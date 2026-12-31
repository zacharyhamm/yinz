//! Display-free graphical client over an established forward.
//!
//! [`ForwardedWindow`] opens exactly what `run_forwarded` hands the window,
//! `App::start_session(Some(session::forwarded(..)))`, so the forwarded opening, the
//! handshake, the reader thread and every message handler are the production ones. Only
//! winit's event loop and surface measurement are replaced: a virtual inner surface size
//! stands in for the measured window both when the first frame lands and on resize.
use super::*;
use std::sync::mpsc::RecvTimeoutError;
use winit::dpi::PhysicalPosition;
use winit::event::DeviceId;

/// A window App attached through a forwarded stream, pumped on the caller's thread.
pub struct ForwardedWindow {
    pub(super) app: App,
    wakes: Receiver<u64>,
    /// The inner surface size, in physical pixels, that measurement reports.
    surface: PhysicalSize<u32>,
    exited: bool,
    // Text stands in for RGBA textures on the virtual surface.
    textures: HashMap<String, Vec<String>>,
    texture_size: (u32, u32),
    /// A remote run's state and preparation worker, finished as `run_remote` finishes them.
    remote: Option<(
        Arc<crate::remote::Attachment>,
        Option<std::thread::JoinHandle<()>>,
    )>,
}

impl Drop for ForwardedWindow {
    fn drop(&mut self) {
        if let Some((attachment, worker)) = self.remote.take() {
            self.app.finish_remote(&attachment, worker);
        }
    }
}

impl ForwardedWindow {
    #[cfg(test)]
    pub(super) fn next_inventory_test_wake(&self) -> u64 {
        self.wakes
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
    }

    /// Load config as the window does, then open the forwarded attachment.
    pub fn start(
        opts: CliArgs,
        args: TerminalArgs,
        stream: interprocess::local_socket::Stream,
        host: Option<String>,
        name: String,
        focus: &SessionConnection,
    ) -> Result<Self> {
        let (wake, wakes) = mpsc::channel();
        let paths = std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process()?);
        let mut config = load_native_config(&opts, &paths)?;
        // This fixture drives input without presenting a graphical surface.
        config.1.disable_splash_screen = Some(true);
        let connection = session::forwarded(
            stream,
            host,
            None,
            name,
            &args,
            focus,
            args.opening_size(),
            session::Limits::default(),
            session::Participation::Declined,
        );
        let mut app = App::new(
            paths,
            args,
            opts,
            config,
            Arc::new(move |id| wake.send(id).is_ok()),
            Clipboard::in_memory,
        )?;
        app.start_session(Some(connection), crate::Host::Embedding)?;
        let surface = Self::surface_for(&app, app.connection_geometry.seed);
        Ok(Self {
            app,
            wakes,
            surface,
            exited: false,
            textures: HashMap::new(),
            texture_size: (0, 0),
            remote: None,
        })
    }

    /// Open the window as `run_remote` does: `prepare` runs on the production worker while the
    /// window is connecting, and the attachment is installed from its result at the window's
    /// grid. Returns once installed, or with the error the window would show. With `reattach`,
    /// a forward lost after the first frame is recovered as the window recovers it, while
    /// [`ForwardedWindow::pump_until`] runs the loop's recovery work.
    pub fn start_remote(
        opts: CliArgs,
        args: TerminalArgs,
        host: String,
        prepare: crate::remote::Prepare,
        reattach: Option<crate::remote::Reattach>,
        timeout: Duration,
    ) -> Result<Self> {
        let (wake, wakes) = mpsc::channel();
        let paths = std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process()?);
        let mut config = load_native_config(&opts, &paths)?;
        // This fixture drives input without presenting a graphical surface.
        config.1.disable_splash_screen = Some(true);
        let mut app = App::new(
            paths,
            args,
            opts,
            config,
            Arc::new(move |id| wake.send(id).is_ok()),
            Clipboard::in_memory,
        )?;
        let attachment = Arc::new(crate::remote::Attachment::default());
        let worker = app.start_remote(host, prepare, attachment.clone(), None, reattach)?;
        let surface = Self::surface_for(&app, app.connection_geometry.seed);
        let mut window = Self {
            app,
            wakes,
            surface,
            exited: false,
            textures: HashMap::new(),
            texture_size: (0, 0),
            remote: Some((attachment, Some(worker))),
        };
        let limit = Instant::now() + timeout;
        while window.app.connecting.is_some() {
            let now = Instant::now();
            anyhow::ensure!(now < limit, "timed out connecting the remote window");
            match window.wakes.recv_timeout(limit - now) {
                Ok(REMOTE_WAKE) => {
                    let mut exited = false;
                    window.app.remote_wake(|| exited = true);
                    window.exited |= exited;
                },
                Ok(_) | Err(RecvTimeoutError::Timeout) => {},
                Err(RecvTimeoutError::Disconnected) => bail!("remote wake channel closed"),
            }
        }
        if let Some(error) = window.app.error.take() {
            return Err(error);
        }
        anyhow::ensure!(
            window.app.sender.is_some(),
            "the remote window installed no attachment"
        );
        Ok(window)
    }

    /// The inner size whose measurement yields `grid` with the live cell and padding.
    fn surface_for(app: &App, grid: Size) -> PhysicalSize<u32> {
        let padding = app.padding_layout();
        let metrics = app.cache.metrics();
        PhysicalSize::new(
            padding.horizontal() + grid.cols as u32 * metrics.width.max(1),
            padding.vertical() + grid.rows as u32 * metrics.height.max(1),
        )
    }

    /// Apply session messages as reader wakes arrive until `done` holds.
    pub fn pump_until(
        &mut self,
        what: &str,
        timeout: Duration,
        mut done: impl FnMut(&Self) -> bool,
    ) -> Result<()> {
        self.pump_draws(what, timeout, |window| done(window))
    }

    /// Like pump_until, allowing a virtual presentation before each observation.
    pub fn pump_draws(
        &mut self,
        what: &str,
        timeout: Duration,
        done: impl FnMut(&mut Self) -> bool,
    ) -> Result<()> {
        anyhow::ensure!(
            self.pump(what, Instant::now() + timeout, done)?,
            "timed out waiting for {what}"
        );
        Ok(())
    }

    /// Observe every turn until the next scheduled input, even when no frame arrives.
    pub fn pump_to(&mut self, deadline: Instant, mut observe: impl FnMut(&Self)) -> Result<()> {
        self.pump("scheduled input", deadline, |window| {
            observe(window);
            false
        })?;
        Ok(())
    }

    fn pump(
        &mut self,
        what: &str,
        limit: Instant,
        mut done: impl FnMut(&mut Self) -> bool,
    ) -> Result<bool> {
        loop {
            if done(self) {
                return Ok(true);
            }
            anyhow::ensure!(!self.exited, "the attachment exited before {what}");
            let now = Instant::now();
            if now >= limit {
                return Ok(false);
            }
            // Short slices let `done` observe state outside the App, such as a relay log,
            // while the App keeps answering host queries promptly.
            match self
                .wakes
                .recv_timeout((limit - now).min(Duration::from_millis(20)))
            {
                Ok(REMOTE_WAKE) => {
                    let mut exited = false;
                    self.app.remote_wake(|| exited = true);
                    self.exited |= exited;
                },
                Ok(INVENTORY_WAKE) => self
                    .app
                    .dispatch_user_event(INVENTORY_WAKE, || self.exited = true),
                Ok(id) if id == self.app.connection_id => self.receive()?,
                // A staged recovery attempt; wakes with retired ids change nothing.
                Ok(id) => self.app.receive_switch(id, Instant::now())?,
                Err(RecvTimeoutError::Timeout) => {},
                Err(RecvTimeoutError::Disconnected) => bail!("reader wake channel closed"),
            }
            // The loop's `about_to_wait` work, which the event loop runs between wakes.
            self.app
                .recovery_tick(Instant::now(), std::time::SystemTime::now());
            // The virtual surface presents the recovered screen at the end of this turn.
            self.app.recovery_frame_presented(Instant::now());
            self.exited |= self.app.exit_requested;
        }
    }

    /// One message per wake, as the event loop's `user_event` takes it.
    fn receive(&mut self) -> Result<()> {
        let message = match receive_message(self.app.messages.as_ref()) {
            Ok(Some(message)) => message,
            Ok(None) => return Ok(()),
            Err(error) if error.is::<Lost>() && self.app.recoverable() => {
                self.app
                    .lose_connection(format!("{error:#}"), Instant::now());
                return Ok(());
            },
            Err(error) => return Err(error),
        };
        // Production measures the surface where these call `refresh_geometry`, which does
        // nothing without one; measure the virtual surface in its place.
        let remeasure = matches!(message, ServerToClientMsg::QueryTerminalSize)
            || (!self.app.connection_geometry.received_frame
                && matches!(message, ServerToClientMsg::RenderFrame { .. }));
        let mut exited = false;
        self.app.handle_message(message, || exited = true)?;
        self.exited |= exited;
        if remeasure && self.app.connection_geometry.received_frame {
            self.publish()?;
        }
        Ok(())
    }

    fn publish(&mut self) -> Result<()> {
        if let Some(geometry) = self.app.measure_geometry(self.surface)? {
            self.app.publish_geometry(geometry)?;
        }
        Ok(())
    }

    /// Resize the virtual surface to show `grid`, as `resize_to` does for a window.
    pub fn resize(&mut self, grid: Size) -> Result<()> {
        self.surface = Self::surface_for(&self.app, grid);
        self.publish()
    }

    /// Has the server applied this viewer's cell measurements?
    pub fn pane_metrics_confirmed(&self) -> bool {
        self.app.pane_metrics_confirmed()
    }

    /// Has this attachment acknowledged every counted input written so far?
    pub fn inputs_acknowledged(&self) -> bool {
        self.app.state.handled_inputs() == self.app.connection_geometry.sent.get()
    }

    /// Run the native capture and presentation decisions for an unobscured,
    /// stationary window. Return the copied preview rows (None for a live
    /// draw) and the equivalent RGBA storage of all retained textures.
    pub fn navigation_draw(&mut self) -> (Option<Vec<String>>, u64) {
        let size = (self.surface.width, self.surface.height);
        let app = &mut self.app;
        let rows = app.refresh_rows(Some(size)).unwrap().unwrap();
        let origin = app.content_origin(size);
        let band = app
            .padding_layout()
            .band_origin(origin, app.cache.metrics());
        let paint = app.tab_paint(
            false,
            rows.preedit.as_ref(),
            app.focus_outline(Instant::now()).is_some(),
        );
        let capture = app.tabs.prepare(&app.state, size, paint.capture).is_some()
            && app.prepare_tab_capture(size, origin, band);
        if self.texture_size != size {
            self.textures.clear();
            self.texture_size = size;
        }
        self.textures
            .retain(|id, _| app.tabs.retained_ids().contains(id));
        let live = app
            .state
            .navigation()
            .filter(|_| capture)
            .map(|nav| nav.active.as_str());
        if let Some(id) = live {
            self.textures.insert(id.to_owned(), app.drawn_rows());
        }
        let preview = app
            .tabs
            .preview()
            .filter(|id| self.textures.contains_key(*id));
        let mut copied = None;
        app.tabs.copy_tab(preview, live, &app.paints, |id, _| {
            // The first frame of a cold destination can arrive before
            // its covering ack. Copying the just-captured live texture
            // in that case is not a hit on previously retained pixels.
            if Some(id) != live {
                copied = Some(self.textures[id].clone());
            }
        });
        app.present_tab(TabDisplay::visible(preview));
        (
            copied,
            self.textures.len() as u64 * u64::from(size.0) * u64::from(size.1) * 4,
        )
    }

    /// Pixel bounds of the temporary focus outline on the next local draw.
    pub fn focus_preview(&self) -> Option<(i32, u32)> {
        let scene = self.app.focus_outline(Instant::now())?;
        let edge = scene.rects.first()?;
        Some((edge.x, edge.width))
    }

    pub fn key(&mut self, text: &str) -> Result<()> {
        self.app.key_pressed(
            &keyboard::Press::new(Key::Character(text.into()), ModifiersState::empty()),
            false,
        )
    }

    pub fn enter(&mut self) -> Result<()> {
        self.app.key_pressed(
            &keyboard::Press::new(Key::Named(NamedKey::Enter), ModifiersState::empty()),
            false,
        )
    }

    fn named(&mut self, key: NamedKey, modifiers: ModifiersState) -> Result<()> {
        self.app
            .key_pressed(&keyboard::Press::new(Key::Named(key), modifiers), false)
    }

    pub fn alt_right(&mut self) -> Result<()> {
        self.named(NamedKey::ArrowRight, ModifiersState::ALT)
    }

    pub fn alt_down(&mut self) -> Result<()> {
        self.named(NamedKey::ArrowDown, ModifiersState::ALT)
    }

    pub fn shift_enter(&mut self) -> Result<()> {
        self.named(NamedKey::Enter, ModifiersState::SHIFT)
    }

    pub fn backspace(&mut self) -> Result<()> {
        self.named(NamedKey::Backspace, ModifiersState::empty())
    }

    pub fn escape(&mut self) -> Result<()> {
        self.named(NamedKey::Escape, ModifiersState::empty())
    }

    pub fn control(&mut self, letter: char) -> Result<()> {
        self.app.key_pressed(
            &keyboard::Press::new(
                Key::Character(letter.to_string().into()),
                ModifiersState::CONTROL,
            ),
            false,
        )
    }

    /// Put `text` on the in-memory clipboard, then paste it as the window does.
    pub fn paste(&mut self, text: &str) -> Result<()> {
        self.app.set_clipboard(text.into());
        self.app.paste()
    }

    pub fn focus(&mut self, focused: bool) -> Result<()> {
        self.app.set_focused(focused)
    }

    fn event(&mut self, event: WindowEvent) -> Result<()> {
        let mut exited = false;
        self.app.event(event, || exited = true)?;
        self.exited |= exited;
        Ok(())
    }

    /// Move the pointer to the middle of grid cell (`row`, `col`).
    pub fn pointer(&mut self, row: usize, col: usize) -> Result<()> {
        let metrics = self.app.cache.metrics();
        // `App::cell` measures against the surfaces it has; this App has none.
        let origin = self.app.content_origin((0, 0));
        let position = PhysicalPosition::new(
            f64::from(origin.0) + (col as f64 + 0.5) * f64::from(metrics.width),
            f64::from(origin.1) + (row as f64 + 0.5) * f64::from(metrics.height),
        );
        self.event(WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position,
        })
    }

    /// Model a pointer already resting in the padding, with no pending hover.
    pub fn rest_in_left_padding(&mut self, row: usize) {
        self.app.settings.padding_left = Some(6.0);
        let origin = self.app.content_origin((0, 0));
        self.app.pointer = (
            f64::from(origin.0) - 1.0,
            f64::from(origin.1) + (row as f64 + 0.5) * f64::from(self.app.cache.metrics().height),
        );
        assert!(self.app.pointer_past_grid());
        assert_eq!(self.app.cell(), (row, 0));
    }

    pub fn left_button(&mut self, pressed: bool) -> Result<()> {
        self.event(WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state: if pressed {
                ElementState::Pressed
            } else {
                ElementState::Released
            },
            button: MouseButton::Left,
        })
    }

    pub fn render_compression(&self) -> bool {
        self.app
            .state
            .negotiated(yinz_types::render_negotiation::QUIC_ZSTD)
    }

    pub fn state(&self) -> &TerminalState {
        &self.app.state
    }

    pub fn shows(&self, marker: &str) -> bool {
        self.row_with(marker).is_some()
    }

    /// The first visible row containing `marker`.
    pub fn row_with(&self, marker: &str) -> Option<String> {
        let size = self.app.state.size();
        (0..size.rows)
            .map(|row| self.line(row))
            .find(|line| line.contains(marker))
    }

    /// The grid cell where `marker` starts, on the first visible row containing it.
    pub fn find(&self, marker: &str) -> Option<(usize, usize)> {
        (0..self.app.state.size().rows).find_map(|row| {
            let line = self.line(row);
            line.find(marker)
                .map(|byte| (row, line[..byte].chars().count()))
        })
    }

    fn line(&self, row: usize) -> String {
        (0..self.app.state.size().cols)
            .map(|col| self.app.state.screen().cell(row, col).character())
            .collect()
    }

    /// Quick echo samples and the first gate blocking a preview of a plain letter.
    pub fn prediction_status(&self) -> (usize, Option<&'static str>) {
        self.app.prediction_status()
    }

    /// The text of the grid's rows as the window draws them, with the text it draws before the
    /// session shows it. Compare [`Self::applied_rows`].
    pub fn drawn_rows(&self) -> Vec<String> {
        self.app.drawn_rows()
    }

    /// Cursor drawn on the main grid, including any preedit displacement.
    pub fn drawn_cursor(&self) -> Option<(usize, usize)> {
        self.app.with_next_draw(|draw| {
            let (cursor, visible) = draw.cursor_trail_state();
            visible.then_some((cursor.row, cursor.col))
        })
    }

    /// The text of the grid's rows in the last frame.
    pub fn applied_rows(&self) -> Vec<String> {
        (0..self.app.state.size().rows)
            .map(|row| self.line(row))
            .collect()
    }

    pub fn mouse_mode(&self) -> bool {
        self.app.mouse_mode
    }

    pub fn selection_text(&self) -> Option<String> {
        self.app.selection.text(self.app.state.screen())
    }

    pub fn clipboard(&self) -> Option<String> {
        self.app.get_clipboard()
    }

    pub fn set_clipboard(&mut self, text: &str) {
        self.app.set_clipboard(text.into());
    }

    /// The live cell size in physical pixels.
    pub fn cell(&self) -> (usize, usize) {
        let metrics = self.app.cache.metrics();
        (metrics.width as usize, metrics.height as usize)
    }

    /// The grid this window last reported to the session.
    pub fn reported_grid(&self) -> Option<Size> {
        self.app
            .connection_geometry
            .reported
            .map(|geometry| geometry.grid)
    }

    /// The bytes `window_host_reply` answers for `query` at this moment.
    pub fn host_reply(&self, query: &[u8]) -> Vec<u8> {
        let size = self.app.state.size();
        let geometry = host_query_geometry(
            self.app.connection_geometry.reported,
            Size {
                rows: size.rows,
                cols: size.cols,
            },
            self.app.cache.metrics(),
        );
        match window_host_reply(0, query, geometry, &self.app.paints) {
            ClientToServerMsg::ForwardedReplyFromHost { reply_bytes, .. } => reply_bytes,
            _ => unreachable!("window_host_reply answers with a forwarded reply"),
        }
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    /// Whether the window is between losing its attachment and adopting a replacement.
    pub fn recovering(&self) -> bool {
        self.app.recovering()
    }

    /// Whether the window shows that nothing arrives through its tunnel.
    pub fn out_of_contact(&self) -> bool {
        self.app.contact_overlay(Instant::now()).is_some()
    }

    /// The local socket of the forward the window currently owns.
    pub fn forward_socket(&self) -> Option<std::path::PathBuf> {
        self.app
            .prepared
            .as_ref()
            .map(|prepared| prepared.socket().to_owned())
    }

    /// The session the window is attached to, renames included.
    pub fn session_name(&self) -> Option<&str> {
        self.app.args.session_name.as_deref()
    }

    /// How many reconnection attempts the current or last recovery started.
    pub fn recovery_attempts(&self) -> usize {
        self.app
            .recovery
            .as_ref()
            .map_or(0, |recovery| recovery.attempt_number)
    }

    /// The error the run ends with, such as a recovery's permanent stop.
    pub fn error(&self) -> Option<String> {
        self.app.error.as_ref().map(|error| format!("{error:#}"))
    }
}
