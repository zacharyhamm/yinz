//! A window's side of the apps in its panes.
//!
//! A thread of its own finds the apps, listens to them and copies their pictures, so that no app
//! can hold up the window.
use crate::{
    socket::Directory,
    wire::{self, Request, Update, View, VERSION},
    Picture,
};
use anyhow::{anyhow, Context};
use smithay::reexports::{
    calloop::{
        channel::{self, Channel},
        generic::Generic,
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
    mem::MaybeUninit,
    os::fd::OwnedFd,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
};

/// The visible panes of a window, by their whole references.
type Views = BTreeMap<String, View>;

/// The apps in a window's panes. Dropping it ends the window's connections. The apps go on.
pub struct Apps {
    tasks: channel::Sender<Task>,
    news: mpsc::Receiver<News>,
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

enum Task {
    Show(Views),
    Focus(bool),
    Presented(u64),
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
        std::thread::Builder::new()
            .name("pane-apps".to_owned())
            .spawn(move || {
                if let Err(error) = read(sockets, queue, sender, wake) {
                    log::error!("could not go on showing the apps in panes: {error:#}");
                }
            })
            .context("start a thread for the apps in panes")?;
        Ok(Self { tasks, news })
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

    fn tell(&self, task: Task) {
        // The thread logs why it ended.
        if self.tasks.send(task).is_err() {
            log::debug!("the thread for the apps in panes has ended");
        }
    }
}

fn read(
    sockets: PathBuf,
    tasks: Channel<Task>,
    news: mpsc::Sender<News>,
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
        sources: events.handle(),
        news,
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
    sources: LoopHandle<'static, Self>,
    news: mpsc::Sender<News>,
    wake: Box<dyn Fn() -> bool>,
    /// The window is gone.
    done: bool,
}

#[derive(Default)]
struct Pane {
    /// None while the pane is hidden.
    view: Option<View>,
    connection: Option<Connection>,
}

struct Connection {
    number: u64,
    socket: Rc<OwnedFd>,
    /// The app speaks this version.
    greeted: bool,
    /// What the app was told last. None before anything.
    told: Option<Request>,
    /// The app sent a picture that the window has not answered.
    owed: bool,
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
                let name = self.panes.iter().find_map(|(name, pane)| {
                    let connection = pane.connection.as_ref()?;
                    (connection.number == number).then(|| name.clone())
                });
                // Otherwise the connection ended meanwhile.
                if let Some(name) = name {
                    self.answer(&name);
                }
            },
        }
    }

    /// Take every app in a visible pane from the window that has it. One that has not greeted yet
    /// is taken when it does.
    fn take_apps(&mut self) {
        for name in self.panes.keys().cloned().collect::<Vec<_>>() {
            let connection = self
                .panes
                .get(&name)
                .and_then(|pane| pane.connection.as_ref())
                .filter(|connection| matches!(connection.told, Some(Request::Show(_))));
            if let Some(connection) = connection {
                let sent = Request::Take.send(&connection.socket);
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
                    connection: None,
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

    /// Drop the hidden panes that have no connection.
    fn forget_idle(&mut self) {
        self.panes
            .retain(|_, pane| pane.view.is_some() || pane.connection.is_some());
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
        if let Err(error) = self.connect(name) {
            // Panes come and go often, and the reason is mostly the same for all of them.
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
        let Some(socket) = Directory::open(&self.sockets)?.connect(name)? else {
            return Ok(());
        };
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
                greeted: false,
                told: None,
                owed: false,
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
            WatchFlags::CREATE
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
            self.unsupported.remove(&name);
            // The app that the pane had is gone, or it would still have its socket.
            self.end(&name);
            self.find_app(&name);
        }
        if lost {
            self.watching = false;
        }
        if lost || missed {
            self.unsupported.clear();
            self.find_apps();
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
                self.end(name);
                return PostAction::Remove;
            },
            Err(Errno::WOULDBLOCK | Errno::INTR) => return PostAction::Continue,
            Err(error) => {
                log::warn!("lost the app in pane {name}: {error}");
                self.end(name);
                return PostAction::Remove;
            },
        };
        if !connection.greeted {
            match packet.greeting() {
                Some(VERSION) => {
                    connection.greeted = true;
                    self.tell(name);
                    return PostAction::Continue;
                },
                Some(version) => log::warn!(
                    "another version of Yinz started the app in pane {name}. Restart the app to \
                     show it in this window. (The app uses version {version} of the \
                     connection, and this window version {VERSION}.)"
                ),
                None => log::warn!("the socket of pane {name} does not belong to an app"),
            }
            self.unsupported.insert(name.to_owned());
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
            Err(error) => {
                log::warn!("could not understand the app in pane {name}: {error:#}");
                self.end(name);
                PostAction::Remove
            },
        }
    }

    /// Tell the app about its pane, if that changed.
    fn tell(&mut self, name: &str) {
        let Some(pane) = self.panes.get_mut(name) else {
            return;
        };
        let Some(connection) = pane.connection.as_mut().filter(|app| app.greeted) else {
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
        let mut sent = request.send(&connection.socket);
        connection.told = Some(request);
        if appears && self.focused {
            sent = sent.and_then(|()| Request::Take.send(&connection.socket));
        }
        self.check(name, sent);
    }

    /// End the connection if the app did not take a request. It is gone, or so far behind that
    /// waiting for it would hold up the others.
    fn check(&mut self, name: &str, sent: Result<(), Errno>) {
        if let Err(error) = sent {
            log::warn!("lost the app in pane {name}: {error}");
            self.end(name);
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
