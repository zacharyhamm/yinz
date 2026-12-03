//! Linux desktop selection ownership survives the graphical process's exec via a private lease.
mod selection;

use super::clipboard_helper::{command, read_exact, receive, remaining, send, write_all, TIMEOUT};
use crate::resume::ClipboardText;
use nix::sys::socket::{recvmsg, sendmsg, ControlMessage, ControlMessageOwned, MsgFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, IoSlice, IoSliceMut},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            fs::MetadataExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use yinz_client::update::resume::{MAX_RESUME_BYTES, OWNER_SOCKET};
use yinz_runtime::errors::prelude::*;

// Earlier helpers acknowledged an unversioned Adopt with incompatible command framing.
pub const REVISION: u32 = 2;
const LISTENER_POLL: Duration = Duration::from_millis(200);

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lease {
    operation: uuid::Uuid,
    nonce: uuid::Uuid,
    device: u64,
    inode: u64,
}

impl Lease {
    pub fn new(path: &Path, operation: uuid::Uuid) -> Result<Self> {
        let metadata = fs::symlink_metadata(path).context("inspect clipboard lease record")?;
        let lease = Self {
            operation,
            nonce: uuid::Uuid::new_v4(),
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        anyhow::ensure!(lease.matches(&metadata), "invalid clipboard lease record");
        Ok(lease)
    }

    fn matches(&self, metadata: &fs::Metadata) -> bool {
        metadata.is_file()
            && metadata.uid() == nix::unistd::geteuid().as_raw()
            && metadata.mode() & 0o7777 == 0o600
            && metadata.nlink() == 1
            && metadata.dev() == self.device
            && metadata.ino() == self.inode
    }
}

#[derive(Serialize, Deserialize)]
enum Request {
    Set { primary: bool },
    Arm { record: PathBuf, lease: Lease },
    AdoptOwner { revision: u32, lease: Lease },
    Disarm,
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Accepted,
    OwnerReady { revision: u32 },
    Refused,
}

pub(crate) struct Owner {
    stream: UnixStream,
}

impl Owner {
    pub fn start() -> Result<Self> {
        let (stream, peer) =
            UnixStream::pair().context("create private clipboard control channel")?;
        let fd: OwnedFd = peer.into();
        let mut child = command(Path::new("/proc/self/exe"), "serve")
            .stdin(Stdio::from(fd))
            .stdout(Stdio::null())
            .spawn()
            .context("start clipboard owner")?;
        let mut owner = Self { stream };
        let acknowledged = receive_owner_ready(&mut owner.stream, Instant::now() + TIMEOUT);
        if acknowledged.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            acknowledged?;
        } else {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Ok(owner)
    }

    pub fn set(&mut self, primary: bool, text: &str) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        let mut command = self.request(Request::Set { primary }, deadline)?;
        // The resume record limit applies to capture. Ordinary copy carries raw UTF-8.
        write_all(&mut command, &(text.len() as u64).to_be_bytes(), deadline)?;
        write_all(&mut command, text.as_bytes(), deadline)?;
        receive_ack(&mut command, deadline)
    }

    pub fn arm(&mut self, record: PathBuf, lease: Lease) -> Result<()> {
        self.send(Request::Arm { record, lease })
    }

    pub fn disarm(&mut self) -> Result<()> {
        self.send(Request::Disarm)
    }

    pub fn adopt(record: &Path, lease: Lease) -> Result<Self> {
        let dir = record
            .parent()
            .context("clipboard lease has no private directory")?;
        anyhow::ensure!(
            lease.matches(
                &fs::symlink_metadata(record).context("inspect recoverable clipboard lease")?
            ),
            "clipboard lease does not belong to the claimed record"
        );
        let socket = dir.join(OWNER_SOCKET);
        let stream =
            UnixStream::connect(&socket).context("connect to the retained clipboard owner")?;
        let mut owner = Self { stream };
        let deadline = Instant::now() + TIMEOUT;
        // The old request tag would authenticate against an incompatible helper.
        send(
            &mut owner.stream,
            &Request::AdoptOwner {
                revision: REVISION,
                lease,
            },
            deadline,
        )?;
        receive_owner_ready(&mut owner.stream, deadline)?;
        Ok(owner)
    }

