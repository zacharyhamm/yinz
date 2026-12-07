//! State of an attached graphical CLI window across executable replacement.
use crate::{emulation::color::Paints, text::font::FontOptions, window};
use serde::{Deserialize, Serialize};
use winit::monitor::MonitorHandle;
use yinz_config::config::Config;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    data::{ClientId, SessionConnection},
    input::native_terminal::TerminalConfig,
    update_client::{NativeGrant, NATIVE_RESUME_REVISION},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeResume {
    pub operation: uuid::Uuid,
    pub source_client: ClientId,
    /// The destination-issued claim for this window's single reopening attempt.
    pub grant: NativeGrant,
    pub target: SessionConnection,
    pub settings: TerminalConfig,
    pub paints: Paints,
    pub zoom: f32,
    pub scale: f64,
    pub fonts: FontOptions,
    pub window: WindowState,
    pub clipboard: ClipboardState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::emulation::selection::SourceSelection>,
}

impl NativeResume {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            !self.operation.is_nil() && self.source_client.get() > 0,
            "invalid native resume operation or original client"
        );
        // Parse equality: the server's verbatim string is what gets presented.
        anyhow::ensure!(
            self.grant.revision == NATIVE_RESUME_REVISION
                && uuid::Uuid::parse_str(&self.grant.operation).ok() == Some(self.operation)
                && self.grant.source_client == self.source_client
                && self.grant.claim.generation > 0
                && !self.grant.claim.attempt.is_nil(),
            "invalid native resume grant"
        );
        let target = self
            .target
            .name
            .as_ref()
            .context("native resume requires a named session")?;
        yinz_session::sessions::validate_session_name(target.as_str())
            .map_err(|_| anyhow!("invalid active local session name"))?;
        anyhow::ensure!(
            self.target.layout.is_none()
                && self.target.cwd.is_none()
                && self.target.tab_position.is_none()
                && self.target.pane_id.is_none(),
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
        Ok(())
    }

    pub fn decode(claim: &yinz_client::update::resume::NativeClaim) -> Result<Self> {
        let state: Self = claim.decode()?;
        state.validate()?;
        Ok(state)
    }

    /// Decode and validate a verified bound input from the leased entry. Its state must also
    /// name the operation and original client its binding names.
    pub fn decode_bound(input: &yinz_client::update::resume::NativeInput) -> Result<Self> {
        let state: Self = input.decode()?;
        state.validate()?;
        let binding = input.binding();
        anyhow::ensure!(
            state.operation == binding.operation
                && state.source_client.get() == binding.source_client.get(),
            "native resume state names another operation or original client"
        );
        Ok(state)
    }

    pub fn write(
        mut self,
        paths: &yinz_runtime::RuntimePaths,
    ) -> Result<yinz_client::update::resume::NativeRecord> {
        self.validate()?;
        let mut record = yinz_client::update::resume::NativeRecord::create(paths)?;
        self.write_with(|state| record.write(state))?;
        Ok(record)
    }

    /// Write the record, shedding optional state while it exceeds the record limit.
    /// The visual selection goes first. Primary text goes next when the regular text
    /// then fits. Otherwise the regular text overflows the record by itself, so it goes
    /// instead and primary text stays if it fits alone. Clipboard size alone therefore
    /// never fails a record write.
    fn write_with(&mut self, mut write: impl FnMut(&Self) -> Result<()>) -> Result<()> {
        fn too_large(result: &Result<()>) -> bool {
            result
                .as_ref()
                .is_err_and(|error| error.is::<yinz_client::update::resume::RecordTooLarge>())
        }
        let mut result = write(self);
        if too_large(&result) && self.selection.take().is_some() {
            result = write(self);
        }
        if !too_large(&result) {
            return result;
        }
        let primary = shed(&mut self.clipboard.primary);
        if primary.is_some() {
            result = write(self);
            if !too_large(&result) {
                return result;
            }
        }
        if shed(&mut self.clipboard.regular).is_none() {
            return result;
        }
        if let Some(primary) = primary {
            self.clipboard.primary = primary;
            result = write(self);
            if !too_large(&result) {
                return result;
            }
            self.clipboard.primary = ClipboardText::Indeterminate;
        }
        write(self)
    }
}

/// Degrade clipboard text to Indeterminate, returning the text it held.
fn shed(text: &mut ClipboardText) -> Option<ClipboardText> {
    matches!(text, ClipboardText::Text(_))
        .then(|| std::mem::replace(text, ClipboardText::Indeterminate))
}

fn validate_scale(scale: f64) -> Result<()> {
    anyhow::ensure!(
        scale.is_finite() && scale > 0.0 && scale <= 32.0,
        "invalid native resume scale"
    );
    Ok(())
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
            width > 0 && height > 0,
            "native resume window extent is outside supported bounds"
        );
        Ok(())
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
    pub name: Option<String>,
    pub origin: [i32; 2],
    pub size: [u32; 2],
}

impl Monitor {
    pub fn from_handle(monitor: MonitorHandle) -> Self {
        let origin = monitor.position();
        let size = monitor.size();
        Self {
            name: monitor.name(),
            origin: [origin.x, origin.y],
            size: [size.width, size.height],
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClipboardState {
    pub memory: bool,
    pub regular: ClipboardText,
    pub primary: ClipboardText,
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

impl ClipboardState {
    pub(crate) fn unavailable() -> Self {
        Self {
            memory: false,
            regular: ClipboardText::Indeterminate,
            primary: if cfg!(target_os = "linux") {
                ClipboardText::Indeterminate
            } else {
                ClipboardText::Unsupported
            },
        }
    }
}
#[cfg(test)]
#[path = "unit/resume_tests.rs"]
mod tests;
