//! Linux desktop selection ownership survives the graphical process's exec via a private lease.
mod selection;

use crate::resume::{ClipboardState, ClipboardText};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{
            fs::MetadataExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use yinz_client::update::resume::{MAX_RESUME_BYTES, OWNER_SOCKET};
use yinz_runtime::errors::prelude::*;

pub const ARG: &str = "--native-clipboard-owner";
const MESSAGE_LIMIT: usize = MAX_RESUME_BYTES * 6 + 1024;
const TIMEOUT: Duration = Duration::from_secs(3);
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
    Set { primary: bool, text: String },
    Arm { record: PathBuf, lease: Lease },
    Adopt(Lease),
    Disarm,
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Accepted,
    Refused,
}

pub(crate) struct Owner {
    stream: UnixStream,
}

fn helper(mode: &str) -> Command {
    let mut command = Command::new("/proc/self/exe");
    command.arg(ARG).arg(mode).stderr(Stdio::null());
    command
}

impl Owner {
    pub fn start() -> Result<Self> {
        let (stream, peer) =
            UnixStream::pair().context("create private clipboard control channel")?;
        let fd: OwnedFd = peer.into();
        let mut child = helper("serve")
            .stdin(Stdio::from(fd))
            .stdout(Stdio::null())
            .spawn()
            .context("start clipboard owner")?;
        let mut owner = Self { stream };
        let acknowledged = owner.receive_ack(Instant::now() + TIMEOUT);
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
        anyhow::ensure!(
            text.len() <= MAX_RESUME_BYTES,
            "clipboard text exceeds the owner message limit"
        );
        self.send(Request::Set {
            primary,
            text: text.to_owned(),
        })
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
        owner.send(Request::Adopt(lease))?;
        Ok(owner)
    }

    fn send(&mut self, request: Request) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        send(&mut self.stream, &request, deadline).context("send private clipboard command")?;
        self.receive_ack(deadline)
    }

    fn receive_ack(&mut self, deadline: Instant) -> Result<()> {
        let reply: Reply = receive(&mut self.stream, deadline)
            .context("read private clipboard acknowledgement")?;
        anyhow::ensure!(
            matches!(reply, Reply::Accepted),
            "the clipboard owner refused the operation"
        );
        Ok(())
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "clipboard message deadline elapsed",
        ))
    } else {
        Ok(remaining)
    }
}

fn send(stream: &mut UnixStream, message: &impl Serialize, deadline: Instant) -> Result<()> {
    let payload = serde_json::to_vec(message).map_err(|_| anyhow!("encode clipboard message"))?;
    anyhow::ensure!(
        payload.len() <= MESSAGE_LIMIT,
        "clipboard message exceeded its limit"
    );
    let header = (payload.len() as u32).to_be_bytes();
    for data in [&header[..], &payload] {
        let mut data = data;
        while !data.is_empty() {
            stream
                .set_write_timeout(Some(remaining(deadline)?))
                .context("bound clipboard command write")?;
            match stream.write(data) {
                Ok(0) => bail!("clipboard channel closed during write"),
                Ok(written) => data = &data[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) => return Err(error).context("write clipboard command"),
            }
        }
    }
    Ok(())
}

fn read_exact(stream: &mut UnixStream, mut output: &mut [u8], deadline: Instant) -> Result<()> {
    while !output.is_empty() {
        stream
            .set_read_timeout(Some(remaining(deadline)?))
            .context("bound clipboard command read")?;
        match stream.read(output) {
            Ok(0) => bail!("clipboard control channel closed"),
            Ok(read) => output = &mut output[read..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
            Err(error) => return Err(error).context("read clipboard command"),
        }
    }
    Ok(())
}

fn receive<T: DeserializeOwned>(stream: &mut UnixStream, deadline: Instant) -> Result<T> {
    let mut length = [0u8; 4];
    read_exact(stream, &mut length, deadline)?;
    let length = u32::from_be_bytes(length) as usize;
    anyhow::ensure!(
        length <= MESSAGE_LIMIT,
        "clipboard message exceeded its limit"
    );
    let mut payload = vec![0; length];
    read_exact(stream, &mut payload, deadline)?;
    serde_json::from_slice(&payload).map_err(|_| anyhow!("invalid private clipboard message"))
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
        let authenticated = receive::<Request>(&mut stream, deadline)
            .is_ok_and(|request| matches!(request, Request::Adopt(lease) if lease == armed.lease))
            && armed.linked();
        let reply = if authenticated {
            Reply::Accepted
        } else {
            Reply::Refused
        };
        if send(&mut stream, &reply, deadline).is_ok() && authenticated {
            return Ok(Some(stream));
        }
    }
}

