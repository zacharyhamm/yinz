//! One app on its display, from its start to its exit.
use crate::{
    app::{exit_code, App},
    display::{Connection, Display, Globals},
    Picture,
};
use anyhow::{anyhow, Context};
use smithay::reexports::{
    calloop::{generic::Generic, EventLoop, EventSource, Interest, Mode, PostAction},
    wayland_server,
};
use std::{
    ffi::{OsStr, OsString},
    fs::Permissions,
    io::{ErrorKind, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::Arc,
    time::Duration,
};

pub struct Launch<'a> {
    /// The program, found as a shell finds it.
    pub command: &'a OsStr,
    /// Passed to the program unchanged.
    pub args: &'a [OsString],
    /// Where to put the display's socket, in a directory of its own.
    pub sockets: &'a Path,
    /// The directory from which libxkbcommon reads keymaps.
    pub keymaps: &'a Path,
}

/// Run an app until it exits, and return its exit status. A hangup, interrupt, quit or
/// termination signal asks it to close.
pub fn run(launch: &Launch) -> anyhow::Result<i32> {
    // Before the app starts, so that none of them can end this process and leave the app behind.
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
    let mut session = Session::start(launch)?;
    session.watch(signals, |_, display| {
        display.close();
        // The first signal decides, and any other changes nothing.
        PostAction::Remove
    })?;
    // The app runs without this line too, such as when the pane has just closed.
    if let Err(error) = writeln!(std::io::stdout(), "{}", session.display.app.name()) {
        log::warn!("could not print the app's name: {error}");
    }
    session.wait()
}

/// A running app. Dropping it ends the app and removes the socket.
pub struct Session {
    // Dropped in this order: the app, its connections, the socket.
    display: Display,
    events: EventLoop<'static, Display>,
    _socket: tempfile::TempDir,
}

impl Session {
    pub fn start(launch: &Launch) -> anyhow::Result<Self> {
        let events = EventLoop::try_new().context("create the display's event loop")?;
        let clients = wayland_server::Display::<Display>::new().context("create the display")?;
        let handle = clients.handle();
        let globals = Globals::new(&handle, launch.keymaps)?;

        let directory = tempfile::Builder::new()
            .prefix("open-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(launch.sockets)
            .with_context(|| {
                format!(
                    "create a directory for the display in {}",
                    launch.sockets.display()
                )
            })?;
        let socket = std::path::absolute(directory.path())
            .context("locate the display's directory")?
            .join("wayland");
        let listener = UnixListener::bind(&socket)
            .with_context(|| format!("listen on {}", socket.display()))?;
        listener
            .set_nonblocking(true)
            .context("accept apps without waiting")?;

        let app = App::start(launch, &socket)?;
        let exit = app.exit_watch()?;
        let output = app.output_watch()?;
        let mut session = Self {
            display: Display::new(handle, globals, app, events.handle()),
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
                // SAFETY: the display stays where it is, and keeps its descriptor.
                unsafe { clients.get_mut() }.dispatch_clients(display)?;
                Ok(PostAction::Continue)
            },
        )?;
        Ok(session)
    }

    /// The latest picture of the app's window. None before the window shows anything.
    pub fn picture(&self) -> Option<&Picture> {
        self.display.picture()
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
        self.display.redraw();
        self.flush()
    }

    /// Run until the app exits.
    pub fn wait(mut self) -> anyhow::Result<i32> {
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
    fn watch<F: std::os::fd::AsFd + 'static>(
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

/// Take every connection that waits on the socket.
fn accept(listener: &UnixListener, display: &mut Display) {
    loop {
        let accepted = listener.accept().and_then(|(stream, _)| {
            stream.set_nonblocking(true)?;
            display
                .handle
                .insert_client(stream, Arc::new(Connection::default()))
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
