//! Paste reads that cannot run on the window thread. In clipboard publisher mode a paste
//! waits for the window's own earlier copies and then reads through the isolated reader,
//! so it runs on one worker and posts [`PASTE_WAKE`] with its text.
//!
//! A paste keeps its place among the user's input. While a read is pending, keys, typed
//! text and further paste gestures are held in order and released once it resolves, so a
//! paste followed by Enter submits the pasted line, as a synchronous paste would.
use super::*;
use std::collections::VecDeque;

/// A read that returns the text to paste, or `None` after reporting why there is none.
pub(crate) type PasteJob = Box<dyn FnOnce() -> Option<String> + Send>;

/// Input held while a paste read is pending. The read is bounded by the publisher's settle
/// deadline and the reader's deadline, so only a few seconds of input can be held; this
/// bound covers key repeat during that time with room to spare.
const MAX_HELD_INPUT: usize = 4096;

#[derive(Default)]
struct Slot {
    busy: bool,
    /// The connection that asked and the text read for it, or `None` when the read gave
    /// nothing to paste. Set when the read finishes.
    done: Option<(u64, Option<String>)>,
}

/// Input that arrived while a paste read was pending, in arrival order.
pub(super) enum Held {
    Input(ClientToServerMsg),
    Paste(ClipboardTarget),
}

/// At most one paste read in flight. Input that follows a pending read waits behind it.
#[derive(Default)]
pub(super) struct PasteWorker {
    slot: Arc<Mutex<Slot>>,
    /// A read started and its outcome not yet taken by the window thread.
    pending: bool,
    /// Each held entry with the connection it was meant for.
    held: VecDeque<(u64, Held)>,
    /// Whether input was discarded because [`MAX_HELD_INPUT`] was reached for this read.
    overflowed: bool,
}

impl PasteWorker {
    #[cfg_attr(
        not(target_os = "linux"),
        expect(
            dead_code,
            reason = "only the Linux clipboard publisher defers paste reads"
        )
    )]
    pub(super) fn start(&mut self, connection: u64, read: PasteJob, wake: &ReaderWake) {
        let Ok(mut slot) = self.slot.lock() else {
            return;
        };
        slot.busy = true;
        slot.done = None;
        drop(slot);
        self.pending = true;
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
            self.pending = false;
        }
    }

    /// Whether input must wait behind a paste read.
    pub(super) fn pending(&self) -> bool {
        self.pending
    }

    /// Keep `held` until the pending read resolves. Past the bound it is dropped, with one
    /// report per read.
    pub(super) fn hold(&mut self, connection: u64, held: Held) {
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
    pub(super) fn take(&mut self) -> Option<(u64, Option<String>)> {
        let done = self.slot.lock().ok()?.done.take()?;
        self.pending = false;
        Some(done)
    }

    /// The next held entry, while no read is pending.
    pub(super) fn next_held(&mut self) -> Option<(u64, Held)> {
        if self.pending {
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
    /// Send pane input, or hold it behind a pending paste read so it keeps its order.
    pub(super) fn send_input(&mut self, message: ClientToServerMsg) -> Result<()> {
        if self.paste_worker.pending() {
            self.paste_worker
                .hold(self.connection_id, Held::Input(message));
            return Ok(());
        }
        self.send(message)
    }

    /// Start a read off the window thread. Input that follows waits for it.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(
            dead_code,
            reason = "only the Linux clipboard publisher defers paste reads"
        )
    )]
    pub(super) fn start_paste(&mut self, read: PasteJob) {
        self.paste_worker
            .start(self.connection_id, read, &self.wake_reader);
    }

    /// A paste read off the window thread: only the attachment that asked receives it, and
    /// only while input is accepted. Input held behind it follows under the same rule, up
    /// to the next paste gesture that must itself be read off the window thread.
    pub(super) fn finish_paste(&mut self) -> Result<()> {
        let Some((connection, chars)) = self.paste_worker.take() else {
            return Ok(());
        };
        if let Some(chars) = chars
            && self.accepts_input_for(connection)
        {
            self.send_paste(chars)?;
        }
        while let Some((connection, held)) = self.paste_worker.next_held() {
            if !self.accepts_input_for(connection) {
                continue;
            }
            match held {
                Held::Input(message) => {
                    self.pacer.schedule();
                    self.send(message)?;
                },
                Held::Paste(target) => self.paste_from(target)?,
            }
        }
        Ok(())
    }

    fn accepts_input_for(&self, connection: u64) -> bool {
        connection == self.connection_id
            && self.connection_geometry.received_frame
            && !self.recovery_blocks_input()
            && self.sender.is_some()
    }
}
