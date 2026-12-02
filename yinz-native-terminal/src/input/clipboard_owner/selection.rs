//! Bounded clipboard reads for the isolated capture process. The ownership helper never
//! waits on a different application's selection transfer.
use super::{remaining, wait_readable, MAX_RESUME_BYTES};
use crate::resume::ClipboardText;
use std::{
    io::Read,
    os::fd::AsFd,
    time::{Duration, Instant},
};
use wl_clipboard_rs::paste::{get_contents, ClipboardType, Error as WaylandError, MimeType, Seat};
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

pub(super) fn capture(deadline: Instant) -> (ClipboardText, ClipboardText) {
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && wl_clipboard_rs::utils::is_primary_selection_supported().is_ok()
    {
        return (
            wayland(ClipboardType::Regular, deadline),
            wayland(ClipboardType::Primary, deadline),
        );
    }
    match X11::connect() {
        Ok(reader) => (
            reader
                .read(reader.regular, deadline)
                .unwrap_or(ClipboardText::Indeterminate),
            reader
                .read(AtomEnum::PRIMARY.into(), deadline)
                .unwrap_or(ClipboardText::Indeterminate),
        ),
        Err(_) => (ClipboardText::Indeterminate, ClipboardText::Indeterminate),
    }
}

fn wayland(selection: ClipboardType, deadline: Instant) -> ClipboardText {
    match get_contents(selection, Seat::Unspecified, MimeType::Text) {
        Ok((pipe, _)) => {
            read_pipe(pipe, deadline, MAX_RESUME_BYTES).unwrap_or(ClipboardText::Indeterminate)
        },
        Err(WaylandError::ClipboardEmpty) => ClipboardText::Absent,
        Err(WaylandError::PrimarySelectionUnsupported) => ClipboardText::Unsupported,
        Err(_) => ClipboardText::Indeterminate,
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

    fn read(&self, selection: Atom, deadline: Instant) -> Result<ClipboardText> {
        let owner = self
            .connection
            .get_selection_owner(selection)
            .context("query X11 selection owner")?
            .reply()
            .context("read X11 selection owner")?;
        if owner.owner == x11rb::NONE {
            return Ok(ClipboardText::Absent);
        }
        for target in self.targets {
            if let Some(bytes) = self.convert(selection, target, deadline)? {
                return Ok(bytes);
            }
        }
        Ok(ClipboardText::Indeterminate)
    }

    fn convert(
        &self,
        selection: Atom,
        target: Atom,
        deadline: Instant,
    ) -> Result<Option<ClipboardText>> {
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
        let mut incremental = false;
        let mut bytes = Vec::new();
        loop {
            let remaining = remaining(deadline)?;
            match self
                .connection
                .poll_for_event()
                .context("poll X11 clipboard events")?
            {
                Some(Event::SelectionNotify(event))
                    if !incremental
                        && event.requestor == self.window
                        && event.selection == selection
                        && event.target == target =>
                {
                    if event.property == x11rb::NONE {
                        return Ok(None);
                    }
                    anyhow::ensure!(
                        event.property == self.property,
                        "unexpected X11 clipboard property"
                    );
                    let reply = self.property(MAX_RESUME_BYTES)?;
                    incremental = reply.type_ == self.incr;
                    if incremental {
                        let announced = reply.value32().and_then(|mut values| values.next());
                        if announced.is_some_and(|size| size as usize > MAX_RESUME_BYTES) {
                            return Ok(Some(ClipboardText::TooLarge));
                        }
                    } else {
                        return Ok(Some(text_reply(reply, target, MAX_RESUME_BYTES)));
                    }
                },
                Some(Event::PropertyNotify(event))
                    if incremental
                        && event.window == self.window
                        && event.atom == self.property
                        && event.state == Property::NEW_VALUE =>
                {
                    let available = MAX_RESUME_BYTES - bytes.len();
                    let reply = self.property(available)?;
                    if reply.bytes_after > 0 || reply.value.len() > available {
                        return Ok(Some(ClipboardText::TooLarge));
                    }
                    anyhow::ensure!(reply.format == 8, "unexpected X11 clipboard chunk type");
                    if reply.value.is_empty() {
                        return Ok(Some(decode_x11(bytes, target)));
                    }
                    bytes.extend_from_slice(&reply.value);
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

fn text_reply(reply: xproto::GetPropertyReply, target: Atom, maximum: usize) -> ClipboardText {
    if reply.bytes_after > 0 || reply.value.len() > maximum {
        ClipboardText::TooLarge
    } else if reply.format != 8 {
        ClipboardText::Indeterminate
    } else {
        decode_x11(reply.value, target)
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
