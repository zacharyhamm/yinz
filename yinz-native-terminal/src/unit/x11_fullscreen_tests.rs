use super::*;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex},
};
use x11rb::{
    protocol::xproto::{GetPropertyReply, InternAtomReply, Screen, Setup},
    rust_connection::DefaultStream,
    x11_utils::Serialize,
};

const WINDOW: Window = 7;
const INTERN_ATOM: u8 = 16;
const GET_PROPERTY: u8 = 20;
const MAXIMIZED: Atom = 90;

/// As much of an X server as tells one client the states of a window.
struct XServer {
    socket: UnixStream,
    names: Vec<String>,
    /// `None` while the window does not have the property.
    states: Arc<Mutex<Option<Vec<Atom>>>>,
}

impl XServer {
    fn start() -> (Live, Arc<Mutex<Option<Vec<Atom>>>>, UnixStream) {
        let (client, socket) = UnixStream::pair().unwrap();
        let states = Arc::new(Mutex::new(None));
        let control = socket.try_clone().unwrap();
        let server = Self {
            socket,
            names: vec![],
            states: Arc::clone(&states),
        };
        std::thread::spawn(move || server.serve());
        let (stream, _) = DefaultStream::from_unix_stream(client).unwrap();
        let connection = RustConnection::connect_to_stream(stream, 0).unwrap();
        (Live::open(connection).unwrap(), states, control)
    }

    fn serve(mut self) {
        let mut hello = [0; 12];
        self.socket.read_exact(&mut hello).unwrap();
        self.socket.write_all(&setup()).unwrap();
        let mut sequence = 0;
        let mut head = [0; 4];
        // Until the client closes its end.
        while self.socket.read_exact(&mut head).is_ok() {
            sequence += 1;
            let length = usize::from(u16::from_ne_bytes([head[2], head[3]])) * 4;
            let mut body = vec![0; length - 4];
            self.socket.read_exact(&mut body).unwrap();
            let mut reply = match head[0] {
                INTERN_ATOM => self.intern(sequence, &body),
                GET_PROPERTY => self.property(sequence, &body),
                other => panic!("unexpected request {other}"),
            };
            reply.resize(reply.len().next_multiple_of(4).max(32), 0);
            self.socket.write_all(&reply).unwrap();
        }
    }

    fn intern(&mut self, sequence: u16, body: &[u8]) -> Vec<u8> {
        let length = usize::from(u16::from_ne_bytes([body[0], body[1]]));
        let name = String::from_utf8(body[4..4 + length].to_vec()).unwrap();
        self.names.push(name);
        let atom = self.names.len() as Atom;
        let reply = InternAtomReply {
            sequence,
            length: 0,
            atom,
        };
        reply.serialize().to_vec()
    }

    fn property(&self, sequence: u16, body: &[u8]) -> Vec<u8> {
        let word = |at: usize| u32::from_ne_bytes(body[at..at + 4].try_into().unwrap());
        assert_eq!(word(0), WINDOW);
        assert_eq!(self.names[word(4) as usize - 1], "_NET_WM_STATE");
        let states = self.states.lock().unwrap().clone();
        let value = states.iter().flatten().flat_map(|atom| atom.to_ne_bytes());
        let value: Vec<u8> = value.collect();
        let reply = GetPropertyReply {
            format: if states.is_some() { 32 } else { 0 },
            sequence,
            length: value.len() as u32 / 4,
            type_: states.map_or(x11rb::NONE, |_| AtomEnum::ATOM.into()),
            bytes_after: 0,
            value_len: value.len() as u32 / 4,
            value,
        };
        reply.serialize()
    }
}

fn setup() -> Vec<u8> {
    let mut setup = Setup {
        status: 1,
        protocol_major_version: 11,
        resource_id_base: 0x0020_0000,
        resource_id_mask: 0x001f_ffff,
        maximum_request_length: u16::MAX,
        roots: vec![Screen::default()],
        ..Default::default()
    };
    // In units of four bytes, without the first eight.
    setup.length = (setup.serialize().len() as u16 - 8) / 4;
    setup.serialize()
}

fn follower(live: Live) -> X11Fullscreen {
    X11Fullscreen {
        server: Server::Live(live),
        ..Default::default()
    }
}

#[test]
fn x11_fullscreen_follows_the_window_manager_whatever_the_window_asked_for() {
    for requested in [false, true] {
        let (live, states, _socket) = XServer::start();
        let on = live.fullscreen;
        let mut fullscreen = follower(live);
        for (shown, expected) in [
            (None, false),
            (Some(vec![MAXIMIZED, on]), true),
            (Some(vec![MAXIMIZED]), false),
            (Some(vec![on]), true),
            (Some(vec![]), false),
            (None, false),
        ] {
            *states.lock().unwrap() = shown.clone();
            fullscreen.refresh(WINDOW, true);
            assert_eq!(fullscreen.is_on(requested), expected, "{shown:?}");
        }
    }
}

