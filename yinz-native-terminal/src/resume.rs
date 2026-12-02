//! State of an attached graphical CLI window across executable replacement.
use crate::{emulation::color::Paints, text::font::FontOptions, window};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    monitor::MonitorHandle,
};
use yinz_cli::args::CliArgs;
use yinz_config::config::Config;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    data::{ClientId, SessionConnection},
    input::native_terminal::{StartupMode, TerminalConfig},
    session_update::ServerIdentity,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeResume {
    pub operation: uuid::Uuid,
    pub source_client: ClientId,
    pub attempt: uuid::Uuid,
    pub source: ServerIdentity,
    pub destination: ServerIdentity,
    pub target: SessionConnection,
    pub installation: Installation,
    pub reload: Reload,
    pub settings: TerminalConfig,
    pub paints: Paints,
    pub zoom: f32,
    pub scale: f64,
    pub fonts: FontOptions,
    pub window: WindowState,
    pub clipboard: ClipboardState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::emulation::selection::MigrationSelection>,
}

impl NativeResume {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            !self.operation.is_nil() && !self.attempt.is_nil() && self.source_client.get() > 0,
            "invalid native resume operation, attempt or original client"
        );
        anyhow::ensure!(
            valid_server(&self.source)
                && valid_server(&self.destination)
                && self.source != self.destination,
            "invalid native resume source or destination server"
        );
        let target = self
            .target
            .name
            .as_ref()
            .context("native resume requires a named session")?;
        yinz_client::remote_sessions::validate_name(target.as_str())
            .context("validate native resume destination name")?;
        anyhow::ensure!(
            self.target.layout.is_none() && self.target.cwd.is_none(),
            "native resume requires an attach-only session target"
        );
        anyhow::ensure!(
            (0.25..=4.0).contains(&self.zoom),
            "invalid native resume zoom"
        );
        validate_scale(self.scale)?;
        Config::validate_terminal_settings(&self.settings)
            .map_err(|_| anyhow!("invalid native resume terminal settings"))?;
        // The effective options include scale, zoom, and the same clamps used by App.
        // Check the entire saved value before it reaches the font loader.
        anyhow::ensure!(
            self.fonts == window::effective_font_options(&self.settings, self.zoom, self.scale),
            "invalid native resume effective font settings"
        );
        self.window.validate()?;
        anyhow::ensure!(
            self.selection
                .as_ref()
                .is_none_or(|selection| selection.valid()),
            "invalid native resume selection evidence"
        );
        anyhow::ensure!(
            !matches!(self.clipboard.regular, ClipboardText::TooLarge)
                && !matches!(self.clipboard.primary, ClipboardText::TooLarge),
            "invalid oversized clipboard marker in native resume state"
        );
        self.installation.validate()
    }

    pub fn claim(&self, generation: u32) -> yinz_types::update_client::NativeClaim {
        yinz_types::update_client::NativeClaim {
            attempt: self.attempt,
            generation,
            destination: self.destination.clone(),
        }
    }

    pub fn fonts_at_scale(&self, scale: f64) -> FontOptions {
        if scale == self.scale {
            self.fonts.clone()
        } else {
            window::effective_font_options(&self.settings, self.zoom, scale)
        }
    }
}

fn valid_server(server: &ServerIdentity) -> bool {
    server.server_pid > 0
        && !server.server_instance.is_empty()
        && server.server_instance.len() <= 256
        && !server.server_instance.chars().any(char::is_control)
}

fn validate_scale(scale: f64) -> Result<()> {
    anyhow::ensure!(
        scale.is_finite() && scale > 0.0 && scale <= 32.0,
        "invalid native resume scale"
    );
    Ok(())
}

/// The resolved updates directory is independent of what the new process gets from its environment.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Installation {
    pub host: uuid::Uuid,
    pub executable: PathBuf,
    pub data_dir: PathBuf,
}

impl Installation {
    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            !self.host.is_nil() && self.executable.is_absolute() && self.data_dir.is_absolute(),
            "invalid native resume installation identity"
        );
        Ok(())
    }

    pub fn verify(&self) -> Result<()> {
        let data = self
            .data_dir
            .canonicalize()
            .context("resolve native resume data directory")?;
        let image = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .context("resolve native resume executable")?;
        anyhow::ensure!(
            data == self.data_dir && image == self.executable,
            "native resume installation path does not match this executable"
        );
        self.verify_host()
    }

    pub fn verify_host(&self) -> Result<()> {
        let data = &self.data_dir;
        let host = std::fs::read_to_string(data.join(".update-host-id"))
            .context("read native resume installation identity")?;
        anyhow::ensure!(
            uuid::Uuid::parse_str(host.trim()).ok() == Some(self.host),
            "native resume installation host does not match"
        );
        Ok(())
    }
}