    fn send(&mut self, request: Request) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        let mut command = self.request(request, deadline)?;
        receive_ack(&mut command, deadline)
    }

    fn request(&self, request: Request, deadline: Instant) -> Result<UnixStream> {
        // Each command gets a fresh stream. A partial request or a late reply stays on
        // that stream, and a timeout leaves the clipboard owner and its lease channel up.
        let (mut command, peer) =
            UnixStream::pair().context("create private clipboard command channel")?;
        let descriptors = [peer.as_raw_fd()];
        let sent = sendmsg::<()>(
            self.stream.as_raw_fd(),
            &[IoSlice::new(&[0])],
            &[ControlMessage::ScmRights(&descriptors)],
            MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_NOSIGNAL,
            None,
        )
        .context("open private clipboard command")?;
        anyhow::ensure!(sent == 1, "clipboard control channel closed during write");
        send(&mut command, &request, deadline).context("send private clipboard command")?;
        Ok(command)
    }
}

fn receive_ack(stream: &mut UnixStream, deadline: Instant) -> Result<()> {
    let reply: Reply =
        receive(stream, deadline).context("read private clipboard acknowledgement")?;
    anyhow::ensure!(
        matches!(reply, Reply::Accepted),
        "the clipboard owner refused the operation"
    );
    Ok(())
}

fn receive_owner_ready(stream: &mut UnixStream, deadline: Instant) -> Result<()> {
    let reply: Reply =
        receive(stream, deadline).context("read clipboard owner revision acknowledgement")?;
    anyhow::ensure!(
        matches!(reply, Reply::OwnerReady { revision: REVISION }),
        "clipboard owner did not acknowledge the required command revision"
    );
    Ok(())
}

fn receive_command(stream: &UnixStream) -> Result<Option<UnixStream>> {
    // Linux permits at most 253 descriptors per message. Accept the ancillary data
    // without truncation so unexpected descriptors can also be closed.
    let mut ancillary = nix::cmsg_space!([RawFd; 253]);
    let mut byte = [0];
    let mut buffers = [IoSliceMut::new(&mut byte)];
    let message = loop {
        match recvmsg::<()>(
            stream.as_raw_fd(),
            &mut buffers,
            Some(&mut ancillary),
            MsgFlags::MSG_CMSG_CLOEXEC,
        ) {
            Ok(message) => break message,
            Err(nix::errno::Errno::EINTR) => {},
            Err(error) => return Err(error).context("receive private clipboard command channel"),
        }
    };
    if message.bytes == 0 {
        return Ok(None);
    }
    let mut descriptors = Vec::new();
    for control in message
        .cmsgs()
        .context("read clipboard command descriptors")?
    {
        if let ControlMessageOwned::ScmRights(fds) = control {
            descriptors.extend(fds.into_iter().map(|fd| {
                // SAFETY: SCM_RIGHTS installs a new descriptor owned by the receiver.
                unsafe { OwnedFd::from_raw_fd(fd) }
            }));
        }
    }
    anyhow::ensure!(
        descriptors.len() == 1 && byte == [0],
        "invalid clipboard command channel"
    );
    Ok(descriptors.pop().map(UnixStream::from))
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

fn receive_text(stream: &mut UnixStream, deadline: Instant) -> Result<String> {
    let mut length = [0; 8];
    read_exact(stream, &mut length, deadline)?;
    let mut remaining = u64::from_be_bytes(length);
    let mut text = Vec::new();
    let mut buffer = [0; 8192];
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        read_exact(stream, &mut buffer[..count], deadline)?;
        text.try_reserve(count).context("allocate clipboard text")?;
        text.extend_from_slice(&buffer[..count]);
        remaining -= count as u64;
    }
    String::from_utf8(text).map_err(|_| anyhow!("invalid clipboard command text"))
}

struct Armed {
    record: PathBuf,
    socket: PathBuf,
    listener: UnixListener,
    lease: Lease,
}

impl Armed {
    fn new(record: PathBuf, lease: Lease) -> Result<Self> {
        let dir = record
            .parent()
            .context("clipboard lease has no private directory")?;
        let metadata = fs::symlink_metadata(dir).context("inspect clipboard lease directory")?;
        anyhow::ensure!(
            metadata.is_dir()
                && metadata.uid() == nix::unistd::geteuid().as_raw()
                && metadata.mode() & 0o7777 == 0o700
                && lease.matches(
                    &fs::symlink_metadata(&record).context("inspect clipboard lease record")?
                ),
            "clipboard lease failed its private file identity check"
        );
        let socket = dir.join(OWNER_SOCKET);
        yinz_runtime::paths::validate_unix_socket_path(&socket)?;
        let listener = UnixListener::bind(&socket).context("bind clipboard recovery socket")?;
        let armed = Self {
            record,
            socket,
            listener,
            lease,
        };
        armed
            .listener
            .set_nonblocking(true)
            .context("set clipboard recovery listener mode")?;
        Ok(armed)
    }

