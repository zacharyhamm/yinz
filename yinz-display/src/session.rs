//! One app on its display, from its start to its exit.
use crate::{
    app::{exit_code, App},
    detached::Detached,
    display::{Connection, Display, Globals},
    record::Record,
    socket::{Directory, Listener},
    terminal::{self, Terminal},
};
use anyhow::{anyhow, Context};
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
    io::{ErrorKind, IsTerminal, Write},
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

/// How often to look whether a shell has brought this process to the foreground.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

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
    /// The socket of the Wayland desktop whose clipboard the app shares. Without one, the app has a
    /// clipboard of its own.
    pub clipboard: Option<&'a Path>,
}

/// Run an app until it exits, and return its exit status. A hangup, interrupt, quit or
/// termination signal asks it to close. In a pane, the app gets the keys that the user types
/// there while this process is in the foreground. What it did not get is discarded.
pub fn run(launch: &Launch) -> anyhow::Result<i32> {
    let signals = take_signals()?;
    let mut session = Session::start(launch)?;
    session.close_on(signals)?;
    let mut terminal = session.take_terminal();
    // The app runs without this line too, such as when the pane has just closed.
    if let Err(error) = writeln!(std::io::stdout(), "{}", session.display.app.name()) {
        log::warn!("could not print the app's name: {error}");
    }
    let status = session.wait_with(&mut terminal);
    let hid_text = session.display.hid_text;
    // The picture goes with the connection, and the text comes back.
    drop(session);
    match terminal {
        Some(terminal) => drop(terminal),
        None if hid_text => terminal::discard_typed_text(),
        None => {},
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
    /// A window can find the app by its pane.
    in_pane: bool,
    /// Another program has the terminal, such as the shell that runs this one in the background.
    /// It can give the terminal to this process later, and does not say so.
    in_background: bool,
}

impl Session {
    pub fn start(launch: &Launch) -> anyhow::Result<Self> {
        let setup = Setup::new(launch.keymaps)?;
        let socket = PrivateSocket::new(launch.sockets)?;
        // Before the app starts, so that windows can find it from its first moment on. The app is
        // useful without a window too, such as one that plays music.
        let windows = launch
            .pane
            .as_ref()
            .map(|pane| open_apps(pane.sockets)?.listen(pane.reference));
        let app = App::start(launch.command, launch.args, &socket.path, false)?;
        let mut session = Self::new(setup, app, socket.listener, Some(socket.directory))?;
        session.display.share_clipboard(launch.clipboard);
        if let Some(windows) = windows {
            match windows.and_then(|windows| session.wait_for_windows(windows)) {
                Ok(()) => session.in_pane = true,
                Err(error) => log::warn!(
                    "no window can show {}: {error:#}",
                    session.display.app.name()
                ),
            }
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
        session.display.detach(windows.keeps_record());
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
        session.display.share_clipboard(launch.clipboard);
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
            mut clients,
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
            in_pane: false,
            in_background: false,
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
        // calloop only lends a source that it watches, and the display has to change.
        let ready = clients
            .as_fd()
            .try_clone_to_owned()
            .context("watch the app's requests")?;
        session.insert(
            Generic::new(ready, Interest::READ, Mode::Level),
            move |_, _, display| {
                clients.dispatch_clients(display)?;
                Ok(PostAction::Continue)
            },
        )?;
        Ok(session)
    }

    /// Send the app what the user types in this process's terminal, until the result is dropped.
    /// The terminal stays as it is if no window can show the app, so that `Ctrl+c` still ends it.
    fn take_terminal(&mut self) -> Option<Terminal> {
        if !self.in_pane {
            return None;
        }
        let taken = Terminal::take().and_then(|terminal| {
            if let Some(terminal) = &terminal {
                self.read_keys_from(terminal.input()?)?;
            }
            Ok(terminal)
        });
        self.in_background = matches!(taken, Ok(None)) && std::io::stdin().is_terminal();
        taken.unwrap_or_else(|error| {
            let app = self.display.app.name();
            log::warn!("{app} gets no keys from the terminal: {error:#}");
            None
        })
    }

    /// Send the app the keys that come from this terminal, or from anything else that sends the
    /// same bytes.
    pub(crate) fn read_keys_from(&mut self, terminal: OwnedFd) -> anyhow::Result<()> {
        self.display.read_keys_from(terminal)
    }

    /// How many keys the app has not been sent.
    #[cfg(test)]
    pub(crate) fn waiting_keys(&self) -> usize {
        self.display.waiting_keys()
    }

    /// Whether the user sees the pane's text and no app.
    #[cfg(test)]
    pub(crate) fn shows_text(&self) -> bool {
        self.display.shows_text()
    }

    /// Let windows find the app.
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

    /// Run until the app exits. Take the terminal too if this process started in the background
    /// and comes to the foreground.
    fn wait_with(&mut self, terminal: &mut Option<Terminal>) -> anyhow::Result<i32> {
        loop {
            if let Some(status) = self.status() {
                return Ok(status);
            }
            self.dispatch(self.in_background.then_some(LOOK_AGAIN))?;
            if self.in_background && self.status().is_none() {
                *terminal = self.take_terminal();
            }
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
