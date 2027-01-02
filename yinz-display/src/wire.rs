//! What a window and `yinz open` tell each other about an app, over a local socket.
//!
//! Each packet is one message. The app greets every connection with the version that it speaks,
//! and the window decides whether to go on. The greeting never changes, so that any two versions
//! can tell each other apart.
use crate::{
    input::{Cursor, Input, Modifiers, Unit},
    picture::MAX_SIDE,
    record::Record,
    Picture,
};
use anyhow::{bail, ensure, Context};
use smithay::input::pointer::CursorIcon;
use smithay::reexports::rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    fs::{fcntl_add_seals, fcntl_get_seals, memfd_create, MemfdFlags, SealFlags},
    io::Errno,
    net::{
        recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
        SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
    },
};
use std::{
    fs::File,
    io::{IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::FileExt,
    },
};
use yinz_key_codec::keys::BareKey;

/// The version of the messages after the greeting. An app keeps its version when Yinz is
/// updated, so a window that stops speaking this one leaves running apps behind.
///
/// [`Request::Opened`], [`Request::Close`] and [`Update::Settled`] came later. Only an app outside
/// any pane and its windows use them, and no such app is older.
///
/// Pointer input came later still, and an older app would end the connection over it. So an app
/// says in its greeting that it takes the pointer, which older windows do not read. The cursor
/// goes only to a window that has sent pointer input. Keys came after the pointer, and the greeting
/// says in the same way whether the app takes them.
pub(crate) const VERSION: u32 = 1;
const GREETING: [u8; 8] = *b"yinz-app";
/// The app takes pointer input. This is a bit of the number after the version.
const TAKES_POINTER: u32 = 1;
/// The app takes keys.
const TAKES_KEYS: u32 = 2;
/// What the system needs to pass one file.
const FILE_SPACE: usize = smithay::reexports::rustix::cmsg_space!(ScmRights(1));
/// The names in a record are those of files and SSH hosts, which are short.
const LONGEST_RECORD: usize = 16 * 1024;
/// A kind and three numbers.
const MESSAGE: usize = 1 + 3 * 4;
/// Positions and distances in pixels are sent in parts of this size, as in Wayland.
const PIXEL_PARTS: f64 = 256.0;
/// Steps of a wheel are sent in parts of this size, as in Wayland.
const LINE_PARTS: f64 = 120.0;
/// What the third number of a wheel has besides the modifiers.
const WHEEL_LINES: u32 = 1 << 4;
const WHEEL_ENDED: u32 = 1 << 5;
/// The largest side of a cursor. Desktops draw them with up to 256 pixels.
pub(crate) const MAX_CURSOR_SIDE: usize = 512;
/// The cursors that have a name, in the order of Wayland's cursor shapes. A cursor is sent as
/// its place here, so new ones go to the end.
const ICONS: [CursorIcon; 36] = [
    CursorIcon::Default,
    CursorIcon::ContextMenu,
    CursorIcon::Help,
    CursorIcon::Pointer,
    CursorIcon::Progress,
    CursorIcon::Wait,
    CursorIcon::Cell,
    CursorIcon::Crosshair,
    CursorIcon::Text,
    CursorIcon::VerticalText,
    CursorIcon::Alias,
    CursorIcon::Copy,
    CursorIcon::Move,
    CursorIcon::NoDrop,
    CursorIcon::NotAllowed,
    CursorIcon::Grab,
    CursorIcon::Grabbing,
    CursorIcon::EResize,
    CursorIcon::NResize,
    CursorIcon::NeResize,
    CursorIcon::NwResize,
    CursorIcon::SResize,
    CursorIcon::SeResize,
    CursorIcon::SwResize,
    CursorIcon::WResize,
    CursorIcon::EwResize,
    CursorIcon::NsResize,
    CursorIcon::NeswResize,
    CursorIcon::NwseResize,
    CursorIcon::ColResize,
    CursorIcon::RowResize,
    CursorIcon::AllScroll,
    CursorIcon::ZoomIn,
    CursorIcon::ZoomOut,
    CursorIcon::DndAsk,
    CursorIcon::AllResize,
];

