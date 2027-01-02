//! Supervises an established remote attachment without releasing the terminal workers.
use crate::{
    command_is_executing::CommandIsExecuting,
    os_input_output::ClientOsApi,
    remote_failure::{ConnectionFailure, FailureKind},
    session_switch::{self, PreparedConnection},
    terminal_escapes::color_code,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};
use unicode_width::UnicodeWidthChar;
use yinz_config::config::Config;
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    input::{cli_assets::CliAssets, options::Options},
    pane_size::Size,
    style::{default_palette, HostTerminalThemeMode, StyleDeclaration},
};

pub(crate) const READ_POLL: Duration = Duration::from_millis(100);
/// How long one write to a remote attachment may block before the attachment counts as lost.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long one reconnection attempt may take, from preparation to the first repaint.
pub const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(30);

/// Remote reads poll every 100ms, even when the server has nothing to send.
/// A long gap means the client may have been suspended with a stale SSH tunnel.
/// Use wall time because Instant does not include suspend on every platform.
/// A forward clock adjustment or prolonged scheduling stall can also trigger a
/// unnecessary reconnect; a backwards adjustment simply starts a new interval.
pub(crate) struct ResumeDetector {
    last_poll: SystemTime,
}
impl ResumeDetector {
    pub(crate) fn new(now: SystemTime) -> Self {
        Self { last_poll: now }
    }

