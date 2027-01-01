//! The Wayland side: the objects that the app sees, and what its requests do.
use crate::{app::App, Picture};
use anyhow::Context;
use smithay::{
    delegate_compositor, delegate_data_device, delegate_output, delegate_seat, delegate_shm,
    delegate_xdg_shell,
    input::{keyboard::XkbConfig, Seat, SeatHandler, SeatState},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            LoopHandle,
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
    utils::{IsAlive, Logical, Point, Serial, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            with_states, with_surface_tree_upward, BufferAssignment, CompositorClientState,
            CompositorHandler, CompositorState, SubsurfaceCachedState, SurfaceAttributes,
            SurfaceData, TraversalAction,
        },
        output::OutputHandler,
        selection::{
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            SelectionHandler,
        },
        shell::xdg::{
            PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
            XdgShellState,
        },
        shm::{ShmHandler, ShmState},
    },
};
use std::{
    path::Path,
    process::ExitStatus,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The size of the output, and the size that the window is asked to take.
const OUTPUT_SIZE: (i32, i32) = (1280, 720);
/// Frames per thousand seconds, as Wayland counts them.
const REFRESH: i32 = 60_000;
/// How long a frame lasts. An app that animates draws one picture in each.
const FRAME: Duration = Duration::from_micros(1_000_000_000 / REFRESH as u64);
/// How long an app has to close. The pane's supervisor kills `yinz open` after 2 seconds, and
/// that would leave the app running.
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

#[derive(Default)]
pub(crate) struct Connection(CompositorClientState);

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
    timers: LoopHandle<'static, Self>,
    started: Instant,
    window: Option<ToplevelSurface>,
    picture: Option<Picture>,
    /// A surface changed after `picture` was drawn.
    stale: bool,
    /// Callbacks to answer when the current frame ends.
    frames: Vec<WlCallback>,
    closing: bool,
}

/// The globals of a display, ready for an app to connect to.
pub(crate) struct Globals {
    compositor: CompositorState,
    shm: ShmState,
    xdg_shell: XdgShellState,
    data_device: DataDeviceState,
    seats: SeatState<Display>,
}

impl Globals {
    /// `keymaps` is the directory that libxkbcommon reads.
    pub(crate) fn new(handle: &DisplayHandle, keymaps: &Path) -> anyhow::Result<Self> {
        // libxkbcommon would report this only on stderr.
        anyhow::ensure!(
            keymaps.is_dir(),
            "yinz open needs the keymaps of a desktop, and {} is missing. \
             Install xkeyboard-config (xkb-data on Debian and Ubuntu).",
            keymaps.display()
        );
        let mut seats = SeatState::new();
        let mut seat: Seat<Display> = seats.new_wl_seat(handle, "seat0");
        seat.add_keyboard(XkbConfig::default(), 200, 25)
            .with_context(|| format!("load a keymap from {}", keymaps.display()))?;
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
            timers,
            started: Instant::now(),
            window: None,
            picture: None,
            stale: false,
            frames: Vec::new(),
            closing: false,
        }
    }

    /// The latest picture of the window. None before the window shows anything.
    pub(crate) fn picture(&self) -> Option<&Picture> {
        self.picture.as_ref()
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

    /// Draw the window again if one of its surfaces changed.
    pub(crate) fn redraw(&mut self) {
        if !std::mem::take(&mut self.stale) {
            return;
        }
        self.picture = self.window.as_ref().and_then(|window| {
            let window = window.wl_surface();
            if !window.alive() {
                return None;
            }
            let mut layers = Vec::new();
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
                        layers.push((*place + offset(surface == window, states), contents));
                    }
                },
                |_, _, _| true,
            );
            let geometry = with_states(window, |states| {
                let mut cached = states.cached_state.get::<SurfaceCachedState>();
                cached.current().geometry
            });
            let layers: Vec<_> = layers
                .iter()
                .map(|(place, contents)| (*place, contents.as_ref()))
                .collect();
            Picture::window(&layers, geometry)
        });
    }

    /// Answer the callbacks of a commit when its frame ends. The app then draws the next one.
    fn answer_later(&mut self, callbacks: Vec<WlCallback>) {
        if callbacks.is_empty() {
            return;
        }
        let waiting = !self.frames.is_empty();
        self.frames.extend(callbacks);
        if waiting {
            return;
        }
        let answer = |_, _: &mut (), display: &mut Self| {
            display.answer_frames();
            TimeoutAction::Drop
        };
        if let Err(error) = self
            .timers
            .insert_source(Timer::from_duration(FRAME), answer)
        {
            log::warn!("could not wait for a frame to end: {error}");
            self.answer_frames();
        }
    }

    fn answer_frames(&mut self) {
        // Wayland counts milliseconds from any start, in 32 bits that may wrap.
        let now = self.started.elapsed().as_millis() as u32;
        for callback in self.frames.drain(..) {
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
        let Connection(state) = client
            .get_data()
            .expect("every client is inserted with a Connection");
        state
    }

    fn commit(&mut self, surface: &WlSurface) {
        let (buffer, scale, callbacks) = with_states(surface, |states| {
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
        self.answer_later(callbacks);
    }

    fn destroyed(&mut self, _surface: &WlSurface) {
        self.stale = true;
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
        surface.with_pending_state(|state| {
            state.size = Some(OUTPUT_SIZE.into());
            state.states.set(xdg_toplevel::State::Activated);
        });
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
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        log::warn!(
            "dismissing a popup of {}: a pane shows only the window",
            self.app.name()
        );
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
}

impl OutputHandler for Display {}

// Nothing is shared with the desktop's clipboard, and no pointer can start a drag.
impl SelectionHandler for Display {
    type SelectionUserData = ();
}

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
delegate_data_device!(Display);
delegate_output!(Display);
