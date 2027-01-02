//! An app outside any pane, on a display in a process of its own.
//!
//! A window starts the process, and its environment is the app's. Otherwise the two are
//! independent: the process goes on when the window closes, and any window of the app's session
//! finds it through the app's record. The first connection is there from the start, so that the
//! process knows a window that still opens the app's pane.
use crate::{
    app::display_name,
    record::{AppId, Owner, Record},
    session::{take_signals, Session},
    wire::{self, Greeting, VERSION},
};
use anyhow::{anyhow, bail, ensure, Context};
use smithay::reexports::rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    io::Errno,
    net::{socketpair, AddressFamily, SocketFlags, SocketType},
};
use std::{
    ffi::{OsStr, OsString},
    io::Read,
    os::{fd::OwnedFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use yinz_sys::child::{ChildSetup, Step};

/// How long a process has to start its app. It only has to load a keymap and run a program.
const START_LIMIT: Duration = Duration::from_secs(20);

/// How to start the process of an app: a program that calls [`run_detached`] with its standard
/// input, and ends at once in the process that it was started as. It gets the directory of the
/// apps' sockets, the app's program and its arguments after `args`.
#[derive(Clone, Debug)]
pub struct Launcher {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

/// An app that runs, and the first connection to it. That counts as opening a pane.
#[derive(Debug)]
pub(crate) struct Running {
    pub(crate) app: AppId,
    pub(crate) program: String,
    pub(crate) socket: OwnedFd,
    pub(crate) greeting: Greeting,
}

impl Launcher {
    /// Start an app for a session, and wait until it runs.
    pub(crate) fn start(
        &self,
        sockets: &Path,
        owner: Owner,
        program: &OsStr,
        args: &[OsString],
    ) -> anyhow::Result<Running> {
        let record = Record {
            app: AppId::random().context("choose an ID for the app")?,
            program: display_name(program),
            owner,
        };
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (socket, process) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None)
            .context("create a connection to the app's process")?;
        // Not as arguments, which every user of this computer can see.
        wire::assign(&socket, &record)?;
        let mut command = Command::new(&self.program);
        command
            .arg0("yinz")
            .args(&self.args)
            .arg(sockets)
            .arg(program)
            .args(args)
            .stdin(process)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            // The libraries of a window leave some descriptors open. With its connection to the
            // desktop, the desktop would not notice that the window is gone.
            .child_setup([Step::CloseOnExecFrom(3)]);
        let mut child = command
            .spawn()
            .context("start a process for the app's display")?;
        // This side would otherwise keep the process's end open.
        drop(command);
        let errors = child.stderr.take();
        // It ends at once, whatever becomes of the app, and would be a zombie until then.
        if let Err(error) = child.wait() {
            log::warn!("could not wait for an app to detach: {error}");
        }
        let greeting = greeting(&socket);
        if let Some(greeting) = greeting? {
            let Record { app, program, .. } = record;
            log::info!("{program} runs outside any pane as {app}");
            return Ok(Running {
                app,
                program,
                socket,
                greeting,
            });
        }
        // The process is gone, so this ends.
        let mut reason = String::new();
        if let Some(mut errors) = errors {
            errors
                .read_to_string(&mut reason)
                .context("read why the app did not start")?;
        }
        let reason = reason.trim();
        let reason = reason.strip_prefix("Error: ").unwrap_or(reason);
        ensure!(
            !reason.is_empty(),
            "the process for {} ended before it ran",
            record.program
        );
        bail!("{reason}")
    }
}

/// Wait for the app to run. None if its process ended instead.
fn greeting(socket: &OwnedFd) -> anyhow::Result<Option<Greeting>> {
    let limit = Instant::now() + START_LIMIT;
    loop {
        match wire::receive(socket) {
            Ok(Some(packet)) => match packet.greeting() {
                Some(greeting) if greeting.version == VERSION => return Ok(Some(greeting)),
                greeting => bail!("the app's process speaks another version: {greeting:?}"),
            },
            Ok(None) => return Ok(None),
            Err(Errno::WOULDBLOCK | Errno::INTR) => {},
            Err(error) => return Err(error).context("wait for the app to run"),
        }
        // A process that is too late finds the window gone, and ends its app.
        let left = limit.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "the app did not start in time");
        let left = Timespec::try_from(left).map_err(|error| anyhow!("wait {left:?}: {error}"))?;
        match poll(&mut [PollFd::new(socket, PollFlags::IN)], Some(&left)) {
            Ok(_) | Err(Errno::INTR) => {},
            Err(error) => return Err(error).context("wait for the app's process"),
        }
    }
}

/// An app that this process runs for a window.
pub struct Detached<'a> {
    /// The program, found as a shell finds it.
    pub command: &'a OsStr,
    /// Passed to the program unchanged.
    pub args: &'a [OsString],
    /// The directory from which libxkbcommon reads keymaps.
    pub keymaps: &'a Path,
    /// The directory in which windows look for apps.
    pub sockets: &'a Path,
    /// A socket that leads to the desktop that the window is on. The app is asked to close when the
    /// other end is gone. Without one, the app goes on until it is closed.
    pub desktop: Option<OwnedFd>,
    /// The socket of the Wayland desktop whose clipboard the app shares, as in a
    /// [`Launch`](crate::Launch).
    pub clipboard: Option<&'a Path>,
}

/// Run an app until it exits, and return its exit status. `window` is the standard input that
/// the process was started with. `started` is called once the app runs, before the window hears
/// of it. Afterwards nobody reads this process's output.
pub fn run_detached(
    launch: Detached,
    window: OwnedFd,
    started: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<i32> {
    let record = wire::assignment(&window)?;
    let signals = take_signals()?;
    let mut session = Session::detached(launch, &record)?;
    session.close_on(signals)?;
    started()?;
    session
        .meet_first(window)
        .context("the window did not wait for its app")?;
    session.wait()
}

#[cfg(test)]
#[path = "unit/detached.rs"]
mod tests;
