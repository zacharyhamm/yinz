//! What a window and `yinz open` tell each other about an app, over a local socket.
//!
//! Each packet is one message. The app greets every connection with the version that it speaks,
//! and the window decides whether to go on. The greeting never changes, so that any two versions
//! can tell each other apart.
use crate::{picture::MAX_SIDE, record::Record, Picture};
use anyhow::{bail, ensure, Context};
use smithay::reexports::rustix::{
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

/// The version of the messages after the greeting. An app keeps its version when Yinz is
/// updated, so a window that stops speaking this one leaves running apps behind.
///
/// [`Request::Opened`], [`Request::Close`] and [`Update::Settled`] came later. Only an app outside
/// any pane and its windows use them, and no such app is older.
pub(crate) const VERSION: u32 = 1;
const GREETING: [u8; 8] = *b"yinz-app";
/// What the system needs to pass one file.
const FILE_SPACE: usize = smithay::reexports::rustix::cmsg_space!(ScmRights(1));
/// The names in a record are those of files and SSH hosts, which are short.
const LONGEST_RECORD: usize = 16 * 1024;
/// A kind and three numbers.
const MESSAGE: usize = 1 + 3 * 4;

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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
}

/// From the app to the window.
#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Update {
    Picture(Picture),
    /// The app has no window, or an empty one, or another window of Yinz shows it.
    NoPicture,
    /// No window is opening a pane for the app any more. Sent once to each window.
    Settled,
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
    receive_up_to(64, socket)
}

fn receive_up_to(longest: usize, socket: impl AsFd) -> Result<Option<Packet>, Errno> {
    let mut bytes = vec![0; longest];
    let mut space = [MaybeUninit::uninit(); FILE_SPACE];
    let mut files = RecvAncillaryBuffer::new(&mut space);
    let received = match recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut bytes)],
        &mut files,
        RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
    ) {
        // It left before it read everything.
        Err(Errno::CONNRESET) => return Ok(None),
        received => received?,
    };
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

/// Tell a new connection which version the app speaks.
pub(crate) fn greet(socket: impl AsFd, version: u32) -> Result<(), Errno> {
    send(
        socket,
        &[GREETING.as_slice(), &version.to_le_bytes()].concat(),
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

    /// The version that the app speaks, if this is a greeting. A later version can add to it.
    pub(crate) fn greeting(&self) -> Option<u32> {
        let version = self.bytes.strip_prefix(&GREETING)?.first_chunk()?;
        Some(u32::from_le_bytes(*version))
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
            (kind, _) => bail!("unknown request {kind}"),
        })
    }
}

impl Update {
    /// Read an update, with a copy of the picture that came with it. The app can write to its
    /// own memory at any time, so nothing else here depends on that memory.
    pub(crate) fn read(packet: Packet) -> anyhow::Result<Self> {
        let (width, height) = match packet.message()? {
            (1, [width, height, _]) => (width, height),
            (2, _) => return Ok(Self::NoPicture),
            (3, _) => return Ok(Self::Settled),
            (kind, _) => bail!("unknown update {kind}"),
        };
        let sides = 1..=MAX_SIDE as u32;
        ensure!(
            sides.contains(&width) && sides.contains(&height),
            "a picture of {width}x{height} pixels"
        );
        let file = File::from(packet.file.context("a picture without its memory")?);
        let seals = fcntl_get_seals(&file).context("read the seals of a picture")?;
        ensure!(
            seals.contains(SealFlags::SHRINK),
            "a picture that can become shorter"
        );
        let (width, height) = (width as usize, height as usize);
        let mut pixels = vec![0_u32; width * height];
        let bytes = bytes_mut(&mut pixels);
        let length = file.metadata().context("read the size of a picture")?.len();
        ensure!(
            length >= bytes.len() as u64,
            "a picture of {width}x{height} pixels in {length} bytes"
        );
        file.read_exact_at(bytes, 0).context("read a picture")?;
        Ok(Self::Picture(Picture::new(width, height, pixels)))
    }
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
        let bytes = bytes(picture.pixels());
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

fn bytes(pixels: &[u32]) -> &[u8] {
    // SAFETY: the bytes are the same memory, and every byte of a `u32` is initialized.
    unsafe { std::slice::from_raw_parts(pixels.as_ptr().cast(), size_of_val(pixels)) }
}

fn bytes_mut(pixels: &mut [u32]) -> &mut [u8] {
    // SAFETY: the bytes are the same memory, and any four bytes are a `u32`.
    unsafe { std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast(), size_of_val(pixels)) }
}

#[cfg(test)]
#[path = "unit/wire.rs"]
mod tests;
