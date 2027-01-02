//! One app on its display, from its start to its exit.
use crate::{
    app::{exit_code, App},
    detached::Detached,
    display::{Connection, Display, Globals},
    record::Record,
    socket::{Directory, Listener},
};
use anyhow::{anyhow, Context};
use nix::{
    sys::termios::{tcflush, FlushArg},
    unistd::{getpgrp, tcgetpgrp},
};
use smithay::reexports::{
    calloop::{generic::Generic, EventLoop, EventSource, Interest, Mode, PostAction},
    rustix::{
        io::Errno,
        net::{recv, RecvFlags},
    },
    wayland_server,
};
use std::{
    ffi::{OsStr, OsString},
    fs::Permissions,
    io::{ErrorKind, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// The pane that an app runs in.
pub struct Pane<'a> {
    /// The whole reference of the pane.
    pub reference: &'a str,
    /// The directory in which windows look for apps.
    pub sockets: &'a Path,
}

pub struct Launch<'a> {
    /// The program, found as a shell finds it.
    pub command: &'a OsStr,
    /// Passed to the program unchanged.
    pub args: &'a [OsString],
    /// Where to put the display's socket, in a directory of its own.
    pub sockets: &'a Path,
    /// The directory from which libxkbcommon reads keymaps.
    pub keymaps: &'a Path,
    /// Without one, no window can show the app.
    pub pane: Option<Pane<'a>>,
}

/// Run an app until it exits, and return its exit status. A hangup, interrupt, quit or
/// termination signal asks it to close. What the user typed while a window drew the app over the
/// pane's text is discarded.
pub fn run(launch: &Launch) -> anyhow::Result<i32> {
    let signals = take_signals()?;
    let mut session = Session::start(launch)?;
    session.close_on(signals)?;
    // The app runs without this line too, such as when the pane has just closed.
    if let Err(error) = writeln!(std::io::stdout(), "{}", session.display.app.name()) {
        log::warn!("could not print the app's name: {error}");
    }
    let status = session.wait();
    let hid_text = session.display.hid_text;
    // The picture goes with the connection, and the text comes back.
    drop(session);
    if hid_text {
        discard_typed_text();
    }
    status
}

/// Turn the signals that ask an app to close into input. Call this before the app starts, so that
/// none of them can end this process and leave the app behind.
pub(crate) fn take_signals() -> anyhow::Result<UnixStream> {
    let (signals, sender) = UnixStream::pair().context("create a pipe for signals")?;
    for signal in [
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGQUIT,
        signal_hook::consts::SIGTERM,
    ] {
        let sender = sender.try_clone().context("share the signal pipe")?;
        signal_hook::low_level::pipe::register(signal, sender)
            .with_context(|| format!("handle signal {signal}"))?;
    }
    Ok(signals)
}

/// The app gets no keys, so what the user types waits in the terminal. They could not see it
/// there, and the shell would run it.
fn discard_typed_text() {
    let terminal = std::io::stdin();
    // In the background, the text is for the program that has the terminal. Without a terminal
    // there is none.
    if tcgetpgrp(&terminal) != Ok(getpgrp()) {
        return;
    }
    if let Err(error) = tcflush(&terminal, FlushArg::TCIFLUSH) {
        log::warn!("could not discard what was typed over the app: {error}");
    }
}

/// Find out whether this system can run apps, without starting one. `sockets` and `keymaps` are
/// those of a [`Launch`].
pub fn check(sockets: &Path, keymaps: &Path) -> anyhow::Result<()> {
    Setup::new(keymaps)?;
    PrivateSocket::new(sockets).map(drop)
}

/// A display without an app.
struct Setup {
    events: EventLoop<'static, Display>,
    clients: wayland_server::Display<Display>,
    globals: Globals,
}

impl Setup {
    fn new(keymaps: &Path) -> anyhow::Result<Self> {
        let events = EventLoop::try_new().context("create the display's event loop")?;
        let clients = wayland_server::Display::<Display>::new().context("create the display")?;
        let globals = Globals::new(&clients.handle(), keymaps)?;
        Ok(Self {
            events,
            clients,
            globals,
        })
    }
}

/// Where a display waits for its app, in a directory of its own.
struct PrivateSocket {
    listener: UnixListener,
    path: PathBuf,
    directory: tempfile::TempDir,
}

