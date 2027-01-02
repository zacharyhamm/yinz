//! The pointer over the app. It belongs to the window that has the app, and is somewhere else as
//! soon as another window gets the app or the pane is hidden.
use super::{Contents, Display, FRAME};
use crate::{
    input::{Cursor, Input, Modifiers, Unit},
    picture::{self, Picture},
    wire::MAX_CURSOR_SIDE,
};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState},
    input::pointer::{
        AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, CursorImageSurfaceData, MotionEvent,
        PointerHandle,
    },
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::compositor::{with_states, RegionAttributes, SurfaceAttributes},
};
use std::sync::Arc;

/// How far an app scrolls for one step of a wheel, in pixels. Other desktops use the same.
const LINE_PIXELS: f64 = 15.0;
/// What one step of a wheel is in Wayland.
const LINE_PARTS: f64 = 120.0;

pub(super) struct Pointer {
    handle: PointerHandle<Display>,
    /// The window that this pointer is in. None until it comes to the app.
    window: Option<u64>,
    /// Where it is in the app's picture.
    place: Option<Point<f64, Logical>>,
    /// Where the surface below it is in the window, as the app was told.
    origin: Option<Point<f64, Logical>>,
    /// The buttons that the app saw go down.
    pressed: Vec<u32>,
    /// The modifiers that are held, as the window said last.
    pub(super) modifiers: Modifiers,
    /// What the app wants it to look like.
    cursor: CursorImageStatus,
    /// The window may not have this cursor.
    cursor_changed: bool,
    /// The cursor that the window has. None before it has any for this visit of the pointer.
    sent: Option<Cursor>,
    /// A timer runs that sends the cursor.
    cursor_waits: bool,
}

/// A surface of the app's window.
pub(super) struct Placed {
    pub(super) surface: WlSurface,
    /// In the window's own surface.
    pub(super) place: Point<i32, Logical>,
    pub(super) contents: Arc<Picture>,
    /// The part that takes the pointer. None for all of it.
    input: Option<RegionAttributes>,
}

impl Placed {
    pub(super) fn new(
        surface: &WlSurface,
        place: Point<i32, Logical>,
        contents: Arc<Picture>,
        attributes: &SurfaceAttributes,
    ) -> Self {
        Self {
            surface: surface.clone(),
            place,
            contents,
            input: attributes.input_region.clone(),
        }
    }

    fn takes(&self, location: Point<f64, Logical>) -> bool {
        let inside = location - self.place.to_f64();
        Rectangle::from_size(self.contents.size().to_f64()).contains(inside)
            && self
                .input
                .as_ref()
                .is_none_or(|region| region.contains(inside.to_i32_floor::<i32>()))
    }
}

impl Pointer {
    pub(super) fn new(handle: PointerHandle<Display>) -> Self {
        Self {
            handle,
            window: None,
            place: None,
            origin: None,
            pressed: Vec::new(),
            modifiers: Modifiers::default(),
            cursor: CursorImageStatus::default_named(),
            cursor_changed: true,
            sent: None,
            cursor_waits: false,
        }
    }

    /// The app wants another cursor. This can come in the middle of a pointer event.
    pub(super) fn set_cursor(&mut self, cursor: CursorImageStatus) {
        self.cursor = cursor;
        self.cursor_changed = true;
    }

    fn is_drawn_by(&self, surface: &WlSurface) -> bool {
        matches!(&self.cursor, CursorImageStatus::Surface(cursor) if cursor == surface)
    }

    /// A surface has other contents, or is gone. It can be the cursor.
    pub(super) fn surface_changed(&mut self, surface: &WlSurface) {
        if !self.is_drawn_by(surface) {
            return;
        }
        self.cursor_changed = true;
        if !surface.alive() {
            return;
        }
        with_states(surface, |states| {
            let mut cached = states.cached_state.get::<SurfaceAttributes>();
            let moved = cached.current().buffer_delta.take();
            if let Some(moved) = moved
                && let Some(attributes) = states.data_map.get::<CursorImageSurfaceData>()
            {
                let mut attributes = attributes.lock().unwrap_or_else(|error| error.into_inner());
                attributes.hotspot -= moved;
            }
        });
    }

