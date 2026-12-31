//! State of an attached graphical CLI window across executable replacement.
use crate::{emulation::color::Paints, text::font::FontOptions, window};
use serde::{Deserialize, Serialize};
use winit::monitor::MonitorHandle;
use yinz_config::config::Config;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    data::{ClientId, SessionConnection},
    input::native_terminal::{QuicKeepAlive, RemoteTransport, TerminalConfig},
    update_client::{NativeGrant, NATIVE_REMOTE_TARGET_REVISION, NATIVE_RESUME_REVISION},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeResume {
    pub operation: uuid::Uuid,
    pub source_client: ClientId,
    /// The destination-issued claim for this window's single reopening attempt. Required in
    /// #256's unleased v3 record. #361's bound v4 state leaves it out: the source writes the
    /// record before any grant exists (#257), and every attempt's grant lives in the private
    /// attempt entry instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<NativeGrant>,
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
    /// The Linux clipboard publisher lease (#333), only inside #361's bound v4 state. An image
    /// without #333 refuses a leased state through `deny_unknown_fields` before it consumes
    /// anything, and launchers probe for the lease before exec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_lease: Option<ClipboardLease>,
    /// The SSH target of a remote window (#260), only inside #361's bound v4 state. An image
    /// without remote targets refuses such a state through `deny_unknown_fields` before it
    /// consumes anything, and launchers probe for remote-target support before exec. A local
    /// window's record leaves it out, so its bytes are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteResumeTarget>,
}

/// Where a remote window's successor reattaches: the SSH host exactly as the launch gave it,
/// and the Yinz configuration's SSH environment and transport the launch read, which every
/// reconnection of the window reuses rather than reading the configuration again. OpenSSH
/// still reads its own configuration on each invocation. The record is private (0600, in the
/// secure temporary root), the same trust boundary as the terminal client's resume record,
/// which carries the whole configuration.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoteResumeTarget {
    pub revision: u32,
    pub host: String,
    pub env: yinz_types::envs::EnvironmentVariables,
    /// Left out for ssh, so such a target keeps the bytes images without the field accept; a
    /// target without it, from such an image, is ssh. The revision stays: launchers require an
    /// exact support report, so raising it would stop running windows from updating here.
    #[serde(default, skip_serializing_if = "is_ssh")]
    pub transport: RemoteTransport,
    /// Independent of the potentially reloaded terminal settings. Leave out the
    /// default so existing records still round-trip without another field.
    #[serde(default, skip_serializing_if = "is_default_keep_alive")]
    pub quic_keep_alive_ms: QuicKeepAlive,
}

fn is_default_keep_alive(interval: &QuicKeepAlive) -> bool {
    *interval == QuicKeepAlive::default()
}

fn is_ssh(transport: &RemoteTransport) -> bool {
    *transport == RemoteTransport::Ssh
}

impl RemoteResumeTarget {
    pub(crate) fn new(host: String, settings: crate::remote::RemoteSettings) -> Self {
        let crate::remote::RemoteSettings {
            env,
            transport,
            quic_keep_alive_ms,
        } = settings;
        Self {
            revision: NATIVE_REMOTE_TARGET_REVISION,
            host,
            env,
            transport,
            quic_keep_alive_ms,
        }
    }
}

/// The lease a bound state may carry. Only Linux serves and claims leases; elsewhere any lease
/// is decoded opaquely and refused by validation.
#[cfg(target_os = "linux")]
pub(crate) type ClipboardLease = crate::input::clipboard_publisher::lease::PublisherLease;
#[cfg(not(target_os = "linux"))]
pub(crate) type ClipboardLease = serde_json::Value;