impl PrivateSocket {
    fn new(sockets: &Path) -> anyhow::Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("open-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(sockets)
            .with_context(|| {
                format!(
                    "create a directory for the display in {}",
                    sockets.display()
                )
            })?;
        let path = std::path::absolute(directory.path())
            .context("locate the display's directory")?
            .join("wayland");
        let listener =
            UnixListener::bind(&path).with_context(|| format!("listen on {}", path.display()))?;
        Ok(Self {
            listener,
            path,
            directory,
        })
    }
}

/// A running app. Dropping it ends the app and removes the sockets.
pub struct Session {
    // Dropped in this order: the app, its connections and the socket for windows, its own socket.
    display: Display,
    events: EventLoop<'static, Display>,
    /// None if the app's own socket goes together with the one for windows.
    _socket: Option<tempfile::TempDir>,
}

impl Session {
    pub fn start(launch: &Launch) -> anyhow::Result<Self> {
        let setup = Setup::new(launch.keymaps)?;
        let socket = PrivateSocket::new(launch.sockets)?;
        let app = App::start(launch.command, launch.args, &socket.path, false)?;
        let mut session = Self::new(setup, app, socket.listener, Some(socket.directory))?;
        // The app is useful without a window too, such as one that plays music.
        if let Some(pane) = &launch.pane
            && let Err(error) = session.wait_in(pane)
        {
            log::warn!(
                "no window can show {}: {error:#}",
                session.display.app.name()
            );
        }
        Ok(session)
    }

    /// Start an app outside any pane. Without its socket and record no window could find it, so
    /// it does not start without them.
    pub(crate) fn detached(launch: Detached, record: &Record) -> anyhow::Result<Self> {
        let setup = Setup::new(launch.keymaps)?;
        let (windows, listener, socket) = open_apps(launch.sockets)?.host(record)?;
        let app = App::start(launch.command, launch.args, &socket, true)?;
        let mut session = Self::new(setup, app, listener, None)?;
        session.display.detach();
        session.wait_for_windows(windows)?;
        if let Some(desktop) = launch.desktop {
            session.watch(desktop, |desktop, display| {
                if is_there(desktop) {
                    return PostAction::Continue;
                }
                log::info!("the desktop of {} is gone", display.app.name());
                display.close();
                PostAction::Remove
            })?;
        }
        Ok(session)
    }

