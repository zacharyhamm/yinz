//! The app that the session tests open. It is this test binary, started again with its part in
//! `PART`. It tells the test what it saw on stdout, which the display logs.
use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::FileExt},
};
use wayland_client::{
    delegate_noop,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_data_device::WlDataDevice,
        wl_data_device_manager::WlDataDeviceManager,
        wl_keyboard::{self, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_registry::WlRegistry,
        wl_seat::WlSeat,
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
    Connection, Dispatch, EventQueue, QueueHandle,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::XdgPositioner,
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

pub(super) const PART: &str = "YINZ_DISPLAY_TEST_APP";
/// Where the subsurface is in the window.
pub(super) const PATCH_PLACE: (usize, usize) = (100, 50);
pub(super) const PATCH_SIZE: (usize, usize) = (3, 2);
/// Half of full red, already multiplied by its alpha.
pub(super) const PATCH: u32 = 0x8080_0000;
/// The smallest size of the app's window in the part "minimum".
pub(super) const MINIMUM: (usize, usize) = (300, 200);
/// The app's exit status after its window is asked to close.
pub(super) const CLOSED: i32 = 3;

/// A different colour for every pixel, so that a shifted row or column shows. The top byte is
/// not part of the colour in the window's format.
pub(super) fn background(x: usize, y: usize) -> u32 {
    0x1200_0000 | (x as u32) << 12 | y as u32
}

/// The colour of an animation's picture, which counts from 1.
pub(super) fn frame_pixel(count: u32) -> u32 {
    0xff00_0000 | count
}

#[derive(Default)]
struct Seen {
    size: (i32, i32),
    configured: bool,
    released: bool,
    framed: bool,
    mode: (i32, i32),
    output_scale: i32,
    keymap: bool,
    second_closed: bool,
    popup_done: bool,
    closed: bool,
    ignore_close: bool,
    activated: bool,
    suspended: bool,
}

/// Which window a toplevel is.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    First,
    Second,
}

struct App {
    queue: EventQueue<Seen>,
    handle: QueueHandle<Seen>,
    seen: Seen,
    compositor: WlCompositor,
    subcompositor: WlSubcompositor,
    shm: WlShm,
    shell: XdgWmBase,
}

pub(super) fn run(part: &str) {
    let connection = Connection::connect_to_env().expect("connect to the display");
    let (globals, queue) = registry_queue_init::<Seen>(&connection).expect("list the globals");
    let handle = queue.handle();
    let mut app = App {
        compositor: globals.bind(&handle, 4..=6, ()).unwrap(),
        subcompositor: globals.bind(&handle, 1..=1, ()).unwrap(),
        shm: globals.bind(&handle, 1..=1, ()).unwrap(),
        shell: globals.bind(&handle, 1..=6, ()).unwrap(),
        queue,
        handle: handle.clone(),
        seen: Seen {
            ignore_close: matches!(part, "ignore-close" | "close-after-frame"),
            ..Default::default()
        },
    };
    let _output: WlOutput = globals.bind(&handle, 2..=4, ()).unwrap();
    let seat: WlSeat = globals.bind(&handle, 1..=7, ()).unwrap();
    seat.get_keyboard(&handle, ());
    app.wait(|seen| seen.keymap && seen.output_scale != 0);
    println!("output {:?} scale {}", app.seen.mode, app.seen.output_scale);

    let (surface, xdg_surface) = app.window(Place::First);
    if part == "empty" {
        // Such a commit has nothing to show, and the app waits for its callback all the same.
        surface.frame(&app.handle, ());
        surface.commit();
        app.wait(|seen| seen.framed);
        println!("framed without contents");
        app.wait(|_| false);
    }
    app.wait(|seen| seen.configured);
    match part {
        "frames" => app.animate(&surface),
        "minimum" => app.keep_minimum(&surface),
        _ => {},
    }
    println!("window {:?}", app.seen.size);
    let pool = app.draw_with_patch(&surface);
    match part {
        "window" => {
            // Both mean that the display no longer reads the buffer.
            app.wait(|seen| seen.released && seen.framed);
            let length = pool.metadata().unwrap().len() as usize;
            pool.write_all_at(&vec![0x55; length], 0).unwrap();
            println!("buffer reused");
        },
        "ignore-close" => println!("ready"),
        "data-device" => {
            let manager: WlDataDeviceManager = globals.bind(&handle, 1..=3, ()).unwrap();
            manager.get_data_device(&seat, &handle, ());
            // An error would end the connection.
            app.queue.roundtrip(&mut app.seen).unwrap();
            println!("data device ready");
        },
        "more-windows" => {
            app.window(Place::Second);
            app.wait(|seen| seen.second_closed);
            println!("second window closed");
            app.popup(&xdg_surface);
            app.wait(|seen| seen.popup_done);
            println!("popup dismissed");
        },
        "unchanged" => {
            for _ in 0..3 {
                app.wait(|seen| seen.framed);
                app.seen.framed = false;
                surface.frame(&app.handle, ());
                surface.commit();
            }
            app.wait(|seen| seen.framed);
            println!("went on without a change");
        },
        "close-after-frame" => {
            app.queue.roundtrip(&mut app.seen).unwrap();
            println!("waiting for a frame");
            app.wait(|seen| seen.closed && seen.framed);
            std::process::exit(CLOSED);
        },
        "hide" => {
            // The window has the picture then. The display answers a roundtrip only after it has
            // sent what changed, so the test sees each step.
            app.wait(|seen| seen.framed);
            surface.attach(None, 0, 0);
            surface.commit();
            app.queue.roundtrip(&mut app.seen).unwrap();
            app.seen.configured = false;
            surface.commit();
            app.wait(|seen| seen.configured);
            app.draw(&surface, (8, 4), Format::Argb8888, |_, _| PATCH);
            surface.commit();
        },
        part => panic!("unknown part {part}"),
    }
    // Until the window is asked to close.
    app.wait(|_| false);
}

impl App {
    fn wait(&mut self, done: impl Fn(&Seen) -> bool) {
        while !done(&self.seen) {
            self.queue
                .blocking_dispatch(&mut self.seen)
                .expect("read events from the display");
        }
    }

    /// Draw a new picture each time the last one was shown, and say what the display asks for.
    fn animate(&mut self, surface: &WlSurface) -> ! {
        let mut count = 0;
        loop {
            count += 1;
            let (width, height) = self.seen.size;
            surface.frame(&self.handle, ());
            self.draw(
                surface,
                (width as usize, height as usize),
                Format::Argb8888,
                |_, _| frame_pixel(count),
            );
            surface.commit();
            self.queue.roundtrip(&mut self.seen).unwrap();
            println!("drew {count} at {width}x{height}");
            while !std::mem::take(&mut self.seen.framed) {
                if std::mem::take(&mut self.seen.configured) {
                    let Seen {
                        size: (width, height),
                        activated,
                        suspended,
                        ..
                    } = self.seen;
                    println!(
                        "asked for {width}x{height}{}{}",
                        if activated { " active" } else { "" },
                        if suspended { " suspended" } else { "" },
                    );
                }
                self.queue.blocking_dispatch(&mut self.seen).unwrap();
            }
        }
    }

    /// Draw once for each size that the display asks for, and never smaller than `MINIMUM`.
    fn keep_minimum(&mut self, surface: &WlSurface) -> ! {
        loop {
            self.wait(|seen| seen.configured);
            self.seen.configured = false;
            let (width, height) = self.seen.size;
            let size = (
                MINIMUM.0.max(width as usize),
                MINIMUM.1.max(height as usize),
            );
            self.draw(surface, size, Format::Argb8888, |_, _| PATCH);
            surface.commit();
            self.queue.roundtrip(&mut self.seen).unwrap();
            println!("drew {}x{}", size.0, size.1);
        }
    }

    fn window(&self, place: Place) -> (WlSurface, XdgSurface) {
        let surface = self.compositor.create_surface(&self.handle, ());
        let xdg_surface = self.shell.get_xdg_surface(&surface, &self.handle, ());
        xdg_surface.get_toplevel(&self.handle, place);
        surface.commit();
        (surface, xdg_surface)
    }

    fn popup(&self, parent: &XdgSurface) {
        let positioner = self.shell.create_positioner(&self.handle, ());
        positioner.set_size(10, 10);
        positioner.set_anchor_rect(0, 0, 1, 1);
        let surface = self.compositor.create_surface(&self.handle, ());
        self.shell
            .get_xdg_surface(&surface, &self.handle, ())
            .get_popup(Some(parent), &positioner, &self.handle, ());
        surface.commit();
    }

    /// Fill the window, with a subsurface in it. Returns the memory that the window's buffer uses.
    fn draw_with_patch(&self, window: &WlSurface) -> File {
        let patch = self.compositor.create_surface(&self.handle, ());
        let place = self
            .subcompositor
            .get_subsurface(&patch, window, &self.handle, ());
        place.set_position(PATCH_PLACE.0 as i32, PATCH_PLACE.1 as i32);
        self.draw(&patch, PATCH_SIZE, Format::Argb8888, |_, _| PATCH);
        patch.commit();
        let (width, height) = self.seen.size;
        let size = (width as usize, height as usize);
        let pool = self.draw(window, size, Format::Xrgb8888, background);
        window.frame(&self.handle, ());
        window.commit();
        pool
    }

    /// Attach a buffer that starts inside its pool, and has space after each row.
    fn draw(
        &self,
        surface: &WlSurface,
        (width, height): (usize, usize),
        format: Format,
        pixel: impl Fn(usize, usize) -> u32,
    ) -> File {
        let (offset, stride) = (64, width * 4 + 32);
        let mut bytes = vec![0xee; offset + stride * height];
        for y in 0..height {
            for x in 0..width {
                let place = offset + y * stride + x * 4;
                bytes[place..place + 4].copy_from_slice(&pixel(x, y).to_le_bytes());
            }
        }
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&bytes, 0).unwrap();
        let pool = self
            .shm
            .create_pool(file.as_fd(), bytes.len() as i32, &self.handle, ());
        let (width, height) = (width as i32, height as i32);
        let buffer = pool.create_buffer(
            offset as i32,
            width,
            height,
            stride as i32,
            format,
            &self.handle,
            // Only the window's buffer is used again.
            format == Format::Xrgb8888,
        );
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        file
    }
}

