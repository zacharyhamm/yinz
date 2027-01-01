use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::engine::Engine as _;
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_types::input::actions::Action;

pub type ClipboardHandle = Arc<Mutex<Clipboard>>;

/// How long a capture waits to reap a killed reader. A capture worker is wedged
/// only if it outlives its deadline by more than this.
pub(crate) const REAP_MARGIN: std::time::Duration = std::time::Duration::from_millis(250);

/// Which desktop selection an OSC 52 write or a paste names. `p` is PRIMARY; every other
/// target writes the regular clipboard. Platforms without PRIMARY use the regular clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardTarget {
    Regular,
    Primary,
}

pub struct Clipboard {
    backend: Backend,
    #[cfg(target_os = "linux")]
    context: Option<super::clipboard_context::DesktopContext>,
    #[cfg(target_os = "linux")]
    reader: std::path::PathBuf,
}

pub(crate) enum ClipboardRead {
    Complete(crate::resume::ClipboardState),
    #[cfg(target_os = "linux")]
    Regular(crate::resume::ClipboardText),
    #[cfg(target_os = "linux")]
    Primary(crate::resume::ClipboardText),
}

impl ClipboardRead {
    /// Records cannot hold an oversized marker, so an oversized selection is recorded
    /// as indeterminate and the other selection is kept.
    pub(crate) fn apply(self, state: &mut crate::resume::ClipboardState) {
        use crate::resume::ClipboardText;
        let recordable = |text| match text {
            ClipboardText::TooLarge => ClipboardText::Indeterminate,
            text => text,
        };
        match self {
            Self::Complete(value) => {
                state.memory = value.memory;
                state.regular = recordable(value.regular);
                state.primary = recordable(value.primary);
            },
            #[cfg(target_os = "linux")]
            Self::Regular(text) => state.regular = recordable(text),
            #[cfg(target_os = "linux")]
            Self::Primary(text) => state.primary = recordable(text),
        }
    }
}

/// A paste's text, now or from a read that must run off the window thread.
pub(crate) enum PasteRead {
    Now(Option<String>),
    #[cfg(target_os = "linux")]
    Later(crate::window::PasteJob),
}

enum Backend {
    System(Box<arboard::Clipboard>),
    Memory { clipboard: String, primary: String },
}

fn system_or_memory() -> Backend {
    match arboard::Clipboard::new() {
        Ok(clipboard) => Backend::System(Box::new(clipboard)),
        Err(e) => {
            report!(
                "no system clipboard ({}); copy and paste stay inside this window",
                e
            );
            memory()
        },
    }
}

fn memory() -> Backend {
    Backend::Memory {
        clipboard: String::new(),
        primary: String::new(),
    }
}

impl Clipboard {
    pub fn open() -> Self {
        Self::with_backend(system_or_memory())
    }

    pub fn in_memory() -> Self {
        Self::with_backend(memory())
    }

    fn with_backend(backend: Backend) -> Self {
        Self {
            backend,
            #[cfg(target_os = "linux")]
            context: None,
            #[cfg(target_os = "linux")]
            reader: "/proc/self/exe".into(),
        }
    }

    /// Bind capture and paste reads to the window's desktop.
    #[cfg(target_os = "linux")]
    pub(crate) fn bind(&mut self, binding: super::clipboard_context::Binding) {
        use super::clipboard_context::Binding;
        let (context, refused) = match binding {
            Binding::Bound(context) => (Some(context), None),
            Binding::Refused(reason) => (None, Some(reason)),
        };
        log::info!(
            "native clipboard binding {}",
            serde_json::json!({
                "context": serde_json::to_value(&context).unwrap_or_default(),
                "refused": refused,
            })
        );
        self.context = context;
    }

    #[cfg(all(target_os = "linux", any(test, feature = "attachment-test-support")))]
    pub(crate) fn read_from(&mut self, executable: std::path::PathBuf) {
        self.reader = executable;
    }

