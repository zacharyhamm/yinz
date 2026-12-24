use super::*;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex},
};

#[test]
fn a_scale_is_the_mode_over_the_logical_size_that_fits_the_whole_scale() {
    for (mode, logical, whole, expected) in [
        ((3024, 1964), (2016, 1309), 2, 1.5),
        // The logical size is rounded.
        ((2560, 1664), (1707, 1109), 2, 1.5),
        ((2560, 1664), (2048, 1331), 2, 1.25),
        ((2560, 1664), (1463, 951), 2, 1.75),
        ((2560, 1664), (1280, 832), 2, 2.0),
        ((2561, 1665), (1280, 832), 2, 2.0),
        ((1920, 1080), (1920, 1080), 1, 1.0),
        ((1920, 1080), (2560, 1440), 1, 0.75),
        // Turned on its side.
        ((2560, 1664), (1109, 1707), 2, 1.5),
        // Laid out in physical pixels, which says nothing about the scale.
        ((2560, 1664), (2560, 1664), 2, 2.0),
        ((3840, 2160), (3840, 2160), 3, 3.0),
    ] {
        let found = scale(mode, logical, whole).unwrap();
        assert!(
            (found - expected).abs() < 0.002,
            "{mode:?} {logical:?} {whole}: {found}"
        );
    }
    assert_eq!(scale((0, 0), (1280, 832), 2), None);
    assert_eq!(scale((2560, 1664), (0, 0), 2), None);
}

const MANAGER: u32 = 1;
const WL_DISPLAY: u32 = 1;

/// The bytes of a message's arguments.
fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_ne_bytes()).collect()
}

fn string(text: &str) -> Vec<u8> {
    let mut bytes = words(&[text.len() as u32 + 1]);
    bytes.extend(text.bytes());
    bytes.push(0);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes
}

struct Screen {
    global: u32,
    name: &'static str,
    mode: (u32, u32),
    whole: u32,
    logical: (u32, u32),
    /// What the client calls the output, and what describes it.
    objects: (u32, u32),
}

fn screen(
    global: u32,
    name: &'static str,
    mode: (u32, u32),
    whole: u32,
    logical: (u32, u32),
) -> Screen {
    Screen {
        global,
        name,
        mode,
        whole,
        logical,
        objects: (0, 0),
    }
}

/// As much of a compositor as announces outputs to one client.
struct Compositor {
    socket: UnixStream,
    /// Events that were not sent yet.
    events: Vec<u8>,
    registry: u32,
    manager: u32,
    describes: bool,
    screens: Vec<Screen>,
}

impl Compositor {
    fn start(describes: bool, screens: Vec<Screen>) -> (Connection, Arc<Mutex<Self>>) {
        let (client, socket) = UnixStream::pair().unwrap();
        let mut requests = socket.try_clone().unwrap();
        let compositor = Arc::new(Mutex::new(Self {
            socket,
            events: vec![],
            registry: 0,
            manager: 0,
            describes,
            screens,
        }));
        let serving = Arc::clone(&compositor);
        std::thread::spawn(move || {
            let mut head = [0; 8];
            // Until the client closes its end.
            while requests.read_exact(&mut head).is_ok() {
                let word = |at: usize| u32::from_ne_bytes(head[at..at + 4].try_into().unwrap());
                let mut body = vec![0; (word(4) >> 16) as usize - 8];
                requests.read_exact(&mut body).unwrap();
                let request = (word(0), word(4) & 0xffff);
                let mut compositor = serving.lock().unwrap();
                compositor.answer(request, &body);
                compositor.flush();
            }
        });
        (Connection::from_socket(client).unwrap(), compositor)
    }

    fn send(&mut self, object: u32, event: u32, body: &[u8]) {
        let head = words(&[object, ((body.len() as u32 + 8) << 16) | event]);
        self.events.extend(head);
        self.events.extend(body);
    }

    /// Everything goes out at once, as from a compositor. The end of a roundtrip is two events: if
    /// the second came later, the client would read it in place of what the test does next.
    fn flush(&mut self) {
        let events = std::mem::take(&mut self.events);
        self.socket.write_all(&events).unwrap();
    }

    fn announce(&mut self, global: u32, interface: &str, version: u32) {
        let mut body = words(&[global]);
        body.extend(string(interface));
        body.extend(words(&[version]));
        self.send(self.registry, 0, &body);
    }