/// The number of the first key below. No character has one this large.
const FIRST_NAMED_KEY: u32 = 0x11_0000;
/// The keys that type no character, and then the function keys. A key is sent as its place here,
/// so the list stays as it is.
const NAMED_KEYS: [BareKey; 20] = [
    BareKey::PageDown,
    BareKey::PageUp,
    BareKey::Left,
    BareKey::Down,
    BareKey::Up,
    BareKey::Right,
    BareKey::Home,
    BareKey::End,
    BareKey::Backspace,
    BareKey::Delete,
    BareKey::Insert,
    BareKey::Tab,
    BareKey::Esc,
    BareKey::Enter,
    BareKey::CapsLock,
    BareKey::ScrollLock,
    BareKey::NumLock,
    BareKey::PrintScreen,
    BareKey::Pause,
    BareKey::Menu,
];

/// The space that a pane has for its app.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct View {
    /// In pixels.
    pub width: u32,
    pub height: u32,
    /// What the user types goes to this pane.
    pub focused: bool,
}

/// From the window to the app.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Request {
    /// The pane is visible. The window gets the app if no other window shows it.
    Show(View),
    /// The pane is not visible, so the app has nothing to draw for.
    Hide,
    /// The last picture is on the screen, or was taken back before. The app can draw the next
    /// one. Each picture is answered once.
    Presented,
    /// The user is in this window, so it gets the app from the one that has it.
    Take,
    /// The window that started the app is done with opening a pane for it.
    Opened,
    /// The app has no pane any more, so it has to close.
    Close,
    /// What the pointer does. Only for an app that takes it.
    Input(Input),
    /// The user typed this whole key for the app. Only for an app that takes keys.
    Key(BareKey, Modifiers),
}

/// From the app to the window.
#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Update {
    Picture(Picture),
    /// The app has no window, or an empty one, or another window of Yinz shows it.
    NoPicture,
    /// No window is opening a pane for the app any more. Sent once to each window.
    Settled,
    /// What the pointer looks like over the app. Only for a window that sends pointer input.
    Cursor(Cursor),
}

/// What an app says about itself first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Greeting {
    pub(crate) version: u32,
    pub(crate) takes_pointer: bool,
    pub(crate) takes_keys: bool,
}

impl Greeting {
    /// That of this version.
    pub(crate) const OWN: Self = Self {
        version: VERSION,
        takes_pointer: true,
        takes_keys: true,
    };
}

/// Tell the process that is about to run an app which one it is. This comes before the greeting.
pub(crate) fn assign(socket: impl AsFd, record: &Record) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(record).context("describe an app")?;
    ensure!(
        bytes.len() <= LONGEST_RECORD,
        "a description of {} bytes",
        bytes.len()
    );
    send(socket, &bytes, None).context("describe the app to its process")
}

pub(crate) fn assignment(socket: impl AsFd) -> anyhow::Result<Record> {
    let packet = receive_up_to(LONGEST_RECORD, socket)
        .context("ask the window which app to run")?
        .context("the window is gone")?;
    serde_json::from_slice(&packet.bytes).context("read which app to run")
}

/// One packet, and the file that came with it.
pub(crate) struct Packet {
    bytes: Vec<u8>,
    file: Option<OwnedFd>,
}

/// Take the next packet. None once the other end is gone. Fails with `WOULDBLOCK` if there is
/// no packet yet.
pub(crate) fn receive(socket: impl AsFd) -> Result<Option<Packet>, Errno> {
    match receive_up_to(64, &socket) {
        // The other end left before it read everything. The system says so once, before what that
        // end sent.
        Err(Errno::CONNRESET) => receive_up_to(64, &socket),
        received => received,
    }
}

fn receive_up_to(longest: usize, socket: impl AsFd) -> Result<Option<Packet>, Errno> {
    let mut bytes = vec![0; longest];
    let mut space = [MaybeUninit::uninit(); FILE_SPACE];
    let mut files = RecvAncillaryBuffer::new(&mut space);
    let received = recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut bytes)],
        &mut files,
        RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
    )?;
    let file = files.drain().find_map(|message| match message {
        RecvAncillaryMessage::ScmRights(mut files) => files.next(),
        _ => None,
    });
    if received.bytes == 0 {
        return Ok(None);
    }
    if received.flags.contains(ReturnFlags::TRUNC) {
        return Err(Errno::MSGSIZE);
    }
    bytes.truncate(received.bytes);
    Ok(Some(Packet { bytes, file }))
}

