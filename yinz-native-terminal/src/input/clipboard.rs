use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::engine::Engine as _;
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_types::input::actions::Action;

pub type ClipboardHandle = Arc<Mutex<Clipboard>>;

/// How long a capture waits to reap a killed reader. A capture worker is wedged
/// only if it outlives its deadline by more than this.
pub(crate) const REAP_MARGIN: std::time::Duration = std::time::Duration::from_millis(250);

pub struct Clipboard {
    backend: Backend,
    #[cfg(target_os = "linux")]
    source: super::clipboard_helper::Source,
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

enum Backend {
    System(Box<arboard::Clipboard>),
    Memory { clipboard: String, primary: String },
}

impl Clipboard {
    pub fn open() -> Self {
        match arboard::Clipboard::new() {
            Ok(clipboard) => Self {
                backend: Backend::System(Box::new(clipboard)),
                #[cfg(target_os = "linux")]
                source: super::clipboard_helper::Source::at_open(),
            },
            Err(e) => {
                report!(
                    "no system clipboard ({}); copy and paste stay inside this window",
                    e
                );
                Self::in_memory()
            },
        }
    }

    pub fn in_memory() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            source: super::clipboard_helper::Source::Unknown,
            backend: Backend::Memory {
                clipboard: String::new(),
                primary: String::new(),
            },
        }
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
            Backend::System(_) => None,
        };
        #[cfg(target_os = "linux")]
        let source = self.source.clone();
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
    pub fn set(&mut self, text: &str) {
        match &mut self.backend {
            Backend::System(clipboard) => {
                if let Err(e) = clipboard.set_text(text) {
                    report!("failed to write the clipboard: {}", e);
                }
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
            Backend::System(clipboard) => set_primary_text(clipboard, text),
            Backend::Memory { primary, .. } => {
                primary.clear();
                primary.push_str(text);
            },
        }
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

#[cfg(freedesktop)]
fn set_primary_text(clipboard: &mut arboard::Clipboard, text: &str) {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    if let Err(e) = clipboard
        .set()
        .clipboard(LinuxClipboardKind::Primary)
        .text(text.to_owned())
    {
        report!("failed to write the primary selection: {}", e);
    }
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
