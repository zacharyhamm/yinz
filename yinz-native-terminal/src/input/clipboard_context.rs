//! The desktop context a Linux window's clipboard is bound to: winit's chosen backend, the
//! display its own connection reaches, and on Wayland the sole seat. Nothing here re-derives
//! the provider from the ambient environment; an ambiguous context is refused, never guessed.
use super::clipboard_helper::{Source, WaylandSeat};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    os::fd::BorrowedFd,
    path::{Path, PathBuf},
};
use yinz_runtime::errors::prelude::*;

/// ext-data-control-v1, which always carries PRIMARY.
pub(crate) const EXT_DATA_CONTROL: &str = "ext_data_control_manager_v1";
/// wlr-data-control-unstable-v1, which carries PRIMARY from version 2.
pub(crate) const ZWLR_DATA_CONTROL: &str = "zwlr_data_control_manager_v1";

/// Where the window's clipboard is served and read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "backend")]
pub enum DesktopContext {
    X11 {
        /// A DISPLAY value that reaches the window's X server.
        display: String,
    },
    Wayland {
        /// The absolute path of the compositor socket the window is connected to.
        socket: PathBuf,
        seat: WaylandSeat,
        /// Whether the compositor's data-control protocol carries PRIMARY.
        primary: bool,
    },
}

impl DesktopContext {
    /// The isolated reader's provider for this context.
    pub(crate) fn source(&self) -> Source {
        match self {
            Self::X11 { display } => Source::X11(display.into()),
            Self::Wayland { socket, .. } => Source::Wayland(socket.clone()),
        }
    }

    pub(crate) fn seat(&self) -> Option<&WaylandSeat> {
        match self {
            Self::X11 { .. } => None,
            Self::Wayland { seat, .. } => Some(seat),
        }
    }

    pub(crate) fn primary_supported(&self) -> bool {
        match self {
            Self::X11 { .. } => true,
            Self::Wayland { primary, .. } => *primary,
        }
    }
}

/// The outcome of binding a window's clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Binding {
    Bound(DesktopContext),
    Refused(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowBackend {
    X11,
    Wayland,
}

/// The display variables as winit saw them, captured before the event loop is built.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DisplayEnv {
    pub display: Option<OsString>,
    pub wayland_display: Option<OsString>,
    pub runtime_dir: Option<OsString>,
    pub wayland_socket: Option<OsString>,
}

impl DisplayEnv {
    pub(crate) fn capture() -> Self {
        Self {
            display: std::env::var_os("DISPLAY"),
            wayland_display: std::env::var_os("WAYLAND_DISPLAY"),
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR"),
            wayland_socket: std::env::var_os("WAYLAND_SOCKET"),
        }
    }

    /// The compositor socket libwayland connects to for this environment.
    fn wayland_path(&self) -> Option<PathBuf> {
        let name = PathBuf::from(
            self.wayland_display
                .clone()
                .unwrap_or_else(|| "wayland-0".into()),
        );
        if name.is_absolute() {
            Some(name)
        } else {
            Some(PathBuf::from(self.runtime_dir.clone()?).join(name))
        }
    }
}

/// The address the window's display connection is connected to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Peer {
    Path(PathBuf),
    Abstract(Vec<u8>),
    Unnamed,
    /// A TCP display: not a Unix socket.
    Network,
}

/// One global the compositor advertises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Global {
    pub interface: String,
    pub name: u32,
    pub version: u32,
}

/// What a registry probe of the window's own Wayland connection found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WaylandGlobals {
    pub globals: Vec<Global>,
    /// The name of the seat when exactly one was bound.
    pub seat_name: Option<String>,
}

/// Bind from the window's backend, its connection's peer, the startup environment and, on
/// Wayland, the registry of the window's own connection.
pub(crate) fn derive(
    backend: WindowBackend,
    peer: Result<Peer>,
    env: &DisplayEnv,
    wayland: Option<Result<WaylandGlobals>>,
) -> Binding {
    let peer = match peer {
        Ok(peer) => peer,
        Err(error) => return Binding::Refused(format!("{error:#}")),
    };
    match backend {
        WindowBackend::X11 => x11(peer, env),
        WindowBackend::Wayland => match wayland {
            Some(Ok(globals)) => self::wayland(peer, env, &globals),
            Some(Err(error)) => Binding::Refused(format!(
                "could not list the compositor's globals: {error:#}"
            )),
            None => Binding::Refused("no registry probe of the window's connection".into()),
        },
    }
}

