//! Bounded clipboard reads for the isolated capture process. The ownership helper never
//! waits on a different application's selection transfer.
use super::{remaining, Mode, Source, WaylandSeat, MAX_RESUME_BYTES};
use crate::resume::ClipboardText;
use std::{
    io::Read,
    os::fd::AsFd,
    time::{Duration, Instant},
};
use wl_clipboard_rs::paste::{
    get_contents, get_mime_types_ordered, ClipboardType, Error as WaylandError, MimeType, Seat,
};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            self, Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, Property, Window,
            WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
};
use yinz_runtime::errors::prelude::*;

fn wait_readable(stream: &impl AsFd, duration: Duration) -> Result<bool> {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    let mut descriptors = [PollFd::new(stream.as_fd(), PollFlags::POLLIN)];
    let timeout = PollTimeout::try_from(duration).context("encode clipboard channel wait")?;
    match poll(&mut descriptors, timeout) {
        Ok(count) => Ok(count > 0),
        Err(nix::errno::Errno::EINTR) => Ok(false),
        Err(error) => Err(error).context("wait on private clipboard channel"),
    }
}

pub(super) fn capture(
    source: Source,
    seat: Option<&WaylandSeat>,
    mode: Mode,
    deadline: Instant,
) -> ClipboardText {
    let primary = matches!(mode, Mode::Primary | Mode::PastePrimary);
    let paste = matches!(mode, Mode::PasteRegular | Mode::PastePrimary);
    match source {
        Source::X11(_) => X11::connect()
            .and_then(|reader| {
                reader.read(
                    if primary {
                        AtomEnum::PRIMARY.into()
                    } else {
                        reader.regular
                    },
                    paste,
                    deadline,
                )
            })
            .unwrap_or(ClipboardText::Indeterminate),
        Source::Wayland(_) => {
            let Some(seat) = seat else {
                return ClipboardText::Indeterminate;
            };
            wayland(
                seat,
                if primary {
                    ClipboardType::Primary
                } else {
                    ClipboardType::Regular
                },
                paste,
                deadline,
            )
        },
        Source::Unknown => ClipboardText::Indeterminate,
    }
}

// arboard reads an unspecified seat. Only a sole named seat can identify the
// same offer unambiguously. Request that exact seat on the transfer connection.
pub(super) fn only_wayland_seat() -> Option<WaylandSeat> {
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
    let connection = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<Probe>(&connection).ok()?;
    let global = globals.contents().with_list(|list| {
        unique_seat(
            list.iter()
                .filter(|entry| entry.interface == "wl_seat")
                .map(|entry| (entry.name, entry.version)),
        )
    })?;
    if global.1 < 2 {
        return None;
    }
    let _seat = globals
        .registry()
        .bind::<wl_seat::WlSeat, _, _>(global.0, 2, &queue.handle(), ());
    let mut probe = Probe::default();
    queue.roundtrip(&mut probe).ok()?;
    Some(WaylandSeat {
        global: global.0,
        name: probe.0?,
    })
}

fn unique_seat<T>(mut seats: impl Iterator<Item = T>) -> Option<T> {
    let first = seats.next()?;
    seats.next().is_none().then_some(first)
}

fn wayland(
    seat: &WaylandSeat,
    selection: ClipboardType,
    paste: bool,
    deadline: Instant,
) -> ClipboardText {
    // Request the pinned name on the offer connection and verify that its registry
    // global still identifies the sole seat, even if a hotplug reused the name.
    let pinned = Seat::Specific(&seat.name);
    let transfer = read_wayland_offer(
        paste,
        deadline,
        || get_mime_types_ordered(selection, pinned),
        |mime| {
            get_contents(selection, pinned, MimeType::Specific(mime))
                .map(|(pipe, mime)| wayland_text(pipe, &mime, paste, deadline))
        },
    );
    let result = match transfer {
        Ok(text) => text,
        Err(WaylandError::ClipboardEmpty) => ClipboardText::Absent,
        Err(WaylandError::PrimarySelectionUnsupported) => ClipboardText::Unsupported,
        Err(_) => ClipboardText::Indeterminate,
    };
    if only_wayland_seat().as_ref() == Some(seat) {
        result
    } else {
        ClipboardText::Indeterminate
    }
}

