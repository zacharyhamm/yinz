//! Who gets the window's pointer: the session, or an app that is drawn in a pane (#1397). The
//! window's shortcuts use the same rule for which app has the focus (#1401).
//!
//! An app has the pointer while it is over the part of the app that is drawn and the app's pane
//! has the focus. Everything else goes to the session as if there were no apps, except that
//! nothing over a drawn app, or in the window's margin beside it, reaches the text behind it. Each
//! button belongs to the side that got its press, and while one is held all of the pointer's input
//! goes to that side.
use super::*;
use crate::render::scene::{CellRect, PixelRect};
use winit::{
    event::TouchPhase,
    window::{Cursor as WindowCursor, CustomCursor},
};
use yinz_display::{Cursor, Input, Modifiers, Picture, Unit};
use yinz_types::{internal_ids::TerminalId, structured_render::PaneRect};

#[derive(Default)]
pub(super) struct AppPointer {
    /// The pointer is in the window, and has said where.
    inside: bool,
    /// The buttons that are down, with who got the press.
    presses: Vec<(MouseButton, Side)>,
    /// The app that has the pointer.
    over: Option<Over>,
    /// Where the session last saw the pointer.
    session_at: (f64, f64),
    /// The focused popups that a click over an app already went to.
    dismissed: Vec<PaneRect>,
    /// Counts the cursors of apps, so that the window sets each one once.
    cursors: u64,
    /// Which cursor the window shows. `None` for its own.
    shown: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    /// The app in [`AppPointer::over`].
    App,
    /// The session. The pane is the one whose content the press was on.
    Session(Option<pane_apps::Source>),
    /// Neither gets the rest of this press.
    Nobody,
}

struct Over {
    connection: u64,
    /// The last motion that the app got.
    at: (f64, f64),
    modifiers: Modifiers,
    /// What the app wants the pointer to look like.
    cursor: Option<(u64, Cursor)>,
}

/// Where an event goes.
pub(super) enum Route {
    /// An app got it, or nobody does.
    Taken,
    Session,
    /// To the session, with the pointer here.
    SessionAt((f64, f64)),
}

/// The app that is drawn below the pointer, or in the cell that the session has for it.
struct Hit {
    connection: u64,
    /// From the corner of the app's picture.
    at: (f64, f64),
    terminal: Option<TerminalId>,
    /// Its pane has the focus, and no popup has it.
    focused: bool,
    /// The pointer is in the margin beside the app. The app does not get it there, and for the
    /// session it would be on the text behind the app's edge.
    beside: bool,
}