fn x11(peer: Peer, env: &DisplayEnv) -> Binding {
    let Some(snapshot) = env.display.as_ref().and_then(|value| value.to_str()) else {
        return Binding::Refused("the window's X11 display was not named by DISPLAY".into());
    };
    let socket = match &peer {
        Peer::Path(path) => x11_socket_number(path.as_os_str().as_encoded_bytes()),
        Peer::Abstract(name) => x11_socket_number(name),
        Peer::Network => {
            // winit connected over TCP with exactly this value.
            return match parse_display(snapshot) {
                Some((host, _)) if !host.is_empty() && host != "unix" => {
                    Binding::Bound(DesktopContext::X11 {
                        display: snapshot.to_owned(),
                    })
                },
                _ => Binding::Refused(format!(
                    "the X11 connection is not local but DISPLAY is {snapshot:?}"
                )),
            };
        },
        Peer::Unnamed => None,
    };
    let Some(number) = socket else {
        return Binding::Refused(format!(
            "the X11 connection reaches an unrecognized peer {peer:?}"
        ));
    };
    match parse_display(snapshot) {
        Some((host, display)) if (host.is_empty() || host == "unix") && display == number => {
            Binding::Bound(DesktopContext::X11 {
                display: format!(":{number}"),
            })
        },
        _ => Binding::Refused(format!(
            "the X11 connection reaches display :{number} but DISPLAY is {snapshot:?}"
        )),
    }
}

