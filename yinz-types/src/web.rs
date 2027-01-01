//! The plugin interface of the mobile web interface.
//!
//! `yinz-web` turns an authenticated HTTP request into a [`WebRequest`], the plugin thread hands
//! it to the configured web plugin, and the plugin answers with a [`WebReply`]. Public pages and
//! static assets never reach the plugin: the plugin freezes them into a [`Site`] when it loads,
//! and native code serves that snapshot through the shared [`SiteHandle`].
//!
//! The HTTP server, the bus and the plugin host all name these types.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

/// The largest request body forwarded to the plugin.
pub const MAX_REQUEST_BODY: usize = 64 * 1024;
/// The largest response body a plugin may answer with.
pub const MAX_RESPONSE_BODY: usize = 4 * 1024 * 1024;

/// Whether JSON text has no object with a repeated key. Native operations reject
/// duplicate fields, but parsing into a JSON object keeps only the last value.
pub fn json_has_unique_keys(text: &str) -> bool {
    use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
    struct Unique;
    impl<'de> DeserializeSeed<'de> for Unique {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, input: D) -> std::result::Result<(), D::Error> {
            input.deserialize_any(self)
        }
    }
    impl<'de> Visitor<'de> for Unique {
        type Value = ();
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("JSON")
        }
        fn visit_bool<E>(self, _: bool) -> std::result::Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _: i64) -> std::result::Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _: u64) -> std::result::Result<(), E> {
            Ok(())
        }
        fn visit_f64<E>(self, _: f64) -> std::result::Result<(), E> {
            Ok(())
        }
        fn visit_str<E>(self, _: &str) -> std::result::Result<(), E> {
            Ok(())
        }
        fn visit_unit<E>(self) -> std::result::Result<(), E> {
            Ok(())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> std::result::Result<(), A::Error> {
            while items.next_element_seed(Unique)?.is_some() {}
            Ok(())
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<(), A::Error> {
            let mut keys = std::collections::HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !keys.insert(key) {
                    return Err(A::Error::custom("duplicate key"));
                }
                map.next_value_seed(Unique)?;
            }
            Ok(())
        }
    }
    let mut input = serde_json::Deserializer::from_str(text);
    Unique.deserialize(&mut input).is_ok() && input.end().is_ok()
}
/// Decode keyboard bytes or a complete batch of xterm mouse reports.
pub fn decode_terminal_bytes(encoded: &str, mouse: bool) -> Option<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let bytes = STANDARD.decode(encoded).ok()?;
    (!mouse || valid_mouse_reports(&bytes)).then_some(bytes)
}

/// Consume one decimal field of xterm's SGR or SGR-pixel encoding.
fn mouse_number(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let end = bytes.iter().position(|b| !b.is_ascii_digit())?;
    let (digits, rest) = bytes.split_at(end);
    Some((std::str::from_utf8(digits).ok()?.parse().ok()?, rest))
}

fn valid_mouse_reports(mut bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    while !bytes.is_empty() {
        // Shift, Alt and Ctrl occupy bits 2–4 of the xterm button code.
        match bytes {
            [0x1b, b'[', b'M', button @ 32..=255, 33..=255, 33..=255, rest @ ..] => {
                let button = (button - 32) & !0x1c;
                if !matches!(button, 0..=3 | 32..=35 | 64..=65) {
                    return false;
                }
                bytes = rest;
            },
            [0x1b, b'[', b'<', fields @ ..] => {
                let Some((button, [b';', fields @ ..])) = mouse_number(fields) else {
                    return false;
                };
                let Some((_, [b';', fields @ ..])) = mouse_number(fields) else {
                    return false;
                };
                let Some((_, [end, rest @ ..])) = mouse_number(fields) else {
                    return false;
                };
                // Pixel coordinates may be zero. Wheel and motion reports end in M.
                let button = button & !0x1c;
                if !matches!((button, end), (0..=2, b'M' | b'm') | (32..=35 | 64..=65, b'M')) {
                    return false;
                }
                bytes = rest;
            },
            _ => return false,
        }
    }
    true
}