fn serve(mut stream: UnixStream) -> Result<()> {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    let mut clipboard =
        arboard::Clipboard::new().map_err(|_| anyhow!("open the desktop clipboard owner"))?;
    send(&mut stream, &Reply::Accepted, Instant::now() + TIMEOUT)?;
    let mut armed = None::<Armed>;
    loop {
        if armed.as_ref().is_some_and(|lease| !lease.linked()) {
            armed = None;
        }
        if !wait_readable(&stream, LISTENER_POLL)? {
            continue;
        }
        let request = match receive::<Request>(&mut stream, Instant::now() + TIMEOUT) {
            Ok(request) => request,
            Err(_) => {
                let Some(lease) = &armed else { return Ok(()) };
                let Some(recovered) = recover(lease)? else {
                    return Ok(());
                };
                stream = recovered;
                continue;
            },
        };
        let accepted = match request {
            Request::Set { primary, text } if text.len() <= MAX_RESUME_BYTES => {
                let selection = if primary {
                    LinuxClipboardKind::Primary
                } else {
                    LinuxClipboardKind::Clipboard
                };
                clipboard.set().clipboard(selection).text(text).is_ok()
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
        let _ = send(&mut stream, &reply, Instant::now() + TIMEOUT);
    }
}

/// Read external selections in a disposable process. Arboard desktop reads can block or
/// accumulate incremental transfers, so keep them away from the process serving owned text.
pub(crate) fn capture() -> Result<ClipboardState> {
    let (mut stream, peer) =
        UnixStream::pair().context("create isolated clipboard reader channel")?;
    let fd: OwnedFd = peer.into();
    let mut child = helper("read")
        .stdin(Stdio::from(fd))
        .stdout(Stdio::null())
        .spawn()
        .context("start isolated clipboard reader")?;
    let deadline = Instant::now() + TIMEOUT;
    let result = (|| {
        let state: ClipboardState = receive(&mut stream, deadline)
            .context("capture desktop clipboard within its deadline")?;
        loop {
            if let Some(status) = child.try_wait().context("reap isolated clipboard reader")? {
                anyhow::ensure!(
                    status.success(),
                    "the isolated clipboard reader exceeded its resource limit"
                );
                anyhow::ensure!(
                    !matches!(state.regular, ClipboardText::TooLarge)
                        && !matches!(state.primary, ClipboardText::TooLarge),
                    "client resume state exceeded its 4 MiB limit while capturing desktop text"
                );
                return Ok(state);
            }
            std::thread::sleep(remaining(deadline)?.min(Duration::from_millis(10)));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn read_desktop(mut stream: UnixStream) -> Result<()> {
    use nix::sys::resource::{setrlimit, Resource};
    const MEMORY_LIMIT: u64 = 256 * 1024 * 1024;
    setrlimit(Resource::RLIMIT_AS, MEMORY_LIMIT, MEMORY_LIMIT)
        .context("bound isolated clipboard reader memory")?;
    let (regular, primary) =
        selection::capture(Instant::now() + TIMEOUT - Duration::from_millis(250));
    let result = ClipboardState {
        memory: false,
        regular,
        primary,
        lease: None,
    };
    send(&mut stream, &result, Instant::now() + TIMEOUT)
}

pub fn run(mode: &str) -> Result<()> {
    // The source passes one end of a socket pair as stdin. Duplicate it with CLOEXEC.
    let fd = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .context("open private clipboard control descriptor")?;
    let stream = UnixStream::from(fd);
    match mode {
        "serve" => serve(stream),
        "read" => read_desktop(stream),
        _ => bail!("invalid clipboard helper invocation"),
    }
}
