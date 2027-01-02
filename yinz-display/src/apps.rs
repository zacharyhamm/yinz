//! A window's side of the apps in its panes.
//!
//! A thread of its own finds the apps, listens to them and copies their pictures, so that no app
//! can hold up the window.
//!
//! An app outside any pane belongs to a session. The window stays connected to those of its own
//! session, visible or not, and so hears when one ends. Only the record of an app leads to it. A
//! session can name any app as visible, but that alone connects to nothing.
use crate::{
    detached::{Launcher, Running},
    input::{Cursor, Input, Modifiers, Unsent},
    record::{AppId, Owner, Record},
    socket::{is_reference, Directory},
    wire::{self, Greeting, Request, Update, View, VERSION},
    Picture,
};
use anyhow::{anyhow, Context};
use smithay::reexports::{
    calloop::{
        channel::{self, Channel},
        generic::Generic,
        timer::{TimeoutAction, Timer},
        EventLoop, EventSource, Interest, LoopHandle, Mode, PostAction,
    },
    rustix::{
        fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags},
        io::Errno,
        net::{shutdown, Shutdown},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    mem::MaybeUninit,
    os::fd::OwnedFd,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::Duration,
};
use yinz_key_codec::keys::{BareKey, KeyWithModifier};

/// How long to wait before looking again for an app that did not answer.
const RETRY: Duration = Duration::from_secs(1);

/// The visible panes of a window, by their whole references. An app that runs outside any pane is
/// here under its ID.
type Views = BTreeMap<String, View>;

/// The apps in a window's panes. Dropping it ends the window's connections. The apps go on.
pub struct Apps {
    sockets: PathBuf,
    tasks: channel::Sender<Task>,
    news: mpsc::Receiver<News>,
    cursors: mpsc::Receiver<(u64, Cursor)>,
    events: mpsc::Receiver<(u64, Event)>,
    /// The session whose apps the window has.
    owner: Option<Owner>,
    /// How many sessions there were. An event of an earlier one means nothing any more.
    session: u64,
    /// How many apps the window was asked to start.
    starts: u64,
}

/// What an app shows now.
#[derive(Debug)]
pub struct News {
    /// The whole reference of the app's pane.
    pub pane: String,
    /// Which connection this came over. Pass it to [`Apps::presented`].
    pub connection: u64,
    /// None if the app shows nothing, or is gone.
    pub picture: Option<Picture>,
}

/// An app that runs outside any pane, for the session of the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnApp {
    pub id: AppId,
    pub program: String,
    /// The app can have keys through [`Apps::type_key`]. One that was started before Yinz could
    /// send them cannot.
    pub takes_keys: bool,
}

/// What happened to an app that runs outside any pane, for the session of the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The app of this call of [`Apps::launch`] runs, or this is why it does not. The window now
    /// opens a pane for it, and says so with [`Apps::opened`].
    Started {
        start: u64,
        result: Result<OwnApp, String>,
    },
    /// The app ran before. It can come again for the same app.
    Found(OwnApp),
    /// No window is opening a pane for the app any more. From now on a session without a pane for
    /// it has lost the app.
    Settled(AppId),
    /// The app is gone, or had ended before the window came. The session can still have a pane for
    /// it. Once that is closed, [`Apps::forget`] removes the last trace of the app.
    Ended(AppId),
}

enum Task {
    Show(Views),
    Focus(bool),
    Presented(u64),
    Input(u64, Input),
    Key(String, BareKey, Modifiers),
    Follow(u64, Option<Owner>),
    Rename { from: Owner, to: Owner },
    Started(Started),
    Opened(AppId),
    Close(AppId),
    Forget(AppId),
    Answer(mpsc::Sender<()>),
}

/// How the start of an app ended.
struct Started {
    /// The session that it was started for, by its number and as it was called then.
    session: u64,
    owner: Owner,
    start: u64,
    result: anyhow::Result<Running>,
}

impl Apps {
    /// Look for apps in the directory of their sockets. `wake` tells the window that there is
    /// news, and returns false once the window is gone.
    pub fn start(
        sockets: PathBuf,
        wake: impl Fn() -> bool + Send + 'static,
    ) -> anyhow::Result<Self> {
        let (tasks, queue) = channel::channel();
        let (sender, news) = mpsc::channel();
        let (pointer, cursors) = mpsc::channel();
        let (teller, events) = mpsc::channel();
        let directory = sockets.clone();
        std::thread::Builder::new()
            .name("pane-apps".to_owned())
            .spawn(move || {
                if let Err(error) = read(directory, queue, (sender, pointer, teller), wake) {
                    log::error!("could not go on showing the apps in panes: {error:#}");
                }
            })
            .context("start a thread for the apps in panes")?;
        Ok(Self {
            sockets,
            tasks,
            news,
            cursors,
            events,
            owner: None,
            session: 0,
            starts: 0,
        })
    }