    pub(crate) fn resumed(&mut self, now: SystemTime) -> bool {
        let previous = std::mem::replace(&mut self.last_poll, now);
        now.duration_since(previous)
            .is_ok_and(|gap| gap >= Duration::from_secs(5))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Connected,
    Reconnecting,
    Repainting,
    Stopped,
}

struct State {
    generation: u64,
    phase: Phase,
    failure: Option<String>,
    reader_drained: bool,
    quit_requested: bool,
    capabilities: Vec<ClientToServerMsg>,
}

/// Shared with the transport and keyboard workers. It never holds an IPC lock.
#[derive(Clone)]
pub struct RecoveryControl {
    state: Arc<Mutex<State>>,
    cancelled: Arc<AtomicBool>,
    command: CommandIsExecuting,
}
impl RecoveryControl {
    pub(crate) fn new(command: CommandIsExecuting) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                generation: 0,
                phase: Phase::Connected,
                failure: None,
                reader_drained: false,
                quit_requested: false,
                capabilities: Vec::new(),
            })),
            cancelled: Arc::new(AtomicBool::new(false)),
            command,
        }
    }
    pub(crate) fn stamp(&self) -> (u64, bool) {
        let state = self.state.lock().unwrap();
        (state.generation, state.phase == Phase::Connected)
    }
    pub(crate) fn phase(&self) -> Phase {
        self.state.lock().unwrap().phase
    }
    pub(crate) fn can_write(&self) -> bool {
        matches!(self.phase(), Phase::Connected | Phase::Repainting)
    }
    pub(crate) fn accepts(&self, generation: u64) -> bool {
        self.stamp().0 == generation
    }
    pub(crate) fn can_read(&self, generation: u64) -> bool {
        let state = self.state.lock().unwrap();
        state.generation == generation && state.phase != Phase::Stopped
    }
    /// Called by the client loop after all preceding router messages were handled.
    pub(crate) fn reader_drained(&self, generation: u64) {
        let mut state = self.state.lock().unwrap();
        if state.generation == generation && state.phase == Phase::Reconnecting {
            state.reader_drained = true;
            // The server was asked to end this attachment, and no answer came before the
            // connection did. Nothing is left to reconnect for.
            if state.quit_requested {
                self.cancelled.store(true, Ordering::Release);
            }
        }
    }
    pub(crate) fn lost(&self, generation: u64, diagnostic: String) {
        let mut state = self.state.lock().unwrap();
        if state.generation == generation
            && matches!(state.phase, Phase::Connected | Phase::Repainting)
        {
            state.phase = Phase::Reconnecting;
            state.failure = Some(diagnostic);
            state.reader_drained = false;
            self.command.clone().unblock_input_thread();
        }
    }
    /// Remember that the user wants to leave, so that a lost connection is not replaced. Returns
    /// whether the server is connected and so has to be asked. Otherwise this cancels recovery.
    pub(crate) fn request_quit(&self) -> bool {
        let connected = {
            let mut state = self.state.lock().unwrap();
            state.quit_requested = true;
            state.phase == Phase::Connected
        };
        if !connected {
            self.cancel();
        }
        connected
    }
    pub(crate) fn cancel(&self) {
        crate::terminal_escapes::abandon_stalled_output();
        self.cancelled.store(true, Ordering::Release);
        self.command.clone().unblock_input_thread();
    }
    pub(crate) fn stop(&self) {
        self.state.lock().unwrap().phase = Phase::Stopped;
        self.cancelled.store(true, Ordering::Release);
        self.command.clone().unblock_input_thread();
    }
    pub(crate) fn cache(&self, message: &ClientToServerMsg) {
        if matches!(
            message,
            ClientToServerMsg::TerminalPixelDimensions { .. }
                | ClientToServerMsg::BackgroundColor { .. }
                | ClientToServerMsg::ForegroundColor { .. }
                | ClientToServerMsg::ColorRegisters { .. }
                | ClientToServerMsg::HostTerminalThemeChanged { .. }
                | ClientToServerMsg::HostTerminalFocusChanged { .. }
                | ClientToServerMsg::KittyGraphicsSupport { .. }
                | ClientToServerMsg::KittyKeyboardSupport { .. }
                | ClientToServerMsg::SixelSupport { .. }
                | ClientToServerMsg::SynchronizedOutputSupport { .. }
        ) {
            let mut state = self.state.lock().unwrap();
            if let ClientToServerMsg::ColorRegisters { color_registers } = message {
                let mut registers = std::collections::BTreeMap::new();
                for cached in &state.capabilities {
                    if let ClientToServerMsg::ColorRegisters { color_registers } = cached {
                        for register in color_registers {
                            registers.insert(register.index, register.clone());
                        }
                    }
                }
                for register in color_registers {
                    registers.insert(register.index, register.clone());
                }
                state
                    .capabilities
                    .retain(|old| !matches!(old, ClientToServerMsg::ColorRegisters { .. }));
                state.capabilities.push(ClientToServerMsg::ColorRegisters {
                    color_registers: registers.into_values().collect(),
                });
                return;
            }
            if let ClientToServerMsg::TerminalPixelDimensions { pixel_dimensions } = message
                && let Some(ClientToServerMsg::TerminalPixelDimensions {
                    pixel_dimensions: cached,
                }) = state
                    .capabilities
                    .iter_mut()
                    .find(|old| matches!(old, ClientToServerMsg::TerminalPixelDimensions { .. }))
            {
                cached.merge(*pixel_dimensions);
                return;
            }
            state
                .capabilities
                .retain(|old| std::mem::discriminant(old) != std::mem::discriminant(message));
            state.capabilities.push(message.clone());
        }
    }
    pub(crate) fn replay(&self, os: &dyn ClientOsApi) {
        os.replay_terminal_state(self, os.get_terminal_size());
    }
    /// Snapshot only while serialized with live observations by the transport's sender lock.
    pub(crate) fn replay_messages(&self, new_size: Size) -> Vec<ClientToServerMsg> {
        let mut messages = vec![ClientToServerMsg::TerminalResize { new_size }];
        messages.extend(self.state.lock().unwrap().capabilities.clone());
        messages.push(ClientToServerMsg::ModifiersHeld {
            modifiers: Default::default(),
        });
        messages
    }
    pub(crate) fn replacing(&self) {
        let mut state = self.state.lock().unwrap();
        state.generation += 1;
        state.phase = Phase::Repainting;
        state.failure = None;
        state.reader_drained = false;
    }
    pub(crate) fn repainted(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.phase != Phase::Repainting {
            return false;
        }
        state.phase = Phase::Connected;
        true
    }
}

/// Retry delays for a lost remote attachment: immediately, then 1, 2, 4, 8 and 16 seconds,
/// then every 30 seconds, each with ±20% jitter.
#[derive(Default)]
pub struct Backoff {
    retries: usize,
}
impl Backoff {
    /// The next delay, with `sample` (0..=400) choosing the jitter.
    pub fn delay(&mut self, sample: u16) -> Duration {
        let seconds = match self.retries {
            0 => 0,
            1..=5 => 1 << (self.retries - 1),
            _ => 30,
        };
        self.retries = self.retries.saturating_add(1);
        // Integer milliseconds make the endpoints deterministic in tests.
        Duration::from_millis((seconds * (800 + u64::from(sample.min(400)))).min(30_000))
    }
    /// The next delay, with a random jitter sample.
    pub fn next_delay(&mut self) -> Duration {
        let sample = uuid::Uuid::new_v4().as_u128() % 401;
        self.delay(sample as u16)
    }
    /// Start over after an attachment stayed healthy for a minute or more.
    pub fn healthy(&mut self, elapsed: Duration) {
        if elapsed >= Duration::from_secs(60) {
            self.retries = 0;
        }
    }
}

