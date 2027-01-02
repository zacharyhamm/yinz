//! Keys for the apps of this window that run outside any pane (#1666). The window gives them to the
//! app itself, and the session gets only those that Yinz takes.
//!
//! The server says which ones these are, for the mode and the focus that it has at that time. So
//! after input that can change either, all later input waits here until the session is done with
//! it. Then each key finds out in its turn whether it is a shortcut of the window, and whether the
//! session or the app gets it. What is for the session in any case, like a click on another pane,
//! only waits for the input before it. The window's shortcuts that do not concern the session do
//! not wait for a silent one.
//!
//! `Ctrl+g` in Locked mode is special, as the session waits only 250 ms for the `g` after it. The
//! window tells it at once what follows, and waits for the outcome.
use super::{
    paste::{Held, WaitingPress},
    *,
};
use yinz_display::Input;
use yinz_types::{
    app_pane::AppPaneId,
    keys::{BareKey, KeyModifier, KeyWithModifier},
    render_negotiation::APP_KEYS,
    structured_render::{AppKeysRequest, KeyUse},
};

/// How long the window waits for the next answer with shortcuts that concern only itself. The
/// session gives its plugins up to a second.
const ANSWER_LIMIT: Duration = Duration::from_millis(1500);

/// What the window waits for before it gives out keys.
#[derive(Default)]
pub(super) struct AppKeysHold {
    /// How many requests there were, on any connection. Each has a number of its own, as a session
    /// in the background keeps its connection.
    numbers: u64,
    /// The connection that the rest is about.
    connection: u64,
    /// The last request.
    asked: u64,
    /// The last answer that the window has seen.
    answered: u64,
    /// When that came, or the first request after it.
    since: Option<Instant>,
    /// What the session has not answered yet includes a key, which can lock the client.
    after_key: bool,
    /// The pointer did something after that request. Another one follows its answer.
    stale: bool,
    /// The last input was a `Ctrl+g` that can wait for its `g`.
    pair: bool,
    /// What the session was asked about the first key that waits.
    answer: Option<Answer>,
    /// The presses that an app did not get, with its connection. It must not get their releases.
    refused: Vec<(u64, u32)>,
}

struct Answer {
    number: u64,
    /// The key is the `g` after `Ctrl+g`.
    quotes: bool,
}

/// What the first key that waits can do.
pub(super) enum Turn {
    Wait,
    Go,
    /// It stands for a `Ctrl+g` in the app.
    Quote,
}

/// What input for the session changes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    Nothing,
    /// The mode or the focus. The pointer can do that many times in a row.
    Pointer,
    /// The mode or the focus.
    Keys,
}

impl App {
    /// Whether this window has to give keys to an app of the session that it shows. With an older
    /// server or an older app, all keys go to the session. So they do while the session has no pane
    /// that could get the focus.
    pub(super) fn gives_app_keys(&self) -> bool {
        let mut apps = self.detached_apps.running.iter();
        self.state.negotiated(APP_KEYS)
            && self.follows_detached_apps()
            && apps.any(|(id, app)| app.takes_keys && !self.lacks_pane(*id))
    }

    /// The same for input that arrives now. The window can be back in a session with apps that it
    /// has not looked at again.
    pub(super) fn attends_to_apps(&mut self) -> bool {
        if !self.detached_apps.running.is_empty() && !self.follows_detached_apps() {
            self.follow_detached_apps();
        }
        self.gives_app_keys()
    }

    /// Whether the window does not know yet who gets the next key.
    pub(super) fn awaits_app_keys(&self) -> bool {
        let report = self.state.app_keys();
        let hold = &self.app_keys;
        let handled = report.map_or(0, |report| report.handled);
        if hold.connection == self.connection_id && (hold.stale || handled < hold.asked) {
            return true;
        }
        self.gives_app_keys()
            && (!self.detached_apps.has_asked(self.connection_id)
                || report.is_some_and(|report| report.unsettled))
    }