    /// Freeze the memory values or the identity of the system provider while holding
    /// the clipboard lock. Only the returned operation performs desktop I/O.
    pub(crate) fn snapshot(
        &self,
    ) -> anyhow::Result<impl FnOnce(std::time::Instant, &mut dyn FnMut(ClipboardRead)) + Send + use<>>
    {
        use crate::resume::{ClipboardState, ClipboardText};
        // Each selection is bounded on its own, without cloning an oversized value.
        // The record writer enforces the combined limit for every backend.
        let bounded = |text: &String| {
            if text.len() > yinz_client::update::resume::MAX_RESUME_BYTES {
                ClipboardText::Indeterminate
            } else {
                ClipboardText::Text(text.clone())
            }
        };
        let memory = match &self.backend {
            Backend::Memory { clipboard, primary } => Some(ClipboardState {
                memory: true,
                regular: bounded(clipboard),
                primary: bounded(primary),
            }),
            _ => None,
        };
        #[cfg(target_os = "linux")]
        let source = self
            .context
            .as_ref()
            .map_or(super::clipboard_helper::Source::Unknown, |context| {
                context.source()
            });
        Ok(move |deadline, publish: &mut dyn FnMut(ClipboardRead)| {
            if let Some(memory) = memory {
                publish(ClipboardRead::Complete(memory));
                return;
            }
            #[cfg(target_os = "linux")]
            super::clipboard_helper::snapshot(&source, deadline, publish);
            #[cfg(target_os = "macos")]
            publish(ClipboardRead::Complete(super::clipboard_helper::snapshot(
                deadline,
            )));
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            publish(ClipboardRead::Complete(ClipboardState::unavailable()));
        })
    }

    /// Write `text` to `target`. PRIMARY exists only on freedesktop platforms; elsewhere
    /// it is the regular clipboard, as servers there route copies.
    pub fn write(&mut self, target: ClipboardTarget, text: &str) {
        match target {
            ClipboardTarget::Primary if cfg!(freedesktop) => self.set_primary(text),
            _ => self.set(text),
        }
    }

    /// Only a successful in-process system write can supply a queued paste.
    #[cfg(target_os = "linux")]
    pub(crate) fn write_window_copy(&mut self, target: ClipboardTarget, text: &str) -> bool {
        let Backend::System(clipboard) = &mut self.backend else {
            self.write(target, text);
            return false;
        };
        match target {
            ClipboardTarget::Regular => set_text(clipboard, text),
            ClipboardTarget::Primary => set_primary_text(clipboard, text),
        }
    }

    /// Prepare Linux desktop reads under the lock, leaving all I/O to the paste worker.
    pub(crate) fn paste(&mut self, target: ClipboardTarget) -> PasteRead {
        #[cfg(target_os = "linux")]
        if matches!(self.backend, Backend::System(_)) {
            return desktop_paste(self.context.as_ref(), target, &self.reader);
        }
        PasteRead::Now(match target {
            ClipboardTarget::Primary if cfg!(freedesktop) => self.get_primary(),
            _ => self.get(),
        })
    }

    /// Seed an in-memory clipboard with a reopened window's recorded text. A system
    /// clipboard is never written: providers keep their own content, and writing could
    /// replace something newer. Returns whether the memory backend was seeded.
    pub(crate) fn restore_memory(&mut self, state: &crate::resume::ClipboardState) -> bool {
        use crate::resume::ClipboardText;
        let Backend::Memory { clipboard, primary } = &mut self.backend else {
            return false;
        };
        if !state.memory {
            return false;
        }
        for (slot, recorded) in [(clipboard, &state.regular), (primary, &state.primary)] {
            if let ClipboardText::Text(text) = recorded {
                slot.clone_from(text);
            }
        }
        true
    }

    pub fn set(&mut self, text: &str) {
        match &mut self.backend {
            Backend::System(clipboard) => {
                set_text(clipboard, text);
            },
            Backend::Memory { clipboard, .. } => {
                clipboard.clear();
                clipboard.push_str(text);
            },
        }
    }

    pub fn get(&mut self) -> Option<String> {
        match &mut self.backend {
            Backend::System(clipboard) => reported(clipboard.get_text(), true),
            Backend::Memory { clipboard, .. } => (!clipboard.is_empty()).then(|| clipboard.clone()),
        }
    }

    pub fn get_primary(&mut self) -> Option<String> {
        match &mut self.backend {
            Backend::System(clipboard) => primary_text(clipboard),
            Backend::Memory { primary, .. } => (!primary.is_empty()).then(|| primary.clone()),
        }
    }

    pub fn set_primary(&mut self, text: &str) {
        match &mut self.backend {
            Backend::System(clipboard) => {
                set_primary_text(clipboard, text);
            },
            Backend::Memory { primary, .. } => {
                primary.clear();
                primary.push_str(text);
            },
        }
    }

    #[cfg(any(test, all(target_os = "linux", feature = "attachment-test-support")))]
    pub(crate) fn in_memory_mode(&self) -> bool {
        matches!(self.backend, Backend::Memory { .. })
    }
}

