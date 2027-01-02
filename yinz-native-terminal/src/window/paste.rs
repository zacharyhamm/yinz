//! Linux system pastes run on a worker and post [`PASTE_WAKE`] with the result.
//!
//! A paste keeps its place among the user's input. While a read is pending, keys, mouse
//! reports, typed text and further pastes wait in order. A paste followed by Enter
//! submits the pasted line, as a synchronous paste would.
//!
//! Input also waits here while the window does not know who gets a key, see `app_keys.rs`.
use super::*;
use std::collections::VecDeque;

/// A read that returns the text to paste, or `None` after reporting why there is none.
pub(crate) type PasteJob = Box<dyn FnOnce() -> Option<String> + Send>;

/// Leave room for key repeat until the paste reader's deadline.
pub(super) const MAX_HELD_INPUT: usize = 4096;

#[derive(Default)]
struct Slot {
    busy: bool,
    /// The connection that asked and the text read for it, or `None` when the read gave
    /// nothing to paste. Set when the read finishes.
    done: Option<(u64, Option<String>)>,
}

/// A key that waits, with what it composed already done.
#[cfg(target_os = "linux")]
pub(super) struct WaitingPress {
    pub(super) press: keyboard::Press,
    pub(super) repeat: bool,
    pub(super) physical: Option<PhysicalKey>,
    /// It can be a shortcut of the window. Composed text cannot.
    pub(super) shortcut: bool,
}

