//! The Wayland side: the objects that the app sees, and what its requests do.
mod clipboard;
mod delivery;
mod keyboard;
mod keymap;
mod pointer;
mod typing;

use crate::{
    app::App,
    picture::MAX_SIDE,
    viewer::{self, Heard, Scene, Viewer},
    wire::{self, Request, View},
    Picture,
};
use anyhow::Context;
use clipboard::Clipboard;
use delivery::Delivery;
use keyboard::{Keyboard, SOON};
use keymap::Keymap;
use pointer::{Placed, Pointer};
use smithay::{
    delegate_compositor, delegate_cursor_shape, delegate_output, delegate_seat, delegate_shm,
    delegate_xdg_shell,
    input::{keyboard::XkbConfig, pointer::CursorImageStatus, Seat, SeatHandler, SeatState},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            generic::Generic,
            timer::{TimeoutAction, Timer},
            Interest, LoopHandle, PostAction,
        },
        rustix::process::Signal,
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            backend::ClientData,
            protocol::{
                wl_buffer::WlBuffer, wl_callback::WlCallback, wl_seat::WlSeat,
                wl_surface::WlSurface,
            },
            Client, DisplayHandle,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            with_states, with_surface_tree_upward, BufferAssignment, CompositorClientState,
            CompositorHandler, CompositorState, SubsurfaceCachedState, SurfaceAttributes,
            SurfaceData, TraversalAction,
        },
        cursor_shape::CursorShapeManagerState,
        output::OutputHandler,
        selection::data_device::{
            ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
        },
        shell::xdg::{
            PopupSurface, PositionerState, SurfaceCachedState, ToplevelState, ToplevelSurface,
            XdgShellHandler, XdgShellState,
        },
        shm::{ShmHandler, ShmState},
        tablet_manager::TabletSeatHandler,
    },
};
use std::{
    cell::Cell,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::ExitStatus,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use typing::Typing;
use yinz_key_codec::keys::KeyWithModifier;

/// The size of the output, and the size that the app is asked to take until a pane shows it.
const OUTPUT_SIZE: (i32, i32) = (1280, 720);
/// Frames per thousand seconds, as Wayland counts them.
const REFRESH: i32 = 60_000;
/// How long a frame lasts. An app that animates draws one picture in each.
const FRAME: Duration = Duration::from_micros(1_000_000_000 / REFRESH as u64);
/// How long an app has to close. The pane's supervisor kills `yinz open` after 2 seconds, and
/// that would leave the app running. An app outside any pane has the same time.
const CLOSE_GRACE: Duration = Duration::from_millis(1500);

/// What a surface shows: the copy of its last buffer.
#[derive(Default)]
struct Contents(Mutex<Option<Arc<Picture>>>);

impl Contents {
    fn set(states: &SurfaceData, picture: Option<Picture>) {
        states
            .data_map
            .insert_if_missing_threadsafe(Contents::default);
        if let Some(Contents(contents)) = states.data_map.get() {
            *contents.lock().unwrap_or_else(|error| error.into_inner()) = picture.map(Arc::new);
        }
    }

    fn get(states: &SurfaceData) -> Option<Arc<Picture>> {
        let Contents(contents) = states.data_map.get()?;
        contents
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

/// What the display keeps for a connection of the app.
pub(crate) struct Connection {
    compositor: CompositorClientState,
    /// The display's end, to see whether the app reads its events.
    stream: UnixStream,
}

impl Connection {
    pub(crate) fn new(stream: UnixStream) -> Self {
        Self {
            compositor: CompositorClientState::default(),
            stream,
        }
    }
}

impl ClientData for Connection {}

pub(crate) struct Display {
    pub(crate) handle: DisplayHandle,
    pub(crate) app: App,
    /// Set once the app has exited.
    pub(crate) status: Option<ExitStatus>,
    compositor: CompositorState,
    shm: ShmState,
    xdg_shell: XdgShellState,
    data_device: DataDeviceState,
    seats: SeatState<Self>,
    seat: Seat<Self>,
    timers: LoopHandle<'static, Self>,
    started: Instant,
    window: Option<ToplevelSurface>,
    /// The space that the app's pane has, or had when it was last visible.
    view: View,
    pane: Visibility,
    /// The windows that asked for the app. The last one has it, and the one before it had it
    /// last.
    windows: Vec<Viewer>,
    /// How many connections there were.
    connections: u64,
    /// The window that has the app may not have the latest picture.
    stale: bool,
    /// Callbacks of commits that this window has not been sent.
    frames: Vec<WlCallback>,
    /// A timer runs that answers `frames`.
    frame_ends: bool,
    /// A window got a picture of the pane's size, which hides the text of the pane.
    pub(crate) hid_text: bool,
    /// Since when the app draws another size than the pane's, although it knows that one. None
    /// once it has drawn the pane's size.
    misfit: Option<Instant>,
    /// The log has a picture of another size.
    size_logged: bool,
    /// The log has a dismissed popup.
    popup_logged: bool,
    pointer: Pointer,
    keyboard: Keyboard,
    delivery: Delivery,
    clipboard: Clipboard,
    /// None for an app whose keys do not come from a terminal.
    typing: Option<Typing>,
    /// The surfaces of the app's window may have changed.
    surfaces_changed: bool,
    closing: bool,
    /// None for an app in a pane, which has its pane from the start.
    opening: Option<Opening>,
    /// The session can have a pane for the app, which a window has to close if the app ends.
    keeps_record: Rc<Cell<bool>>,
}

/// Whether an app outside any pane waits for its first pane. Until it has one, a session without a
/// pane for it says nothing about the app.
#[derive(Default)]
struct Opening {
    /// The connection of the window that started the app, while it opens the pane.
    by: Option<u64>,
    /// The windows that want to know when that is over.
    waiting: Vec<(u64, Rc<OwnedFd>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    /// No window has shown the app yet. It can prepare its first picture.
    Unknown,
    Shown,
    Hidden,
}

/// The globals of a display, ready for an app to connect to.
pub(crate) struct Globals {
    compositor: CompositorState,
    shm: ShmState,
    xdg_shell: XdgShellState,
    data_device: DataDeviceState,
    seats: SeatState<Display>,
    seat: Seat<Display>,
    pointer: Pointer,
    keyboard: Keyboard,
}

impl Globals {
    /// `keymaps` is the directory that libxkbcommon reads.
    pub(crate) fn new(handle: &DisplayHandle, keymaps: &Path) -> anyhow::Result<Self> {
        // libxkbcommon would report this only on stderr.
        anyhow::ensure!(
            keymaps.is_dir(),
            "Wayland apps need the keymaps of a desktop, and {} is missing. \
             Install xkeyboard-config (xkb-data on Debian and Ubuntu).",
            keymaps.display()
        );
        let mut seats = SeatState::new();
        let mut seat: Seat<Display> = seats.new_wl_seat(handle, "seat0");
        let keyboard = seat
            .add_keyboard(XkbConfig::default(), 200, 25)
            .with_context(|| format!("load a keymap from {}", keymaps.display()))?;
        let keyboard = Keyboard::new(keyboard, Keymap::load()?);
        let pointer = Pointer::new(seat.add_pointer());
        CursorShapeManagerState::new::<Display>(handle);
        let output = Output::new(
            "yinz".to_owned(),
            PhysicalProperties {
                // Unknown, as for any virtual output.
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Yinz".to_owned(),
                model: "Pane".to_owned(),
            },
        );
        let mode = Mode {
            size: OUTPUT_SIZE.into(),
            refresh: REFRESH,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Integer(1)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        output.create_global::<Display>(handle);
        Ok(Self {
            compositor: CompositorState::new::<Display>(handle),
            // Smithay always offers Argb8888 and Xrgb8888.
            shm: ShmState::new::<Display>(handle, []),
            // None: the window cannot be maximized, minimized or made fullscreen.
            xdg_shell: XdgShellState::new_with_capabilities::<Display>(handle, []),
            // GTK 4 apps exit without it.
            data_device: DataDeviceState::new::<Display>(handle),
            seats,
            seat,
            pointer,
            keyboard,
        })
    }
}

impl Display {
    pub(crate) fn new(
        handle: DisplayHandle,
        globals: Globals,
        app: App,
        timers: LoopHandle<'static, Self>,
    ) -> Self {
        let Globals {
            compositor,
            shm,
            xdg_shell,
            data_device,
            seats,
            seat,
            pointer,
            keyboard,
        } = globals;
        Self {
            handle,
            app,
            status: None,
            compositor,
            shm,
            xdg_shell,
            data_device,
            seats,
            seat,
            timers,
            started: Instant::now(),
            window: None,
            view: View {
                width: OUTPUT_SIZE.0 as u32,
                height: OUTPUT_SIZE.1 as u32,
                focused: true,
            },
            pane: Visibility::Unknown,
            windows: Vec::new(),
            connections: 0,
            stale: false,
            frames: Vec::new(),
            frame_ends: false,
            hid_text: false,
            misfit: None,
            size_logged: false,
            popup_logged: false,
            pointer,
            keyboard,
            delivery: Delivery::default(),
            clipboard: Clipboard::default(),
            typing: None,
            surfaces_changed: false,
            closing: false,
            opening: None,
            keeps_record: Rc::default(),
        }
    }

    /// Run an app that has no pane of its own.
    /// `keeps_record` decides whether the app's record stays when the app ends.
    pub(crate) fn detach(&mut self, keeps_record: Rc<Cell<bool>>) {
        self.opening = Some(Opening::default());
        self.keeps_record = keeps_record;
    }

    /// Greet the window that started the app, and that opens a pane for it next.
    pub(crate) fn meet_first(&mut self, socket: OwnedFd) -> anyhow::Result<()> {
        if let Some(opening) = &mut self.opening {
            opening.by = Some(self.connections + 1);
            self.keeps_record.set(true);
        }
        self.meet(socket)
    }

    /// Greet a window that looks for the app.
    pub(crate) fn meet(&mut self, socket: OwnedFd) -> anyhow::Result<()> {
        self.connections += 1;
        let mut connection =
            viewer::Connection::new(self.connections, socket).context("greet a window")?;
        if let Some(opening) = &mut self.opening {
            if opening.by.is_some() {
                let socket = connection.socket.clone();
                opening.waiting.push((connection.number, socket));
            } else {
                wire::settled(&connection.socket).context("tell a window about the app's pane")?;
            }
        }
        let source = Generic::new(
            connection.socket.clone(),
            Interest::READ,
            smithay::reexports::calloop::Mode::Level,
        );
        self.timers
            .insert_source(source, move |_, _, display| {
                Ok(display.hear(&mut connection))
            })
            // The error holds the source, which cannot be shared with `anyhow`.
            .map_err(|error| anyhow::anyhow!("listen to a window: {}", error.error))?;
        Ok(())
    }

    /// A window is gone, or is done with opening the app's pane. Once no window opens it, tell
    /// those that wait for that.
    fn finish_opening(&mut self, number: u64, gone: bool) {
        let Some(opening) = &mut self.opening else {
            return;
        };
        if gone {
            opening.waiting.retain(|(waiting, _)| *waiting != number);
        }
        if opening.by != Some(number) {
            return;
        }
        opening.by = None;
        for (_, window) in opening.waiting.drain(..) {
            if let Err(error) = wire::settled(&window) {
                log::warn!("lost a window of {}: {error}", self.app.name());
                // It asks again when it comes back.
                viewer::end(&window);
            }
        }
    }

    /// Do what a window asks for.
    fn hear(&mut self, connection: &mut viewer::Connection) -> PostAction {
        let after = self.obey(connection);
        if after == PostAction::Remove {
            self.finish_opening(connection.number, true);
        }
        after
    }

    fn obey(&mut self, connection: &mut viewer::Connection) -> PostAction {
        let heard = connection.hear();
        let window = self
            .windows
            .iter()
            .position(|window| window.number == connection.number);
        if connection.asked && window.is_none() {
            // This side ended the connection. A window that is gone can still have closed the app.
            match heard {
                Heard::End => return PostAction::Remove,
                Heard::Request(Request::Close) => self.close_for_window(),
                Heard::Nothing | Heard::Request(_) => {},
            }
            return PostAction::Continue;
        }
        match (heard, window) {
            (Heard::End, _) => {
                self.lose(connection.number);
                return PostAction::Remove;
            },
            (Heard::Request(Request::Show(view)), Some(window)) => {
                self.windows[window].view = Some(view);
                self.settle();
            },
            (Heard::Request(Request::Show(view)), None) => {
                connection.asked = true;
                let window = Viewer::new(connection.number, connection.socket.clone(), view);
                // Behind every other window, until the user comes to this one.
                self.windows.insert(0, window);
                self.stale = true;
                self.settle();
            },
            (Heard::Request(Request::Hide), Some(window)) => {
                self.windows[window].view = None;
                self.settle();
            },
            (Heard::Request(Request::Take), Some(window))
                if self.windows[window].view.is_some() =>
            {
                self.give_to(window);
                self.settle();
            },
            (Heard::Request(Request::Presented), Some(window)) => {
                let window = &mut self.windows[window];
                window.ready = true;
                let frames = std::mem::take(&mut window.frames);
                self.answer(frames);
            },
            (Heard::Request(Request::Opened), _) => self.finish_opening(connection.number, false),
            (Heard::Request(Request::Close), _) => self.close_for_window(),
            (Heard::Request(Request::Input(input)), Some(_)) => {
                self.point(connection.number, input);
            },
            (Heard::Request(Request::Key(bare_key, modifiers)), Some(_)) => {
                self.type_key(KeyWithModifier {
                    bare_key,
                    key_modifiers: modifiers.into(),
                });
            },
            (Heard::Nothing | Heard::Request(_), _) => {},
        }
        PostAction::Continue
    }

    /// Let a window that shows the pane have the app, if there is one, and tell the app about its
    /// space there. Without one, the app waits for the next.
    fn settle(&mut self) {
        // The one that has the app is the last, so it keeps it while it shows the pane.
        if let Some(shown) = self
            .windows
            .iter()
            .rposition(|window| window.view.is_some())
        {
            self.give_to(shown);
        }
        match self.windows.last().and_then(|window| window.view) {
            Some(view) => {
                self.view = view;
                // The app may not draw again if its picture has this size already.
                self.compare_size(false);
                self.set_visible(Visibility::Shown);
            },
            None => self.set_visible(Visibility::Hidden),
        }
        self.check_pointer();
        self.follow_focus();
    }

    /// Give the app to this one of the windows.
    fn give_to(&mut self, window: usize) {
        if window + 1 == self.windows.len() {
            return;
        }
        let window = self.windows.remove(window);
        if let Some(mut last) = self.windows.pop() {
            self.frames.append(&mut last.frames);
            match last.withdraw() {
                Ok(()) => self.windows.push(last),
                Err(error) => {
                    log::warn!("lost a window of {}: {error:#}", self.app.name());
                    last.dismiss();
                },
            }
        }
        self.windows.push(window);
        self.stale = true;
    }

    /// A window is gone. If it had the app, the app goes to another one that shows the pane.
    fn lose(&mut self, number: u64) {
        let Some(window) = self
            .windows
            .iter()
            .position(|window| window.number == number)
        else {
            // It only looked whether an app runs here.
            return;
        };
        let mut window = self.windows.remove(window);
        window.dismiss();
        self.frames.append(&mut window.frames);
        self.stale = true;
        self.settle();
    }

    /// Tell the app about its space and its visibility.
    fn set_visible(&mut self, pane: Visibility) {
        self.pane = pane;
        let Some(window) = &self.window else { return };
        window.with_pending_state(|state| self.describe(state));
        // The first commit of the window asks for the rest.
        if window.is_initial_configure_sent() {
            window.send_pending_configure();
        }
    }

    fn describe(&self, state: &mut ToplevelState) {
        let side = |side: u32| side.min(MAX_SIDE as u32) as i32;
        state.size = Some((side(self.view.width), side(self.view.height)).into());
        let hidden = self.pane == Visibility::Hidden;
        for (name, holds) in [
            (xdg_toplevel::State::Activated, self.view.focused && !hidden),
            (xdg_toplevel::State::Suspended, hidden),
        ] {
            if holds {
                state.states.set(name);
            } else {
                state.states.unset(name);
            }
        }
    }

    /// The window knows that the session has no pane for the app.
    fn close_for_window(&mut self) {
        self.keeps_record.set(false);
        self.close();
    }

    /// Ask the app to close, and kill it if it does not.
    pub(crate) fn close(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        log::info!("asking {} to close", self.app.name());
        match &self.window {
            Some(window) => window.send_close(),
            // Wayland can close only a window.
            None => self.app.signal(Signal::TERM),
        }
        let kill = |_, _: &mut (), display: &mut Self| {
            log::warn!("{} did not close in time", display.app.name());
            display.app.signal(Signal::KILL);
            TimeoutAction::Drop
        };
        if let Err(error) = self
            .timers
            .insert_source(Timer::from_duration(CLOSE_GRACE), kill)
        {
            log::error!("could not wait for {} to close: {error}", self.app.name());
            self.app.signal(Signal::KILL);
        }
    }

    /// Whether the window that has the app waits for a picture.
    fn is_asked(&self) -> bool {
        self.pane == Visibility::Shown && self.windows.last().is_some_and(|window| window.ready)
    }

    /// Send the window the latest picture if it waits for one, and see that no callback waits for
    /// a picture that will not come.
    pub(crate) fn advance(&mut self) {
        if std::mem::take(&mut self.surfaces_changed) {
            self.follow_surfaces();
            self.follow_focus();
        }
        self.sync_clipboard();
        self.resume_reading();
        self.show_cursor();
        // Again if that window is lost and another one gets the app.
        while self.is_asked() && std::mem::take(&mut self.stale) {
            let scene = self.scene();
            let Some(window) = self.windows.last_mut() else {
                break;
            };
            match window.send(&scene, &mut self.frames) {
                Ok(new) => self.compare_size(new),
                Err(error) => {
                    log::warn!("lost the window of {}: {error:#}", self.app.name());
                    let number = window.number;
                    self.lose(number);
                },
            }
        }
        if self.closing
            && let Some(window) = self.windows.last_mut()
        {
            // The app may need its callbacks to close, and the window may be gone by then.
            self.frames.append(&mut window.frames);
        }
        self.answer_later();
    }

    /// The window draws its picture only if that has the pane's size. Note if it has, or if the app
    /// knows that size and has drawn another one. If that picture is `new`, say so once: an app
    /// that has only heard of the size may still draw it.
    fn compare_size(&mut self, new: bool) {
        let Some((width, height)) = self.windows.last().and_then(|window| window.picture) else {
            return;
        };
        let pane = (self.view.width, self.view.height);
        if (width, height) == (pane.0 as usize, pane.1 as usize) {
            self.hid_text = true;
            self.misfit = None;
            return;
        }
        let asked = Some((pane.0 as i32, pane.1 as i32).into());
        let knows = |window: &ToplevelSurface| window.current_state().size == asked;
        if !self.window.as_ref().is_some_and(knows) {
            return;
        }
        self.misfit.get_or_insert_with(Instant::now);
        if new && !std::mem::replace(&mut self.size_logged, true) {
            log::warn!(
                "{} drew {width}x{height} pixels for a pane of {}x{}. The pane shows its text \
                 until the sizes match, so an app with a larger minimum size needs a larger pane.",
                self.app.name(),
                pane.0,
                pane.1
            );
        }
    }

    /// Whether the user sees the pane's text and no app: no window has drawn it yet, or it has not
    /// fitted its pane for a while. An app can need a moment to draw a new size.
    pub(crate) fn shows_text(&self) -> bool {
        !self.hid_text || self.misfit.is_some_and(|since| since.elapsed() >= SOON)
    }

    /// The app's window as it is now. Empty without one.
    fn scene(&self) -> Scene {
        let layers = self.surfaces().into_iter();
        Scene {
            layers: layers
                .map(|placed| (placed.place, placed.contents))
                .collect(),
            geometry: self.geometry(),
        }
    }

    /// The part of its surfaces that the app calls its window.
    fn geometry(&self) -> Option<Rectangle<i32, Logical>> {
        let window = self.window.as_ref()?.wl_surface();
        if !window.alive() {
            return None;
        }
        with_states(window, |states| {
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            cached.current().geometry
        })
    }

    /// The surfaces of the app's window that have contents, from the lowest to the highest.
    fn surfaces(&self) -> Vec<Placed> {
        let mut surfaces = Vec::new();
        let Some(window) = &self.window else {
            return surfaces;
        };
        let window = window.wl_surface();
        if !window.alive() {
            return surfaces;
        }
        with_surface_tree_upward(
            window,
            Point::from((0, 0)),
            |surface, states, place| {
                // A surface without contents hides those that belong to it.
                if Contents::get(states).is_none() {
                    return TraversalAction::SkipChildren;
                }
                TraversalAction::DoChildren(*place + offset(surface == window, states))
            },
            |surface, states, place| {
                if let Some(contents) = Contents::get(states) {
                    let place = *place + offset(surface == window, states);
                    let mut cached = states.cached_state.get::<SurfaceAttributes>();
                    surfaces.push(Placed::new(surface, place, contents, cached.current()));
                }
            },
            |_, _, _| true,
        );
        surfaces
    }

    /// Whether the callbacks in `frames` have no picture to wait for.
    fn can_answer(&self) -> bool {
        self.closing || self.is_asked()
    }

    /// Answer the callbacks at the end of a frame if the window has what they came with. So an
    /// app that commits without a change goes on, and no faster than a screen.
    fn answer_later(&mut self) {
        if self.frames.is_empty() || self.frame_ends || !self.can_answer() {
            return;
        }
        let answer = |_, _: &mut (), display: &mut Self| {
            display.frame_ends = false;
            // Others can have come meanwhile. They wait as long as this was not their picture.
            if display.can_answer() {
                let frames = std::mem::take(&mut display.frames);
                display.answer(frames);
            }
            TimeoutAction::Drop
        };
        match self
            .timers
            .insert_source(Timer::from_duration(FRAME), answer)
        {
            Ok(_) => self.frame_ends = true,
            Err(error) => {
                log::warn!("could not wait for a frame to end: {error}");
                let frames = std::mem::take(&mut self.frames);
                self.answer(frames);
            },
        }
    }

    fn answer(&self, frames: Vec<WlCallback>) {
        let now = self.now();
        for callback in frames {
            callback.done(now);
        }
    }
}

/// Where a surface is in its parent.
fn offset(root: bool, states: &SurfaceData) -> Point<i32, Logical> {
    if root {
        return (0, 0).into();
    }
    let mut cached = states.cached_state.get::<SubsurfaceCachedState>();
    cached.current().location
}

impl CompositorHandler for Display {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        let Connection { compositor, .. } = client
            .get_data()
            .expect("every client is inserted with a Connection");
        compositor
    }

    fn commit(&mut self, surface: &WlSurface) {
        let (buffer, scale, mut callbacks) = with_states(surface, |states| {
            let mut cached = states.cached_state.get::<SurfaceAttributes>();
            let current = cached.current();
            (
                current.buffer.take(),
                current.buffer_scale,
                std::mem::take(&mut current.frame_callbacks),
            )
        });
        let mut unmapped = false;
        match buffer {
            Some(BufferAssignment::NewBuffer(buffer)) => {
                match Picture::copy(&buffer, scale) {
                    Ok(picture) => {
                        with_states(surface, |states| Contents::set(states, Some(picture)));
                    },
                    Err(error) => log::warn!("{}: {error:#}", self.app.name()),
                }
                // The copy is complete, so the app can draw in the buffer again.
                buffer.release();
            },
            Some(BufferAssignment::Removed) => {
                unmapped = with_states(surface, |states| {
                    let shown = Contents::get(states).is_some();
                    Contents::set(states, None);
                    shown
                });
            },
            None => {},
        }
        if let Some(window) = &self.window
            && window.wl_surface() == surface
        {
            if unmapped {
                // A hidden window asks for its size again before it comes back.
                window.reset_initial_configure_sent();
            } else if !window.is_initial_configure_sent() {
                window.send_configure();
            }
        }
        self.stale = true;
        self.surfaces_changed = true;
        self.pointer.surface_changed(surface);
        self.frames.append(&mut callbacks);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.stale = true;
        self.surfaces_changed = true;
        self.pointer.surface_changed(surface);
    }
}

impl XdgShellHandler for Display {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        if self.window.is_some() {
            log::warn!(
                "closing another window of {}: a pane shows only one",
                self.app.name()
            );
            surface.send_close();
            return;
        }
        surface.with_pending_state(|state| self.describe(state));
        if self.closing {
            surface.send_close();
        }
        // Its first commit asks for the size.
        self.window = Some(surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if self.window.as_ref() == Some(&surface) {
            self.window = None;
            self.stale = true;
            self.surfaces_changed = true;
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        // Tooltips are popups too, and come whenever the pointer rests.
        if !std::mem::replace(&mut self.popup_logged, true) {
            log::warn!(
                "dismissing a popup of {}: a pane shows only the window",
                self.app.name()
            );
        }
        surface.send_popup_done();
    }

    // A dismissed popup can no longer be moved or take the input.
    fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {}

    fn reposition_request(
        &mut self,
        _surface: PopupSurface,
        _positioner: PositionerState,
        _token: u32,
    ) {
    }
}

impl ShmHandler for Display {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl BufferHandler for Display {
    // Every commit copies its buffer, so none is still in use.
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl SeatHandler for Display {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.pointer.set_cursor(image);
    }
}

// Smithay needs it for cursor shapes. The seat has no tablet.
impl TabletSeatHandler for Display {}

impl OutputHandler for Display {}

// What the user drags stays in the app. Only the regular clipboard is shared, in `clipboard`.
impl ClientDndGrabHandler for Display {}

impl ServerDndGrabHandler for Display {}

impl DataDeviceHandler for Display {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}

delegate_compositor!(Display);
delegate_shm!(Display);
delegate_xdg_shell!(Display);
delegate_seat!(Display);
delegate_output!(Display);
delegate_cursor_shape!(Display);