    /// The cursor as a window can show it.
    fn cursor(&self) -> Cursor {
        let surface = match &self.cursor {
            CursorImageStatus::Hidden => return Cursor::Hidden,
            CursorImageStatus::Named(icon) => return Cursor::Named(*icon),
            CursorImageStatus::Surface(surface) => surface,
        };
        if !surface.alive() {
            return Cursor::Hidden;
        }
        let (contents, hotspot) = with_states(surface, |states| {
            let hotspot = states
                .data_map
                .get::<CursorImageSurfaceData>()
                .map(|attributes| {
                    let attributes = attributes.lock().unwrap_or_else(|error| error.into_inner());
                    attributes.hotspot
                });
            (Contents::get(states), hotspot.unwrap_or_default())
        });
        let Some(contents) = contents else {
            return Cursor::Hidden;
        };
        let (width, height) = (contents.width(), contents.height());
        if width == 0 || height == 0 {
            return Cursor::Hidden;
        }
        if width > MAX_CURSOR_SIDE || height > MAX_CURSOR_SIDE {
            return Cursor::Named(CursorIcon::Default);
        }
        let inside =
            |place: i32, side: usize| usize::try_from(place).map_or(0, |at| at.min(side - 1));
        Cursor::Drawn {
            picture: contents.as_ref().clone(),
            hotspot: (inside(hotspot.x, width), inside(hotspot.y, height)),
        }
    }
}

impl Display {
    /// The window that has the app and shows it.
    fn window_with_app(&self) -> Option<u64> {
        let window = self.windows.last()?;
        window.view.is_some().then_some(window.number)
    }

    /// A window's pointer did something over the app.
    pub(super) fn point(&mut self, window: u64, input: Input) {
        // Otherwise the window does not know yet that another one got the app.
        if self.window_with_app() == Some(window) {
            self.pointer.window = Some(window);
            self.delivery.push_pointer(input);
            self.deliver();
        }
    }

    /// See that the pointer is not in a window that no longer has the app.
    pub(super) fn check_pointer(&mut self) {
        if self.pointer.window.is_some() && self.pointer.window != self.window_with_app() {
            self.pointer.window = None;
            self.delivery.forget_pointer();
            self.leave();
        }
    }

    pub(super) fn perform(&mut self, input: Input) {
        match input {
            Input::Motion { x, y, modifiers } => {
                self.hold(modifiers);
                self.pointer.place = Some((x, y).into());
                self.move_pointer();
            },
            Input::Button {
                button,
                pressed,
                modifiers,
            } => {
                self.hold(modifiers);
                if self.pointer.pressed.contains(&button) {
                    self.press(button, false);
                }
                if pressed {
                    self.press(button, true);
                }
                // It can have been dragged to another surface.
                self.follow_surfaces();
            },
            Input::Wheel {
                x,
                y,
                unit,
                ended,
                modifiers,
            } => {
                self.hold(modifiers);
                self.turn_wheel((x, y), unit, ended);
            },
            Input::Leave => self.leave(),
        }
    }