impl NativeResume {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            !self.operation.is_nil() && self.source_client.get() > 0,
            "invalid native resume operation or original client"
        );
        // Parse equality: the server's verbatim string is what gets presented.
        if let Some(grant) = &self.grant {
            anyhow::ensure!(
                grant.revision == NATIVE_RESUME_REVISION
                    && uuid::Uuid::parse_str(&grant.operation).ok() == Some(self.operation)
                    && grant.source_client == self.source_client
                    && grant.claim.generation > 0
                    && !grant.claim.attempt.is_nil(),
                "invalid native resume grant"
            );
        }
        let target = self
            .target
            .name
            .as_ref()
            .context("native resume requires a named session")?;
        match &self.remote {
            // The session lives on the recorded host, so only its name's syntax is checked here.
            Some(remote) => {
                anyhow::ensure!(
                    remote.revision == NATIVE_REMOTE_TARGET_REVISION,
                    "unsupported native resume remote target revision {}",
                    remote.revision
                );
                yinz_client::remote_sessions::validate_host(&remote.host)
                    .map_err(|_| anyhow!("invalid native resume SSH host"))?;
                yinz_client::remote_sessions::validate_name(target.as_str())
                    .map_err(|_| anyhow!("invalid native resume session name"))?;
            },
            None => yinz_session::sessions::validate_session_name(target.as_str())
                .map_err(|_| anyhow!("invalid native resume session name"))?,
        }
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
        if let Some(lease) = &self.clipboard_lease {
            #[cfg(target_os = "linux")]
            lease.validate(self.operation)?;
            #[cfg(not(target_os = "linux"))]
            {
                let _ = lease;
                bail!("a clipboard publisher lease is refused on this platform");
            }
            // The leased publisher keeps the offers; recorded text is observation only and
            // never initializes, sets or replays a selection.
            anyhow::ensure!(
                !self.clipboard.memory,
                "a clipboard publisher lease requires desktop clipboard state"
            );
        }
        Ok(())
    }

    /// Decode and validate an unleased v3 record for #256's reopen. A lease never reaches
    /// it, so its in-memory seeding never sees one.
    pub fn decode(claim: &yinz_client::update::resume::NativeClaim) -> Result<Self> {
        let state: Self = claim.decode()?;
        state.validate()?;
        anyhow::ensure!(state.grant.is_some(), "invalid native resume grant");
        anyhow::ensure!(
            state.clipboard_lease.is_none(),
            "an unleased native resume record carries a clipboard publisher lease"
        );
        // Only #361's bound state carries a remote target, as with the lease.
        anyhow::ensure!(
            state.remote.is_none(),
            "an unleased native resume record names a remote target"
        );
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

    /// Write #256's single-use v3 record. Production restarts write #361's bound record
    /// ([`Self::write_bound_in`]) since #257; v3 records remain readable for reopening.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "only tests write v3 records since the bound restart"
        )
    )]
    pub fn write(
        mut self,
        paths: &yinz_runtime::RuntimePaths,
    ) -> Result<yinz_client::update::resume::NativeRecord> {
        self.validate()?;
        anyhow::ensure!(self.grant.is_some(), "invalid native resume grant");
        let mut record = yinz_client::update::resume::NativeRecord::create(paths)?;
        self.write_with(|state| record.write(state))?;
        Ok(record)
    }

    /// Write #361's bound record for this state in a fresh private directory under `root`,
    /// shedding optional state as [`Self::write`] does. A desktop observation that would
    /// exceed the record limit is reduced to Indeterminate instead of failing the record, so
    /// it can never veto a publisher lease.
    pub fn write_bound_in(
        mut self,
        root: &std::path::Path,
        executables: yinz_client::update::resume::Executables,
    ) -> Result<yinz_client::update::resume::BoundRecord> {
        self.validate()?;
        let (operation, source_client) = (self.operation, self.source_client);
        let mut record = None;
        self.write_with(|state| {
            record = Some(yinz_client::update::resume::BoundRecord::create_in(
                root,
                operation,
                source_client,
                executables,
                state,
            )?);
            Ok(())
        })?;
        record.context("no bound native resume record was written")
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

#[derive(Clone, Serialize, Deserialize)]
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