    /// The app that has the focus and takes keys.
    fn app_with_keys(&self) -> Option<AppPaneId> {
        let report = self.state.app_keys()?;
        // Without them, the session gets all keys.
        report.keys.as_ref()?;
        report.focus.filter(|app| {
            let running = self.detached_apps.running.get(app);
            self.gives_app_keys() && running.is_some_and(|app| app.takes_keys)
        })
    }

    fn app_keys_mut(&mut self) -> &mut AppKeysHold {
        let hold = &mut self.app_keys;
        if hold.connection != self.connection_id {
            *hold = AppKeysHold {
                numbers: hold.numbers,
                connection: self.connection_id,
                refused: std::mem::take(&mut hold.refused),
                ..AppKeysHold::default()
            };
        }
        hold
    }

    /// Ask the session to do something after all that it was sent. Keys wait until it did. Returns
    /// the number of the request, or `None` if the connection is lost.
    fn ask(&mut self, request: AppKeysRequest) -> Result<Option<u64>> {
        let number = self.app_keys_mut().numbers + 1;
        let message = ClientToServerMsg::AppKeys { number, request };
        if !self
            .write_message(message, false)
            .context("ask the session about the keys of apps")?
        {
            return Ok(None);
        }
        let handled = self.state.app_keys().map_or(0, |report| report.handled);
        let hold = self.app_keys_mut();
        if handled >= hold.asked {
            hold.since = Some(Instant::now());
        }
        hold.numbers = number;
        hold.asked = number;
        hold.stale = false;
        Ok(Some(number))
    }

    /// Keys wait until the session has done what it was asked for the panes of apps.
    pub(super) fn wait_for_app_panes(&mut self) -> Result<()> {
        if self.gives_app_keys() {
            self.ask(AppKeysRequest::Settle)?;
        }
        Ok(())
    }

    /// Give out what waited, as far as the session has answered.
    pub(super) fn follow_app_keys(&mut self) -> Result<()> {
        let handled = self.state.app_keys().map_or(0, |report| report.handled);
        let hold = self.app_keys_mut();
        if handled > hold.answered {
            hold.answered = handled;
            hold.since = Some(Instant::now());
        }
        if handled >= hold.asked {
            hold.after_key = false;
        }
        if hold.stale && handled >= hold.asked {
            self.ask(AppKeysRequest::Settle)?;
        }
        self.release_held()?;
        self.run_overdue_shortcuts(Instant::now())
    }

    /// Whether the session is silent although the window waits for it.
    fn answer_is_overdue(&self, now: Instant) -> bool {
        let hold = &self.app_keys;
        let silent = |since| now.saturating_duration_since(since) >= ANSWER_LIMIT;
        hold.connection == self.connection_id
            && hold.since.is_some_and(silent)
            && self.awaits_app_keys()
    }

    /// When an answer is overdue for a key that waits.
    pub(super) fn app_keys_wake(&self) -> Option<Instant> {
        let waits = self.paste_worker.holds_keys() && self.awaits_app_keys();
        Some(self.app_keys.since.filter(|_| waits)? + ANSWER_LIMIT)
    }

    /// Do what the user asked only the window for, if the session is silent.
    pub(super) fn run_overdue_shortcuts(&mut self, now: Instant) -> Result<()> {
        while self.answer_is_overdue(now)
            && let Some((key, waiting)) = self.take_window_key(now)
        {
            self.run_window_key(key, &waiting.press, waiting.repeat, waiting.physical)?;
        }
        Ok(())
    }