    /// Wayland counts milliseconds from any start, in 32 bits that may wrap.
    pub(super) fn now(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    /// Tell the app which modifiers are held, if it does not know.
    fn hold(&mut self, modifiers: Modifiers) {
        if self.pointer.modifiers != modifiers && self.client().is_some() {
            self.pointer.modifiers = modifiers;
            self.tell_modifiers(modifiers, false);
        }
    }

    /// Tell the app where the pointer is, unless it knows.
    fn move_pointer(&mut self) {
        let Some(place) = self.pointer.place else {
            return;
        };
        let surfaces = self.surfaces();
        let layers = surfaces
            .iter()
            .map(|placed| (placed.place, placed.contents.size()));
        let window = picture::bounds(layers, self.geometry()).unwrap_or_default();
        // The picture starts at the corner of the window.
        let location = place + window.loc.to_f64();
        let below = surfaces
            .iter()
            .rev()
            .filter(|_| window.to_f64().contains(location))
            .find(|placed| placed.takes(location))
            .map(|placed| (placed.surface.clone(), placed.place.to_f64()));
        let pointer = self.pointer.handle.clone();
        let origin = below.as_ref().map(|(_, origin)| *origin);
        if pointer.current_location() == location
            && pointer.current_focus().as_ref() == below.as_ref().map(|(surface, _)| surface)
            && self.pointer.origin == origin
        {
            return;
        }
        self.pointer.origin = origin;
        let event = MotionEvent {
            location,
            serial: SERIAL_COUNTER.next_serial(),
            time: self.now(),
        };
        // While a button is held, this stays with the surface that it went down on.
        pointer.motion(self, below, &event);
        pointer.frame(self);
    }

    /// The app's surfaces may have changed below a pointer that rests.
    pub(super) fn follow_surfaces(&mut self) {
        if !self.pointer.handle.is_grabbed() {
            self.move_pointer();
        }
    }

    fn press(&mut self, button: u32, pressed: bool) {
        self.pointer.pressed.retain(|held| *held != button);
        let state = if pressed {
            self.pointer.pressed.push(button);
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        let event = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: self.now(),
            button,
            state,
        };
        let pointer = self.pointer.handle.clone();
        pointer.button(self, &event);
        pointer.frame(self);
    }

    fn turn_wheel(&mut self, (x, y): (f64, f64), unit: Unit, ended: bool) {
        let mut frame = AxisFrame::new(self.now());
        frame = match unit {
            Unit::Lines => {
                let parts = |lines: f64| (lines * LINE_PARTS).round() as i32;
                frame
                    .source(AxisSource::Wheel)
                    .v120(Axis::Horizontal, parts(x))
                    .v120(Axis::Vertical, parts(y))
                    .value(Axis::Horizontal, x * LINE_PIXELS)
                    .value(Axis::Vertical, y * LINE_PIXELS)
            },
            Unit::Pixels => frame
                .source(AxisSource::Finger)
                .value(Axis::Horizontal, x)
                .value(Axis::Vertical, y),
        };
        // A wheel does not end.
        if ended && unit == Unit::Pixels {
            frame = frame.stop(Axis::Horizontal).stop(Axis::Vertical);
        }
        let pointer = self.pointer.handle.clone();
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// The pointer is somewhere else. The app does not hear of buttons that are still held, as
    /// they are released elsewhere.
    fn leave(&mut self) {
        self.pointer.place = None;
        self.pointer.origin = None;
        let pointer = self.pointer.handle.clone();
        let (serial, time) = (SERIAL_COUNTER.next_serial(), self.now());
        let event = MotionEvent {
            location: pointer.current_location(),
            serial,
            time,
        };
        // While a button is held, this only notes that nothing is below the pointer. A drag then
        // ends without a drop.
        pointer.motion(self, None, &event);
        pointer.unset_grab(self, serial, time);
        for button in std::mem::take(&mut self.pointer.pressed) {
            let event = ButtonEvent {
                serial,
                time,
                button,
                state: ButtonState::Released,
            };
            pointer.button(self, &event);
        }
        self.hold(Modifiers::default());
        // The app chooses again when the pointer comes back.
        self.pointer.set_cursor(CursorImageStatus::default_named());
        self.pointer.sent = None;
    }

    /// Send the window the cursor for its pointer, if that changed.
    pub(super) fn show_cursor(&mut self) {
        if !self.pointer.cursor_changed || self.pointer.place.is_none() {
            return;
        }
        let Some(window) = self
            .windows
            .last()
            .filter(|window| Some(window.number) == self.pointer.window)
        else {
            return;
        };
        let cursor = self.pointer.cursor();
        if self.pointer.sent.as_ref() == Some(&cursor) {
            self.pointer.cursor_changed = false;
            return;
        }
        if !window.keeps_up() {
            self.show_cursor_later();
            return;
        }
        self.pointer.cursor_changed = false;
        let number = window.number;
        match window.send_cursor(&cursor) {
            Ok(()) => self.pointer.sent = Some(cursor),
            Err(error) => {
                log::warn!("lost the window of {}: {error:#}", self.app.name());
                self.lose(number);
            },
        }
    }

    fn show_cursor_later(&mut self) {
        if self.pointer.cursor_waits {
            return;
        }
        // The cursor is sent after every event, and so after this one.
        let again = |_, _: &mut (), display: &mut Self| {
            display.pointer.cursor_waits = false;
            TimeoutAction::Drop
        };
        match self
            .timers
            .insert_source(Timer::from_duration(FRAME), again)
        {
            Ok(_) => self.pointer.cursor_waits = true,
            Err(error) => log::warn!("could not wait to send a cursor: {error}"),
        }
    }
}