#[cfg(target_os = "linux")]
fn desktop_paste(
    context: Option<&super::clipboard_context::DesktopContext>,
    target: ClipboardTarget,
    executable: &std::path::Path,
) -> PasteRead {
    if target == ClipboardTarget::Primary && context.is_some_and(|ctx| !ctx.primary_supported()) {
        report!("this desktop has no PRIMARY selection; nothing was pasted");
        return PasteRead::Now(None);
    }
    let context = context.cloned();
    let executable = executable.to_owned();
    PasteRead::Later(Box::new(move || {
        let deadline = std::time::Instant::now() + super::clipboard_helper::TIMEOUT;
        paste_text(super::clipboard_helper::read_selection(
            context.as_ref(),
            &executable,
            target == ClipboardTarget::Primary,
            deadline,
        ))
    }))
}

#[cfg(target_os = "linux")]
pub(crate) fn paste_text(text: crate::resume::ClipboardText) -> Option<String> {
    use crate::resume::ClipboardText;
    match text {
        ClipboardText::Text(text) if !text.is_empty() => Some(text),
        ClipboardText::Text(_) | ClipboardText::Absent => {
            report!("the clipboard holds no text; nothing to paste");
            None
        },
        ClipboardText::TooLarge => {
            report!("the clipboard text exceeds the 4 MiB paste limit; nothing was pasted");
            None
        },
        ClipboardText::Unsupported => {
            report!("this desktop has no such selection; nothing was pasted");
            None
        },
        ClipboardText::Indeterminate => {
            report!("could not read the clipboard; nothing was pasted");
            None
        },
    }
}

#[cfg(freedesktop)]
fn primary_text(clipboard: &mut arboard::Clipboard) -> Option<String> {
    use arboard::{GetExtLinux, LinuxClipboardKind};
    reported(
        clipboard
            .get()
            .clipboard(LinuxClipboardKind::Primary)
            .text(),
        false,
    )
}

fn set_text(clipboard: &mut arboard::Clipboard, text: &str) -> bool {
    if let Err(e) = clipboard.set_text(text) {
        report!("failed to write the clipboard: {}", e);
        return false;
    }
    true
}

#[cfg(freedesktop)]
fn set_primary_text(clipboard: &mut arboard::Clipboard, text: &str) -> bool {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    if let Err(e) = clipboard
        .set()
        .clipboard(LinuxClipboardKind::Primary)
        .text(text.to_owned())
    {
        report!("failed to write the primary selection: {}", e);
        return false;
    }
    true
}

#[cfg(not(freedesktop))]
fn set_primary_text(_clipboard: &mut arboard::Clipboard, _text: &str) {}

#[cfg(not(freedesktop))]
fn primary_text(_clipboard: &mut arboard::Clipboard) -> Option<String> {
    None
}

fn reported(read: Result<String, arboard::Error>, announce_empty: bool) -> Option<String> {
    match read {
        Ok(text) if !text.is_empty() => Some(text),
        Ok(_) => None,
        Err(arboard::Error::ContentNotAvailable) => {
            if announce_empty {
                report!("the clipboard holds no text; nothing to paste");
            }
            None
        },
        Err(e) => {
            report!("failed to read the clipboard: {}", e);
            None
        },
    }
}

pub fn osc52_reply(query_bytes: &[u8], clipboard: &ClipboardHandle) -> Option<Vec<u8>> {
    let (selection, terminator) = parse_osc52_query(query_bytes)?;
    let text = clipboard
        .lock()
        .map_err(|_| ())
        .ok()
        .and_then(|mut clipboard| clipboard.get())
        .unwrap_or_default();

    let mut reply = format!("\u{1b}]52;{};{}", selection, BASE64.encode(text)).into_bytes();
    reply.extend_from_slice(terminator);
    Some(reply)
}

fn parse_osc52_query(bytes: &[u8]) -> Option<(char, &[u8])> {
    let rest = bytes.strip_prefix(b"\x1b]52;")?;
    let (selection, rest) = rest.split_first()?;
    let rest = rest.strip_prefix(b";")?;
    let rest = rest.strip_prefix(b"?")?;
    match rest {
        b"\x07" | b"\x1b\\" => Some((*selection as char, rest)),
        _ => None,
    }
}

pub fn paste_message(chars: String) -> ClientToServerMsg {
    paste_message_into(chars, None)
}

pub fn paste_message_into(
    chars: String,
    pane_id: Option<yinz_types::data::PaneId>,
) -> ClientToServerMsg {
    ClientToServerMsg::Action {
        action: Action::Paste { chars, pane_id },
        terminal_id: None,
        client_id: None,
        is_cli_client: false,
    }
}