    /// Whether a shortcut that concerns only the window goes before the input that waits. It has to
    /// wait if that can put the focus in an app in Locked mode, which then gets the key. The pointer
    /// moves the focus, but locks nothing. `after_paste` says whether a paste waits before it.
    pub(super) fn goes_first(&self, key: &WindowKey, after_paste: bool, now: Instant) -> bool {
        if !self.awaits_app_keys() && !self.input_waits() {
            return false;
        }
        // The paste takes what the clipboard has in its turn.
        if after_paste && matches!(key, WindowKey::Copy(_)) {
            return false;
        }
        // A switch to another session would drop it.
        let loses_paste = after_paste && matches!(key, WindowKey::Bookmark);
        let can_be_locked =
            self.state.locked() || self.app_keys.after_key || self.paste_worker.holds_keys();
        !(loses_paste || can_be_locked) || self.answer_is_overdue(now)
    }

    /// Whether the window keeps a paste to itself. Its own app has the focus, and the session's host
    /// must not get the text. The app pastes with a key of its own.
    pub(super) fn keeps_paste_from_session(&self) -> bool {
        let keys = self
            .state
            .app_keys()
            .and_then(|report| report.keys.as_ref());
        self.app_with_keys().is_some() && !keys.is_some_and(|keys| keys.text)
    }

    /// The user pressed a key that is no modifier. What it composes is known at once. Everything
    /// else about it is found out in its turn.
    pub(super) fn type_press(
        &mut self,
        press: &keyboard::Press,
        repeat: bool,
        now: Instant,
        physical: Option<PhysicalKey>,
    ) -> Result<()> {
        // These work during a composition too.
        let first = !self.app_gets_shortcuts()
            && (pastes_regular(press) || bookmarks::chord(press).is_some());
        if !first && self.compose_key(press, now)? {
            return Ok(());
        }
        if let Some(key) = self.window_key(press)
            && self.goes_first(&key, self.paste_worker.holds_paste(), now)
        {
            return self.run_window_key(key, press, repeat, physical);
        }
        self.type_in_turn(WaitingPress {
            press: press.clone(),
            repeat,
            physical,
            shortcut: true,
        })
    }

    pub(super) fn type_in_turn(&mut self, press: WaitingPress) -> Result<()> {
        if keyboard::typed(&press.press).is_none() {
            return Ok(());
        }
        // The next answer would come too early for this key.
        if self.app_keys_mut().stale {
            self.ask(AppKeysRequest::Settle)?;
        }
        self.hold_input(Held::Press(press));
        self.release_held()
    }

    /// Find out whether the first key that waits can go. If a `Ctrl+g` waits for its `g`, this
    /// tells the session what the key is.
    pub(super) fn turn_of(&mut self, press: &keyboard::Press) -> Result<Turn> {
        let waits = self.awaits_app_keys();
        let report = self.state.app_keys();
        let quoted = report.map_or(0, |report| report.quoted);
        let waiting_pair = report
            .and_then(|report| report.keys.as_ref())
            .is_some_and(|keys| keys.pair);
        let for_app = self.app_with_keys().is_some();
        let hold = self.app_keys_mut();
        if let Some(answer) = &hold.answer {
            if waits {
                return Ok(Turn::Wait);
            }
            let quotes = answer.quotes && quoted == answer.number;
            hold.answer = None;
            return Ok(if quotes { Turn::Quote } else { Turn::Go });
        }
        let ready = if waits { Turn::Wait } else { Turn::Go };
        // Until the session has answered, only the window knows that there may be a pair.
        if !(if waits { hold.pair } else { waiting_pair }) {
            return Ok(ready);
        }
        let quotes = matches!(
            keyboard::typed(press),
            Some(keyboard::Typed::Key(key))
                if key.bare_key == BareKey::Char('g') && key.has_no_modifiers()
        );
        if !for_app {
            // The session gets this one in any case, and would get it too late.
            return Ok(if quotes { Turn::Go } else { ready });
        }
        let request = if quotes {
            AppKeysRequest::Quote
        } else {
            AppKeysRequest::Interrupt
        };
        if let Some(number) = self.ask(request)? {
            let hold = self.app_keys_mut();
            hold.pair = false;
            hold.answer = Some(Answer { number, quotes });
        }
        Ok(Turn::Wait)
    }

