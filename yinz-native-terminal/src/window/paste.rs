//! Linux system pastes run on a worker and post [`PASTE_WAKE`] with the result.
//! In publisher mode the worker first waits for the window's own earlier copies.
//!
//! A paste keeps its place among the user's input. While a read is pending, keys, mouse
//! reports, typed text and further pastes wait in order. A paste followed by Enter
//! submits the pasted line, as a synchronous paste would.
use super::*;
use std::collections::VecDeque;

/// A read that returns the text to paste, or `None` after reporting why there is none.
pub(crate) type PasteJob = Box<dyn FnOnce() -> Option<String> + Send>;

/// Input held while a paste read is pending. The read is bounded by the publisher's settle
/// deadline and the reader's deadline, so only a few seconds of input can be held; this
/// bound covers key repeat during that time with room to spare.
pub(super) const MAX_HELD_INPUT: usize = 4096;

#[derive(Default)]
struct Slot {
    busy: bool,
    /// The connection that asked and the text read for it, or `None` when the read gave
    /// nothing to paste. Set when the read finishes.
    done: Option<(u64, Option<String>)>,
}

/// Input that arrived while a paste read was pending, in arrival order.
enum Held {
    Input(ClientToServerMsg),
    Window(ClientToServerMsg),
    Paste {
        target: ClipboardTarget,
        selection: u64,
        #[cfg(target_os = "linux")]
        copy: Option<Arc<resume::ClipboardText>>,
    },
}

/// At most one paste read in flight. Input that follows a pending read waits behind it.
#[derive(Default)]
pub(super) struct PasteWorker {
    slot: Arc<Mutex<Slot>>,
    /// Selection generation at the pending gesture, until its outcome is taken.
    pending: Option<u64>,
    /// A paste may clear only the selection that existed at its gesture.
    pub(super) selection: u64,
    /// Successful system writes during this wait, scoped to the originating attachment.
    #[cfg(target_os = "linux")]
    copies: HashMap<ClipboardTarget, (u64, Arc<resume::ClipboardText>)>,
    /// Each held entry with the connection it was meant for.
    held: VecDeque<(u64, Held)>,
    /// Whether input was discarded because [`MAX_HELD_INPUT`] was reached for this read.
    overflowed: bool,
}

impl PasteWorker {
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only Linux defers system paste reads")
    )]
    pub(super) fn start(
        &mut self,
        connection: u64,
        read: PasteJob,
        wake: &ReaderWake,
        selection: u64,
    ) {
        let Ok(mut slot) = self.slot.lock() else {
            return;
        };
        slot.busy = true;
        slot.done = None;
        drop(slot);
        self.pending = Some(selection);
        self.overflowed = false;
        let shared = self.slot.clone();
        let wake = wake.clone();
        let spawned = std::thread::Builder::new()
            .name("native-clipboard-paste".into())
            .spawn(move || {
                let text = read();
                if let Ok(mut slot) = shared.lock() {
                    slot.busy = false;
                    slot.done = Some((connection, text));
                }
                wake(PASTE_WAKE);
            });
        if let Err(error) = spawned {
            report!("could not start the clipboard paste reader: {}", error);
            if let Ok(mut slot) = self.slot.lock() {
                slot.busy = false;
            }
            self.pending = None;
        }
    }

    /// Whether input must wait behind a paste read.
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn copied(
        &mut self,
        connection: u64,
        target: ClipboardTarget,
        text: Option<String>,
    ) {
        self.copies.remove(&target);
        if let Some(text) = text {
            let text = crate::input::clipboard_helper::bounded(resume::ClipboardText::Text(text));
            self.copies.insert(target, (connection, Arc::new(text)));
        }
    }

    #[cfg(target_os = "linux")]
    fn displaced(&self, target: ClipboardTarget, copy: &Arc<resume::ClipboardText>) -> bool {
        self.copies
            .get(&target)
            .is_none_or(|(_, latest)| !Arc::ptr_eq(copy, latest))
    }

    pub(super) fn hold_paste(&mut self, connection: u64, target: ClipboardTarget) {
        self.hold(
            connection,
            Held::Paste {
                target,
                selection: self.selection,
                #[cfg(target_os = "linux")]
                copy: self
                    .copies
                    .get(&target)
                    .filter(|(id, _)| *id == connection)
                    .map(|(_, text)| text.clone()),
            },
        );
    }

    /// Keep `held` until the pending read resolves. Past the bound it is dropped, with one
    /// report per read.
    fn hold(&mut self, connection: u64, held: Held) {
        if self.held.len() >= MAX_HELD_INPUT {
            if !self.overflowed {
                self.overflowed = true;
                report!(
                    "too much input arrived while a clipboard paste was read; some was dropped"
                );
            }
            return;
        }
        self.held.push_back((connection, held));
    }

    /// The finished read's connection and text. Once taken, input is no longer held.
    fn take(&mut self) -> Option<(u64, Option<String>, u64)> {
        let (connection, text) = self.slot.lock().ok()?.done.take()?;
        Some((connection, text, self.pending.take()?))
    }

    /// The next held entry, while no read is pending.
    fn next_held(&mut self) -> Option<(u64, Held)> {
        if self.pending() {
            return None;
        }
        self.held.pop_front()
    }

    #[cfg(all(target_os = "linux", feature = "attachment-test-support"))]
    pub(crate) fn busy(&self) -> bool {
        self.slot.lock().is_ok_and(|slot| slot.busy)
    }
}