impl App {
    /// Decide who gets this event, and give it to the app if that is who gets it.
    pub(super) fn route_to_app(&mut self, event: &WindowEvent, now: Instant) -> Result<Route> {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                self.app_pointer.inside = true;
                self.pointer = (position.x, position.y);
                return self.route_motion(now);
            },
            WindowEvent::CursorLeft { .. } => return self.route_leave(),
            WindowEvent::MouseInput { state, button, .. } => {
                self.settle_app_pointer()?;
                return match state {
                    ElementState::Pressed => self.route_press(*button, now),
                    ElementState::Released => self.route_release(*button),
                };
            },
            WindowEvent::MouseWheel { delta, phase, .. } => {
                self.settle_app_pointer()?;
                return Ok(self.route_wheel(*delta, *phase, now));
            },
            _ => {},
        }
        Ok(Route::Session)
    }

    fn route_motion(&mut self, now: Instant) -> Result<Route> {
        self.settle_app_pointer()?;
        let taken = match self.app_pointer.holder() {
            Some(Side::App | Side::Nobody) => true,
            // An app came over the text that this press was on.
            Some(Side::Session(pane)) => pane.is_some_and(|pane| self.app_drawn_in(pane)),
            None => self.app_pointer.over.is_some(),
        };
        if taken {
            self.record_activity(now, false);
            return Ok(Route::Taken);
        }
        self.app_pointer.session_at = self.pointer;
        Ok(Route::Session)
    }

    fn route_leave(&mut self) -> Result<Route> {
        self.app_pointer.inside = false;
        if self.x11 {
            // The motion and the release of a held button still come.
            if self.app_pointer.holder() == Some(Side::App) {
                return Ok(Route::Taken);
            }
        } else {
            // While a button is down the pointer stays in the window on Wayland, unless the
            // desktop takes it away. Then no release comes.
            self.app_pointer.presses.clear();
        }
        // The session already knows that the pointer is not over its panes.
        let app_had_it = self.app_pointer.over.is_some();
        self.settle_app_pointer()?;
        Ok(if app_had_it {
            Route::Taken
        } else {
            Route::Session
        })
    }

    fn route_press(&mut self, button: MouseButton, now: Instant) -> Result<Route> {
        // If this button is still down, its release never came. Nothing else ends what it started.
        self.app_pointer.release(button);
        let unreleased = self.forget_session_press(button);
        let hit = self.app_under_pointer();
        let holder = self.app_pointer.holder();
        let side = match (holder, &hit) {
            (Some(side @ (Side::App | Side::Nobody)), _) => side,
            (Some(Side::Session(_)), Some(_)) => Side::Nobody,
            (Some(Side::Session(_)) | None, None) => Side::Session(self.pane_under_pointer()),
            (None, Some(hit)) if hit.focused && !hit.beside => Side::App,
            (None, Some(_)) => Side::Nobody,
        };
        self.app_pointer.presses.push((button, side));
        if unreleased && !matches!(side, Side::Session(_)) {
            self.release_in_session(button)?;
        }
        match side {
            Side::Session(_) => {
                self.app_pointer.session_at = self.pointer;
                return Ok(Route::Session);
            },
            Side::App => self.send_app_button(button, true),
            Side::Nobody => {
                if holder.is_none()
                    && let Some(hit) = hit
                {
                    self.click_unfocused_app(&hit)?;
                }
            },
        }
        self.record_activity(now, false);
        Ok(Route::Taken)
    }

    fn route_release(&mut self, button: MouseButton) -> Result<Route> {
        match self.app_pointer.release(button) {
            Some(Side::App) => self.send_app_button(button, false),
            Some(Side::Nobody) => {},
            // The press came before the window did, or a session that is gone had it.
            None => return Ok(Route::Session),
            Some(Side::Session(pane)) => {
                return Ok(if pane.is_some_and(|pane| self.app_drawn_in(pane)) {
                    Route::SessionAt(self.app_pointer.session_at)
                } else {
                    Route::Session
                });
            },
        }
        self.settle_app_pointer()?;
        Ok(Route::Taken)
    }

    fn route_wheel(&mut self, delta: MouseScrollDelta, phase: TouchPhase, now: Instant) -> Route {
        let app = match self.app_pointer.holder() {
            Some(Side::App) => true,
            Some(Side::Nobody) => false,
            Some(Side::Session(_)) if self.app_under_pointer().is_some() => false,
            None if self.app_pointer.over.is_some() => true,
            None if self.app_under_pointer().is_some() => false,
            Some(Side::Session(_)) | None => return Route::Session,
        };
        self.record_activity(now, false);
        if app && let Some(over) = &self.app_pointer.over {
            // winit turns Wayland's direction around.
            let (x, y, unit) = match delta {
                MouseScrollDelta::LineDelta(x, y) => (-f64::from(x), -f64::from(y), Unit::Lines),
                MouseScrollDelta::PixelDelta(by) => (-by.x, -by.y, Unit::Pixels),
            };
            let connection = over.connection;
            let wheel = Input::Wheel {
                x,
                y,
                unit,
                ended: phase == TouchPhase::Ended,
                modifiers: self.app_modifiers(),
            };
            self.point_app(connection, wheel);
        }
        Route::Taken
    }

    /// Give the pointer to the side that has to have it now. The pointer can stand still while a
    /// frame moves the focus, closes a menu or hides an app.
    pub(super) fn settle_app_pointer(&mut self) -> Result<()> {
        if self.app_pointer.over.is_none() && !self.pane_apps.drawn() {
            return Ok(());
        }
        let target = self.app_with_pointer();
        let connection = target.map(|(connection, _)| connection);
        if let Some(over) = self
            .app_pointer
            .over
            .take_if(|over| Some(over.connection) != connection)
        {
            self.point_app(over.connection, Input::Leave);
            // The app that had the press cannot get its end any more.
            for (_, side) in &mut self.app_pointer.presses {
                if *side == Side::App {
                    *side = Side::Nobody;
                }
            }
        }
        // An app takes no input before it knows that its pane is visible.
        self.show_pane_apps();
        let Some((connection, at)) = target else {
            return Ok(());
        };
        let modifiers = self.app_modifiers();
        let comes = self.app_pointer.over.is_none();
        let over = self.app_pointer.over.get_or_insert(Over {
            connection,
            at,
            modifiers,
            cursor: None,
        });
        if comes || (over.at, over.modifiers) != (at, modifiers) {
            (over.at, over.modifiers) = (at, modifiers);
            let motion = Input::Motion {
                x: at.0,
                y: at.1,
                modifiers,
            };
            self.point_app(connection, motion);
        }
        if comes {
            self.tell_session_pointer_left()?;
        }
        Ok(())
    }

    /// The connection of the app that has to have the pointer now, and where on it that is.
    fn app_with_pointer(&self) -> Option<(u64, (f64, f64))> {
        match (self.app_pointer.holder(), &self.app_pointer.over) {
            (Some(Side::App), Some(over)) => self
                .apps_below_pointer()
                .find(|(_, app)| app.latest.connection == over.connection)
                .map(|(at, app)| (app.latest.connection, at)),
            (None, _) => self
                .app_under_pointer()
                .filter(|hit| hit.focused && !hit.beside)
                .map(|hit| (hit.connection, hit.at)),
            _ => None,
        }
    }

    /// What a new frame, or news from an app, changes for the pointer and for local selection.
    pub(super) fn follow_app_pointer(&mut self) {
        if let Err(error) = self.settle_app_pointer() {
            log::warn!("could not tell the session that the pointer left: {error:#}");
        }
        if self.focused_popups().next().is_none() {
            self.app_pointer.dismissed.clear();
        }
        self.hide_app_text();
    }

    /// Keep the text behind the apps out of local selections.
    pub(super) fn hide_app_text(&mut self) {
        let cell = self.cache.metrics();
        let cells = |from: i32, to: i32, size: u32| {
            (from.max(0) as u32 / size) as usize..(to.max(0) as u32 / size) as usize
        };
        let apps = self.fitting_apps();
        let hidden = apps
            .iter()
            .flat_map(|app| &app.space.regions)
            .map(|region| {
                (
                    cells(region.top, region.bottom, cell.height),
                    cells(region.left, region.right, cell.width),
                )
            })
            .collect();
        let panes: Vec<_> = apps
            .iter()
            .filter(|app| !app.space.regions.is_empty())
            .map(|app| app.pane)
            .collect();
        self.selection.hide(self.state.screen(), hidden);
        // A pane with its own text size has its own selection, all of which the app hides.
        self.drop_pane_selection(&panes);
    }

    /// Show the cursor of the app that has the pointer, or the window's own.
    pub(super) fn show_app_cursor(&mut self, event_loop: &ActiveEventLoop) {
        let Some(surfaces) = &self.surfaces else {
            return;
        };
        let window = &surfaces.window;
        let wanted = self.app_pointer.cursor();
        let number = wanted.map(|(number, _)| *number);
        if number == self.app_pointer.shown {
            return;
        }
        match wanted {
            Some((_, Cursor::Hidden)) => window.set_cursor_visible(false),
            wanted => {
                let cursor = match wanted {
                    Some((_, Cursor::Named(icon))) => WindowCursor::Icon(*icon),
                    Some((_, Cursor::Drawn { picture, hotspot })) => {
                        drawn_cursor(event_loop, picture, *hotspot).unwrap_or_else(|error| {
                            log::warn!("could not show an app's cursor: {error:#}");
                            WindowCursor::default()
                        })
                    },
                    Some((_, Cursor::Hidden)) | None => WindowCursor::default(),
                };
                window.set_cursor(cursor);
                window.set_cursor_visible(true);
            },
        }
        self.app_pointer.shown = number;
    }

    fn send_app_button(&mut self, button: MouseButton, pressed: bool) {
        if let Some(over) = &self.app_pointer.over
            && let Some(button) = button_code(button, self.x11)
        {
            let connection = over.connection;
            let input = Input::Button {
                button,
                pressed,
                modifiers: self.app_modifiers(),
            };
            self.point_app(connection, input);
        }
    }

    /// Give the app what the pointer did while earlier input waited. The focus can have left the
    /// app meanwhile. Then a click only brings it back, like any click on an app without it.
    pub(super) fn point_in_turn(
        &mut self,
        connection: u64,
        input: Input,
        pointer: (f64, f64),
    ) -> Result<()> {
        if !matches!(input, Input::Button { pressed: true, .. }) {
            self.give_pointer(connection, input);
            return Ok(());
        }
        let hit = self
            .apps_below_pointer()
            .find(|(_, app)| app.latest.connection == connection)
            .map(|(at, app)| Hit {
                connection,
                at,
                terminal: self.pane_source(app.pane).map(|(_, terminal)| terminal),
                focused: self.app_is_focused(&app),
                beside: false,
            });
        if hit.as_ref().is_some_and(|hit| hit.focused) {
            self.give_pointer(connection, input);
            return Ok(());
        }
        self.refuse_press(connection, &input);
        let Some(hit) = hit else {
            return Ok(());
        };
        let now = std::mem::replace(&mut self.pointer, pointer);
        let clicked = self.click_unfocused_app(&hit);
        self.pointer = now;
        clicked
    }

    /// The first click on an app gives its pane the focus. It does nothing else, in the app or in
    /// the text behind it. If a popup has the focus instead, the click is one beside that popup.
    fn click_unfocused_app(&mut self, hit: &Hit) -> Result<()> {
        if hit.focused {
            // A click in the margin beside it.
            return Ok(());
        }
        let popups: Vec<_> = self.focused_popups().copied().collect();
        if popups.is_empty() {
            let Some(pane_id) = hit.terminal else {
                return Ok(());
            };
            return self.action(Action::FocusTerminalPaneWithId {
                pane_id,
                should_float_if_hidden: false,
                should_be_in_place_if_hidden: false,
            });
        }
        // A menu closes at a click beside it. Notifications stay, and the session gives their
        // click to the pane. There a second one would select a word of the hidden text.
        if !self.mouse_mode || self.app_pointer.dismissed == popups {
            return Ok(());
        }
        self.app_pointer.dismissed = popups;
        let buttons = std::mem::replace(&mut self.buttons, (true, false, false));
        let modifiers = std::mem::take(&mut self.modifiers);
        let clicked = [MouseEventType::Press, MouseEventType::Release]
            .into_iter()
            .try_for_each(|kind| self.mouse(kind, (false, false, false, false)));
        self.buttons = buttons;
        self.modifiers = modifiers;
        clicked
    }

    /// End what a press in the session started in this window. Returns whether the session got
    /// that press and no release.
    fn forget_session_press(&mut self, button: MouseButton) -> bool {
        match button {
            MouseButton::Left => {
                self.cancel_selection_drag();
                let local = std::mem::take(&mut self.local_left_press);
                std::mem::take(&mut self.buttons.0) && !local
            },
            MouseButton::Right => std::mem::take(&mut self.buttons.1),
            MouseButton::Middle => std::mem::take(&mut self.buttons.2),
            _ => false,
        }
    }

    /// Give the session a release that never came, where it last saw the pointer.
    fn release_in_session(&mut self, button: MouseButton) -> Result<()> {
        if !self.mouse_mode {
            return Ok(());
        }
        let released = (
            button == MouseButton::Left,
            button == MouseButton::Right,
            button == MouseButton::Middle,
        );
        let buttons = std::mem::replace(&mut self.buttons, released);
        let pointer = std::mem::replace(&mut self.pointer, self.app_pointer.session_at);
        let sent = self.mouse(MouseEventType::Release, (false, false, false, false));
        self.buttons = buttons;
        self.pointer = pointer;
        sent?;
        if self.app_pointer.over.is_some() {
            self.tell_session_pointer_left()?;
        }
        Ok(())
    }

    fn app_modifiers(&self) -> Modifiers {
        Modifiers {
            shift: self.modifiers.shift_key(),
            ctrl: self.modifiers.control_key(),
            alt: self.modifiers.alt_key(),
            logo: self.modifiers.super_key(),
        }
    }

    /// The pointer from the corner of the window's grid, in pixels.
    fn pointer_in_grid(&self) -> (f64, f64) {
        let window = self.surfaces.as_ref().map_or((0, 0), Surfaces::size);
        let origin = self.content_origin(window);
        let (x, y) = self.whole_grid_pointer(origin);
        (x - f64::from(origin.0), y - f64::from(origin.1))
    }

    /// The apps that are on the screen.
    fn apps_on_screen(&self) -> Vec<pane_apps::FittingApp<'_>> {
        // Each of these draws something else in place of the panes.
        let shown = self.pane_ready()
            && self.startup_error.is_none()
            && self.picker.is_none()
            && self.saver_display == SaverDisplay::Hidden
            && !self.preview_visible;
        if shown {
            self.fitting_apps()
        } else {
            Vec::new()
        }
    }

    /// The same, each with the pointer from the corner of its picture.
    fn apps_below_pointer(
        &self,
    ) -> impl Iterator<Item = ((f64, f64), pane_apps::FittingApp<'_>)> + '_ {
        let (x, y) = self.pointer_in_grid();
        self.apps_on_screen().into_iter().map(move |app| {
            let (left, top) = app.space.origin;
            ((x - f64::from(left), y - f64::from(top)), app)
        })
    }

    /// Whether this app's pane has the focus, and no popup has it.
    fn app_is_focused(&self, app: &pane_apps::FittingApp<'_>) -> bool {
        // A menu leaves the flag on the pane below it, and comes after that pane.
        let panes = &self.state.geometry().panes;
        panes.iter().rposition(|pane| pane.focused()) == Some(app.pane)
    }

    /// Whether the pane that has the focus shows an app.
    pub(super) fn shows_focused_app(&self) -> bool {
        let apps = self.apps_on_screen();
        apps.iter()
            .any(|app| !app.space.regions.is_empty() && self.app_is_focused(app))
    }

    /// Whether the session does not have the pointer because of an app.
    pub(super) fn pointer_over_app(&self) -> bool {
        self.app_pointer.over.is_some() || self.app_under_pointer().is_some()
    }

    /// The app that is drawn where the pointer is. In the margin that is the one in the nearest
    /// cell, which is where the session has the pointer.
    fn app_under_pointer(&self) -> Option<Hit> {
        if !self.app_pointer.inside {
            return None;
        }
        let (x, y) = self.pointer_in_grid();
        let (cell, size) = (self.cache.metrics(), self.state.size());
        let last = |cells: usize, size: u32| (cells as f64 * f64::from(size) - 1.0).max(0.0);
        let nearest = (
            x.clamp(0.0, last(size.cols, cell.width)),
            y.clamp(0.0, last(size.rows, cell.height)),
        );
        let (at, app) = self
            .apps_below_pointer()
            .find(|(_, app)| app.space.regions.iter().any(|part| holds(part, nearest)))?;
        Some(Hit {
            connection: app.latest.connection,
            at,
            terminal: self.pane_source(app.pane).map(|(_, terminal)| terminal),
            focused: self.app_is_focused(&app),
            beside: self.pointer_past_grid(),
        })
    }

    /// The pane whose content is where the pointer is. A frame is no content.
    fn pane_under_pointer(&self) -> Option<pane_apps::Source> {
        let (row, col) = self.cell();
        let panes = &self.state.geometry().panes;
        let pane = panes
            .iter()
            .rposition(|pane| CellRect::outer_of(pane).contains(row, col))?;
        CellRect::content_of(&panes[pane])
            .contains(row, col)
            .then(|| self.pane_source(pane))?
            .map(|(source, _)| source)
    }

    /// Whether an app is drawn in this pane.
    fn app_drawn_in(&self, pane: pane_apps::Source) -> bool {
        self.fitting_apps().iter().any(|app| {
            let source = self.pane_source(app.pane);
            !app.space.regions.is_empty() && source.is_some_and(|(source, _)| source == pane)
        })
    }

    /// The popups that have the focus, like a menu.
    fn focused_popups(&self) -> impl Iterator<Item = &PaneRect> {
        let panes = self.state.geometry().panes.iter();
        panes.filter(|pane| pane.popup() && pane.focused())
    }

    fn tell_session_pointer_left(&mut self) -> Result<()> {
        self.last_mouse = None;
        if self
            .state
            .negotiated(yinz_types::render_negotiation::POINTER_LEAVE)
        {
            self.send_after_mouse(ClientToServerMsg::PointerLeft)?;
        }
        Ok(())
    }
}