/// Replace the position of each SGR report in `reports`, which [`decode_terminal_bytes`] accepted.
/// Reports in the legacy encoding stay as they are.
pub fn map_sgr_mouse_positions(
    mut reports: &[u8],
    map: impl Fn(u32, u32) -> (usize, usize),
) -> Vec<u8> {
    let mut mapped = Vec::with_capacity(reports.len());
    while !reports.is_empty() {
        let sgr = reports.strip_prefix(b"\x1b[<").and_then(|fields| {
            let (button, fields) = mouse_number(fields)?;
            let (x, fields) = mouse_number(fields.strip_prefix(b";")?)?;
            let (y, fields) = mouse_number(fields.strip_prefix(b";")?)?;
            let (end, rest) = fields.split_first()?;
            Some((button, map(x, y), char::from(*end), rest))
        });
        if let Some((button, (x, y), end, rest)) = sgr {
            mapped.extend_from_slice(format!("\x1b[<{button};{x};{y}{end}").as_bytes());
            reports = rest;
        } else {
            // ESC [ M and three bytes.
            let (legacy, rest) = reports.split_at(reports.len().min(6));
            mapped.extend_from_slice(legacy);
            reports = rest;
        }
    }
    mapped
}

/// The methods that can reach a plugin. Everything else is refused natively.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum WebMethod {
    Get,
    Head,
    Post,
}

/// The authenticated browser session a request belongs to. The bearer token itself never
/// leaves native code; the plugin sees only the session's public id and label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAuth {
    pub session: String,
    pub label: String,
}

/// Optional host-only precondition on requests from a cached Inspector module.
pub const SECTION_REGISTRATION_HEADER: &str = "x-yinz-section-registration";

/// One authenticated request, normalized and bounded by `yinz-web` before it is forwarded.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct WebRequest {
    pub id: u64,
    pub method: WebMethod,
    pub path: String,
    /// The percent-decoded path segments, without empty segments.
    pub segments: Vec<String>,
    /// Decoded query pairs, in request order.
    pub query: Vec<(String, String)>,
    /// Lowercase guest allowlist plus the host-only [`SECTION_REGISTRATION_HEADER`].
    pub headers: Vec<(String, String)>,
    /// UTF-8 body of a POST, at most [`MAX_REQUEST_BODY`] bytes.
    pub body: Option<String>,
    pub auth: WebAuth,
    /// Unix milliseconds after which native code stops waiting for the reply.
    pub deadline_ms: i64,
}

/// Bodies and queries may carry prompts and other user text, so they are never logged.
impl std::fmt::Debug for WebRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebRequest")
            .field("id", &self.id)
            .field("method", &self.method)
            .field("path", &self.path)
            .field("body_len", &self.body.as_ref().map(String::len))
            .finish_non_exhaustive()
    }
}

/// What the plugin thread answers for one [`WebRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebReply {
    /// A validated plugin response.
    Response(WebResponse),
    /// The plugin cannot answer now; native code replies 503 with `Retry-After`.
    Unavailable { reason: String, retry_after_s: u32 },
    /// The plugin failed or answered something invalid; native code replies 502.
    Failed(String),
}

/// A plugin response after host validation (status range, header allowlist, size).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebResponse {
    pub status: u16,
    /// Lowercase header names from the host allowlist.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// One frozen file of a [`Site`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticFile {
    pub bytes: Arc<[u8]>,
    pub content_type: &'static str,
    /// A strong ETag, quotes included.
    pub etag: String,
}

/// The public pages and static assets a web plugin froze when it loaded.
///
/// Built by the plugin host from `HttpAssets` and `HttpPublish`, served by `yinz-web`. A new
/// plugin generation starts a fresh `Site`, so files from two generations are never mixed.
/// Other plugins add only `section_assets`, through `HttpSection`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Site {
    pub plugin_id: Option<crate::internal_ids::PluginId>,
    pub generation: u64,
    /// URL prefix (for example `/static/`, with both slashes) to files keyed by their path
    /// relative to that prefix.
    pub assets: BTreeMap<String, BTreeMap<String, StaticFile>>,
    /// The files of the live plugin sections, keyed like `assets` by `/static/plugins/<id>/`.
    /// They belong to the section's plugin, so they say nothing about whether the app published.
    pub section_assets: BTreeMap<String, BTreeMap<String, StaticFile>>,
    /// Exact paths (for example `/` and `/login`) to pre-rendered pages.
    pub pages: BTreeMap<String, StaticFile>,
}

