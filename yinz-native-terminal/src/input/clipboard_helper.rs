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

pub(super) fn command(mode: &str) -> Result<Command> {
    #[cfg(target_os = "linux")]
    let executable = "/proc/self/exe";
    #[cfg(target_os = "macos")]
    let executable = std::env::current_exe().context("locate native clipboard reader")?;
    let mut command = Command::new(executable);
    command.arg(ARG).arg(mode).stderr(Stdio::null());
    Ok(command)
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
pub(crate) fn capture() -> Result<ClipboardState> {
    let (mut stream, peer) =
        UnixStream::pair().context("create isolated clipboard reader channel")?;
    let fd: OwnedFd = peer.into();
    let mut child = command("read")?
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