    /// The window now shows this session, or one that has no apps here. Look for the apps of it
    /// that run outside any pane. Returns whether it is another session than before. The window
    /// then has none of the earlier apps, and they wait for their own session.
    pub fn follow(&mut self, owner: Option<Owner>) -> bool {
        let another = self.owner != owner;
        if another {
            self.session += 1;
            self.owner.clone_from(&owner);
        }
        self.tell(Task::Follow(self.session, owner));
        another
    }

    /// A session has a new name, which its apps follow.
    pub fn rename(&mut self, from: Owner, to: Owner) {
        if self.owner.as_ref() == Some(&from) {
            self.owner = Some(to.clone());
        }
        self.tell(Task::Rename { from, to });
    }

    /// Start an app outside any pane for the window's session. Returns the number that its
    /// [`Event::Started`] has. Only the window itself may call this, and never for a session that
    /// asks for it.
    pub fn launch(
        &mut self,
        launcher: &Launcher,
        program: OsString,
        args: Vec<OsString>,
    ) -> anyhow::Result<u64> {
        let owner = self
            .owner
            .clone()
            .context("this window cannot tell which computer its session is on")?;
        self.starts += 1;
        let (session, start) = (self.session, self.starts);
        let (launcher, sockets, tasks) =
            (launcher.clone(), self.sockets.clone(), self.tasks.clone());
        // It takes a while, and other apps go on meanwhile.
        std::thread::Builder::new()
            .name("start-app".to_owned())
            .spawn(move || {
                let result = launcher.start(&sockets, owner.clone(), &program, &args);
                let started = Started {
                    session,
                    owner,
                    start,
                    result,
                };
                if tasks.send(Task::Started(started)).is_err() {
                    log::debug!("the window closed while an app started");
                }
            })
            .context("start a thread for the app's start")?;
        Ok(start)
    }

    /// The app that this window started has a pane, or will not get one from this window.
    pub fn opened(&self, app: &AppId) {
        self.tell(Task::Opened(app.clone()));
    }

    /// The app's pane is gone. Ask the app to close, and kill it after 1.5 seconds. It can only be
    /// one of the window's session.
    pub fn close(&self, app: &AppId) {
        self.tell(Task::Close(app.clone()));
    }

    /// The session has no pane for this app, which has ended. No window has to hear of it again.
    pub fn forget(&self, app: &AppId) {
        self.tell(Task::Forget(app.clone()));
    }

    /// Wait until the apps have what they were sent, such as before the window goes. They then act
    /// on it without the window.
    pub fn flush(&self, limit: Duration) {
        let (done, answer) = mpsc::channel();
        self.tell(Task::Answer(done));
        if let Err(mpsc::RecvTimeoutError::Timeout) = answer.recv_timeout(limit) {
            log::warn!("the apps could not be told everything in time");
        }
    }

    /// What happened to the apps of the window's session since the last call.
    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events
            .try_iter()
            .filter(|(session, _)| *session == self.session)
            .map(|(_, event)| event)
    }

    /// Set which panes are visible. Every other pane is hidden. An app that is not connected is
    /// looked for when its pane appears.
    pub fn show(&self, panes: BTreeMap<String, View>) {
        self.tell(Task::Show(panes));
    }

    /// Set whether the user is in this window. It then takes the apps in its visible panes from
    /// other windows, now and when a pane or an app appears. Otherwise it gets only those that no
    /// other window shows. At first the user is elsewhere.
    pub fn focus(&self, focused: bool) {
        self.tell(Task::Focus(focused));
    }

    /// The last picture that came over `connection` is on the screen. The app can draw again.
    pub fn presented(&self, connection: u64) {
        self.tell(Task::Presented(connection));
    }

    /// What happened since the last call.
    pub fn news(&self) -> impl Iterator<Item = News> + '_ {
        self.news.try_iter()
    }

    /// The window's pointer did something over the app of `connection`, which has the pointer
    /// until [`Input::Leave`]. An app that was started before Yinz could send it the pointer gets
    /// nothing.
    pub fn point(&self, connection: u64, input: Input) {
        self.tell(Task::Input(connection, input));
    }

    /// The user typed this key for the app of a pane. It gets the key behind everything else that
    /// the window did with it, however long the app is busy.
    pub fn type_key(&self, pane: &str, key: &KeyWithModifier) {
        let modifiers = Modifiers::from(&key.key_modifiers);
        self.tell(Task::Key(pane.to_owned(), key.bare_key, modifiers));
    }

    /// What the pointer looks like over the app of a connection, as far as that changed since the
    /// last call. Each time that the pointer comes to an app, it starts as the usual one.
    pub fn cursors(&self) -> impl Iterator<Item = (u64, Cursor)> + '_ {
        self.cursors.try_iter()
    }

    fn tell(&self, task: Task) {
        // The thread logs why it ended.
        if self.tasks.send(task).is_err() {
            log::debug!("the thread for the apps in panes has ended");
        }
    }
}