impl App {
    /// A resize can invalidate the click's grid epoch, and leaving clears the last hover.
    pub(super) fn send_after_mouse(&mut self, message: ClientToServerMsg) -> Result<()> {
        let held = &mut self.paste_worker.held;
        // A second paste can leave a window report queued after its mouse report drains.
        let waiting = held.iter().rev().any(|(connection, entry)| match entry {
            Held::Window(_)
            | Held::Input(ClientToServerMsg::PaneMouse(_))
            | Held::Input(ClientToServerMsg::Action {
                action: Action::MouseEvent { .. },
                ..
            }) => *connection == self.connection_id,
            _ => false,
        });
        if !waiting {
            return self.send(message);
        }
        // Even a full input queue must deliver the final window state. Beyond the limit
        // no new input can intervene, so keep only the latest report of each kind.
        for (connection, entry) in held.iter_mut().skip(MAX_HELD_INPUT) {
            if *connection == self.connection_id
                && let Held::Window(old) = entry
                && std::mem::discriminant(old) == std::mem::discriminant(&message)
            {
                *old = message;
                return Ok(());
            }
        }
        held.push_back((self.connection_id, Held::Window(message)));
        Ok(())
    }

    /// Send pane input, or hold it behind a pending paste read so it keeps its order.
    pub(super) fn send_input(&mut self, message: ClientToServerMsg) -> Result<()> {
        if self.paste_worker.pending() {
            self.paste_worker
                .hold(self.connection_id, Held::Input(message));
            return Ok(());
        }
        self.write_tab_input(message)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn start_paste(&mut self, read: PasteJob) {
        self.paste_worker.start(
            self.connection_id,
            read,
            &self.wake_reader,
            self.paste_worker.selection,
        );
    }

    /// A paste read off the window thread: only the attachment that asked receives it, and
    /// only while input is accepted. Input held behind it follows under the same rule, up
    /// to the next paste gesture that must itself be read off the window thread.
    pub(super) fn finish_paste(&mut self) -> Result<()> {
        let Some((connection, chars, selection)) = self.paste_worker.take() else {
            return Ok(());
        };
        if let Some(chars) = chars
            && self.accepts_input_for(connection)
        {
            self.send_paste(chars, selection)?;
        }
        // Later mouse reports still use the displayed grid. Move only geometry past
        // the last such report, keeping pointer exits and user input in arrival order.
        let held = &mut self.paste_worker.held;
        if let Some(last_mouse) = held.iter().rposition(|(id, entry)| {
            *id == self.connection_id
                && matches!(entry, Held::Input(ClientToServerMsg::PaneMouse(_)))
        }) {
            held.make_contiguous()[..=last_mouse].sort_by_key(|(_, entry)| match entry {
                Held::Window(message) => !matches!(message, ClientToServerMsg::PointerLeft),
                _ => false,
            });
        }
        while let Some((connection, held)) = self.paste_worker.next_held() {
            match held {
                Held::Window(message) => {
                    if connection == self.connection_id {
                        self.send(message)?;
                    }
                },
                _ if !self.accepts_input_for(connection) => continue,
                Held::Input(message) => {
                    self.pacer.schedule();
                    self.write_tab_input(message)?;
                },
                #[cfg(target_os = "linux")]
                Held::Paste {
                    target,
                    selection,
                    copy: Some(copy),
                } if self.paste_worker.displaced(target, &copy) => {
                    // A later local write displaced this gesture's copy. Never republish it.
                    if let Some(chars) =
                        crate::input::clipboard::paste_text(Arc::unwrap_or_clone(copy))
                    {
                        self.send_paste(chars, selection)?;
                    }
                },
                Held::Paste {
                    target, selection, ..
                } => self.read_paste(target, selection)?,
            }
        }
        #[cfg(target_os = "linux")]
        if !self.paste_worker.pending() {
            self.paste_worker.copies.clear();
        }
        Ok(())
    }

    fn accepts_input_for(&self, connection: u64) -> bool {
        connection == self.connection_id && self.pane_ready() && self.sender.is_some()
    }
}