    fn linked(&self) -> bool {
        fs::symlink_metadata(&self.record).is_ok_and(|metadata| self.lease.matches(&metadata))
    }
}

impl Drop for Armed {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
        if let Some(dir) = self.socket.parent() {
            let _ = fs::remove_dir(dir);
        }
    }
}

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

fn recover(armed: &Armed) -> Result<Option<UnixStream>> {
    loop {
        if !armed.linked() {
            return Ok(None);
        }
        if !wait_readable(&armed.listener, LISTENER_POLL)? {
            continue;
        }
        let (mut stream, _) = match armed.listener.accept() {
            Ok(client) => client,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error).context("accept clipboard recovery claimant"),
        };
        let deadline = Instant::now() + TIMEOUT;
        let authenticated = receive::<Request>(&mut stream, deadline).is_ok_and(|request| {
            matches!(request, Request::AdoptOwner { revision: REVISION, lease } if lease == armed.lease)
        }) && armed.linked();
        let reply = if authenticated {
            Reply::OwnerReady { revision: REVISION }
        } else {
            Reply::Refused
        };
        if send(&mut stream, &reply, deadline).is_ok() && authenticated {
            return Ok(Some(stream));
        }
    }
}

pub(super) fn serve(mut stream: UnixStream) -> Result<()> {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    let mut clipboard =
        arboard::Clipboard::new().map_err(|_| anyhow!("open the desktop clipboard owner"))?;
    send(
        &mut stream,
        &Reply::OwnerReady { revision: REVISION },
        Instant::now() + TIMEOUT,
    )?;
    serve_commands(stream, |primary, text| {
        let selection = if primary {
            LinuxClipboardKind::Primary
        } else {
            LinuxClipboardKind::Clipboard
        };
        clipboard.set().clipboard(selection).text(text).is_ok()
    })
}

fn serve_commands(mut stream: UnixStream, mut set: impl FnMut(bool, String) -> bool) -> Result<()> {
    let mut armed = None::<Armed>;
    loop {
        let readable = wait_readable(&stream, LISTENER_POLL)?;
        // A successor can consume its record and arm the next one while we're
        // waiting for a command. Retire the consumed lease before dispatch.
        if armed.as_ref().is_some_and(|lease| !lease.linked()) {
            armed = None;
        }
        if !readable {
            continue;
        }
        let Some(mut command) = receive_command(&stream)? else {
            let Some(lease) = &armed else { return Ok(()) };
            let Some(recovered) = recover(lease)? else {
                return Ok(());
            };
            stream = recovered;
            continue;
        };
        let deadline = Instant::now() + TIMEOUT;
        let Ok(request) = receive::<Request>(&mut command, deadline) else {
            continue;
        };
        let accepted = match request {
            Request::Set { primary } => {
                receive_text(&mut command, deadline).is_ok_and(|text| set(primary, text))
            },
            Request::Arm { record, lease } if armed.is_none() => {
                armed = Armed::new(record, lease).ok();
                armed.is_some()
            },
            Request::Disarm => {
                armed = None;
                true
            },
            _ => false,
        };
        let reply = if accepted {
            Reply::Accepted
        } else {
            Reply::Refused
        };
        // A vanished source or claimant can still leave a valid lease.
        let _ = send(&mut command, &reply, Instant::now() + TIMEOUT);
    }
}

pub(super) fn read_desktop() -> Result<(ClipboardText, ClipboardText)> {
    use nix::sys::resource::{setrlimit, Resource};
    const MEMORY_LIMIT: u64 = 256 * 1024 * 1024;
    setrlimit(Resource::RLIMIT_AS, MEMORY_LIMIT, MEMORY_LIMIT)
        .context("bound isolated clipboard reader memory")?;
    Ok(selection::capture(
        Instant::now() + TIMEOUT - Duration::from_millis(250),
    ))
}

#[cfg(test)]
#[path = "../unit/clipboard_owner.rs"]
mod tests;