    /// Give what this key types to the app that has the focus, or send it to the session.
    pub(super) fn send_typed(
        &mut self,
        press: &keyboard::Press,
        message: ClientToServerMsg,
    ) -> Result<()> {
        let report = self.state.app_keys();
        let keys = report.and_then(|report| report.keys.as_ref());
        let used = match (&message, report) {
            (ClientToServerMsg::Key { key, .. }, Some(report)) => report.use_of(key),
            _ if keys.is_some_and(|keys| keys.text) => KeyUse::Steady,
            _ => KeyUse::Pane,
        };
        let menu = report.is_some_and(|report| report.menu.is_some());
        if used == KeyUse::Pane
            && let Some(app) = self.app_with_keys()
        {
            if menu {
                self.ask(AppKeysRequest::Interrupt)?;
            }
            self.type_into_app(app, app_keys(press));
            return Ok(());
        }
        let effect = match used {
            KeyUse::Moving => Effect::Keys,
            KeyUse::Pane | KeyUse::Steady => self.effect_of(&message),
        };
        let pair = self.state.locked()
            && effect == Effect::Keys
            && matches!(&message, ClientToServerMsg::Key { key, .. } if *key == prefix());
        self.write_tab_input(message)?;
        self.sent(effect)?;
        self.app_keys_mut().pair = pair;
        Ok(())
    }

    /// The `g` after `Ctrl+g` was in time.
    pub(super) fn quote_prefix(&mut self) {
        if let Some(app) = self.app_with_keys() {
            self.type_into_app(app, vec![prefix()]);
        }
    }

    fn type_into_app(&mut self, app: AppPaneId, keys: Vec<KeyWithModifier>) {
        // The app takes keys only once it knows that its pane has the focus.
        self.show_pane_apps();
        for key in keys {
            self.pane_apps.type_key(app, &key);
        }
    }

    /// What this input changes in a session that has the keys of this window's apps.
    pub(super) fn effect_of(&self, message: &ClientToServerMsg) -> Effect {
        if !self.gives_app_keys() {
            return Effect::Nothing;
        }
        let report = self.state.app_keys();
        let event = match message {
            ClientToServerMsg::PaneMouse(mouse) => mouse.event,
            ClientToServerMsg::Mouse { event, .. }
            | ClientToServerMsg::Action {
                action: Action::MouseEvent { event },
                ..
            } => *event,
            ClientToServerMsg::Action { .. } => return Effect::Keys,
            ClientToServerMsg::Key { .. }
            | ClientToServerMsg::Text(_)
            | ClientToServerMsg::Paste(_) => {
                // A plugin can do anything with it. The others end with any input.
                let hold = &self.app_keys;
                let pair = hold.pair && hold.connection == self.connection_id;
                let changes = pair
                    || report.is_some_and(|report| {
                        report.plugin
                            || report.menu.is_some()
                            || report.keys.as_ref().is_some_and(|keys| keys.pair)
                    });
                return if changes {
                    Effect::Keys
                } else {
                    Effect::Nothing
                };
            },
            _ => return Effect::Nothing,
        };
        let focuses = event.event_type != MouseEventType::Motion
            || (report.is_some_and(|report| report.hover) && self.is_over_another_pane(&event));
        if focuses {
            Effect::Pointer
        } else {
            Effect::Nothing
        }
    }

    fn is_over_another_pane(&self, event: &MouseEvent) -> bool {
        let row = usize::try_from(event.position.line()).unwrap_or(0);
        let column = event.position.column();
        let mut panes = self.state.geometry().panes.iter().rev();
        panes
            .find(|pane| crate::render::scene::CellRect::outer_of(pane).contains(row, column))
            .is_some_and(|pane| !pane.focused())
    }