fn read_wayland_offer(
    paste: bool,
    deadline: Instant,
    mut list: impl FnMut() -> Result<Vec<String>, WaylandError>,
    mut receive: impl FnMut(&str) -> Result<ClipboardText, WaylandError>,
) -> Result<ClipboardText, WaylandError> {
    while Instant::now() < deadline {
        let offers = list()?;
        let mime = wayland_text_offer(&offers, paste).ok_or(WaylandError::NoMimeType)?;
        if Instant::now() >= deadline {
            break;
        }
        // wl-clipboard obtains a fresh offer for the transfer. If the type we
        // just saw has disappeared, choose again from the replacement offer.
        match receive(mime) {
            Err(WaylandError::NoMimeType) => continue,
            result => return result,
        }
    }
    Ok(ClipboardText::Indeterminate)
}

fn wayland_text_offer(offers: &[String], paste: bool) -> Option<&str> {
    // Keep wl-clipboard's preferred text types, then the provider's order among
    // the remaining encodings we can actually decode.
    offers
        .iter()
        .map(String::as_str)
        .filter(|mime| wayland_utf8(mime, paste))
        .min_by_key(|mime| match *mime {
            "text/plain;charset=utf-8" => 0,
            "UTF8_STRING" => 1,
            _ => 2,
        })
}

fn wayland_text(
    pipe: impl Read + AsFd,
    mime: &str,
    paste: bool,
    deadline: Instant,
) -> ClipboardText {
    if wayland_utf8(mime, paste) {
        read_pipe(pipe, deadline, MAX_RESUME_BYTES).unwrap_or(ClipboardText::Indeterminate)
    } else {
        ClipboardText::Indeterminate
    }
}

fn wayland_utf8(mime: &str, paste: bool) -> bool {
    if mime == "UTF8_STRING" || paste && matches!(mime, "TEXT" | "STRING") {
        return true;
    }
    let Ok(offer) = mime.parse::<mime::Mime>() else {
        return false;
    };
    let fallback = paste && wl_clipboard_rs::utils::is_text(mime);
    let mut charsets = offer.params().filter(|(key, _)| *key == mime::CHARSET);
    match charsets.next() {
        Some((_, encoding)) => {
            (offer.type_() == mime::TEXT || fallback)
                && encoding == mime::UTF_8
                && charsets.next().is_none()
        },
        None => offer == mime::TEXT_PLAIN || fallback,
    }
}

fn as_text(bytes: Vec<u8>) -> ClipboardText {
    String::from_utf8(bytes).map_or(ClipboardText::Indeterminate, ClipboardText::Text)
}

fn read_pipe(
    mut pipe: impl Read + AsFd,
    deadline: Instant,
    maximum: usize,
) -> Result<ClipboardText> {
    let flags = nix::fcntl::fcntl(&pipe, nix::fcntl::FcntlArg::F_GETFL)
        .context("read clipboard pipe flags")?;
    nix::fcntl::fcntl(
        &pipe,
        nix::fcntl::FcntlArg::F_SETFL(
            nix::fcntl::OFlag::from_bits_truncate(flags) | nix::fcntl::OFlag::O_NONBLOCK,
        ),
    )
    .context("make clipboard pipe reads nonblocking")?;
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        if !wait_readable(&pipe, remaining(deadline)?)? {
            continue;
        }
        match pipe.read(&mut chunk) {
            Ok(0) => return Ok(as_text(bytes)),
            Ok(count) if count <= maximum - bytes.len() => bytes.extend_from_slice(&chunk[..count]),
            Ok(_) => return Ok(ClipboardText::TooLarge),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {},
            Err(error) => return Err(error).context("read clipboard selection pipe"),
        }
    }
}

struct X11 {
    connection: RustConnection,
    window: Window,
    regular: Atom,
    property: Atom,
    incr: Atom,
    targets: [Atom; 6],
}