/// Whether the other end keeps up. The system says so as long as at most a quarter of the space
/// for unread packets is in use. Input that is sent only then leaves the rest to everything that
/// cannot wait.
pub(crate) fn keeps_up(socket: impl AsFd) -> bool {
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    match poll(&mut [PollFd::new(&socket, PollFlags::OUT)], Some(&now)) {
        Ok(ready) => ready > 0,
        // Sending says what is wrong.
        Err(error) => error != Errno::INTR,
    }
}

/// Send one packet, or fail without waiting.
fn send(socket: impl AsFd, bytes: &[u8], file: Option<&File>) -> Result<(), Errno> {
    let mut space = [MaybeUninit::uninit(); FILE_SPACE];
    let mut files = SendAncillaryBuffer::new(&mut space);
    let file = file.map(|file| [file.as_fd()]);
    if let Some(file) = &file {
        files.push(SendAncillaryMessage::ScmRights(file));
    }
    sendmsg(
        socket,
        &[IoSlice::new(bytes)],
        &mut files,
        SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
    )?;
    Ok(())
}

fn message(kind: u8, numbers: [u32; 3]) -> [u8; MESSAGE] {
    let mut bytes = [kind; MESSAGE];
    for (bytes, number) in bytes[1..].as_chunks_mut::<4>().0.iter_mut().zip(numbers) {
        bytes.copy_from_slice(&number.to_le_bytes());
    }
    bytes
}

/// Tell a new connection which version the app speaks, and what else it can do.
pub(crate) fn greet(socket: impl AsFd, greeting: Greeting) -> Result<(), Errno> {
    let features = [
        (greeting.takes_pointer, TAKES_POINTER),
        (greeting.takes_keys, TAKES_KEYS),
    ];
    let features = features
        .into_iter()
        .filter(|(takes, _)| *takes)
        .fold(0, |all, (_, feature)| all | feature);
    let numbers = [greeting.version, features].map(u32::to_le_bytes);
    send(
        socket,
        &[GREETING.as_slice(), numbers.as_flattened()].concat(),
        None,
    )
}

impl Packet {
    fn message(&self) -> anyhow::Result<(u8, [u32; 3])> {
        ensure!(
            self.bytes.len() == MESSAGE,
            "a message of {} bytes",
            self.bytes.len()
        );
        let number = |at: usize| {
            let bytes = &self.bytes[1 + at * 4..][..4];
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        };
        Ok((self.bytes[0], [number(0), number(1), number(2)]))
    }

    /// What the app says about itself, if this is a greeting. An earlier version ends after its
    /// number, and a later one can add more.
    pub(crate) fn greeting(&self) -> Option<Greeting> {
        let (version, more) = self.bytes.strip_prefix(&GREETING)?.split_first_chunk()?;
        let features = more
            .first_chunk()
            .map_or(0, |bytes| u32::from_le_bytes(*bytes));
        Some(Greeting {
            version: u32::from_le_bytes(*version),
            takes_pointer: features & TAKES_POINTER != 0,
            takes_keys: features & TAKES_KEYS != 0,
        })
    }

    /// The memory of a picture with these sides, as a copy. The app can write to its own memory
    /// at any time, so nothing else here depends on that memory.
    fn picture(self, width: u32, height: u32, longest: usize) -> anyhow::Result<Picture> {
        let (width, height) = (width as usize, height as usize);
        let sides = 1..=longest;
        ensure!(
            sides.contains(&width) && sides.contains(&height),
            "a picture of {width}x{height} pixels"
        );
        let file = File::from(self.file.context("a picture without its memory")?);
        let seals = fcntl_get_seals(&file).context("read the seals of a picture")?;
        ensure!(
            seals.contains(SealFlags::SHRINK),
            "a picture that can become shorter"
        );
        let mut pixels = vec![0_u32; width * height];
        let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut pixels);
        let length = file.metadata().context("read the size of a picture")?.len();
        ensure!(
            length >= bytes.len() as u64,
            "a picture of {width}x{height} pixels in {length} bytes"
        );
        file.read_exact_at(bytes, 0).context("read a picture")?;
        Ok(Picture::new(width, height, pixels))
    }
}

impl Modifiers {
    fn bits(self) -> u32 {
        [self.shift, self.ctrl, self.alt, self.logo]
            .into_iter()
            .enumerate()
            .fold(0, |bits, (at, held)| bits | u32::from(held) << at)
    }

    /// Any other bit has another meaning.
    fn of_bits(bits: u32) -> Self {
        let held = |at: u32| bits >> at & 1 != 0;
        Self {
            shift: held(0),
            ctrl: held(1),
            alt: held(2),
            logo: held(3),
        }
    }
}

