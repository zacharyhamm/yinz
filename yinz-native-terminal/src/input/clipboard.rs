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
    /// The provider isolated reads use: the window's bound context, or unknown before one.
    #[cfg(target_os = "linux")]
    source: super::clipboard_helper::Source,
    #[cfg(target_os = "linux")]
    binding: Option<super::clipboard_context::Binding>,
    #[cfg(target_os = "linux")]
    publisher: PublisherMode,
}

/// The opt-in publisher setting and the executable that serves it.
#[cfg(target_os = "linux")]
struct PublisherMode {
    enabled: bool,
    executable: std::path::PathBuf,
    /// The memory backend stands in for a publisher that could not serve this window.
    fallback: bool,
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
    Memory {
        clipboard: String,
        primary: String,
    },
    /// The opt-in Linux publisher, bound to the window's desktop context.
    #[cfg(target_os = "linux")]
    Publisher {
        handle: Box<super::clipboard_publisher::PublisherHandle>,
        context: super::clipboard_context::DesktopContext,
    },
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
            source: super::clipboard_helper::Source::Unknown,
            #[cfg(target_os = "linux")]
            binding: None,
            #[cfg(target_os = "linux")]
            publisher: PublisherMode {
                enabled: false,
                executable: super::clipboard_publisher::running_image(),
                fallback: false,
            },
        }
    }

    /// Bind to the window's desktop context, once per window. Capture and publisher-mode
    /// paste reads use this context from now on; with the publisher enabled, copies go to
    /// a publisher serving exactly this context.
    #[cfg(target_os = "linux")]
    pub(crate) fn bind(&mut self, binding: super::clipboard_context::Binding, publisher: bool) {
        use super::clipboard_context::Binding;
        self.source = match &binding {
            Binding::Bound(context) => context.source(),
            Binding::Refused(_) => super::clipboard_helper::Source::Unknown,
        };
        self.binding = Some(binding);
        self.publisher.enabled = publisher;
        self.apply_mode();
    }

    /// Serve publisher processes from `executable` instead of the running image.
    #[cfg(all(target_os = "linux", feature = "attachment-test-support"))]
    pub(crate) fn serve_from(&mut self, executable: std::path::PathBuf) {
        self.publisher.executable = executable;
    }

    /// Apply a reloaded `clipboard_publisher` setting. Enabling serves later copies from the
    /// publisher; disabling shuts it down (releasing its offers) and returns to the system
    /// clipboard in this process.
    pub(crate) fn set_publisher(&mut self, enabled: bool) {
        #[cfg(target_os = "linux")]
        if self.publisher.enabled != enabled {
            self.publisher.enabled = enabled;
            self.apply_mode();
        }
        #[cfg(not(target_os = "linux"))]
        let _ = enabled;
    }

    #[cfg(target_os = "linux")]
    fn apply_mode(&mut self) {
        use super::clipboard_context::Binding;
        let Some(binding) = self.binding.clone() else {
            return;
        };
        let publishing = matches!(self.backend, Backend::Publisher { .. });
        let observation = match (self.publisher.enabled, &binding) {
            (true, Binding::Bound(context)) => {
                if !publishing {
                    // Only one owner per window: the in-process provider goes first.
                    self.backend = memory();
                    self.publisher.fallback = true;
                    match super::clipboard_publisher::PublisherHandle::new(
                        self.publisher.executable.clone(),
                        context.clone(),
                    ) {
                        Ok(handle) => {
                            self.backend = Backend::Publisher {
                                handle: Box::new(handle),
                                context: context.clone(),
                            };
                            self.publisher.fallback = false;
                        },
                        Err(error) => report!(
                            "could not start the clipboard publisher controller ({:#}); copy \
                             and paste stay inside this window",
                            error
                        ),
                    }
                }
                "on"
            },
            (true, Binding::Refused(reason)) => {
                // The window keeps the in-process provider `clipboard_publisher false` uses,
                // so opting in on a refused desktop never loses desktop copy and paste.
                // The binding is fixed per window, so this runs once per enabling.
                report!(
                    "the clipboard publisher cannot serve this window ({}); copies use the \
                     in-process system clipboard, as with clipboard_publisher false",
                    reason
                );
                if publishing || self.publisher.fallback {
                    self.backend = system_or_memory();
                    self.publisher.fallback = false;
                }
                "refused"
            },
            (false, _) => {
                if publishing || self.publisher.fallback {
                    self.backend = system_or_memory();
                    self.publisher.fallback = false;
                }
                "off"
            },
        };
        let (context, refused) = match &binding {
            Binding::Bound(context) => (serde_json::to_value(context).unwrap_or_default(), None),
            Binding::Refused(reason) => (serde_json::Value::Null, Some(reason.as_str())),
        };
        log::info!(
            "native clipboard binding {}",
            serde_json::json!({
                "context": context,
                "refused": refused,
                "publisher": observation,
            })
        );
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

    /// Write `text` to `target`. PRIMARY exists only on freedesktop platforms; elsewhere
    /// it is the regular clipboard, as servers there route copies.
    pub fn write(&mut self, target: ClipboardTarget, text: &str) {
        #[cfg(target_os = "linux")]
        if let Backend::Publisher { handle, .. } = &self.backend {
            handle.submit(target, text);
            return;
        }
        match target {
            ClipboardTarget::Primary if cfg!(freedesktop) => self.set_primary(text),
            _ => self.set(text),
        }
    }

    /// What a paste of `target` sends. In publisher mode the read waits for this window's
    /// earlier copies to `target` and runs off the window thread.
    pub(crate) fn paste(&mut self, target: ClipboardTarget) -> PasteRead {
        #[cfg(target_os = "linux")]
        if let Backend::Publisher { handle, context } = &self.backend {
            return publisher_paste(handle, context, target, &self.publisher.executable);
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
                if let Err(e) = clipboard.set_text(text) {
                    report!("failed to write the clipboard: {}", e);
                }
            },
            Backend::Memory { clipboard, .. } => {
                clipboard.clear();
                clipboard.push_str(text);
            },
            #[cfg(target_os = "linux")]
            Backend::Publisher { handle, .. } => handle.submit(ClipboardTarget::Regular, text),
        }
    }

    /// The regular clipboard's text, read synchronously; publisher mode reads only through
    /// [`Clipboard::paste`].
    pub fn get(&mut self) -> Option<String> {
        match &mut self.backend {
            Backend::System(clipboard) => reported(clipboard.get_text(), true),
            Backend::Memory { clipboard, .. } => (!clipboard.is_empty()).then(|| clipboard.clone()),
            #[cfg(target_os = "linux")]
            Backend::Publisher { .. } => None,
        }
    }

    pub fn get_primary(&mut self) -> Option<String> {
        match &mut self.backend {
            Backend::System(clipboard) => primary_text(clipboard),
            Backend::Memory { primary, .. } => (!primary.is_empty()).then(|| primary.clone()),
            #[cfg(target_os = "linux")]
            Backend::Publisher { .. } => None,
        }
    }

    pub fn set_primary(&mut self, text: &str) {
        match &mut self.backend {
            Backend::System(clipboard) => set_primary_text(clipboard, text),
            Backend::Memory { primary, .. } => {
                primary.clear();
                primary.push_str(text);
            },
            #[cfg(target_os = "linux")]
            Backend::Publisher { handle, .. } => handle.submit(ClipboardTarget::Primary, text),
        }
    }

    /// The running publisher's handle, when this window publishes.
    #[cfg(all(target_os = "linux", feature = "attachment-test-support"))]
    pub(crate) fn publisher(&self) -> Option<&super::clipboard_publisher::PublisherHandle> {
        match &self.backend {
            Backend::Publisher { handle, .. } => Some(handle),
            _ => None,
        }
    }

    #[cfg(all(target_os = "linux", feature = "attachment-test-support"))]
    pub(crate) fn in_memory_mode(&self) -> bool {
        matches!(self.backend, Backend::Memory { .. })
    }
}