struct Attempt {
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    result: mpsc::Receiver<Result<PreparedConnection, ConnectionFailure>>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for Attempt {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        // Preparation polls cancellation, including while waiting for the first render.
        if let Some(worker) = self.worker.take() {
            join(worker);
        }
    }
}

pub(crate) struct Recovery {
    pub control: RecoveryControl,
    host: String,
    update_resume: Option<(String, yinz_types::data::ClientId)>,
    env: yinz_types::envs::EnvironmentVariables,
    style: StyleDeclaration,
    host_styles: Option<(StyleDeclaration, StyleDeclaration)>,
    attempt: Option<Attempt>,
    next_retry: Option<Instant>,
    backoff: Backoff,
    attempt_number: usize,
    healthy_since: Option<Instant>,
    pub rendered: bool,
    diagnostic: String,
    status: Option<(Size, StyleDeclaration, String)>,
    status_started: Option<Instant>,
    pub routers: Vec<JoinHandle<()>>,
}
impl Recovery {
    pub fn new(
        host: String,
        command: CommandIsExecuting,
        config: &Config,
        options: &Options,
    ) -> Self {
        Self {
            control: RecoveryControl::new(command),
            host,
            update_resume: None,
            env: config.env.clone(),
            style: config
                .theme_config(options.theme.as_ref())
                .unwrap_or_else(|| default_palette().into())
                .text_unselected,
            host_styles: options
                .theme_dark
                .as_ref()
                .and_then(|name| config.theme_config(Some(name)))
                .zip(
                    options
                        .theme_light
                        .as_ref()
                        .and_then(|name| config.theme_config(Some(name))),
                )
                .map(|(dark, light)| (dark.text_unselected, light.text_unselected)),
            attempt: None,
            next_retry: None,
            backoff: Backoff::default(),
            attempt_number: 0,
            healthy_since: None,
            rendered: false,
            diagnostic: String::new(),
            status: None,
            status_started: None,
            routers: Vec::new(),
        }
    }
    pub fn with_update_resume(
        mut self,
        resume: Option<(String, yinz_types::data::ClientId)>,
    ) -> Self {
        self.update_resume = resume;
        self
    }
    pub fn first_render(&mut self, os: &dyn ClientOsApi, name: &str, now: Instant) {
        self.rendered = true;
        if self.control.phase() == Phase::Repainting {
            self.control.replay(os);
            if self.control.repainted() {
                self.healthy_since = Some(now);
                self.status = None;
                self.status_started = None;
                // The old connection's ancestry was cleared on disconnect. Host pings
                // can keep the silence timer satisfied, so force a new handshake once
                // input handling is connected and can forward the host's reply again.
                crate::terminal_escapes::announce_nested(os, &name.into());
            }
        } else if self.healthy_since.is_none() {
            self.healthy_since = Some(now);
        }
    }
    /// Called after queued server instructions, so an explicit exit or handoff wins over EOF.
    /// `paths` locate the local socket dir a reconnection forwards under.
    pub fn poll(
        &mut self,
        os: &dyn ClientOsApi,
        paths: &std::sync::Arc<yinz_runtime::RuntimePaths>,
        name: &str,
        now: Instant,
    ) -> Result<Option<PreparedConnection>> {
        if self.control.cancelled.load(Ordering::Acquire) {
            bail!("Interrupted while reconnecting");
        }
        for router in self.routers.extract_if(.., |router| router.is_finished()) {
            join(router);
        }
        let failure = {
            let mut state = self.control.state.lock().unwrap();
            if state.reader_drained {
                state.failure.take()
            } else {
                None
            }
        };
        if let Some(failure) = failure {
            self.diagnostic = failure;
            anyhow::ensure!(self.rendered, "{}", self.diagnostic);
            if let Some(since) = self.healthy_since.take() {
                let healthy = now.saturating_duration_since(since);
                self.backoff.healthy(healthy);
                if healthy >= Duration::from_secs(60) {
                    self.attempt_number = 0;
                }
            }
            os.disconnect_session_connection();
            let diagnostics = crate::remote_sessions::release_forward();
            if !diagnostics.is_empty() {
                self.diagnostic.push_str(&format!("\n{diagnostics}"));
            }
            log::warn!(
                "Remote attachment to {} / {name} interrupted: {}",
                self.host,
                self.diagnostic
            );
            if crate::remote_failure::permanent_diagnostic(&self.diagnostic) {
                bail!("{}", self.diagnostic);
            }
            self.schedule(now);
        }
        if let Some(attempt) = &self.attempt {
            match attempt.result.try_recv() {
                Ok(result) => {
                    self.attempt = None;
                    match result {
                        Ok(prepared) => return Ok(Some(prepared)),
                        Err(failure) if failure.kind == FailureKind::Permanent => {
                            bail!("{}", failure.diagnostic)
                        },
                        Err(failure) if failure.kind == FailureKind::Cancelled => {
                            bail!("Interrupted while reconnecting")
                        },
                        Err(failure) => {
                            self.diagnostic = failure.diagnostic;
                            log::warn!(
                                "Remote attachment attempt {} failed: {}",
                                self.attempt_number,
                                self.diagnostic
                            );
                            self.schedule(now);
                        },
                    }
                },
                Err(mpsc::TryRecvError::Empty) => {},
                Err(mpsc::TryRecvError::Disconnected) => {
                    bail!("Remote attachment preparation worker failed")
                },
            }
        }
        if self.next_retry.is_some_and(|retry| now >= retry) {
            self.next_retry = None;
            self.attempt_number = self.attempt_number.saturating_add(1);
            let cancelled = Arc::new(AtomicBool::new(false));
            let stop = cancelled.clone();
            let host = self.host.clone();
            let name = name.to_owned();
            let assets = CliAssets {
                terminal_window_size: os.get_terminal_size(),
                supports_session_requests: true,
                supports_session_management: true,
                supports_open_url: true,
                supports_pixel_motion: true,
                supports_in_place_update: true,
                supports_source_update: true,
                over_ssh: Some(true),
                over_quic: Some(false),
                update_resume: self.update_resume.clone(),
                host_terminal_env:
                    yinz_runtime::host_terminal_env::host_terminal_env_with_overrides(&self.env),
                timezone: os.capture_timezone(),
                ..Default::default()
            };
            let env = self.env.clone();
            let paths = paths.clone();
            let deadline = now + ATTEMPT_TIMEOUT;
            let (sender, result) = mpsc::channel();
            let worker = std::thread::Builder::new()
                .name("remote-reconnect".into())
                .spawn(move || {
                    let prepared = session_switch::prepare_recovery(
                        &paths, host, name, assets, &stop, deadline, &env,
                    )
                    .map_err(|error| ConnectionFailure::classify(error, &stop));
                    let _ = sender.send(prepared);
                })
                .context("start remote reconnection worker")?;
            self.attempt = Some(Attempt {
                cancelled,
                deadline,
                result,
                worker: Some(worker),
            });
        }
        Ok(None)
    }
    fn schedule(&mut self, now: Instant) {
        self.next_retry = Some(now + self.backoff.next_delay());
    }
    pub fn install(
        &mut self,
        os: &dyn ClientOsApi,
        prepared: &mut PreparedConnection,
    ) -> Result<()> {
        self.control.replacing();
        let sender = prepared
            .sender
            .take()
            .context("replacement sender is missing")?;
        sender
            .set_send_timeout(Some(WRITE_TIMEOUT))
            .context("bound remote writes")?;
        let receiver = prepared
            .receiver
            .take()
            .context("replacement receiver is missing")?;
        receiver
            .set_recv_timeout(Some(READ_POLL))
            .context("bound remote reads")?;
        os.install_session_connection(sender, receiver)
            .context("install remote replacement")?;
        crate::remote_sessions::set_owned_forward(prepared.forward.take());
        // An attach's first frame is a complete screen; clear stale cells and the reconnection dialog.
        if let Some((yinz_ipc::ipc::ServerToClientMsg::Render { content }, _)) = prepared
            .buffered
            .iter_mut()
            .find(|(message, _)| matches!(message, yinz_ipc::ipc::ServerToClientMsg::Render { .. }))
        {
            content.insert_str(0, crate::terminal_escapes::CLEAR_SCREEN);
        }
        Ok(())
    }
    pub fn paint_status(&mut self, os: &dyn ClientOsApi, name: &str, now: Instant) -> Result<()> {
        if self.control.phase() != Phase::Reconnecting {
            return Ok(());
        }
        let style = self
            .host_styles
            .and_then(|(dark, light)| {
                self.control
                    .state
                    .lock()
                    .unwrap()
                    .capabilities
                    .iter()
                    .find_map(|message| match message {
                        ClientToServerMsg::HostTerminalThemeChanged { mode } => Some(match mode {
                            HostTerminalThemeMode::Dark => dark,
                            HostTerminalThemeMode::Light => light,
                        }),
                        _ => None,
                    })
            })
            .unwrap_or(self.style);
        let size = os.get_terminal_size();
        let seconds_left = |deadline: Instant| {
            let remaining = deadline.saturating_duration_since(now);
            remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
        };
        let retry = if let Some(at) = self.next_retry {
            format!("next retry {}s", seconds_left(at))
        } else if let Some(attempt) = &self.attempt {
            format!("connecting ({}s left)", seconds_left(attempt.deadline))
        } else {
            "connecting".into()
        };
        let started = *self.status_started.get_or_insert(now);
        let indicator =
            if (now.saturating_duration_since(started).as_millis() / 500).is_multiple_of(2) {
                "📡"
            } else {
                "  "
            };
        let width = size.cols.min(80);
        let bordered = width >= 4 && size.rows >= 6;
        let inner_width = width.saturating_sub(if bordered { 4 } else { 0 });
        let mut lines = vec![
            format!("{indicator} Reconnecting"),
            format!("{} / {name}", self.host),
            format!("Attempt {} · {retry}", self.attempt_number),
            "Ctrl-C to cancel".to_owned(),
        ];
        if size.rows >= 8 {
            lines.insert(1, String::new());
            lines.insert(4, String::new());
        }
        // Very short terminals prioritize the heading and cancellation hint.
        while lines.len() > size.rows {
            lines.remove(1.min(lines.len() - 1));
        }
        let mut lines: Vec<String> = lines
            .into_iter()
            .map(|line| {
                let mut remaining = inner_width;
                let text: String = line
                    .chars()
                    .filter(|character| !character.is_control())
                    .take_while(|character| {
                        let width = character.width().unwrap_or(0);
                        if width > remaining {
                            return false;
                        }
                        remaining -= width;
                        true
                    })
                    .collect();
                let padding = " ".repeat(remaining);
                if bordered {
                    format!("│ {text}{padding} │")
                } else {
                    format!("{text}{padding}")
                }
            })
            .collect();
        if bordered {
            lines.insert(0, format!("┌{}┐", "─".repeat(width - 2)));
            lines.push(format!("└{}┘", "─".repeat(width - 2)));
        }
        let top = size.rows.saturating_sub(lines.len()) / 2 + 1;
        let left = size.cols.saturating_sub(width) / 2 + 1;
        let mut message = String::new();
        for (row, line) in lines.iter().enumerate() {
            message.push_str(&format!("\x1b[{};{left}H{line}", top + row));
        }
        if self
            .status
            .as_ref()
            .is_some_and(|(old_size, old_style, old)| {
                *old_size == size && *old_style == style && *old == message
            })
        {
            return Ok(());
        }
        // Clear stale dialog cells on resize and repaint the background on a theme change.
        let clear = if self
            .status
            .as_ref()
            .is_none_or(|(old_size, old_style, _)| *old_size != size || *old_style != style)
        {
            crate::terminal_escapes::CLEAR_SCREEN
        } else {
            ""
        };
        let foreground = color_code(style.base);
        let background = color_code(style.background);
        let output = format!(
            "\x1b7\x1b[0m\x1b[38;{foreground}m\x1b[48;{background}m{clear}\x1b[1m{message}\x1b[0m\x1b8"
        );
        let mut out = os.get_stdout_writer();
        out.write_all(output.as_bytes())
            .context("write reconnection status")?;
        out.flush().context("flush reconnection status")?;
        self.status = Some((size, style, message));
        Ok(())
    }
    pub fn interrupted(&self) -> bool {
        self.control.cancelled.load(Ordering::Acquire)
    }
    pub fn shutdown(&mut self) {
        self.control.stop();
        self.attempt = None;
    }
}
impl Drop for Recovery {
    fn drop(&mut self) {
        self.shutdown();
    }
}
pub(crate) fn join(worker: JoinHandle<()>) {
    if worker.join().is_err() {
        log::error!("Remote attachment worker panicked");
    }
}

#[cfg(test)]
#[path = "unit/remote_recovery.rs"]
mod tests;