/// A key as a number. A character is its own.
fn key_number(key: BareKey) -> u32 {
    let named = |at| FIRST_NAMED_KEY + at as u32;
    match key {
        BareKey::Char(character) => character.into(),
        BareKey::F(number) => named(NAMED_KEYS.len() + usize::from(number)),
        // Every other key is in the list.
        key => named(
            NAMED_KEYS
                .iter()
                .position(|named| *named == key)
                .unwrap_or(0),
        ),
    }
}

fn key_of(number: u32) -> Option<BareKey> {
    let Some(at) = number.checked_sub(FIRST_NAMED_KEY) else {
        return char::from_u32(number).map(BareKey::Char);
    };
    let at = at as usize;
    NAMED_KEYS
        .get(at)
        .copied()
        .or_else(|| u8::try_from(at - NAMED_KEYS.len()).ok().map(BareKey::F))
}

/// A distance in parts of a unit. One that no screen has is cut off.
fn parts(distance: f64, unit: f64) -> u32 {
    ((distance * unit).round() as i32).cast_unsigned()
}

fn distance(parts: u32, unit: f64) -> f64 {
    f64::from(parts.cast_signed()) / unit
}

fn input_message(input: Input) -> [u8; MESSAGE] {
    match input {
        Input::Motion { x, y, modifiers } => {
            let [x, y] = [x, y].map(|side| parts(side, PIXEL_PARTS));
            message(7, [x, y, modifiers.bits()])
        },
        Input::Button {
            button,
            pressed,
            modifiers,
        } => message(8, [button, pressed.into(), modifiers.bits()]),
        Input::Wheel {
            x,
            y,
            unit,
            ended,
            modifiers,
        } => {
            let (unit, lines) = match unit {
                Unit::Lines => (LINE_PARTS, WHEEL_LINES),
                Unit::Pixels => (PIXEL_PARTS, 0),
            };
            let ended = if ended { WHEEL_ENDED } else { 0 };
            let [x, y] = [x, y].map(|side| parts(side, unit));
            message(9, [x, y, modifiers.bits() | lines | ended])
        },
        Input::Leave => message(10, [0; 3]),
    }
}

impl Request {
    pub(crate) fn send(self, socket: impl AsFd) -> Result<(), Errno> {
        let message = match self {
            Self::Show(View {
                width,
                height,
                focused,
            }) => message(1, [width, height, focused.into()]),
            Self::Hide => message(2, [0; 3]),
            Self::Presented => message(3, [0; 3]),
            Self::Take => message(4, [0; 3]),
            Self::Opened => message(5, [0; 3]),
            Self::Close => message(6, [0; 3]),
            Self::Input(input) => input_message(input),
            Self::Key(key, modifiers) => message(11, [key_number(key), modifiers.bits(), 0]),
        };
        send(socket, &message, None)
    }

    pub(crate) fn read(packet: &Packet) -> anyhow::Result<Self> {
        Ok(match packet.message()? {
            // An app would take an empty size as a wish to choose its own.
            (1, [0, _, _] | [_, 0, _]) => bail!("a visible pane without any space"),
            (1, [width, height, focused]) => Self::Show(View {
                width,
                height,
                focused: focused != 0,
            }),
            (2, _) => Self::Hide,
            (3, _) => Self::Presented,
            (4, _) => Self::Take,
            (5, _) => Self::Opened,
            (6, _) => Self::Close,
            (7, [x, y, modifiers]) => Self::Input(Input::Motion {
                x: distance(x, PIXEL_PARTS),
                y: distance(y, PIXEL_PARTS),
                modifiers: Modifiers::of_bits(modifiers),
            }),
            (8, [button, pressed, modifiers]) => Self::Input(Input::Button {
                button,
                pressed: pressed != 0,
                modifiers: Modifiers::of_bits(modifiers),
            }),
            (9, [x, y, flags]) => {
                let (unit, parts) = if flags & WHEEL_LINES != 0 {
                    (Unit::Lines, LINE_PARTS)
                } else {
                    (Unit::Pixels, PIXEL_PARTS)
                };
                Self::Input(Input::Wheel {
                    x: distance(x, parts),
                    y: distance(y, parts),
                    unit,
                    ended: flags & WHEEL_ENDED != 0,
                    modifiers: Modifiers::of_bits(flags),
                })
            },
            (10, _) => Self::Input(Input::Leave),
            (11, [key, modifiers, _]) => Self::Key(
                key_of(key).with_context(|| format!("unknown key {key}"))?,
                Modifiers::of_bits(modifiers),
            ),
            (kind, _) => bail!("unknown request {kind}"),
        })
    }
}