impl X11 {
    fn connect() -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(None).context("connect bounded clipboard reader to X11")?;
        let window = connection
            .generate_id()
            .context("allocate X11 clipboard request window")?;
        let root = connection.setup().roots[screen].root;
        connection
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .context("create X11 clipboard request window")?
            .check()
            .context("initialize X11 clipboard request window")?;
        let atom = |name: &[u8]| -> Result<Atom> {
            Ok(connection
                .intern_atom(false, name)
                .context("request clipboard atom")?
                .reply()
                .context("read clipboard atom")?
                .atom)
        };
        let regular = atom(b"CLIPBOARD")?;
        let property = atom(b"YINZ_NATIVE_CLIPBOARD_CAPTURE")?;
        let incr = atom(b"INCR")?;
        let targets = [
            atom(b"UTF8_STRING")?,
            atom(b"text/plain;charset=utf-8")?,
            atom(b"text/plain;charset=UTF-8")?,
            AtomEnum::STRING.into(),
            atom(b"TEXT")?,
            atom(b"text/plain")?,
        ];
        Ok(Self {
            connection,
            window,
            regular,
            property,
            incr,
            targets,
        })
    }

    fn read(&self, selection: Atom, paste: bool, deadline: Instant) -> Result<ClipboardText> {
        let owner = self
            .connection
            .get_selection_owner(selection)
            .context("query X11 selection owner")?
            .reply()
            .context("read X11 selection owner")?;
        if owner.owner == x11rb::NONE {
            return Ok(ClipboardText::Absent);
        }
        read_targets(self.targets, |target| {
            self.convert(selection, target, paste, deadline)
        })
    }

    fn convert(
        &self,
        selection: Atom,
        target: Atom,
        paste: bool,
        deadline: Instant,
    ) -> Result<Conversion> {
        self.connection
            .delete_property(self.window, self.property)
            .context("clear X11 clipboard request property")?;
        self.connection
            .convert_selection(
                self.window,
                selection,
                target,
                self.property,
                x11rb::CURRENT_TIME,
            )
            .context("request X11 clipboard conversion")?;
        self.connection
            .flush()
            .context("flush X11 clipboard request")?;
        // Default paste also accepts matching TEXT and text/plain replies as strict UTF-8.
        let [utf8, lower, upper, ..] = self.targets;
        let encodings = [utf8, lower, upper, target];
        let utf8 = if paste {
            &encodings[..]
        } else {
            &encodings[..3]
        };
        let mut transfer = PropertyText::default();
        loop {
            let remaining = remaining(deadline)?;
            match self
                .connection
                .poll_for_event()
                .context("poll X11 clipboard events")?
            {
                Some(Event::SelectionNotify(event))
                    if transfer.minimum_bytes.is_none()
                        && event.requestor == self.window
                        && event.selection == selection
                        && event.target == target =>
                {
                    if event.property == x11rb::NONE {
                        return Ok(Conversion::Refused);
                    }
                    anyhow::ensure!(
                        event.property == self.property,
                        "unexpected X11 clipboard property"
                    );
                    let reply = self.property(MAX_RESUME_BYTES)?;
                    if let Some(outcome) = transfer.start(reply, self.incr, utf8) {
                        return Ok(outcome);
                    }
                },
                Some(Event::PropertyNotify(event))
                    if transfer.minimum_bytes.is_some()
                        && event.window == self.window
                        && event.atom == self.property
                        && event.state == Property::NEW_VALUE =>
                {
                    let available = MAX_RESUME_BYTES - transfer.bytes.len();
                    let reply = self.property(available)?;
                    let finished = reply.value.is_empty();
                    // Once INCR began, the shared property may still receive this
                    // owner's chunks, so no other target is requested.
                    if let Some(text) = transfer.accept(reply, utf8, finished) {
                        return Ok(Conversion::Done(text));
                    }
                },
                Some(_) => {},
                None => std::thread::sleep(remaining.min(Duration::from_millis(1))),
            }
        }
    }

    fn property(&self, maximum: usize) -> Result<xproto::GetPropertyReply> {
        // X11 counts lengths in 32-bit units. Read one extra unit so we can distinguish
        // exact-limit content from an oversized offer without accumulating beyond the cap.
        let words = (maximum / 4 + 1) as u32;
        self.connection
            .get_property(true, self.window, self.property, AtomEnum::ANY, 0, words)
            .context("request bounded X11 clipboard property")?
            .reply()
            .context("read bounded X11 clipboard property")
    }
}

