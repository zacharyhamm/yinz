//! Isolated read-only desktop clipboard acquisition.

#[cfg(target_os = "linux")]
use super::clipboard::ClipboardRead;
#[cfg(any(test, target_os = "macos"))]
use crate::resume::ClipboardState;
use crate::resume::ClipboardText;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use yinz_client::update::resume::MAX_RESUME_BYTES;
use yinz_runtime::errors::prelude::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod selection;

pub const ARG: &str = "--native-clipboard-reader";
pub(super) const TIMEOUT: Duration = Duration::from_secs(3);
// A record may have up to six JSON bytes per input byte before the record writer
// accounts for escaping and the other required state.
const MESSAGE_LIMIT: usize = MAX_RESUME_BYTES * 6 + 1024;

pub(super) fn command(executable: &std::path::Path, mode: &str) -> Command {
    let mut command = Command::new(executable);
    command.arg(ARG).arg(mode).stderr(Stdio::null());
    command
}

#[cfg(target_os = "macos")]
fn running_image_path() -> Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // The kernel resolves the process's executable vnode, including after a rename.
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath writes at most the supplied buffer size.
    let len = unsafe {
        libc::proc_pidpath(
            std::process::id() as i32,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    if len <= 0 {
        return Err(io::Error::last_os_error())
            .context("locate the running native clipboard reader");
    }
    let path =
        std::ffi::CStr::from_bytes_until_nul(&path).context("read native executable path")?;
    Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(
        path.to_bytes(),
    )))
}

#[cfg(target_os = "macos")]
pub(super) fn open_reader_image() -> Result<std::fs::File> {
    // Publication can exchange the path between proc_pidpath and open.
    for _ in 0..2 {
        let file =
            std::fs::File::open(running_image_path()?).context("open source clipboard reader")?;
        if matches_running_image(&file)? {
            return Ok(file);
        }
    }
    bail!("native clipboard reader changed while opening the running image")
}

#[cfg(target_os = "macos")]
fn matches_running_image(file: &std::fs::File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let opened = file.metadata().context("inspect source clipboard reader")?;
    unsafe extern "C" {
        fn yinz_running_image_matches(dev: u64, ino: u64) -> bool;
    }
    // SAFETY: the helper compares integer identifiers without retaining any pointers.
    Ok(unsafe { yinz_running_image_matches(opened.dev(), opened.ino()) })
}

// Run a private link to the source image. Publication and rollback exchange names,
// so compare the new link with the retained descriptor before executing it.
#[cfg(target_os = "macos")]
fn link_reader_image(source: &std::fs::File, reader: &std::path::Path) -> Result<bool> {
    use std::os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    };
    let mut path = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH expects a writable MAXPATHLEN-sized byte buffer.
    if unsafe { libc::fcntl(source.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } < 0 {
        return Ok(false);
    }
    let path = std::ffi::CStr::from_bytes_until_nul(&path).context("read pinned reader path")?;
    if std::fs::hard_link(std::ffi::OsStr::from_bytes(path.to_bytes()), reader).is_err() {
        return Ok(false);
    }
    let linked = std::fs::symlink_metadata(reader).context("inspect linked reader image")?;
    let pinned = source.metadata().context("inspect pinned reader image")?;
    if (linked.dev(), linked.ino()) == (pinned.dev(), pinned.ino()) {
        return Ok(true);
    }
    std::fs::remove_file(reader).context("discard link to a displaced reader image")?;
    Ok(false)
}

// The private reader channel carries this identity for both Wayland selections.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct WaylandSeat {
    global: u32,
    name: String,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    X11(std::ffi::OsString),
    Wayland(std::path::PathBuf),
    Unknown,
}

#[cfg(target_os = "linux")]
impl Source {
    pub(super) fn at_open() -> Self {
        Self::from_displays(
            std::env::var_os("DISPLAY"),
            std::env::var_os("WAYLAND_DISPLAY"),
            std::env::var_os("XDG_RUNTIME_DIR"),
            std::env::var_os("WAYLAND_SOCKET"),
        )
    }
    fn from_displays(
        x11: Option<std::ffi::OsString>,
        wayland: Option<std::ffi::OsString>,
        runtime: Option<std::ffi::OsString>,
        socket: Option<std::ffi::OsString>,
    ) -> Self {
        match (x11, wayland, socket) {
            (Some(display), None, None) => Self::X11(display),
            (None, Some(name), None) => {
                let path = std::path::PathBuf::from(name);
                if path.is_absolute() {
                    Self::Wayland(path)
                } else if let Some(root) = runtime {
                    Self::Wayland(std::path::PathBuf::from(root).join(path))
                } else {
                    Self::Unknown
                }
            },
            _ => Self::Unknown,
        }
    }