delegate_noop!(Seen: WlCompositor);
delegate_noop!(Seen: WlSubcompositor);
delegate_noop!(Seen: WlSubsurface);
delegate_noop!(Seen: WlShmPool);
delegate_noop!(Seen: WlDataDeviceManager);
// The display has no clipboard contents to announce.
delegate_noop!(Seen: WlDataDevice);
delegate_noop!(Seen: XdgPositioner);
delegate_noop!(Seen: ignore WlShm);
delegate_noop!(Seen: ignore WlSeat);
delegate_noop!(Seen: ignore WlSurface);

/// What an event of `$object` changes. `$data` says which object it is.
macro_rules! on_event {
    ($object:ty, $data:ty, |$seen:ident, $proxy:ident, $event:ident, $which:ident| $body:expr) => {
        impl Dispatch<$object, $data> for Seen {
            fn event(
                $seen: &mut Self,
                $proxy: &$object,
                $event: <$object as wayland_client::Proxy>::Event,
                $which: &$data,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                $body
            }
        }
    };
}

// The display never adds or removes a global.
on_event!(
    WlRegistry,
    GlobalListContents,
    |_seen, _registry, _event, _data| {}
);
on_event!(WlOutput, (), |seen, _output, event, _data| match event {
    wl_output::Event::Mode { width, height, .. } => seen.mode = (width, height),
    wl_output::Event::Scale { factor } => seen.output_scale = factor,
    _ => {},
});
on_event!(WlKeyboard, (), |seen, _keyboard, event, _data| {
    seen.keymap |= matches!(event, wl_keyboard::Event::Keymap { size, .. } if size > 0);
});
on_event!(WlBuffer, bool, |seen, _buffer, event, watched| {
    seen.released |= *watched && matches!(event, wl_buffer::Event::Release);
});
on_event!(WlCallback, (), |seen, _callback, event, _data| {
    seen.framed |= matches!(event, wl_callback::Event::Done { .. });
});
on_event!(XdgWmBase, (), |_seen, shell, event, _data| {
    if let xdg_wm_base::Event::Ping { serial } = event {
        shell.pong(serial);
    }
});
on_event!(XdgSurface, (), |seen, surface, event, _data| {
    if let xdg_surface::Event::Configure { serial } = event {
        surface.ack_configure(serial);
        seen.configured = true;
    }
});
on_event!(XdgToplevel, Place, |seen, _toplevel, event, place| {
    match event {
        xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } if *place == Place::First => {
            seen.size = (width, height);
            let has = |state: xdg_toplevel::State| {
                let state = (state as u32).to_ne_bytes();
                states.as_chunks::<4>().0.contains(&state)
            };
            seen.activated = has(xdg_toplevel::State::Activated);
            seen.suspended = has(xdg_toplevel::State::Suspended);
        },
        xdg_toplevel::Event::Close if *place == Place::Second => seen.second_closed = true,
        xdg_toplevel::Event::Close if !seen.ignore_close => std::process::exit(CLOSED),
        xdg_toplevel::Event::Close => seen.closed = true,
        _ => {},
    }
});
on_event!(XdgPopup, (), |seen, _popup, event, _data| {
    seen.popup_done |= matches!(event, xdg_popup::Event::PopupDone);
});