    /// The session was sent input with this effect.
    pub(super) fn sent(&mut self, effect: Effect) -> Result<()> {
        if effect == Effect::Nothing {
            return Ok(());
        }
        let handled = self.state.app_keys().map_or(0, |report| report.handled);
        let hold = self.app_keys_mut();
        hold.pair = false;
        hold.after_key |= effect == Effect::Keys;
        if effect == Effect::Pointer && handled < hold.asked {
            hold.stale = true;
            return Ok(());
        }
        self.ask(AppKeysRequest::Settle)?;
        Ok(())
    }

    /// Tell an app what the pointer did, after the input that waits. A click waits as well until
    /// the window knows where the focus is.
    pub(super) fn point_app(&mut self, connection: u64, input: Input) {
        let pressed = matches!(input, Input::Button { pressed: true, .. });
        let in_order = self.gives_app_keys() || self.paste_worker.holds_app_input();
        if in_order && (self.input_waits() || (pressed && self.awaits_app_keys())) {
            let refused = pressed_button(&input).filter(|_| !self.paste_worker.has_room());
            if let Some(button) = refused {
                self.app_keys.refused.push((connection, button));
            }
            self.hold_input(Held::App {
                app: connection,
                input,
                pointer: self.pointer,
            });
            return;
        }
        self.give_pointer(connection, input);
    }

    /// Tell an app what the pointer did, in its turn.
    pub(super) fn give_pointer(&mut self, connection: u64, input: Input) {
        let refused = &mut self.app_keys.refused;
        match input {
            Input::Button {
                button,
                pressed: false,
                ..
            } => {
                let press = refused
                    .iter()
                    .position(|press| *press == (connection, button));
                if let Some(press) = press {
                    refused.remove(press);
                    return;
                }
            },
            // No release follows.
            Input::Leave => refused.retain(|(app, _)| *app != connection),
            _ => {},
        }
        self.pane_apps.point(connection, input);
    }

    /// The app does not get this press.
    pub(super) fn refuse_press(&mut self, connection: u64, input: &Input) {
        if let Some(button) = pressed_button(input) {
            self.app_keys.refused.push((connection, button));
        }
    }

    /// The user did this for a session that is gone. The app still has to hear what ended.
    pub(super) fn discard_pointer(&mut self, connection: u64, input: Input) {
        match input {
            Input::Button { pressed: true, .. } => self.refuse_press(connection, &input),
            Input::Button { .. } | Input::Leave => self.give_pointer(connection, input),
            Input::Motion { .. } | Input::Wheel { .. } => {},
        }
    }

    /// The keys that waited are gone.
    pub(super) fn forget_answer(&mut self) {
        self.app_keys_mut().answer = None;
    }
}

fn pressed_button(input: &Input) -> Option<u32> {
    match input {
        Input::Button {
            button,
            pressed: true,
            ..
        } => Some(*button),
        _ => None,
    }
}

fn prefix() -> KeyWithModifier {
    KeyWithModifier::new_with_modifiers(BareKey::Char('g'), [KeyModifier::Ctrl].into())
}

/// Shift+Insert, which comes before any composition.
fn pastes_regular(press: &keyboard::Press) -> bool {
    press.logical == Key::Named(NamedKey::Insert) && press.modifiers.shift_key()
}

/// Whether this key is a paste, unless an app gets it in its turn.
pub(super) fn can_paste(press: &keyboard::Press) -> bool {
    pastes_regular(press) || window_shortcut(press).is_some_and(|key| key == "v")
}

/// The keys of an app for this press. Text becomes one key for each character, as in a terminal.
fn app_keys(press: &keyboard::Press) -> Vec<KeyWithModifier> {
    match keyboard::typed(press) {
        Some(keyboard::Typed::Key(key)) => vec![key],
        Some(keyboard::Typed::Text(text)) => text
            .chars()
            .map(|character| {
                KeyWithModifier::new(match character {
                    '\r' | '\n' => BareKey::Enter,
                    '\t' => BareKey::Tab,
                    character => BareKey::Char(character),
                })
            })
            .collect(),
        None => Vec::new(),
    }
}