/// `/tmp/.X11-unix/XN` names local display N.
fn x11_socket_number(address: &[u8]) -> Option<u32> {
    let digits = address.strip_prefix(b"/tmp/.X11-unix/X")?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// `host:display[.screen]`.
fn parse_display(value: &str) -> Option<(&str, u32)> {
    let (host, rest) = value.rsplit_once(':')?;
    let display = rest.split_once('.').map_or(rest, |(display, _)| display);
    if display.is_empty() || !display.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((host, display.parse().ok()?))
}

fn same_path(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

fn wayland(peer: Peer, env: &DisplayEnv, globals: &WaylandGlobals) -> Binding {
    if env.wayland_socket.is_some() {
        return Binding::Refused(
            "the window inherited its Wayland connection (WAYLAND_SOCKET), so no other client \
             can reach the same compositor"
                .into(),
        );
    }
    let Peer::Path(socket) = peer else {
        return Binding::Refused(format!(
            "the Wayland connection reaches an unnamed peer {peer:?}"
        ));
    };
    match env.wayland_path() {
        Some(expected) if same_path(&expected, &socket) => {},
        expected => {
            return Binding::Refused(format!(
                "the Wayland connection reaches {} but the environment names {:?}",
                socket.display(),
                expected
            ))
        },
    }
    let mut seats = globals
        .globals
        .iter()
        .filter(|global| global.interface == "wl_seat");
    let seat = match (seats.next(), seats.next()) {
        (Some(seat), None) => seat,
        (None, _) => return Binding::Refused("the compositor offers no seat".into()),
        (Some(_), Some(_)) => {
            return Binding::Refused(
                "the compositor offers several seats, so the clipboard seat is ambiguous".into(),
            )
        },
    };
    if seat.version < 2 {
        return Binding::Refused("the compositor's seat does not report its name".into());
    }
    let Some(name) = globals.seat_name.clone() else {
        return Binding::Refused("the compositor's seat has no name".into());
    };
    let ext = globals
        .globals
        .iter()
        .any(|global| global.interface == EXT_DATA_CONTROL);
    let zwlr = globals
        .globals
        .iter()
        .filter(|global| global.interface == ZWLR_DATA_CONTROL)
        .map(|global| global.version)
        .max();
    if !ext && zwlr.is_none() {
        return Binding::Refused("compositor offers no data-control protocol".into());
    }
    Binding::Bound(DesktopContext::Wayland {
        socket,
        seat: WaylandSeat {
            global: seat.name,
            name,
        },
        primary: ext || zwlr.is_some_and(|version| version >= 2),
    })
}

/// The address the connected socket `fd` reaches.
pub(crate) fn peer_of(fd: BorrowedFd<'_>) -> Result<Peer> {
    use nix::sys::socket::{
        getpeername, getsockname, AddressFamily, SockaddrLike, SockaddrStorage,
    };
    use std::os::fd::AsRawFd;
    let local: SockaddrStorage =
        getsockname(fd.as_raw_fd()).context("inspect the display connection")?;
    if local.family() != Some(AddressFamily::Unix) {
        return Ok(Peer::Network);
    }
    let peer: nix::sys::socket::UnixAddr =
        getpeername(fd.as_raw_fd()).context("read the display connection's peer")?;
    if let Some(path) = peer.path() {
        return Ok(Peer::Path(path.to_owned()));
    }
    if let Some(name) = peer.as_abstract() {
        return Ok(Peer::Abstract(name.to_owned()));
    }
    Ok(Peer::Unnamed)
}

/// Lists the globals of `connection`, the window's own Wayland connection, and the name of
/// its seat when there is exactly one, on a private event queue.
pub(crate) fn probe_wayland(connection: &wayland_client::Connection) -> Result<WaylandGlobals> {
    use wayland_client::{
        globals::{registry_queue_init, GlobalListContents},
        protocol::{wl_registry, wl_seat},
        Connection, Dispatch, QueueHandle,
    };
    #[derive(Default)]
    struct Probe(Option<String>);
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_seat::WlSeat, ()> for Probe {
        fn event(
            state: &mut Self,
            _: &wl_seat::WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Name { name } = event {
                state.0 = Some(name);
            }
        }
    }
    let (globals, mut queue) =
        registry_queue_init::<Probe>(connection).context("query the Wayland registry")?;
    let list: Vec<Global> = globals.contents().with_list(|list| {
        list.iter()
            .map(|global| Global {
                interface: global.interface.clone(),
                name: global.name,
                version: global.version,
            })
            .collect()
    });
    let mut seats = list.iter().filter(|global| global.interface == "wl_seat");
    let mut probe = Probe::default();
    if let (Some(seat), None) = (seats.next(), seats.next())
        && seat.version >= 2
    {
        let _seat =
            globals
                .registry()
                .bind::<wl_seat::WlSeat, _, _>(seat.name, 2, &queue.handle(), ());
        queue
            .roundtrip(&mut probe)
            .context("read the Wayland seat name")?;
    }
    Ok(WaylandGlobals {
        globals: list,
        seat_name: probe.0,
    })
}

/// Bind the clipboard of a window whose event loop is `event_loop`. Also returns the display
/// server behind the window's own connection, from `SO_PEERCRED` on the descriptor this
/// already inspects, without a protocol round trip. `None` (TCP, an unnamed peer, another pid
/// namespace or an unreadable start time) makes the window ineligible for a publisher lease
/// and changes nothing else.
pub(crate) fn bind_window(
    event_loop: &winit::event_loop::ActiveEventLoop,
    env: &DisplayEnv,
) -> (
    Binding,
    Option<crate::input::clipboard_publisher::lease::ProcessIdentity>,
) {
    use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    let backend = if winit::platform::x11::ActiveEventLoopExtX11::is_x11(event_loop) {
        WindowBackend::X11
    } else {
        WindowBackend::Wayland
    };
    let handle = match event_loop.display_handle() {
        Ok(handle) => handle.as_raw(),
        Err(error) => {
            return (
                Binding::Refused(format!("no display handle: {error}")),
                None,
            )
        },
    };
    match (backend, handle) {
        (WindowBackend::Wayland, RawDisplayHandle::Wayland(handle)) => {
            // SAFETY: the display comes from the live event loop and is used synchronously
            // before this returns, while winit keeps it connected. A foreign-display backend
            // never disconnects the display when dropped.
            let backend = unsafe {
                wayland_backend::sys::client::Backend::from_foreign_display(
                    handle.display.as_ptr().cast(),
                )
            };
            let connection = wayland_client::Connection::from_backend(backend);
            let display = connection.backend();
            let fd = display.poll_fd();
            let peer = peer_of(fd);
            let server = crate::input::clipboard_publisher::display_server_of(fd);
            let globals = probe_wayland(&connection);
            (
                derive(WindowBackend::Wayland, peer, env, Some(globals)),
                server,
            )
        },
        (WindowBackend::X11, RawDisplayHandle::Xlib(handle)) => {
            let Some(display) = handle.display else {
                return (
                    Binding::Refused("winit exposed no Xlib display".into()),
                    None,
                );
            };
            match xlib_fd(display) {
                Ok(fd) => {
                    // SAFETY: the descriptor stays open for as long as winit's display, which
                    // outlives this synchronous inspection.
                    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
                    let server = crate::input::clipboard_publisher::display_server_of(fd);
                    (derive(WindowBackend::X11, peer_of(fd), env, None), server)
                },
                Err(error) => (derive(WindowBackend::X11, Err(error), env, None), None),
            }
        },
        (_, other) => (
            Binding::Refused(format!("unexpected display handle {other:?}")),
            None,
        ),
    }
}

fn xlib_fd(display: std::ptr::NonNull<std::ffi::c_void>) -> Result<std::os::fd::RawFd> {
    let xlib = x11_dl::xlib::Xlib::open().context("load Xlib for the window's display")?;
    // SAFETY: winit's live Xlib display; XConnectionNumber only reads its descriptor.
    let fd = unsafe { (xlib.XConnectionNumber)(display.as_ptr().cast()) };
    anyhow::ensure!(
        fd >= 0,
        "the window's X11 display has no connection descriptor"
    );
    Ok(fd)
}

#[cfg(test)]
#[path = "unit/clipboard_context_tests.rs"]
mod tests;