impl AppPointer {
    /// Who gets the pointer's input while a button is down.
    fn holder(&self) -> Option<Side> {
        let sides = || self.presses.iter().map(|(_, side)| *side);
        sides()
            .find(|side| *side == Side::App)
            .or_else(|| sides().find(|side| matches!(side, Side::Session(_))))
            .or_else(|| sides().next())
    }

    fn release(&mut self, button: MouseButton) -> Option<Side> {
        let at = self.presses.iter().position(|(held, _)| *held == button)?;
        Some(self.presses.remove(at).1)
    }

    /// Take the cursors that apps sent. Only the app with the pointer has one.
    pub(super) fn receive(&mut self, cursors: Vec<(u64, Cursor)>) {
        for (connection, cursor) in cursors {
            self.cursors += 1;
            if let Some(over) = &mut self.over
                && over.connection == connection
            {
                over.cursor = Some((self.cursors, cursor));
            }
        }
    }

    /// The cursor that the app with the pointer wants, with its number.
    pub(super) fn cursor(&self) -> Option<&(u64, Cursor)> {
        self.over.as_ref()?.cursor.as_ref()
    }
}

fn holds(part: &PixelRect, (x, y): (f64, f64)) -> bool {
    (f64::from(part.left)..f64::from(part.right)).contains(&x)
        && (f64::from(part.top)..f64::from(part.bottom)).contains(&y)
}