impl Update {
    /// Read an update, with a copy of the picture that came with it.
    pub(crate) fn read(packet: Packet) -> anyhow::Result<Self> {
        Ok(match packet.message()? {
            (1, [width, height, _]) => {
                Self::Picture(packet.picture(width, height, MAX_SIDE as usize)?)
            },
            (2, _) => Self::NoPicture,
            (3, _) => Self::Settled,
            (4, [name, _, _]) => {
                // A later version can know more of them.
                let icon = ICONS.get(name as usize).copied().unwrap_or_default();
                Self::Cursor(Cursor::Named(icon))
            },
            (5, _) => Self::Cursor(Cursor::Hidden),
            (6, [sides, x, y]) => {
                let picture = packet.picture(sides & 0xffff, sides >> 16, MAX_CURSOR_SIDE)?;
                let hotspot = (x as usize, y as usize);
                ensure!(
                    hotspot.0 < picture.width() && hotspot.1 < picture.height(),
                    "a cursor that points outside its picture"
                );
                Self::Cursor(Cursor::Drawn { picture, hotspot })
            },
            (kind, _) => bail!("unknown update {kind}"),
        })
    }
}

/// Tell a window what the pointer looks like over the app. A picture has at most
/// [`MAX_CURSOR_SIDE`] on each side, and its hotspot is inside.
pub(crate) fn send_cursor(socket: impl AsFd, cursor: &Cursor) -> anyhow::Result<()> {
    let (message, file) = match cursor {
        Cursor::Named(icon) => {
            let name = ICONS.iter().position(|named| named == icon).unwrap_or(0);
            (message(4, [name as u32, 0, 0]), None)
        },
        Cursor::Hidden => (message(5, [0; 3]), None),
        Cursor::Drawn { picture, hotspot } => {
            let sides = (picture.width() | picture.height() << 16) as u32;
            (
                message(6, [sides, hotspot.0 as u32, hotspot.1 as u32]),
                Some(memory(bytemuck::cast_slice(picture.pixels()))?),
            )
        },
    };
    send(socket, &message, file.as_ref()).context("send a cursor")
}

/// Tell a window that no window is opening a pane for the app any more.
pub(crate) fn settled(socket: impl AsFd) -> Result<(), Errno> {
    send(socket, &message(3, [0; 3]), None)
}

/// The app's memory for the pictures that it sends to one window: two, used in turn. The window
/// has read a picture before it presents it, and a third picture waits for that. So no picture
/// is written over while the window reads it.
#[derive(Default)]
pub(crate) struct Outbox {
    files: [Option<File>; 2],
    next: usize,
}

impl Outbox {
    pub(crate) fn send(
        &mut self,
        socket: impl AsFd,
        picture: Option<&Picture>,
    ) -> anyhow::Result<()> {
        let Some(picture) = picture else {
            return send(socket, &message(2, [0; 3]), None)
                .context("send that there is no picture");
        };
        let bytes: &[u8] = bytemuck::cast_slice(picture.pixels());
        let file = &mut self.files[self.next];
        // Sealed memory keeps its size.
        let fits = match file {
            Some(file) => {
                file.metadata().context("measure a picture's memory")?.len() == bytes.len() as u64
            },
            None => false,
        };
        if !fits {
            *file = Some(memory(bytes)?);
        } else if let Some(file) = file {
            file.write_all_at(bytes, 0).context("write a picture")?;
        }
        // Both sides are at most MAX_SIDE.
        let size = [picture.width() as u32, picture.height() as u32, 0];
        send(socket, &message(1, size), file.as_ref()).context("send a picture")?;
        self.next = 1 - self.next;
        Ok(())
    }
}

/// Memory with these contents that keeps its size.
fn memory(contents: &[u8]) -> anyhow::Result<File> {
    let file = memfd_create("yinz-app", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)
        .context("create memory for a picture")?;
    let file = File::from(file);
    file.write_all_at(contents, 0).context("write a picture")?;
    fcntl_add_seals(&file, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)
        .context("seal a picture's memory")?;
    Ok(file)
}

#[cfg(test)]
#[path = "unit/wire.rs"]
mod tests;