type Senders = (
    mpsc::Sender<News>,
    mpsc::Sender<(u64, Cursor)>,
    mpsc::Sender<(u64, Event)>,
);

fn read(
    sockets: PathBuf,
    tasks: Channel<Task>,
    (news, cursors, events_out): Senders,
    wake: impl Fn() -> bool + 'static,
) -> anyhow::Result<()> {
    let mut events = EventLoop::<Reader>::try_new().context("create an event loop")?;
    let mut reader = Reader {
        sockets,
        watching: false,
        focused: false,
        panes: BTreeMap::new(),
        unsupported: BTreeSet::new(),
        failure: None,
        connections: 0,
        owner: None,
        session: 0,
        sources: events.handle(),
        news,
        cursors,
        events: events_out,
        wake: Box::new(wake),
        done: false,
    };
    reader.insert(tasks, |task, _, reader| match task {
        channel::Event::Msg(task) => reader.perform(task),
        channel::Event::Closed => reader.done = true,
    })?;
    while !reader.done {
        events
            .dispatch(None, &mut reader)
            .context("wait for the apps in panes")?;
    }
    Ok(())
}

struct Reader {
    /// The directory of the apps' sockets.
    sockets: PathBuf,
    /// A new socket in the directory is noticed.
    watching: bool,
    /// The user is in this window.
    focused: bool,
    /// Every visible pane, and every hidden one with a connection.
    panes: BTreeMap<String, Pane>,
    /// Panes whose app speaks another version. A new app in the pane gets a new chance.
    unsupported: BTreeSet<String>,
    /// Why an app could not be looked for, as logged last.
    failure: Option<String>,
    /// How many connections there were.
    connections: u64,
    /// The session whose apps the window has, and its number.
    owner: Option<Owner>,
    session: u64,
    sources: LoopHandle<'static, Self>,
    news: mpsc::Sender<News>,
    cursors: mpsc::Sender<(u64, Cursor)>,
    events: mpsc::Sender<(u64, Event)>,
    wake: Box<dyn Fn() -> bool>,
    /// The window is gone.
    done: bool,
}

#[derive(Default)]
struct Pane {
    /// None while the pane is hidden.
    view: Option<View>,
    connection: Option<Connection>,
    /// The app runs outside any pane, for the window's session.
    own: Option<Own>,
}

struct Own {
    app: AppId,
    program: String,
    /// The window knows that the app runs.
    found: bool,
    /// The app has to close.
    closing: bool,
}

struct Connection {
    number: u64,
    socket: Rc<OwnedFd>,
    /// What the app said about itself. None before that, and every later message waits for it.
    greeting: Option<Greeting>,
    /// What the app was told last. None before anything.
    told: Option<Request>,
    /// The app sent a picture that the window has not answered.
    owed: bool,
    /// What the app has not been sent, because it does not keep up.
    unsent: Unsent,
    /// The socket is watched for space.
    waits: bool,
}

impl Connection {
    /// Get the app from the window that has it.
    fn take(&mut self) -> Result<(), Errno> {
        if self.unsent.has_keys() {
            self.unsent.push_take();
            return Ok(());
        }
        Request::Take.send(&self.socket)
    }
}