/// The button as Linux numbers it. X11 has numbers of its own for the rest.
fn button_code(button: MouseButton, x11: bool) -> Option<u32> {
    Some(match button {
        MouseButton::Left => 0x110,
        MouseButton::Right => 0x111,
        MouseButton::Middle => 0x112,
        MouseButton::Back => 0x113,
        MouseButton::Forward => 0x114,
        MouseButton::Other(_) if x11 => return None,
        MouseButton::Other(code) => code.into(),
    })
}

fn drawn_cursor(
    event_loop: &ActiveEventLoop,
    picture: &Picture,
    hotspot: (usize, usize),
) -> Result<WindowCursor> {
    let side = |length: usize| u16::try_from(length).context("measure an app's cursor");
    let source = CustomCursor::from_rgba(
        straight_rgba(picture.pixels()),
        side(picture.width())?,
        side(picture.height())?,
        side(hotspot.0)?,
        side(hotspot.1)?,
    )
    .context("read an app's cursor")?;
    Ok(WindowCursor::Custom(
        event_loop.create_custom_cursor(source),
    ))
}

/// The bytes of pixels whose colours are multiplied by their alpha, without that.
pub(super) fn straight_rgba(pixels: &[u32]) -> Vec<u8> {
    pixels
        .iter()
        .flat_map(|pixel| {
            let [alpha, colors @ ..] = pixel.to_be_bytes();
            let straight = |color: u8| {
                let color = u32::from(color) * 255 + u32::from(alpha) / 2;
                color.checked_div(alpha.into()).unwrap_or(0).min(255) as u8
            };
            let [red, green, blue] = colors.map(straight);
            [red, green, blue, alpha]
        })
        .collect()
}