impl Site {
    /// The file served at `path`: an exact page first, then the asset under the longest
    /// matching prefix.
    pub fn lookup(&self, path: &str) -> Option<&StaticFile> {
        if let Some(page) = self.pages.get(path) {
            return Some(page);
        }
        self.assets
            .iter()
            .chain(&self.section_assets)
            .filter(|(prefix, _)| path.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .and_then(|(prefix, files)| files.get(&path[prefix.len()..]))
    }
}

/// The current [`Site`], shared between the plugin host (writer) and the HTTP server (reader).
#[derive(Clone, Default)]
pub struct SiteHandle(Arc<RwLock<Option<Arc<Site>>>>);

impl SiteHandle {
    pub fn current(&self) -> Option<Arc<Site>> {
        self.0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set(&self, site: Option<Arc<Site>>) {
        *self
            .0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = site;
    }
}

impl std::fmt::Debug for SiteHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let current = self.current();
        f.debug_struct("SiteHandle")
            .field("generation", &current.as_ref().map(|site| site.generation))
            .field(
                "plugin_id",
                &current.as_ref().and_then(|site| site.plugin_id),
            )
            .finish()
    }
}

#[cfg(test)]
#[path = "unit/web_tests.rs"]
mod tests;

/// Private application readiness, independent of the HTTP listener's liveness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationPhase {
    #[default]
    Disabled,
    Loading,
    Ready,
    Retrying,
    Failed,
    PermissionBlocked,
    Paused,
    Stopped,
}

/// Finite diagnostic vocabulary: arbitrary guest errors never enter listener records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationFailure {
    Configuration,
    Initialization,
    PublicationDeadline,
    PermissionDenied,
    Restart,
}
impl ApplicationFailure {
    pub fn summary(self) -> &'static str {
        match self {
            Self::Configuration => "invalid configured application declaration",
            Self::Initialization => "configured application initialization or execution failed",
            Self::PublicationDeadline => {
                "configured application did not publish within 60 active seconds"
            },
            Self::PermissionDenied => "configured application permission denied",
            Self::Restart => "configured application restart preparation failed",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct ApplicationStatus {
    pub phase: ApplicationPhase,
    pub target: Option<crate::internal_ids::PluginId>,
    pub load: Option<u64>,
    pub generation: Option<u64>,
    pub attempts: u32,
    pub failure: Option<ApplicationFailure>,
    /// Delay assigned at the failure transition, not a changing countdown.
    pub retry_after_s: Option<u32>,
    pub retry_not_before_ms: Option<u64>,
    pub publication_rejection: Option<PublicationRejection>,
}
impl ApplicationStatus {
    pub fn ready(&self) -> bool {
        self.phase == ApplicationPhase::Ready
    }
    pub fn recovering(&self) -> bool {
        matches!(
            self.phase,
            ApplicationPhase::Loading | ApplicationPhase::Retrying
        )
    }
}

/// Numeric, bounded ownership evidence for local diagnostics only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct PublicationRejection {
    pub reason: PublicationRejectionReason,
    pub target: Option<crate::internal_ids::PluginId>,
    pub attempted_plugin: crate::internal_ids::PluginId,
    pub attempted_generation: u64,
    pub selected_generation: Option<u64>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationRejectionReason {
    UnsetTarget,
    DifferentTarget,
    UnavailableOrNonselectedGeneration,
}
/// Host-written snapshot shared with the native listener. No guest command exposes it.
#[derive(Clone, Default, Debug)]
pub struct ApplicationHandle(Arc<RwLock<ApplicationStatus>>);
impl ApplicationHandle {
    pub fn current(&self) -> ApplicationStatus {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn set(&self, status: ApplicationStatus) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = status;
    }
}