    fn reader(&self, executable: &std::path::Path, mode: &str) -> Option<Command> {
        let mut cmd = command(executable, mode);
        cmd.env_remove("WAYLAND_SOCKET");
        match self {
            Self::X11(display) => {
                cmd.env("DISPLAY", display).env_remove("WAYLAND_DISPLAY");
            },
            Self::Wayland(path) => {
                cmd.env("WAYLAND_DISPLAY", path).env_remove("DISPLAY");
            },
            Self::Unknown => return None,
        }
        Some(cmd)
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn snapshot(source: &Source, deadline: Instant, publish: &mut dyn FnMut(ClipboardRead)) {
    snapshot_with_reader(
        source,
        std::path::Path::new("/proc/self/exe"),
        deadline,
        publish,
    )
}

#[cfg(target_os = "linux")]
fn snapshot_with_reader(
    source: &Source,
    executable: &std::path::Path,
    deadline: Instant,
    publish: &mut dyn FnMut(ClipboardRead),
) {
    let seat = if matches!(source, Source::Wayland(_)) {
        let seat = source
            .reader(executable, "wayland-seat")
            .and_then(|cmd| reader_reply::<Option<WaylandSeat>>(cmd, deadline, None).ok())
            .flatten();
        if seat.is_none() {
            return;
        }
        seat
    } else {
        None
    };
    read_offers(
        |primary| source.reader(executable, if primary { "primary" } else { "regular" }),
        seat.as_ref(),
        deadline,
        publish,
    )
}

#[cfg(target_os = "linux")]
fn read_offers(
    mut command: impl FnMut(bool) -> Option<Command>,
    seat: Option<&WaylandSeat>,
    deadline: Instant,
    publish: &mut dyn FnMut(ClipboardRead),
) {
    let half = Instant::now() + deadline.saturating_duration_since(Instant::now()) / 2;
    let mut read = |primary, until| {
        command(primary)
            .and_then(|cmd| reader_reply(cmd, until, seat).ok())
            .unwrap_or(ClipboardText::Indeterminate)
    };
    publish(ClipboardRead::Regular(read(false, half)));
    publish(ClipboardRead::Primary(read(true, deadline)));
}

#[cfg(target_os = "macos")]
pub(crate) fn snapshot(deadline: Instant) -> ClipboardState {
    let regular = (|| -> Result<ClipboardText> {
        let source = open_reader_image()?;
        let directory = tempfile::Builder::new()
            .prefix(".yinz-clipboard-reader-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .context("create private clipboard reader directory")?;
        let reader = directory.path().join("yinz");
        anyhow::ensure!(
            link_reader_image(&source, &reader)?,
            "cannot link the running clipboard reader"
        );
        reader_reply(command(&reader, "regular"), deadline, None)
    })()
    .unwrap_or(ClipboardText::Indeterminate);
    ClipboardState {
        memory: false,
        regular,
        primary: ClipboardText::Unsupported,
    }
}

fn reader_reply<T: DeserializeOwned>(
    mut cmd: Command,
    deadline: Instant,
    seat: Option<&WaylandSeat>,
) -> Result<T> {
    remaining(deadline).context("prepare clipboard reader before deadline")?;
    let (mut stream, peer) = UnixStream::pair().context("create clipboard reader channel")?;
    let fd: OwnedFd = peer.into();
    let mut child = cmd
        .stdin(Stdio::from(fd))
        .stdout(Stdio::null())
        .spawn()
        .context("start isolated clipboard reader")?;
    let result = (|| {
        if let Some(seat) = seat {
            send(&mut stream, seat, deadline)?;
        }
        let reply = receive(&mut stream, deadline)?;
        loop {
            if let Some(status) = child.try_wait().context("reap isolated clipboard reader")? {
                anyhow::ensure!(status.success(), "isolated clipboard reader failed");
                return Ok(reply);
            }
            std::thread::sleep(remaining(deadline)?.min(Duration::from_millis(5)));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

pub fn run(mode: &str) -> Result<()> {
    // The source passes one end of a socket pair as stdin. Duplicate it with CLOEXEC.
    let fd = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .context("open private clipboard control descriptor")?;
    let mut stream = UnixStream::from(fd);
    stream
        .peer_addr()
        .context("clipboard helper requires a connected private Unix socket")?;
    let deadline = Instant::now() + TIMEOUT;
    #[cfg(target_os = "linux")]
    let result = {
        use nix::sys::resource::{setrlimit, Resource};
        setrlimit(Resource::RLIMIT_AS, 256 << 20, 256 << 20)
            .context("bound clipboard reader memory")?;
        let source = Source::at_open();
        if mode == "wayland-seat" && matches!(source, Source::Wayland(_)) {
            return send(&mut stream, &selection::only_wayland_seat(), deadline);
        }
        let primary = match mode {
            "primary" => true,
            "regular" => false,
            _ => bail!("invalid clipboard reader selection"),
        };
        let seat = if matches!(source, Source::Wayland(_)) {
            Some(receive(&mut stream, deadline)?)
        } else {
            None
        };
        selection::capture(source, seat.as_ref(), primary, deadline)
    };
    #[cfg(target_os = "macos")]
    let result = match mode {
        "regular" => macos::read_text(),
        _ => bail!("invalid clipboard reader selection"),
    };
    send(&mut stream, &result, deadline)
}

pub(super) fn remaining(deadline: Instant) -> io::Result<Duration> {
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

pub(super) fn send(
    stream: &mut UnixStream,
    message: &impl Serialize,
    deadline: Instant,
) -> Result<()> {
    let payload = serde_json::to_vec(message).map_err(|_| anyhow!("encode clipboard message"))?;
    anyhow::ensure!(
        payload.len() <= MESSAGE_LIMIT,
        "clipboard message exceeded its limit"
    );
    let header = (payload.len() as u32).to_be_bytes();
    write_all(stream, &header, deadline)?;
    write_all(stream, &payload, deadline)
}

pub(super) fn write_all(stream: &mut UnixStream, mut data: &[u8], deadline: Instant) -> Result<()> {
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
    Ok(())
}

pub(super) fn read_exact(
    stream: &mut UnixStream,
    mut output: &mut [u8],
    deadline: Instant,
) -> Result<()> {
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

pub(super) fn receive<T: DeserializeOwned>(
    stream: &mut UnixStream,
    deadline: Instant,
) -> Result<T> {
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

#[cfg(test)]
#[path = "../unit/clipboard_reader_image.rs"]
mod tests;
