//! Shared screensaver artwork and the terminal client’s idle loop.
use crate::os_input_output::ClientOsApi;
use crate::splash::{
    self,
    renderer::{Direction, Renderer, Stage},
};
use crate::stdin_ansi_parser::SyncOutput;
use crate::terminal_escapes::write_synchronised;
use crate::InputInstruction;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use yinz_config::config::Config;
use yinz_key_codec::vendored::termwiz::input::InputEvent;
use yinz_runtime::errors::prelude::*;
use yinz_types::colors::PaletteColor;
use yinz_types::input::options::{
    Options, DEFAULT_SCREENSAVER, DEFAULT_SCREENSAVER_IDLE_TIMEOUT_SECS,
};
use yinz_types::pane_size::Size;
use yinz_types::style::StyleDeclaration;

const LOOP_PAUSE: Duration = Duration::from_secs(3);
const ORIGINAL_LOOPS: u32 = 3;
const BOUNCE_DURATION: Duration = Duration::from_secs(60);

pub(crate) struct Activity {
    last_input: Instant,
    sleeping: bool,
}
pub(crate) type SharedActivity = Arc<Mutex<Activity>>;

/// Returns true only for the event that wakes the client. Protocol replies never count as input.
/// Mouse events reset idle time, but only keyboard input and paste wake the client.
pub(crate) fn record_input(
    activity: &SharedActivity,
    instruction: &InputInstruction,
    now: Instant,
) -> Result<bool> {
    if !matches!(
        instruction,
        InputInstruction::KeyWithModifierEvent(..)
            | InputInstruction::KeyEvent(
                InputEvent::Key(_)
                    | InputEvent::Mouse(_)
                    | InputEvent::PixelMouse(_)
                    | InputEvent::Paste(_),
                _
            )
    ) {
        return Ok(false);
    }
    let mut state = activity
        .lock()
        .to_anyhow()
        .context("record client activity")?;
    state.last_input = now;
    if matches!(
        instruction,
        InputInstruction::KeyEvent(InputEvent::Mouse(_) | InputEvent::PixelMouse(_), _)
    ) {
        return Ok(false);
    }
    Ok(std::mem::take(&mut state.sleeping))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub timeout: Duration,
    style: StyleDeclaration,
    accent: PaletteColor,
}

impl Settings {
    pub fn configured(config: &Config, options: &Options) -> Option<Self> {
        if !options.screensaver.unwrap_or(DEFAULT_SCREENSAVER) {
            return None;
        }
        let (style, accent) = splash::splash_style(config, options);
        Some(Self {
            timeout: Duration::from_secs(u64::from(
                options
                    .screensaver_idle_timeout
                    .unwrap_or(DEFAULT_SCREENSAVER_IDLE_TIMEOUT_SECS)
                    .max(1),
            )),
            style,
            accent,
        })
    }
}

/// The same projection, timing and footer serve both the ANSI and graphical clients.
pub struct Animation {
    settings: Settings,
    size: Size,
    stage: Option<(Stage, usize)>,
    renderer: Option<Renderer>,
    cycle: Option<u128>,
    direction: Option<Direction>,
    client_identity: String,
}

impl Animation {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            size: Size::default(),
            stage: None,
            renderer: None,
            cycle: None,
            direction: None,
            client_identity: identity_line(
                "Client",
                yinz_runtime::consts::VERSION,
                &yinz_runtime::host_identity::host_display_name(),
            ),
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings
    }

    /// Change colors without moving the bouncing letter or restarting the cycle.
    pub fn reconfigure(&mut self, settings: Settings) {
        self.settings = settings;
        self.renderer = None;
    }

    /// Remember the previous launch direction across idle periods.
    pub fn reset(&mut self) {
        self.renderer = None;
        self.cycle = None;
    }

    // Laying out the quotation is only necessary when the grid changes.
    fn stage(&mut self, size: Size) -> Option<(Stage, usize)> {
        if self.size != size {
            self.size = size;
            self.stage = Stage::screensaver(size);
        }
        self.stage
    }

    pub fn fits(&mut self, size: Size) -> bool {
        self.stage(size).is_some()
    }

    /// Emit visible cells and return the background and time to the next frame.
    pub fn paint(
        &mut self,
        size: Size,
        elapsed: Duration,
        server: &str,
        glyph: impl FnMut(usize, usize, char, [u8; 3]),
    ) -> Option<([u8; 3], Duration)> {
        let (stage, rows) = self.stage(size)?;
        let (renderer, client, delay) = self.project(size, stage, rows, elapsed);
        Some((
            renderer.paint(Some((size, rows, client, server)), glyph),
            delay,
        ))
    }

    fn project(
        &mut self,
        size: Size,
        stage: Stage,
        footer_rows: usize,
        elapsed: Duration,
    ) -> (&Renderer, &str, Duration) {
        let renderer = self
            .renderer
            .get_or_insert_with(|| Renderer::new(stage, self.settings.style, self.settings.accent));
        let (cycle, phase) = animation_phase(elapsed);
        let direction = match (self.cycle, self.direction) {
            (Some(active), Some(direction)) if active == cycle => direction,
            _ => {
                // Select only for the observed cycle, including after missed cycles.
                let direction = Direction::random_after(self.direction);
                self.direction = Some(direction);
                self.cycle = Some(cycle);
                direction
            },
        };
        let delay = match phase {
            Phase::Original(time) => {
                if renderer.stage != stage {
                    renderer.resize(stage);
                }
                renderer.project_logo(time.min(splash::DURATION));
                if time < splash::DURATION {
                    splash::FRAME_INTERVAL.min(splash::DURATION - time)
                } else {
                    splash::DURATION + LOOP_PAUSE - time
                }
            },
            Phase::Bouncing(time) => {
                renderer.project_bouncing(size, time, direction, footer_rows);
                splash::FRAME_INTERVAL.min(BOUNCE_DURATION - time)
            },
        };
        (renderer, &self.client_identity, delay)
    }
}