impl Reader {
    fn insert<S: EventSource + 'static>(
        &mut self,
        source: S,
        callback: impl FnMut(S::Event, &mut S::Metadata, &mut Self) -> S::Ret + 'static,
    ) -> anyhow::Result<()> {
        self.sources
            .insert_source(source, callback)
            // The error holds the source, which cannot be shared with `anyhow`.
            .map_err(|error| anyhow!("watch for events: {}", error.error))?;
        Ok(())
    }

    fn perform(&mut self, task: Task) {
        match task {
            Task::Show(views) => self.show(views),
            Task::Focus(focused) => {
                self.focused = focused;
                if focused {
                    self.take_apps();
                    self.find_apps();
                }
            },
            Task::Presented(number) => {
                if let Some(name) = self.pane_of(number) {
                    self.answer(&name);
                }
            },
            Task::Input(number, input) => {
                if let Some(name) = self.pane_of(number) {
                    self.point(&name, input);
                }
            },
            Task::Key(name, key, modifiers) => self.type_key(&name, key, modifiers),
            Task::Follow(session, owner) => self.follow(session, owner),
            Task::Rename { from, to } => {
                if let Err(error) =
                    Directory::open(&self.sockets).and_then(|apps| apps.hand_over(&from, &to))
                {
                    log::error!("apps stay with the old name of their session: {error:#}");
                }
                if self.owner.as_ref() == Some(&from) {
                    self.owner = Some(to);
                    self.find_own();
                }
            },
            Task::Started(started) => self.welcome(started),
            Task::Opened(app) => self.ask(&app, Request::Opened),
            Task::Answer(done) => {
                // A window that no longer waits has given up.
                let _ = done.send(());
            },
            Task::Forget(app) => {
                if let Err(error) =
                    Directory::open(&self.sockets).and_then(|apps| apps.forget(&app))
                {
                    self.warn(&format!("could not forget an app: {error:#}"));
                }
            },
            Task::Close(app) => {
                let own = self.panes.get_mut(app.as_str()).and_then(|pane| {
                    let own = pane.own.as_mut()?;
                    // Also over the next connection, if this one is not ready.
                    own.closing = true;
                    Some(())
                });
                if own.is_some() {
                    self.ask(&app, Request::Close);
                }
            },
        }
    }

    /// None if the connection ended meanwhile.
    fn pane_of(&self, number: u64) -> Option<String> {
        self.panes.iter().find_map(|(name, pane)| {
            let connection = pane.connection.as_ref()?;
            (connection.number == number).then(|| name.clone())
        })
    }

    fn point(&mut self, name: &str, input: Input) {
        let connection = self
            .panes
            .get_mut(name)
            .and_then(|pane| pane.connection.as_mut())
            .filter(|app| app.greeting.is_some_and(|greeting| greeting.takes_pointer));
        if let Some(connection) = connection {
            connection.unsent.push_input(input);
            self.send_unsent(name);
        }
    }

    fn type_key(&mut self, name: &str, key: BareKey, modifiers: Modifiers) {
        let connection = self
            .panes
            .get_mut(name)
            .and_then(|pane| pane.connection.as_mut())
            .filter(|app| app.greeting.is_some_and(|greeting| greeting.takes_keys));
        let Some(connection) = connection else {
            log::warn!("dropped a key for the app in pane {name}, which takes none now");
            return;
        };
        let shown = match connection.told {
            Some(Request::Show(view)) => Some(view),
            _ => None,
        };
        connection.unsent.push_key(key, modifiers, shown);
        self.send_unsent(name);
    }

    /// Send the app what the user did, as long as it keeps up. Input alone never fills the
    /// connection, which would end it.
    fn send_unsent(&mut self, name: &str) {
        let Some(connection) = self
            .panes
            .get_mut(name)
            .and_then(|pane| pane.connection.as_mut())
        else {
            return;
        };
        let mut sent = Ok(());
        while sent.is_ok() && wire::keeps_up(&connection.socket) {
            let Some(request) = connection.unsent.pop() else {
                return;
            };
            sent = request.send(&connection.socket);
        }
        if sent.is_err() {
            self.check(name, sent);
            return;
        }
        if connection.unsent.is_empty() || connection.waits {
            return;
        }
        connection.waits = true;
        let (number, pane) = (connection.number, name.to_owned());
        // Each descriptor can be watched only once, and the other one is watched for updates.
        let watched = connection
            .socket
            .try_clone()
            .context("share a connection")
            .and_then(|socket| {
                let source = Generic::new(socket, Interest::WRITE, Mode::Level);
                self.insert(source, move |_, _, reader| {
                    reader.go_on(&pane, number);
                    Ok(PostAction::Remove)
                })
            });
        if let Err(error) = watched {
            self.warn(&format!(
                "could not wait for the app in pane {name}: {error:#}"
            ));
            self.lose(name, true);
        }
    }

    /// The app has space for more input.
    fn go_on(&mut self, name: &str, number: u64) {
        let connection = self
            .panes
            .get_mut(name)
            .and_then(|pane| pane.connection.as_mut())
            .filter(|connection| connection.number == number);
        if let Some(connection) = connection {
            connection.waits = false;
            self.send_unsent(name);
        }
    }

    /// Send a request to an app that runs outside any pane, if the window has it.
    fn ask(&mut self, app: &AppId, request: Request) {
        let connection = self
            .panes
            .get(app.as_str())
            .filter(|pane| pane.own.is_some())
            .and_then(|pane| pane.connection.as_ref())
            .filter(|connection| connection.greeting.is_some());
        if let Some(connection) = connection {
            let sent = request.send(&connection.socket);
            self.check(app.as_str(), sent);
        }
    }

    fn follow(&mut self, session: u64, owner: Option<Owner>) {
        if self.session != session {
            self.session = session;
            for name in self.panes.keys().cloned().collect::<Vec<_>>() {
                let left = self
                    .panes
                    .get_mut(&name)
                    .and_then(|pane| pane.own.take())
                    .is_some();
                if left {
                    self.end(&name);
                }
            }
            self.forget_idle();
        }
        self.owner = owner;
        self.find_own();
    }

    /// Connect to every app of the window's session that the window does not have.
    fn find_own(&mut self) {
        let Some(owner) = self.owner.clone() else {
            return;
        };
        // First, so that an app that starts now is noticed.
        let records = self
            .watch()
            .and_then(|()| Directory::open(&self.sockets)?.records_of(&owner));
        match records {
            Ok(records) => {
                for record in records {
                    self.join(record);
                }
            },
            Err(error) => self.warn(&format!("could not look for the session's apps: {error:#}")),
        }
    }

    /// Connect to this app if it is one of the window's session.
    fn find_one(&mut self, app: &AppId) {
        let Some(owner) = &self.owner else {
            return;
        };
        match Directory::open(&self.sockets).and_then(|apps| apps.record(app)) {
            Ok(Some(record)) if record.owner == *owner => self.join(record),
            Ok(_) => {},
            Err(error) => self.warn(&format!("could not look for the app {app}: {error:#}")),
        }
    }

    /// Connect to an app of the window's session, unless the window has it.
    fn join(&mut self, record: Record) {
        let Record { app, program, .. } = record;
        let name = app.to_string();
        let pane = self.panes.entry(name.clone()).or_default();
        if pane.own.is_none() && !self.unsupported.contains(&name) {
            pane.own = Some(Own {
                app,
                program,
                found: false,
                closing: false,
            });
            self.rejoin(&name);
        }
        self.forget_idle();
    }

    /// Connect again to an app of the window's session. Without an answer, it has ended.
    fn rejoin(&mut self, name: &str) {
        let wanted = self
            .panes
            .get(name)
            .is_some_and(|pane| pane.own.is_some() && pane.connection.is_none());
        if !wanted {
            return;
        }
        let connected = Directory::open(&self.sockets).and_then(|apps| {
            let socket = apps.connect(name)?;
            socket
                .map(|socket| self.attach(name, socket, None))
                .transpose()
        });
        match connected {
            Ok(Some(())) => {},
            Ok(None) => {
                let own = self.panes.get_mut(name).and_then(|pane| pane.own.take());
                // Also if it ended before this window came: its pane can still be there.
                if let Some(own) = own {
                    self.tell_window(Event::Ended(own.app));
                }
                self.forget_idle();
            },
            Err(error) => {
                self.warn(&format!("could not connect to the app {name}: {error:#}"));
                self.rejoin_later(name);
            },
        }
    }

    fn rejoin_later(&mut self, name: &str) {
        let again = name.to_owned();
        let timer = Timer::from_duration(RETRY);
        if let Err(error) = self.insert(timer, move |_, _, reader| {
            reader.rejoin(&again);
            TimeoutAction::Drop
        }) {
            log::error!("gave up on the app {name}: {error:#}");
        }
    }

    /// Take the app that this window started.
    fn welcome(&mut self, started: Started) {
        let Started {
            session,
            owner,
            start,
            result,
        } = started;
        let Running {
            app,
            program,
            socket,
            greeting,
        } = match result {
            Ok(running) => running,
            Err(error) => {
                log::warn!("could not run an app outside any pane: {error:#}");
                let result = Err(format!("{error:#}"));
                self.tell_window(Event::Started { start, result });
                return;
            },
        };
        if self.session != session {
            // No window will open a pane for it.
            log::info!("closing {program}, because the window left its session");
            if let Err(error) = Request::Close.send(&socket) {
                log::debug!("could not close {program}: {error}");
            }
            return;
        }
        if let Some(now) = self.owner.clone().filter(|now| *now != owner)
            && let Err(error) =
                Directory::open(&self.sockets).and_then(|apps| apps.hand_over(&owner, &now))
        {
            log::error!("an app stays with the old name of its session: {error:#}");
        }
        let name = app.to_string();
        // The window can have found it through its record already. Only the first connection
        // stands for the pane that is opened now.
        self.end(&name);
        self.panes.entry(name.clone()).or_default().own = Some(Own {
            app: app.clone(),
            program: program.clone(),
            found: true,
            closing: false,
        });
        let result = match self.attach(&name, socket, Some(greeting)) {
            Ok(()) => Ok(OwnApp {
                id: app,
                program,
                takes_keys: greeting.takes_keys,
            }),
            // The app then settles, and has no pane.
            Err(error) => Err(format!("{error:#}")),
        };
        self.tell_window(Event::Started { start, result });
        self.tell(&name);
    }

    fn tell_window(&mut self, event: Event) {
        let sent = self.events.send((self.session, event));
        self.done |= sent.is_err() || !(self.wake)();
    }

    /// Log a failure. Panes come and go often, and the reason is mostly the same for all of them.
    fn warn(&mut self, failure: &str) {
        if self.failure.as_deref() != Some(failure) {
            log::warn!("{failure}");
            self.failure = Some(failure.to_owned());
        }
    }

    /// Take every app in a visible pane from the window that has it. One that has not greeted yet
    /// is taken when it does.
    fn take_apps(&mut self) {
        for name in self.panes.keys().cloned().collect::<Vec<_>>() {
            let connection = self
                .panes
                .get_mut(&name)
                .and_then(|pane| pane.connection.as_mut())
                .filter(|connection| matches!(connection.told, Some(Request::Show(_))));
            if let Some(connection) = connection {
                let sent = connection.take();
                self.check(&name, sent);
            }
        }
    }

    /// Tell the app that the window is done with its last picture, once for each.
    fn answer(&mut self, name: &str) {
        let owing = self
            .panes
            .get_mut(name)
            .and_then(|pane| pane.connection.as_mut())
            .filter(|connection| connection.owed);
        if let Some(connection) = owing {
            connection.owed = false;
            let sent = Request::Presented.send(&connection.socket);
            self.check(name, sent);
        }
    }

    fn show(&mut self, mut views: Views) {
        let mut appeared = Vec::new();
        for (name, pane) in &mut self.panes {
            let view = views.remove(name);
            if pane.view.is_none() && view.is_some() && pane.connection.is_none() {
                appeared.push(name.clone());
            }
            pane.view = view;
        }
        for (name, view) in views {
            appeared.push(name.clone());
            self.panes.insert(
                name,
                Pane {
                    view: Some(view),
                    ..Pane::default()
                },
            );
        }
        for name in self.panes.keys().cloned().collect::<Vec<_>>() {
            self.tell(&name);
        }
        self.forget_idle();
        for name in appeared {
            self.find_app(&name);
        }
    }

    /// Drop the hidden panes that have no connection and no app of the window's session.
    fn forget_idle(&mut self) {
        self.panes.retain(|_, pane| {
            pane.view.is_some() || pane.connection.is_some() || pane.own.is_some()
        });
    }

    /// Look for the app in every visible pane that has no connection.
    fn find_apps(&mut self) {
        for name in self.panes.keys().cloned().collect::<Vec<_>>() {
            self.find_app(&name);
        }
    }

    fn find_app(&mut self, name: &str) {
        let wanted = self
            .panes
            .get(name)
            .is_some_and(|pane| pane.view.is_some() && pane.connection.is_none());
        if !wanted || self.unsupported.contains(name) {
            return;
        }
        if let Some(app) = AppId::parse(name) {
            self.find_one(&app);
        } else if let Err(error) = self.connect(name) {
            let failure = format!("{error:#}");
            if self.failure.as_ref() != Some(&failure) {
                log::warn!("could not look for the app in pane {name}: {failure}");
                self.failure = Some(failure);
            }
        }
    }

    fn connect(&mut self, name: &str) -> anyhow::Result<()> {
        // First, so that an app that starts now is noticed.
        self.watch()?;
        match Directory::open(&self.sockets)?.connect(name)? {
            Some(socket) => self.attach(name, socket, None),
            None => Ok(()),
        }
    }

    /// Listen to the app in this pane, which can have sent its greeting already.
    fn attach(
        &mut self,
        name: &str,
        socket: OwnedFd,
        greeting: Option<Greeting>,
    ) -> anyhow::Result<()> {
        let socket = Rc::new(socket);
        self.connections += 1;
        let number = self.connections;
        let pane = name.to_owned();
        let source = Generic::new(socket.clone(), Interest::READ, Mode::Level);
        self.insert(source, move |_, _, reader| Ok(reader.hear(&pane, number)))?;
        if let Some(pane) = self.panes.get_mut(name) {
            pane.connection = Some(Connection {
                number,
                socket,
                greeting,
                told: None,
                owed: false,
                unsent: Unsent::default(),
                waits: false,
            });
        }
        Ok(())
    }

    /// Notice new sockets. Does nothing if that works already.
    fn watch(&mut self) -> anyhow::Result<()> {
        if self.watching {
            return Ok(());
        }
        let directory = Directory::open(&self.sockets)?;
        let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
            .context("create a watch for new apps")?;
        inotify::add_watch(
            &watch,
            &self.sockets,
            // A record gets its name when it is complete.
            WatchFlags::CREATE
                | WatchFlags::MOVED_TO
                | WatchFlags::DELETE_SELF
                | WatchFlags::MOVE_SELF
                | WatchFlags::ONLYDIR
                | WatchFlags::DONT_FOLLOW,
        )
        .with_context(|| format!("watch {}", self.sockets.display()))?;
        self.insert(
            Generic::new(watch, Interest::READ, Mode::Level),
            |_, watch, reader| Ok(reader.notice(watch)),
        )?;
        self.watching = true;
        if let Err(error) = directory.sweep() {
            log::warn!("could not remove the sockets of ended apps: {error:#}");
        }
        Ok(())
    }

    /// Handle what happened in the directory.
    fn notice(&mut self, watch: &OwnedFd) -> PostAction {
        let mut created = Vec::new();
        let (mut missed, mut lost) = (false, false);
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(watch, &mut buffer);
        loop {
            match events.next() {
                Ok(event) => {
                    missed |= event.events().contains(ReadFlags::QUEUE_OVERFLOW);
                    lost |= event.events().intersects(
                        ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF | ReadFlags::IGNORED,
                    );
                    if let Some(name) = event.file_name().and_then(|name| name.to_str().ok()) {
                        created.push(name.to_owned());
                    }
                },
                Err(Errno::INTR) => {},
                Err(Errno::WOULDBLOCK) => break,
                Err(error) => {
                    log::warn!("could not watch for new apps: {error}");
                    lost = true;
                    break;
                },
            }
        }
        for name in created {
            if is_reference(&name) {
                self.unsupported.remove(&name);
                // The app that the pane had is gone, or it would still have its socket.
                self.end(&name);
                self.find_app(&name);
            } else if let Some(app) = AppId::of_record(&name) {
                self.find_one(&app);
            }
        }
        if lost {
            self.watching = false;
        }
        if lost || missed {
            self.unsupported.clear();
            self.find_apps();
            self.find_own();
        }
        if lost {
            PostAction::Remove
        } else {
            PostAction::Continue
        }
    }

    /// Handle what the app in a pane sent.
    fn hear(&mut self, name: &str, number: u64) -> PostAction {
        let Some(connection) = self
            .panes
            .get_mut(name)
            .and_then(|pane| pane.connection.as_mut())
            .filter(|connection| connection.number == number)
        else {
            // This side ended the connection.
            return PostAction::Remove;
        };
        let packet = match wire::receive(&connection.socket) {
            Ok(Some(packet)) => packet,
            Ok(None) => {
                self.lose(name, false);
                return PostAction::Remove;
            },
            Err(Errno::WOULDBLOCK | Errno::INTR) => return PostAction::Continue,
            Err(error) => {
                log::warn!("lost the app in pane {name}: {error}");
                self.lose(name, true);
                return PostAction::Remove;
            },
        };
        if connection.greeting.is_none() {
            match packet.greeting() {
                Some(greeting) if greeting.version == VERSION => {
                    connection.greeting = Some(greeting);
                    self.meet(name);
                    self.tell(name);
                    return PostAction::Continue;
                },
                Some(Greeting { version, .. }) => log::warn!(
                    "another version of Yinz started the app in pane {name}. Restart the app to \
                     show it in this window. (The app uses version {version} of the \
                     connection, and this window version {VERSION}.)"
                ),
                None => log::warn!("the socket of pane {name} does not belong to an app"),
            }
            self.unsupported.insert(name.to_owned());
            if let Some(pane) = self.panes.get_mut(name) {
                pane.own = None;
            }
            self.end(name);
            return PostAction::Remove;
        }
        let update = match Update::read(packet) {
            Ok(Update::Picture(_)) if connection.owed => {
                Err(anyhow!("a picture before the last one was shown"))
            },
            update => update,
        };
        match update {
            Ok(Update::Picture(picture)) => {
                connection.owed = true;
                self.report(name, number, Some(picture));
                PostAction::Continue
            },
            Ok(Update::NoPicture) => {
                self.report(name, number, None);
                // A picture that was taken back will not be on the screen.
                self.answer(name);
                PostAction::Continue
            },
            Ok(Update::Settled) => {
                let own = self.panes.get(name).and_then(|pane| pane.own.as_ref());
                if let Some(app) = own.map(|own| own.app.clone()) {
                    self.tell_window(Event::Settled(app));
                }
                PostAction::Continue
            },
            Ok(Update::Cursor(cursor)) => {
                self.done |= self.cursors.send((number, cursor)).is_err() || !(self.wake)();
                PostAction::Continue
            },
            Err(error) => {
                log::warn!("could not understand the app in pane {name}: {error:#}");
                self.lose(name, true);
                PostAction::Remove
            },
        }
    }

    /// Tell the window about an app of its session that answered.
    fn meet(&mut self, name: &str) {
        let Some(pane) = self.panes.get_mut(name) else {
            return;
        };
        let greeting = pane.connection.as_ref().and_then(|app| app.greeting);
        let Some(own) = &mut pane.own else {
            return;
        };
        own.found = true;
        let (app, closing) = (own.app.clone(), own.closing);
        let found = OwnApp {
            id: app.clone(),
            program: own.program.clone(),
            takes_keys: greeting.is_some_and(|greeting| greeting.takes_keys),
        };
        self.tell_window(Event::Found(found));
        if closing {
            self.ask(&app, Request::Close);
        }
    }

    /// Tell the app about its pane, if that changed.
    fn tell(&mut self, name: &str) {
        let Some(pane) = self.panes.get_mut(name) else {
            return;
        };
        let Some(connection) = pane
            .connection
            .as_mut()
            .filter(|app| app.greeting.is_some())
        else {
            return;
        };
        let request = pane.view.map_or(Request::Hide, Request::Show);
        // The app need not know of a window before its pane is visible.
        if connection.told == Some(request)
            || (connection.told.is_none() && request == Request::Hide)
        {
            return;
        }
        let appears = pane.view.is_some() && !matches!(connection.told, Some(Request::Show(_)));
        // It may not overtake the keys, which are for the pane as it was.
        let mut sent = if connection.unsent.has_keys() {
            connection.unsent.push_view(pane.view);
            Ok(())
        } else {
            request.send(&connection.socket)
        };
        connection.told = Some(request);
        if appears && self.focused {
            sent = sent.and_then(|()| connection.take());
        }
        self.check(name, sent);
    }

    /// End the connection if the app did not take a request. It is gone, or so far behind that
    /// waiting for it would hold up the others.
    fn check(&mut self, name: &str, sent: Result<(), Errno>) {
        if let Err(error) = sent {
            log::warn!("lost the app in pane {name}: {error}");
            self.lose(name, error != Errno::PIPE);
        }
    }

    /// The connection to an app ended, or is of no more use. An app of the window's session is
    /// only gone if nobody answers at its socket any more. One that `answers` and does not get
    /// on with this window is not asked again at once.
    fn lose(&mut self, name: &str, answers: bool) {
        self.end(name);
        if !self.panes.get(name).is_some_and(|pane| pane.own.is_some()) {
            return;
        }
        if answers {
            self.rejoin_later(name);
        } else {
            self.rejoin(name);
        }
    }

    /// End the connection to the app in a pane, if there is one.
    fn end(&mut self, name: &str) {
        let Some(connection) = self
            .panes
            .get_mut(name)
            .and_then(|pane| pane.connection.take())
        else {
            return;
        };
        // This also wakes the source of the connection, which then removes itself.
        if let Err(error) = shutdown(&connection.socket, Shutdown::Both) {
            log::debug!("could not end the connection to pane {name}: {error}");
        }
        self.report(name, connection.number, None);
        self.forget_idle();
    }

    fn report(&mut self, pane: &str, connection: u64, picture: Option<Picture>) {
        let news = News {
            pane: pane.to_owned(),
            connection,
            picture,
        };
        self.done |= self.news.send(news).is_err() || !(self.wake)();
    }
}

#[cfg(test)]
#[path = "unit/apps.rs"]
mod tests;