    fn answer(&mut self, request: (u32, u32), body: &[u8]) {
        let word = |at: usize| u32::from_ne_bytes(body[at..at + 4].try_into().unwrap());
        match request {
            (WL_DISPLAY, 0) => {
                self.send(word(0), 0, &words(&[0]));
                self.send(WL_DISPLAY, 1, &words(&[word(0)]));
            },
            (WL_DISPLAY, 1) => {
                self.registry = word(0);
                for index in 0..self.screens.len() {
                    self.announce(self.screens[index].global, "wl_output", 4);
                }
                // After the outputs, as a compositor may.
                if self.describes {
                    self.announce(MANAGER, "zxdg_output_manager_v1", 3);
                }
            },
            (object, 0) if object == self.registry => {
                let id = word(body.len() - 4);
                if word(0) == MANAGER {
                    self.manager = id;
                    return;
                }
                let mut screens = self.screens.iter_mut();
                let screen = screens.find(|screen| screen.global == word(0)).unwrap();
                screen.objects.0 = id;
                let (mode, whole, name) = (screen.mode, screen.whole, screen.name);
                // The current mode, then one that is only possible.
                self.send(id, 1, &words(&[1, mode.0, mode.1, 60_000]));
                self.send(id, 1, &words(&[0, 640, 480, 60_000]));
                self.send(id, 3, &words(&[whole]));
                self.send(id, 4, &string(name));
            },
            (object, 1) if object == self.manager => {
                let mut screens = self.screens.iter_mut();
                let screen = screens
                    .find(|screen| screen.objects.0 == word(4))
                    .expect("a bound output");
                screen.objects.1 = word(0);
                let logical = screen.logical;
                self.send(word(0), 1, &words(&[logical.0, logical.1]));
            },
            // Requests to forget an output.
            _ => {},
        }
    }
}

fn assert_scale(scales: &OutputScales, name: &str, expected: Option<f64>) {
    let found = scales.of(name);
    assert_eq!(found.is_some(), expected.is_some(), "{name}: {found:?}");
    let difference = found.unwrap_or_default() - expected.unwrap_or_default();
    assert!(difference.abs() < 0.002, "{name}: {found:?}");
}

#[test]
fn output_scales_are_fractional_and_follow_the_compositor() {
    let (connection, compositor) = Compositor::start(
        true,
        vec![
            screen(10, "eDP-1", (2560, 1664), 2, (1707, 1109)),
            screen(11, "DP-1", (1920, 1080), 1, (1920, 1080)),
        ],
    );
    let mut scales = OutputScales::Live(Live::open(connection).unwrap());
    assert_scale(&scales, "eDP-1", Some(1.5));
    assert_scale(&scales, "DP-1", Some(1.0));
    assert_scale(&scales, "HDMI-A-1", None);

    // Nothing new does not block.
    scales.refresh();
    assert_scale(&scales, "eDP-1", Some(1.5));

    // Another scale that rounds up to the same whole one.
    {
        let mut compositor = compositor.lock().unwrap();
        let described = compositor.screens[0].objects.1;
        compositor.send(described, 1, &words(&[1463, 951]));
        compositor.flush();
    }
    scales.refresh();
    assert_scale(&scales, "eDP-1", Some(1.75));

    // The panel is turned off, and another output is plugged in.
    {
        let mut compositor = compositor.lock().unwrap();
        let registry = compositor.registry;
        compositor.send(registry, 1, &words(&[10]));
        let added = screen(12, "HDMI-A-1", (3840, 2160), 2, (3072, 1728));
        compositor.screens.push(added);
        compositor.announce(12, "wl_output", 4);
        compositor.flush();
    }
    scales.refresh();
    let OutputScales::Live(live) = &mut scales else {
        panic!("the compositor is still there");
    };
    live.queue.roundtrip(&mut live.outputs).unwrap();
    assert_scale(&scales, "eDP-1", None);
    assert_scale(&scales, "HDMI-A-1", Some(1.25));

    // Without its compositor nothing is known, and it is not asked again.
    let socket = compositor.lock().unwrap().socket.try_clone().unwrap();
    socket.shutdown(std::net::Shutdown::Both).unwrap();
    scales.refresh();
    assert!(matches!(scales, OutputScales::Unavailable));
    scales.refresh();
    assert_scale(&scales, "DP-1", None);
}

/// A whole scale alone may be rounded up, so it does not count as the scale.
#[test]
fn output_scales_are_unknown_without_logical_sizes() {
    let panel = screen(10, "eDP-1", (2560, 1664), 2, (1707, 1109));
    let (connection, _compositor) = Compositor::start(false, vec![panel]);
    let scales = OutputScales::Live(Live::open(connection).unwrap());
    assert_scale(&scales, "eDP-1", None);
}