    /// Run the display for an app that connects to `listener`.
    fn new(
        setup: Setup,
        app: App,
        listener: UnixListener,
        directory: Option<tempfile::TempDir>,
    ) -> anyhow::Result<Self> {
        let Setup {
            events,
            clients,
            globals,
        } = setup;
        listener
            .set_nonblocking(true)
            .context("accept apps without waiting")?;
        let exit = app.exit_watch()?;
        let output = app.output_watch()?;
        let mut session = Self {
            display: Display::new(clients.handle(), globals, app, events.handle()),
            events,
            _socket: directory,
        };
        session.watch(listener, |listener, display| {
            accept(listener, display);
            PostAction::Continue
        })?;
        session.watch(output, |_, display| {
            if display.app.log_output() {
                PostAction::Continue
            } else {
                PostAction::Remove
            }
        })?;
        session.insert(
            Generic::new(exit, Interest::READ, Mode::Level),
            |_, _, display| {
                display.status = Some(display.app.finish().map_err(std::io::Error::other)?);
                Ok(PostAction::Remove)
            },
        )?;
        session.insert(
            Generic::new(clients, Interest::READ, Mode::Level),
            |_, clients, display| {
                #[expect(
                    unsafe_code,
                    reason = "calloop cannot tell that a source keeps its descriptor"
                )]
                // SAFETY: the display stays where it is, and keeps its descriptor.
                let clients = unsafe { clients.get_mut() };
                clients.dispatch_clients(display)?;
                Ok(PostAction::Continue)
            },
        )?;
        Ok(session)
    }

    /// Let the windows that show this pane find the app.
    fn wait_in(&mut self, pane: &Pane) -> anyhow::Result<()> {
        let listener = open_apps(pane.sockets)?.listen(pane.reference)?;
        self.wait_for_windows(listener)
    }

    fn wait_for_windows(&mut self, listener: Listener) -> anyhow::Result<()> {
        self.watch(listener, |listener, display| {
            loop {
                match listener.accept() {
                    Ok(Some(window)) => {
                        if let Err(error) = display.meet(window) {
                            // It only looked whether an app runs here.
                            log::debug!("could not greet a window: {error:#}");
                        }
                    },
                    Ok(None) => break,
                    Err(error) => {
                        log::warn!("could not accept a window: {error}");
                        break;
                    },
                }
            }
            PostAction::Continue
        })
    }

    /// Greet the window that started the app, which then knows that it runs. The app is not
    /// missing a pane until this window says that it is done with opening one, or goes away.
    pub(crate) fn meet_first(&mut self, window: OwnedFd) -> anyhow::Result<()> {
        self.display.meet_first(window)
    }

    /// Ask the app to close when one of the signals comes.
    pub(crate) fn close_on(&mut self, signals: UnixStream) -> anyhow::Result<()> {
        self.watch(signals, |_, display| {
            display.close();
            // The first signal decides, and any other changes nothing.
            PostAction::Remove
        })
    }

    /// Ask the app to close, and kill it after 1.5 seconds.
    pub fn close(&mut self) {
        self.display.close();
    }

    /// The app's exit status as a shell reports it. None while it runs.
    pub fn status(&self) -> Option<i32> {
        self.display.status.map(exit_code)
    }

    /// Handle what happens next, and wait at most `timeout` for it.
    pub fn dispatch(&mut self, timeout: Option<Duration>) -> anyhow::Result<()> {
        // Answers from outside an event, such as a request to close.
        self.flush()?;
        self.events
            .dispatch(timeout, &mut self.display)
            .context("run the app's display")?;
        self.display.advance();
        self.flush()
    }

    /// Run until the app exits.
    pub fn wait(&mut self) -> anyhow::Result<i32> {
        loop {
            if let Some(status) = self.status() {
                return Ok(status);
            }
            self.dispatch(None)?;
        }
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        self.display
            .handle
            .flush_clients()
            .context("send events to the app")
    }

    /// Call `ready` whenever `source` has something to read.
    fn watch<F: AsFd + 'static>(
        &mut self,
        source: F,
        mut ready: impl FnMut(&F, &mut Display) -> PostAction + 'static,
    ) -> anyhow::Result<()> {
        self.insert(
            Generic::new(source, Interest::READ, Mode::Level),
            move |_, source, display| Ok(ready(source, display)),
        )
    }

    fn insert<S: EventSource + 'static>(
        &mut self,
        source: S,
        callback: impl FnMut(S::Event, &mut S::Metadata, &mut Display) -> S::Ret + 'static,
    ) -> anyhow::Result<()> {
        self.events
            .handle()
            .insert_source(source, callback)
            // The error holds the source, which cannot be shared with `anyhow`.
            .map_err(|error| anyhow!("watch the app's display: {}", error.error))?;
        Ok(())
    }
}

/// Open the directory in which windows look for apps, without what ended apps left there.
fn open_apps(sockets: &Path) -> anyhow::Result<Directory> {
    let directory = Directory::open(sockets)?;
    if let Err(error) = directory.sweep() {
        log::warn!("could not remove the sockets of ended apps: {error:#}");
    }
    Ok(directory)
}

/// Whether the desktop still has its end of this connection. What it says does not matter: an X
/// server tells every client about a new keyboard, for example.
fn is_there(desktop: &OwnedFd) -> bool {
    let mut said = [0; 4096];
    loop {
        match recv(desktop, &mut said, RecvFlags::DONTWAIT) {
            Ok((0, _)) => return false,
            Ok(_) | Err(Errno::INTR) => {},
            Err(error) => return error == Errno::WOULDBLOCK,
        }
    }
}

/// Take every connection that waits on the socket.
fn accept(listener: &UnixListener, display: &mut Display) {
    loop {
        let accepted = listener.accept().and_then(|(stream, _)| {
            stream.set_nonblocking(true)?;
            let connection = Connection::new(stream.try_clone()?);
            display.handle.insert_client(stream, Arc::new(connection))
        });
        match accepted {
            Ok(_) => {},
            Err(error) if error.kind() == ErrorKind::WouldBlock => return,
            Err(error) => {
                log::warn!("could not connect {}: {error}", display.app.name());
                return;
            },
        }
    }
}