/// Input that has to wait, in arrival order.
pub(super) enum Held {
    Input(ClientToServerMsg),
    Window(ClientToServerMsg),
    Paste {
        target: ClipboardTarget,
        selection: u64,
        #[cfg(target_os = "linux")]
        copy: Option<Arc<resume::ClipboardText>>,
    },
    /// A key of a window that gives keys to apps.
    #[cfg(target_os = "linux")]
    Press(WaitingPress),
    /// What the pointer did over the app of this connection, and where it was in the window.
    #[cfg(target_os = "linux")]
    App {
        app: u64,
        input: yinz_display::Input,
        pointer: (f64, f64),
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
    /// What waited is sent now, and overtakes nothing.
    releasing: bool,
    /// Whether input was discarded because [`MAX_HELD_INPUT`] was reached in this wait.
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

    /// Whether later input would overtake input that waits.
    fn holds(&self) -> bool {
        !self.releasing && !self.held.is_empty()
    }

    /// Whether the next input can wait. If not, it is dropped.
    #[cfg(target_os = "linux")]
    pub(super) fn has_room(&self) -> bool {
        self.held.len() < MAX_HELD_INPUT
    }

    #[cfg(target_os = "linux")]
    pub(super) fn holds_app_input(&self) -> bool {
        let mut held = self.held.iter();
        self.holds() && held.any(|(_, held)| matches!(held, Held::App { .. }))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn holds_keys(&self) -> bool {
        let mut held = self.held.iter();
        held.any(|(_, held)| matches!(held, Held::Press(_)))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn holds_paste(&self) -> bool {
        self.held.iter().any(|(_, held)| held.can_paste())
    }

    /// Whether this is a repeat of a key that waits.
    #[cfg(target_os = "linux")]
    fn repeats_what_waits(&self, connection: u64, held: &Held) -> bool {
        let Held::Press(WaitingPress {
            press,
            repeat: true,
            ..
        }) = held
        else {
            return false;
        };
        self.held.iter().any(|(same, held)| {
            *same == connection && matches!(held, Held::Press(waiting) if waiting.press == *press)
        })
    }

    /// Keep `held` until it is its turn. Past the bound it is dropped, with one report per
    /// wait.
    fn hold(&mut self, connection: u64, held: Held) {
        if self.held.is_empty() {
            self.overflowed = false;
        }
        // The session gets one for each answer. All of them would go on after the release.
        #[cfg(target_os = "linux")]
        if self.pending.is_none() && self.repeats_what_waits(connection, &held) {
            return;
        }
        // One motion more says nothing new, and a long wait would fill up with them.
        #[cfg(target_os = "linux")]
        if self.pending.is_none()
            && let Some((same, last)) = self.held.back_mut()
            && *same == connection
            && last.is_replaced_by(&held)
        {
            *last = held;
            return;
        }
        if self.held.len() >= MAX_HELD_INPUT && !held.has_to_arrive() {
            if !self.overflowed {
                self.overflowed = true;
                let reason = if self.pending() {
                    "a clipboard paste was read"
                } else {
                    "the session handled earlier input"
                };
                report!("too much input arrived while {reason}; some was dropped");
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

    #[cfg(all(target_os = "linux", feature = "attachment-test-support"))]
    pub(crate) fn busy(&self) -> bool {
        self.slot.lock().is_ok_and(|slot| slot.busy)
    }
}

impl Held {
    /// The end of something that an app was told of. There are only as many as there were starts.
    fn has_to_arrive(&self) -> bool {
        #[cfg(target_os = "linux")]
        if let Self::App { input, .. } = self {
            use yinz_display::Input;
            return matches!(input, Input::Button { pressed: false, .. } | Input::Leave);
        }
        false
    }

    /// A paste by the pointer is known as one. One by a key is found out in its turn.
    #[cfg(target_os = "linux")]
    fn can_paste(&self) -> bool {
        match self {
            Self::Paste { .. } => true,
            Self::Press(waiting) => waiting.shortcut && app_keys::can_paste(&waiting.press),
            _ => false,
        }
    }

    #[cfg(target_os = "linux")]
    fn is_replaced_by(&self, later: &Self) -> bool {
        use yinz_display::Input::Motion;
        let moves = |held: &Self| {
            let Self::Input(ClientToServerMsg::PaneMouse(mouse)) = held else {
                return false;
            };
            mouse.event.event_type == MouseEventType::Motion
                && !mouse.event.left
                && !mouse.event.middle
                && !mouse.event.right
        };
        match (self, later) {
            (
                Self::App {
                    app,
                    input: Motion { .. },
                    ..
                },
                Self::App {
                    app: same,
                    input: Motion { .. },
                    ..
                },
            ) => app == same,
            (before, after) => moves(before) && moves(after),
        }
    }
}

impl App {
    /// A resize can invalidate the click's grid epoch, and leaving clears the last hover.
    pub(super) fn send_after_mouse(&mut self, message: ClientToServerMsg) -> Result<()> {
        let held = &mut self.paste_worker.held;
        // A second paste can leave a window report queued after its mouse report drains.
        let waiting = held.iter().rev().any(|(connection, entry)| match entry {
            Held::Window(_)
            | Held::Input(ClientToServerMsg::PaneMouse(_) | ClientToServerMsg::Mouse { .. })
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

    /// Whether new input has to wait behind other input.
    pub(super) fn input_waits(&self) -> bool {
        self.paste_worker.pending() || self.paste_worker.holds()
    }

    /// The same for a paste, which also depends on what has the focus then.
    pub(super) fn paste_waits(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.awaits_app_keys() {
            return true;
        }
        self.input_waits()
    }

    pub(super) fn hold_input(&mut self, held: Held) {
        self.paste_worker.hold(self.connection_id, held);
    }

    /// Send pane input, or hold it behind earlier input so it keeps its order.
    pub(super) fn send_input(&mut self, message: ClientToServerMsg) -> Result<()> {
        if self.input_waits() {
            self.hold_input(Held::Input(message));
            return Ok(());
        }
        self.send_in_turn(message)
    }

    fn send_in_turn(&mut self, message: ClientToServerMsg) -> Result<()> {
        #[cfg(target_os = "linux")]
        let effect = self.effect_of(&message);
        self.write_tab_input(message)?;
        #[cfg(target_os = "linux")]
        self.sent(effect)?;
        Ok(())
    }

    /// Send a paste in its turn.
    pub(super) fn send_paste(&mut self, chars: String, selection: u64) -> Result<()> {
        #[cfg(target_os = "linux")]
        if self.keeps_paste_from_session() {
            return Ok(());
        }
        if self.paste_worker.selection == selection {
            self.clear_selection();
        }
        self.pacer.schedule();
        self.send_in_turn(ClientToServerMsg::Paste(chars))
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
        self.release_held()?;
        #[cfg(target_os = "linux")]
        if !self.input_waits() {
            self.paste_worker.copies.clear();
        }
        Ok(())
    }

    /// Send what waited, in order, as far as it does not have to wait any longer.
    pub(super) fn release_held(&mut self) -> Result<()> {
        if self.paste_worker.pending() || !self.paste_worker.holds() {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        self.discard_lost_input();
        self.paste_worker.releasing = true;
        let released = self.release_in_order();
        self.paste_worker.releasing = false;
        released
    }

    fn release_in_order(&mut self) -> Result<()> {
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
        while !self.paste_worker.pending() {
            #[cfg(target_os = "linux")]
            let quotes = match self.turn_of_first()? {
                app_keys::Turn::Wait => break,
                app_keys::Turn::Go => false,
                app_keys::Turn::Quote => true,
            };
            let Some((connection, held)) = self.paste_worker.held.pop_front() else {
                break;
            };
            match held {
                Held::Window(message) => {
                    if connection == self.connection_id {
                        self.send(message)?;
                    }
                },
                _ if !self.accepts_input_for(connection) => continue,
                Held::Input(message) => {
                    self.pacer.schedule();
                    self.send_in_turn(message)?;
                },
                #[cfg(target_os = "linux")]
                Held::Press(_) if quotes => self.quote_prefix(),
                #[cfg(target_os = "linux")]
                Held::Press(WaitingPress {
                    press,
                    repeat,
                    physical,
                    shortcut,
                }) => {
                    if shortcut {
                        self.press_in_turn(&press, repeat, physical, None)?;
                    } else {
                        self.send_press(&press)?;
                    }
                },
                #[cfg(target_os = "linux")]
                Held::App {
                    app,
                    input,
                    pointer,
                } => self.point_in_turn(app, input, pointer)?,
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
        Ok(())
    }

    /// Whether the first input that waits can go. Only keys, pastes and clicks on apps depend on
    /// what the session says.
    #[cfg(target_os = "linux")]
    fn turn_of_first(&mut self) -> Result<app_keys::Turn> {
        use yinz_display::Input;
        let press = match self.paste_worker.held.front() {
            Some((_, Held::Press(waiting))) => waiting.press.clone(),
            Some((
                _,
                Held::App {
                    input: Input::Button { pressed: true, .. },
                    ..
                },
            )) if self.awaits_app_keys() => return Ok(app_keys::Turn::Wait),
            Some((_, Held::Paste { .. })) if self.awaits_app_keys() => {
                return Ok(app_keys::Turn::Wait)
            },
            _ => return Ok(app_keys::Turn::Go),
        };
        self.turn_of(&press)
    }

    /// Take the first key that waits although it concerns only the window and need not wait.
    #[cfg(target_os = "linux")]
    pub(super) fn take_window_key(&mut self, now: Instant) -> Option<(WindowKey, WaitingPress)> {
        let mut held = self.paste_worker.held.iter().enumerate();
        let mut pastes = false;
        let (index, key) = held.find_map(|(index, (connection, held))| {
            let after_paste = pastes;
            pastes |= held.can_paste();
            let Held::Press(waiting) = held else {
                return None;
            };
            if !waiting.shortcut || *connection != self.connection_id {
                return None;
            }
            let key = self.window_key(&waiting.press)?;
            self.goes_first(&key, after_paste, now)
                .then_some((index, key))
        })?;
        let Some((_, Held::Press(waiting))) = self.paste_worker.held.remove(index) else {
            return None;
        };
        if index == 0 {
            self.forget_answer();
        }
        Some((key, waiting))
    }

    /// What was typed for a session that is gone, or that the window has left, is for nobody.
    #[cfg(target_os = "linux")]
    fn discard_lost_input(&mut self) {
        let current = self.connection_id;
        let accepts = self.accepts_input_for(current);
        let lost = |(connection, held): &(u64, Held)| {
            *connection != current || !(accepts || matches!(held, Held::Window(_)))
        };
        if !self.paste_worker.held.iter().any(lost) {
            return;
        }
        let (lost, kept): (Vec<_>, _) = std::mem::take(&mut self.paste_worker.held)
            .into_iter()
            .partition(lost);
        self.paste_worker.held = kept.into();
        self.forget_answer();
        for (_, held) in lost {
            if let Held::App { app, input, .. } = held {
                self.discard_pointer(app, input);
            }
        }
    }

    fn accepts_input_for(&self, connection: u64) -> bool {
        connection == self.connection_id && self.pane_ready() && self.sender.is_some()
    }
}
