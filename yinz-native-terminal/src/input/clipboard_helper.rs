//! Private transport for the clipboard owner and the disposable snapshot reader.

use crate::resume::{ClipboardState, ClipboardText};
use serde::{de::DeserializeOwned, Serialize};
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

pub const ARG: &str = "--native-clipboard-owner";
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
    use std::os::unix::fs::MetadataExt;
    // Publication can exchange the path between proc_pidpath and open.
    for _ in 0..2 {
        let file =
            std::fs::File::open(running_image_path()?).context("open source clipboard reader")?;
        let opened = file.metadata().context("inspect source clipboard reader")?;
        let live =
            std::fs::metadata(running_image_path()?).context("inspect running image after open")?;
        if (opened.dev(), opened.ino()) == (live.dev(), live.ino()) {
            return Ok(file);
        }
    }
    bail!("native clipboard reader changed while opening the running image")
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

#[cfg(any(target_os = "macos", test))]
pub(super) fn capture_from_image(
    source: &mut std::fs::File,
    directory: &std::path::Path,
) -> Result<ClipboardState> {
    use std::{fs, io::Seek, os::unix::fs::PermissionsExt};
    let directory = tempfile::Builder::new()
        .prefix(".yinz-clipboard-reader-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(directory)
        .context("create private source clipboard reader directory")?;
    let reader = directory.path().join("yinz");
    #[cfg(target_os = "macos")]
    if link_reader_image(source, &reader)? {
        return capture(&reader);
    }
    // An unlinked source or a filesystem without hard links still has the open image.
    let mut file =
        fs::File::create_new(&reader).context("create private source clipboard reader")?;
    source.rewind().context("rewind source clipboard reader")?;
    io::copy(source, &mut file).context("copy source clipboard reader")?;
    file.set_permissions(fs::Permissions::from_mode(0o500))
        .context("enable private source clipboard reader")?;
    drop(file);
    capture(&reader)
}

fn desktop_snapshot() -> Result<ClipboardState> {
    #[cfg(target_os = "linux")]
    let (regular, primary) = super::clipboard_owner::read_desktop()?;
    #[cfg(target_os = "macos")]
    let (regular, primary) = (macos::read_text(), ClipboardText::Unsupported);
    Ok(ClipboardState {
        memory: false,
        regular,
        primary,
        #[cfg(target_os = "linux")]
        lease: None,
    })
}

/// A desktop provider can stall or hand over a large value. Keep acquisition in
/// a disposable process and bound the wait for its private reply.
pub(crate) fn capture(executable: &std::path::Path) -> Result<ClipboardState> {
    let (mut stream, peer) =
        UnixStream::pair().context("create isolated clipboard reader channel")?;
    let fd: OwnedFd = peer.into();
    let mut child = command(executable, "read")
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
                anyhow::ensure!(status.success(), "the isolated clipboard reader failed");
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
    match mode {
        #[cfg(target_os = "linux")]
        "serve" => super::clipboard_owner::serve(stream),
        "read" => send(&mut stream, &desktop_snapshot()?, Instant::now() + TIMEOUT),
        _ => bail!("invalid clipboard helper invocation"),
    }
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