pub fn server_identity(version: &str, host: &str) -> String {
    identity_line("Server", version, host)
}

pub(crate) struct Screensaver {
    pub activity: SharedActivity,
    animation: Animation,
    started: Instant,
    next_frame: Instant,
    restoring: bool,
    server_identity: String,
}

impl Screensaver {
    pub fn new(config: &Config, options: &Options) -> Option<Self> {
        let settings = Settings::configured(config, options)?;
        let now = Instant::now();
        Some(Self {
            activity: Arc::new(Mutex::new(Activity {
                last_input: now,
                sleeping: false,
            })),
            animation: Animation::new(settings),
            started: now,
            next_frame: now,
            restoring: false,
            server_identity: server_identity("", ""),
        })
    }

    pub fn set_server_identity(&mut self, version: &str, host: &str) {
        self.server_identity = server_identity(version, host);
        self.next_frame = Instant::now();
    }

    pub fn active(&self) -> bool {
        self.animation.renderer.is_some()
    }

    pub fn repaint_complete(&mut self) {
        self.restoring = false;
    }

    /// Returns true when the session must be repainted after dismissal.
    pub fn tick(
        &mut self,
        os: &dyn ClientOsApi,
        sync: Option<SyncOutput>,
        now: Instant,
        eligible: bool,
    ) -> Result<bool> {
        let mut state = self
            .activity
            .lock()
            .to_anyhow()
            .context("check client idle state")?;
        if !eligible {
            state.last_input = now;
            state.sleeping = false;
            self.animation.reset();
            self.restoring = false;
            return Ok(false);
        }
        let size = os.get_terminal_size();
        let resized = self.animation.size != size;
        let stage = self.animation.stage(size);
        if self.active() && (!state.sleeping || stage.is_none()) {
            state.sleeping = false;
            state.last_input = now;
            self.animation.reset();
            self.restoring = true;
            return Ok(true);
        }
        let Some((stage, footer_rows)) = stage.filter(|_| !self.restoring) else {
            state.last_input = now;
            return Ok(false);
        };
        let activated = !self.active();
        if activated {
            if now.saturating_duration_since(state.last_input) < self.animation.settings.timeout {
                return Ok(false);
            }
            state.sleeping = true;
            self.started = now;
            self.next_frame = now;
        }
        drop(state);
        if activated {
            // Delete placements without deleting image data; wake requests a full graphics replay.
            write_synchronised(
                &mut *os.get_stdout_writer(),
                sync,
                b"\x1b_Ga=d,d=a,q=2\x1b\\",
            )
            .context("hide graphics for screensaver")?;
        }
        if resized || now >= self.next_frame {
            let (renderer, client, delay) = self.animation.project(
                size,
                stage,
                footer_rows,
                now.saturating_duration_since(self.started),
            );
            let mut output = renderer.output();
            renderer.append_screensaver_footer(
                &mut output,
                size,
                footer_rows,
                client,
                &self.server_identity,
            );
            write_synchronised(
                &mut *os.get_stdout_writer(),
                sync,
                format!("\x1b[?25l{output}").as_bytes(),
            )
            .context("draw idle screensaver")?;
            self.next_frame = now + delay;
        }
        Ok(false)
    }

    pub fn wake_at(&self, now: Instant) -> Result<Option<Instant>> {
        if self.active() {
            return Ok(Some(self.next_frame));
        }
        if self.restoring {
            return Ok(None);
        }
        let state = self
            .activity
            .lock()
            .to_anyhow()
            .context("schedule idle screensaver")?;
        Ok(Some(
            state
                .last_input
                .checked_add(self.animation.settings.timeout)
                .unwrap_or(now + Duration::from_secs(60)),
        ))
    }
}

fn identity_line(role: &str, version: &str, host: &str) -> String {
    let component = |value: &str| {
        let value: String = value.chars().filter(|c| !c.is_control()).collect();
        if value.trim().is_empty() {
            "unknown".to_owned()
        } else {
            value
        }
    };
    format!("{role}: {} on {}", component(version), component(host))
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Original(Duration),
    Bouncing(Duration),
}

fn animation_phase(elapsed: Duration) -> (u128, Phase) {
    let original_loop = splash::DURATION + LOOP_PAUSE;
    let original_duration = original_loop * ORIGINAL_LOOPS;
    let cycle = original_duration + BOUNCE_DURATION;
    let time = Duration::from_nanos((elapsed.as_nanos() % cycle.as_nanos()) as u64);
    let phase = if time < original_duration {
        Phase::Original(Duration::from_nanos(
            (time.as_nanos() % original_loop.as_nanos()) as u64,
        ))
    } else {
        Phase::Bouncing(time - original_duration)
    };
    (elapsed.as_nanos() / cycle.as_nanos(), phase)
}

#[cfg(test)]
#[path = "unit/screensaver_tests.rs"]
mod tests;