#[cfg(target_os = "linux")]
fn publisher_paste(
    handle: &super::clipboard_publisher::PublisherHandle,
    context: &super::clipboard_context::DesktopContext,
    target: ClipboardTarget,
    executable: &std::path::Path,
) -> PasteRead {
    use crate::resume::ClipboardText;
    if target == ClipboardTarget::Primary && !context.primary_supported() {
        report!("this desktop has no PRIMARY selection; nothing was pasted");
        return PasteRead::Now(None);
    }
    // The gesture's position among this window's copies is fixed here, on the window thread.
    let waiter = handle.waiter(target);
    let source = context.source();
    let seat = context.seat().cloned();
    let executable = executable.to_owned();
    PasteRead::Later(Box::new(move || {
        let settle = std::time::Instant::now() + super::clipboard_publisher::PASTE_SETTLE_DEADLINE;
        if !waiter.wait(settle) {
            report!("a clipboard copy is still being published; nothing was pasted");
            return None;
        }
        let deadline = std::time::Instant::now() + super::clipboard_helper::TIMEOUT;
        match super::clipboard_helper::read_selection(
            &source,
            seat.as_ref(),
            &executable,
            target == ClipboardTarget::Primary,
            deadline,
        ) {
            ClipboardText::Text(text) if !text.is_empty() => Some(text),
            ClipboardText::Text(_) | ClipboardText::Absent => {
                report!("the clipboard holds no text; nothing to paste");
                None
            },
            ClipboardText::TooLarge => {
                report!("the clipboard text exceeds the paste limit; nothing was pasted");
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
    }))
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