/// Only configuration lookup inputs can be replayed. A record cannot supply a recording path,
/// startup command, timer, layout, or other launch arguments through this type.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reload {
    pub config: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
}

impl Reload {
    pub fn opts(&self, installation: &Installation) -> CliArgs {
        CliArgs {
            config: self.config.clone(),
            config_dir: self.config_dir.clone(),
            data_dir: Some(installation.data_dir.clone()),
            ..Default::default()
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WindowState {
    pub current: Bounds,
    pub normal: Option<Bounds>,
    pub maximized: bool,
    pub fullscreen: bool,
}

impl WindowState {
    fn validate(&self) -> Result<()> {
        self.current.validate()?;
        if let Some(normal) = &self.normal {
            normal.validate()?;
        }
        Ok(())
    }

    pub fn mode(&self) -> StartupMode {
        if self.fullscreen {
            StartupMode::Fullscreen
        } else if self.maximized {
            StartupMode::Maximized
        } else {
            StartupMode::Windowed
        }
    }

    pub fn starting_bounds(&self) -> &Bounds {
        self.normal.as_ref().unwrap_or(&self.current)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bounds {
    pub inner: [u32; 2],
    pub outer: Option<[i32; 2]>,
    pub monitor: Option<Monitor>,
    pub scale: f64,
}

impl Bounds {
    pub fn observe(window: &winit::window::Window, wayland: bool) -> Option<Self> {
        let size = window.inner_size();
        let bounds = Self {
            inner: [size.width, size.height],
            outer: (!wayland)
                .then(|| window.outer_position().ok())
                .flatten()
                .map(|p| [p.x, p.y]),
            monitor: window.current_monitor().map(Monitor::from_handle),
            scale: window.scale_factor(),
        };
        bounds.validate().ok().map(|()| bounds)
    }

    fn validate(&self) -> Result<()> {
        validate_scale(self.scale)?;
        let [width, height] = self.inner;
        anyhow::ensure!(
            width > 0
                && height > 0
                && width <= 16_384
                && height <= 16_384
                && u64::from(width) * u64::from(height) <= 33_177_600,
            "native resume window extent is outside supported bounds"
        );
        Ok(())
    }

    pub fn hint(&self, monitor: Option<&MonitorHandle>) -> PhysicalSize<u32> {
        let [width, height] = self.inner;
        match monitor {
            Some(monitor) => {
                let limit = monitor.size();
                PhysicalSize::new(
                    width.min(limit.width).max(1),
                    height.min(limit.height).max(1),
                )
            },
            None => PhysicalSize::new(width, height),
        }
    }

    pub fn position(&self, monitor: &MonitorHandle) -> Option<PhysicalPosition<i32>> {
        let [x, y] = self.outer?;
        let origin = monitor.position();
        let size = monitor.size();
        let hint = self.hint(Some(monitor));
        let max_x = origin
            .x
            .saturating_add(i32::try_from(size.width - hint.width).ok()?);
        let max_y = origin
            .y
            .saturating_add(i32::try_from(size.height - hint.height).ok()?);
        Some(PhysicalPosition::new(
            x.clamp(origin.x, max_x),
            y.clamp(origin.y, max_y),
        ))
    }
}

pub(crate) fn sample_normal(
    remembered: &mut Option<Bounds>,
    candidate: Option<Bounds>,
    windowed: bool,
    minimized: Option<bool>,
    focused: bool,
) {
    if windowed
        && !minimized.unwrap_or(!focused)
        && let Some(candidate) = candidate
    {
        *remembered = Some(candidate);
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Monitor {
    name: Option<String>,
    origin: [i32; 2],
    size: [u32; 2],
}

impl Monitor {
    fn from_handle(monitor: MonitorHandle) -> Self {
        let origin = monitor.position();
        let size = monitor.size();
        Self {
            name: monitor.name(),
            origin: [origin.x, origin.y],
            size: [size.width, size.height],
        }
    }

    pub fn find(&self, handles: impl IntoIterator<Item = MonitorHandle>) -> Option<MonitorHandle> {
        let mut matching = handles
            .into_iter()
            .filter(|handle| &Self::from_handle(handle.clone()) == self);
        let monitor = matching.next()?;
        matching.next().is_none().then_some(monitor)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClipboardState {
    pub memory: bool,
    pub regular: ClipboardText,
    pub primary: ClipboardText,
    #[cfg(target_os = "linux")]
    pub lease: Option<crate::input::clipboard_owner::Lease>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ClipboardText {
    Text(String),
    Absent,
    Unsupported,
    Indeterminate,
    TooLarge,
}

#[cfg(test)]
#[path = "unit/resume_tests.rs"]
mod tests;