/// The outcome of one X11 target conversion.
enum Conversion {
    Done(ClipboardText),
    /// The owner refused this target with property NONE.
    Refused,
    /// The owner answered with one complete, non-INCR property that had the wrong
    /// type or undecodable text. It was deleted, so nothing more can arrive for it.
    Unsupported,
}

/// Try targets in preference order. Only a refused or completely read unsupported
/// conversion moves on to the next target.
fn read_targets(
    targets: impl IntoIterator<Item = Atom>,
    mut convert: impl FnMut(Atom) -> Result<Conversion>,
) -> Result<ClipboardText> {
    for target in targets {
        match convert(target)? {
            Conversion::Done(text) => return Ok(text),
            Conversion::Refused | Conversion::Unsupported => {},
        }
    }
    Ok(ClipboardText::Indeterminate)
}

#[derive(Default)]
struct PropertyText {
    bytes: Vec<u8>,
    encoding: Option<Atom>,
    minimum_bytes: Option<usize>,
}

impl PropertyText {
    /// Start a transfer from the first property. `None` means an INCR transfer began.
    fn start(
        &mut self,
        reply: xproto::GetPropertyReply,
        incr: Atom,
        utf8: &[Atom],
    ) -> Option<Conversion> {
        let done = |text| Some(Conversion::Done(text));
        if reply.type_ != incr {
            let complete = reply.bytes_after == 0;
            return match self.accept(reply, utf8, true)? {
                ClipboardText::Indeterminate if complete => Some(Conversion::Unsupported),
                text => done(text),
            };
        }
        let Some(minimum) = reply.value32().and_then(|mut values| values.next()) else {
            return done(ClipboardText::Indeterminate);
        };
        if reply.value.len() != 4 || reply.bytes_after != 0 {
            return done(ClipboardText::Indeterminate);
        }
        if minimum as usize > MAX_RESUME_BYTES {
            return done(ClipboardText::TooLarge);
        }
        self.minimum_bytes = Some(minimum as usize);
        None
    }

    fn accept(
        &mut self,
        reply: xproto::GetPropertyReply,
        utf8: &[Atom],
        finished: bool,
    ) -> Option<ClipboardText> {
        let encoding = reply.type_;
        if reply.format != 8
            || !(encoding == u32::from(AtomEnum::STRING) || utf8.contains(&encoding))
            || self.encoding.is_some_and(|old| old != encoding)
        {
            return Some(ClipboardText::Indeterminate);
        }
        if reply.bytes_after > 0 || reply.value.len() > MAX_RESUME_BYTES - self.bytes.len() {
            return Some(ClipboardText::TooLarge);
        }
        self.encoding = Some(encoding);
        self.bytes.extend(reply.value);
        finished.then(|| {
            if self.minimum_bytes.is_some_and(|min| self.bytes.len() < min) {
                ClipboardText::Indeterminate
            } else {
                decode_x11(std::mem::take(&mut self.bytes), encoding)
            }
        })
    }
}

fn decode_x11(bytes: Vec<u8>, target: Atom) -> ClipboardText {
    if target == u32::from(AtomEnum::STRING) {
        // Convert Latin-1 only when the UTF-8 expansion still fits the input budget.
        let size = bytes.len() + bytes.iter().filter(|byte| **byte >= 128).count();
        if size > MAX_RESUME_BYTES {
            ClipboardText::TooLarge
        } else {
            ClipboardText::Text(bytes.into_iter().map(char::from).collect())
        }
    } else {
        as_text(bytes)
    }
}

#[cfg(test)]
#[path = "../../unit/clipboard_capture.rs"]
mod tests;

#[cfg(test)]
#[path = "../../unit/clipboard_desktop.rs"]
mod desktop_tests;
