//! The app that the session tests open. It is this test binary, started again with its part in
//! `PART`. It tells the test what it saw on stdout, which the display logs.
use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::FileExt,
    },
};
use wayland_client::{
    delegate_noop, event_created_child,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_offer::{self, WlDataOffer},
        wl_data_source::{self, WlDataSource},
        wl_keyboard::{self, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_region::WlRegion,
        wl_registry::WlRegistry,
        wl_seat::WlSeat,
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
};
use wayland_protocols::{
    wp::cursor_shape::v1::client::{
        wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    },
    xdg::shell::client::{
        xdg_popup::{self, XdgPopup},
        xdg_positioner::XdgPositioner,
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    },
};
use xkbcommon::xkb;

pub(super) const PART: &str = "YINZ_DISPLAY_TEST_APP";
/// The file whose contents let a busy app go on.
pub(super) const GO_ON: &str = "YINZ_DISPLAY_TEST_GO_ON";
/// Where the subsurface is in the window.
pub(super) const PATCH_PLACE: (usize, usize) = (100, 50);
pub(super) const PATCH_SIZE: (usize, usize) = (3, 2);
/// Half of full red, already multiplied by its alpha.
pub(super) const PATCH: u32 = 0x8080_0000;
/// The smallest size of the app's window in the part "minimum".
pub(super) const MINIMUM: (usize, usize) = (300, 200);
/// The app's exit status after its window is asked to close.
pub(super) const CLOSED: i32 = 3;
/// The window in the part "pointer" has a shadow of this width around it.
pub(super) const SHADOW: i32 = 10;
/// Where the patch is in that window without its shadow, and its sides.
pub(super) const POINTER_PATCH: (i32, i32) = (20, 10);
pub(super) const POINTER_PATCH_SIDE: i32 = 16;
/// What the window without its shadow leaves to others: this many columns at its left side.
pub(super) const DEAD_COLUMNS: i32 = 5;
/// The types of the text that the part "clipboard" copies.
pub(super) const TEXT_TYPES: [&str; 2] = ["text/plain;charset=utf-8", "text/plain"];
pub(super) const IMAGE_TYPE: &str = "image/png";
/// The sides of the drawn cursor in buffer pixels, its scale, and its hotspot.
pub(super) const CURSOR_SIDES: (usize, usize) = (16, 12);
pub(super) const CURSOR_SCALE: i32 = 2;
pub(super) const CURSOR_HOTSPOT: (i32, i32) = (3, 4);

/// A different colour for every pixel, so that a shifted row or column shows. The top byte is
/// not part of the colour in the window's format.
pub(super) fn background(x: usize, y: usize) -> u32 {
    0x1200_0000 | (x as u32) << 12 | y as u32
}

/// The colour of an animation's picture, which counts from 1.
pub(super) fn frame_pixel(count: u32) -> u32 {
    0xff00_0000 | count
}

/// As the Linux kernel numbers it.
const LEFT_BUTTON: u32 = 0x110;

/// The text of the copy with this number, which counts from 1.
pub(super) fn copied_text(count: u32) -> String {
    format!("copied in the app {count} ✓")
}

/// An image, larger than a pipe, with every byte in it. Nobody here looks at its format.
pub(super) fn image() -> Vec<u8> {
    let byte = |at: u32| (at.wrapping_mul(0x9e37_79b9) >> 24) as u8;
    (0..300_000).map(byte).collect()
}

/// How the app names what it pasted. An image is too long for a line.
pub(super) fn pasted(mime_type: &str, content: &[u8]) -> String {
    let what = match str::from_utf8(content) {
        Ok(text) if !mime_type.starts_with("image/") => format!("{text:?}"),
        _ => {
            let sum = content.iter().fold(0u32, |sum, byte| {
                sum.wrapping_mul(31).wrapping_add(u32::from(*byte))
            });
            format!("{} bytes {sum:08x}", content.len())
        },
    };
    format!("pasted {mime_type}: {what}")
}

#[derive(Default)]
struct Seen {
    size: (i32, i32),
    configured: bool,
    released: bool,
    framed: bool,
    mode: (i32, i32),
    output_scale: i32,
    second_closed: bool,
    popup_done: bool,
    closed: bool,
    ignore_close: bool,
    activated: bool,
    suspended: bool,
    pointer: PointerSeen,
    /// What the keys do. None until the keymap comes.
    keys: Option<xkb::State>,
    /// A key came.
    typed: bool,
    /// The keys that went down since the app looked last, with their serials.
    strokes: Vec<(String, u32)>,
    clipboard: ClipboardSeen,
}

/// What the part "clipboard" can paste, and what it has copied.
#[derive(Default)]
struct ClipboardSeen {
    /// The types of an offer that is not in the clipboard yet.
    types: Vec<String>,
    offer: Option<(WlDataOffer, Vec<String>)>,
    source: Option<WlDataSource>,
    /// Readers of a copy that is never served.
    ignored: Vec<OwnedFd>,
}

/// What a source of the app has.
#[derive(Clone)]
enum Copied {
    Content(Vec<u8>),
    /// It never answers.
    Silence,
}

/// What the part "pointer" keeps of the pointer's events.
#[derive(Default)]
struct PointerSeen {
    /// The surfaces that have a name in what the app prints.
    surfaces: Vec<(WlSurface, &'static str)>,
    /// The events of a frame that is not complete.
    frame: Vec<String>,
    /// The serial of the last time that the pointer came.
    entered: Option<u32>,
    /// Buttons that went down since the app looked last.
    clicks: Vec<u32>,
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
    app.wait(|seen| seen.keys.is_some() && seen.output_scale != 0);
    println!("output {:?} scale {}", app.seen.mode, app.seen.output_scale);

    if part == "keys-late" {
        println!("has no window");
        wait_to_go_on();
    }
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
        "minimum" | "minimum-still" => app.keep_minimum(&surface, part == "minimum-still"),
        "keys" | "keys-late" | "keys-busy" => {
            seat.get_pointer(&handle, ());
            app.record_keys(&surface, part == "keys-busy")
        },
        "clipboard" => {
            let manager: WlDataDeviceManager = globals.bind(&handle, 1..=3, ()).unwrap();
            let device = manager.get_data_device(&seat, &handle, ());
            seat.get_pointer(&handle, ());
            app.use_clipboard(&surface, &manager, &device)
        },
        "pointer" | "busy" => {
            let pointer = seat.get_pointer(&handle, ());
            let shapes: WpCursorShapeManagerV1 = globals.bind(&handle, 1..=1, ()).unwrap();
            let shapes = shapes.get_pointer(&pointer, &handle, ());
            app.record_pointer(&surface, &xdg_surface, &pointer, &shapes, part == "busy")
        },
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

/// Do nothing until the test says so.
fn wait_to_go_on() {
    let path = std::env::var_os(GO_ON).unwrap();
    while std::fs::read_to_string(&path)
        .unwrap_or_default()
        .is_empty()
    {
        std::thread::park_timeout(std::time::Duration::from_millis(5));
    }
    println!("goes on");
}

/// The state of a keyboard with this keymap, as every toolkit has one.
fn keyboard_state(keymap: OwnedFd, size: u32) -> xkb::State {
    let mut text = vec![0; size as usize];
    File::from(keymap).read_exact_at(&mut text, 0).unwrap();
    let text = String::from_utf8(text).unwrap();
    let keymap = xkb::Keymap::new_from_string(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        text.trim_end_matches('\0').to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    );
    xkb::State::new(&keymap.expect("a keymap that this app can read"))
}

/// What a key types, with the modifiers that are held.
fn key_name(state: &xkb::State, key: u32) -> String {
    let mut name = String::new();
    for (modifier, short) in [
        (xkb::MOD_NAME_CTRL, "Ctrl"),
        (xkb::MOD_NAME_ALT, "Alt"),
        (xkb::MOD_NAME_SHIFT, "Shift"),
        (xkb::MOD_NAME_LOGO, "Super"),
    ] {
        if state.mod_name_is_active(modifier, xkb::STATE_MODS_EFFECTIVE) {
            name += short;
            name += "+";
        }
    }
    // Wayland counts keys from another number.
    name + &xkb::keysym_get_name(state.key_get_one_sym((key + 8).into()))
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

    /// Draw once for each size that the display asks for, and never smaller than `MINIMUM`. A
    /// `still` app draws only if its own size changes, as toolkits do.
    fn keep_minimum(&mut self, surface: &WlSurface, still: bool) -> ! {
        let mut drawn = None;
        loop {
            self.wait(|seen| seen.configured);
            self.seen.configured = false;
            let (width, height) = self.seen.size;
            let size = (
                MINIMUM.0.max(width as usize),
                MINIMUM.1.max(height as usize),
            );
            let keeps = still && drawn.replace(size) == Some(size);
            if !keeps {
                self.draw(surface, size, Format::Argb8888, |_, _| PATCH);
            }
            surface.commit();
            self.queue.roundtrip(&mut self.seen).unwrap();
            if keeps {
                println!("keeps its picture for {width}x{height}");
            } else {
                println!("drew {}x{}", size.0, size.1);
            }
        }
    }

    /// Say what each key types, and draw again when the size changes. A `busy` app does not read
    /// its events for a while after the first key.
    fn record_keys(&mut self, surface: &WlSurface, mut busy: bool) -> ! {
        self.seen.pointer.surfaces = vec![(surface.clone(), "window")];
        loop {
            if std::mem::take(&mut self.seen.configured) {
                let (width, height) = self.seen.size;
                let size = (width as usize, height as usize);
                self.draw(surface, size, Format::Argb8888, |_, _| PATCH);
                surface.commit();
                self.queue.flush().unwrap();
                println!("drew {width}x{height}");
            }
            if busy && self.seen.typed {
                busy = false;
                println!("busy");
                wait_to_go_on();
            }
            self.queue.blocking_dispatch(&mut self.seen).unwrap();
        }
    }

    /// Say what there is to paste, and do with the clipboard what the keys say: `c` copies a text,
    /// `i` an image and `s` something that it never serves. `v` pastes a text, or else the first type
    /// that there is. `x` clears the clipboard, and `d` destroys what the app copied. After `z`, the app does
    /// not read its events for a while. `y` is the same, but then it copies before it reads them.
    /// A click is `c`, or `v` with the right button.
    fn use_clipboard(
        &mut self,
        surface: &WlSurface,
        manager: &WlDataDeviceManager,
        device: &WlDataDevice,
    ) -> ! {
        let mut count = 0;
        loop {
            if std::mem::take(&mut self.seen.configured) {
                let (width, height) = self.seen.size;
                let size = (width as usize, height as usize);
                self.draw(surface, size, Format::Argb8888, |_, _| PATCH);
                surface.commit();
                println!("drew {width}x{height}");
            }
            for (key, serial) in std::mem::take(&mut self.seen.strokes) {
                let mut copy = |types: &[&str], content: Copied| {
                    let source = manager.create_data_source(&self.handle, content);
                    for name in types {
                        source.offer((*name).to_owned());
                    }
                    device.set_selection(Some(&source), serial);
                    self.seen.clipboard.source = Some(source);
                };
                if matches!(key.as_str(), "y" | "z") {
                    println!("busy");
                    wait_to_go_on();
                }
                match key.as_str() {
                    "c" | "y" => {
                        count += 1;
                        copy(
                            &TEXT_TYPES,
                            Copied::Content(copied_text(count).into_bytes()),
                        );
                    },
                    "i" => copy(&[IMAGE_TYPE], Copied::Content(image())),
                    "s" => copy(&TEXT_TYPES, Copied::Silence),
                    "v" => self.seen.clipboard.paste(),
                    "x" => device.set_selection(None, serial),
                    "d" => {
                        if let Some(source) = self.seen.clipboard.source.take() {
                            source.destroy();
                        }
                    },
                    _ => {},
                }
            }
            self.queue.flush().unwrap();
            self.queue.blocking_dispatch(&mut self.seen).unwrap();
        }
    }

    /// Say what the pointer does over a window with a shadow and a subsurface. Each click on
    /// another button asks for another cursor. A `busy` app does not read its events for a while
    /// after the pointer came.
    fn record_pointer(
        &mut self,
        surface: &WlSurface,
        xdg_surface: &XdgSurface,
        pointer: &WlPointer,
        shapes: &WpCursorShapeDeviceV1,
        busy: bool,
    ) -> ! {
        let (width, height) = self.seen.size;
        let (width, height) = (width + 2 * SHADOW, height + 2 * SHADOW);
        xdg_surface.set_window_geometry(SHADOW, SHADOW, self.seen.size.0, self.seen.size.1);
        let takes = self.compositor.create_region(&self.handle, ());
        takes.add(SHADOW + DEAD_COLUMNS, 0, width, height);
        surface.set_input_region(Some(&takes));
        let patch = self.compositor.create_surface(&self.handle, ());
        let place = self
            .subcompositor
            .get_subsurface(&patch, surface, &self.handle, ());
        place.set_position(SHADOW + POINTER_PATCH.0, SHADOW + POINTER_PATCH.1);
        let side = POINTER_PATCH_SIDE as usize;
        self.draw(&patch, (side, side), Format::Argb8888, |_, _| PATCH);
        patch.commit();
        let size = (width as usize, height as usize);
        self.draw(surface, size, Format::Argb8888, |_, _| PATCH);
        surface.commit();
        self.seen.pointer.surfaces = vec![(surface.clone(), "window"), (patch.clone(), "patch")];
        self.queue.roundtrip(&mut self.seen).unwrap();
        println!("ready for the pointer");

        let cursor = self.compositor.create_surface(&self.handle, ());
        loop {
            self.queue.blocking_dispatch(&mut self.seen).unwrap();
            let Some(serial) = self.seen.pointer.entered else {
                continue;
            };
            if busy {
                println!("busy");
                wait_to_go_on();
                self.queue.roundtrip(&mut self.seen).unwrap();
                println!("read everything");
                loop {
                    self.queue.blocking_dispatch(&mut self.seen).unwrap();
                }
            }
            for button in std::mem::take(&mut self.seen.pointer.clicks) {
                match button {
                    0x110 => shapes.set_shape(serial, Shape::Text),
                    0x111 => {
                        cursor.set_buffer_scale(CURSOR_SCALE);
                        self.draw(&cursor, CURSOR_SIDES, Format::Argb8888, |_, _| PATCH);
                        cursor.commit();
                        let (x, y) = CURSOR_HOTSPOT;
                        pointer.set_cursor(serial, Some(&cursor), x, y);
                    },
                    0x112 => pointer.set_cursor(serial, None, 0, 0),
                    // The window moves away from the pointer, or the patch does.
                    0x113 => {
                        place.set_position(SHADOW, SHADOW);
                        surface.commit();
                    },
                    _ => {
                        surface.attach(None, 0, 0);
                        surface.commit();
                    },
                }
                self.queue.flush().unwrap();
            }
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
delegate_noop!(Seen: XdgPositioner);
delegate_noop!(Seen: ignore WlShm);
delegate_noop!(Seen: ignore WlSeat);
delegate_noop!(Seen: ignore WlSurface);
delegate_noop!(Seen: WlRegion);
delegate_noop!(Seen: WpCursorShapeManagerV1);
delegate_noop!(Seen: WpCursorShapeDeviceV1);

impl ClipboardSeen {
    /// Read a text, or else the first type, on a thread, as the owner can take its time.
    fn paste(&self) {
        let Some((offer, types)) = &self.offer else {
            println!("has nothing to paste");
            return;
        };
        let text = types.iter().find(|name| *name == TEXT_TYPES[0]);
        let name = text.unwrap_or(&types[0]).clone();
        let (mut content, writer) = std::io::pipe().unwrap();
        offer.receive(name.clone(), writer.as_fd());
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            content.read_to_end(&mut bytes).unwrap();
            println!("{}", pasted(&name, &bytes));
        });
    }
}

impl Dispatch<WlDataDevice, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wl_data_device::Event::Selection { id } = event else {
            return;
        };
        let seen = &mut seen.clipboard;
        let types = std::mem::take(&mut seen.types);
        if let [first, .., last] = &types[..]
            && types.len() > 20
        {
            println!("can paste {} types {first} to {last}", types.len());
        } else if id.is_some() {
            println!("can paste {}", types.join(" "));
        } else {
            println!("can paste nothing");
        }
        if let Some((old, _)) = std::mem::replace(&mut seen.offer, id.map(|id| (id, types))) {
            old.destroy();
        }
    }

    event_created_child!(Seen, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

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
    match event {
        wl_keyboard::Event::Keymap { fd, size, .. } => {
            seen.keys = Some(keyboard_state(fd, size));
        },
        wl_keyboard::Event::Modifiers {
            mods_depressed,
            mods_latched,
            mods_locked,
            group,
            ..
        } => {
            println!("holds {mods_depressed}");
            if let Some(keys) = &mut seen.keys {
                keys.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
            }
        },
        wl_keyboard::Event::Enter { keys, .. } => {
            assert!(keys.is_empty(), "no key is held");
            println!("has the keyboard");
        },
        wl_keyboard::Event::Leave { .. } => println!("loses the keyboard"),
        wl_keyboard::Event::Key {
            key, state, serial, ..
        } => {
            let Some(keys) = &seen.keys else { return };
            let pressed = state == WEnum::Value(wl_keyboard::KeyState::Pressed);
            let what = if pressed { "key" } else { "up" };
            let name = key_name(keys, key);
            println!("{what} {name}");
            seen.typed = true;
            if pressed {
                seen.strokes.push((name, serial));
            }
        },
        _ => {},
    }
});
on_event!(WlPointer, (), |seen, _pointer, event, _data| {
    if let wl_pointer::Event::Button {
        button,
        state: WEnum::Value(wl_pointer::ButtonState::Pressed),
        serial,
        ..
    } = event
    {
        let key = if button == LEFT_BUTTON { "c" } else { "v" };
        seen.strokes.push((key.to_owned(), serial));
    }
    let seen = &mut seen.pointer;
    let name = |surface: &WlSurface| {
        let named = seen.surfaces.iter().find(|(named, _)| named == surface);
        named.map_or("nothing", |(_, name)| *name)
    };
    let happened = match event {
        wl_pointer::Event::Enter {
            serial,
            surface,
            surface_x,
            surface_y,
        } => {
            let happened = format!("enter {} {surface_x},{surface_y}", name(&surface));
            seen.entered = Some(serial);
            happened
        },
        wl_pointer::Event::Leave { surface, .. } => format!("leave {}", name(&surface)),
        wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => format!("motion {surface_x},{surface_y}"),
        wl_pointer::Event::Button { button, state, .. } => {
            let pressed = state == WEnum::Value(wl_pointer::ButtonState::Pressed);
            if pressed {
                seen.clicks.push(button);
            }
            format!("{} {button:#x}", if pressed { "press" } else { "release" })
        },
        wl_pointer::Event::Axis { axis, value, .. } => {
            format!("scroll {} {value}", axis_name(axis))
        },
        wl_pointer::Event::AxisDiscrete { axis, discrete } => {
            format!("steps {} {discrete}", axis_name(axis))
        },
        wl_pointer::Event::AxisStop { axis, .. } => format!("stop {}", axis_name(axis)),
        wl_pointer::Event::Frame => {
            println!("pointer: {}", std::mem::take(&mut seen.frame).join(", "));
            return;
        },
        _ => return,
    };
    seen.frame.push(happened);
});
on_event!(WlDataOffer, (), |seen, _offer, event, _data| {
    if let wl_data_offer::Event::Offer { mime_type } = event {
        seen.clipboard.types.push(mime_type);
    }
});
on_event!(WlDataSource, Copied, |seen, source, event, copied| {
    match event {
        wl_data_source::Event::Send { mime_type, fd } => match copied.clone() {
            Copied::Content(content) => {
                println!("serves {mime_type}");
                // Whoever reads can take their time, or go away.
                std::thread::spawn(move || File::from(fd).write_all(&content));
            },
            Copied::Silence => {
                println!("ignores {mime_type}");
                seen.clipboard.ignored.push(fd);
            },
        },
        wl_data_source::Event::Cancelled => {
            println!("lost the clipboard");
            source.destroy();
            seen.clipboard.source.take_if(|own| own == source);
        },
        _ => {},
    }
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

fn axis_name(axis: WEnum<wl_pointer::Axis>) -> &'static str {
    match axis {
        WEnum::Value(wl_pointer::Axis::VerticalScroll) => "y",
        _ => "x",
    }
}