/// The window manager may take a while to act on the request of a window that opens.
#[test]
fn x11_fullscreen_counts_a_request_until_the_window_manager_acts_or_the_session_shows() {
    // The window manager grants it, then the user leaves fullscreen.
    let (live, states, _socket) = XServer::start();
    let on = live.fullscreen;
    let mut fullscreen = follower(live);
    fullscreen.refresh(WINDOW, false);
    assert!(fullscreen.is_on(true));
    assert!(!fullscreen.is_on(false));
    *states.lock().unwrap() = Some(vec![on]);
    fullscreen.refresh(WINDOW, false);
    assert!(fullscreen.is_on(true));
    *states.lock().unwrap() = Some(vec![]);
    fullscreen.refresh(WINDOW, false);
    assert!(!fullscreen.is_on(true));

    // It never does.
    let (live, _states, _socket) = XServer::start();
    let mut fullscreen = follower(live);
    fullscreen.refresh(WINDOW, false);
    assert!(fullscreen.is_on(true));
    fullscreen.refresh(WINDOW, true);
    assert!(!fullscreen.is_on(true));
}

#[test]
fn x11_fullscreen_is_the_request_while_the_server_cannot_be_asked() {
    let unused = X11Fullscreen::default();
    assert!(unused.is_on(true));
    assert!(!unused.is_on(false));

    let (live, states, socket) = XServer::start();
    *states.lock().unwrap() = Some(vec![live.fullscreen]);
    let mut fullscreen = follower(live);
    fullscreen.refresh(WINDOW, true);
    assert!(fullscreen.is_on(false));
    socket.shutdown(std::net::Shutdown::Both).unwrap();
    fullscreen.refresh(WINDOW, true);
    assert!(matches!(fullscreen.server, Server::Unavailable));
    assert!(fullscreen.is_on(true));
    assert!(!fullscreen.is_on(false));
}

/// Each turn of the loop is followed by one read, and a read by none.
#[test]
fn x11_fullscreen_is_read_once_soon_after_the_loop_turned() {
    let (live, _states, _socket) = XServer::start();
    let mut fullscreen = follower(live);
    let start = Instant::now();
    assert_eq!(fullscreen.due(), None);
    assert!(!fullscreen.is_due(start));
    let due = start + SETTLE;
    assert_eq!(fullscreen.due(), Some(due));
    // Further turns do not put it off.
    assert!(!fullscreen.is_due(start + SETTLE / 2));
    assert_eq!(fullscreen.due(), Some(due));
    assert!(fullscreen.is_due(due));
    fullscreen.refresh(WINDOW, true);
    assert_eq!(fullscreen.due(), None);

    // A layout for another reason reads it too, which is enough for the turns before.
    assert!(!fullscreen.is_due(due));
    fullscreen.refresh(WINDOW, true);
    assert_eq!(fullscreen.due(), None);

    assert!(!fullscreen.is_due(due));
    fullscreen.pause();
    assert_eq!(fullscreen.due(), None);
}

/// Window managers set the state before or after the size.
#[test]
fn x11_fullscreen_and_the_new_size_are_followed_together() {
    let (live, _states, _socket) = XServer::start();
    let mut fullscreen = follower(live);
    let start = Instant::now();

    // The size comes first, and more sizes do not put the layout off.
    fullscreen.resized(start);
    let due = start + RESIZE_SETTLE;
    assert!(!fullscreen.is_due(start));
    fullscreen.resized(start + RESIZE_SETTLE / 2);
    assert_eq!(fullscreen.due(), Some(due));
    // Nor does a layout for another reason forget it.
    fullscreen.refresh(WINDOW, true);
    assert_eq!(fullscreen.due(), Some(due));
    assert!(fullscreen.is_due(due) && fullscreen.is_resized());
    assert!(fullscreen.take_resized());
    fullscreen.refresh(WINDOW, true);
    assert!(!fullscreen.is_resized());
    assert_eq!(fullscreen.due(), None);

    // The size comes while the loop waits to read the state.
    assert!(!fullscreen.is_due(start));
    let near = start + SETTLE - RESIZE_SETTLE / 2;
    fullscreen.resized(near);
    assert_eq!(fullscreen.due(), Some(start + SETTLE));

    fullscreen.pause();
    assert!(!fullscreen.is_resized());
    assert_eq!(fullscreen.due(), None);
}
