//! The graphical apps that run outside any pane, each in a process of its own (#1664), and their
//! panes in the session (#1665).
//!
//! Such an app belongs to the session that shows it, which can be on another computer. Its process
//! goes on when the window closes, is updated or loses the session. The next window of the session
//! finds it through its record here, see [`yinz_display::Apps::follow`]. What a session says never
//! starts an app, and never leads to one of another session.
//!
//! The session has a placeholder pane for each app. The window that starts an app asks for the pane
//! once. From then on every window of the session only asks where the panes of its apps are, and
//! gets the answer with the frames. A closed pane closes its app, and an app that ended closes its
//! pane, here or in the next window of the session.
use super::*;
use std::collections::BTreeMap;
use std::ffi::OsString;
use yinz_display::{AppId, Event, Launcher, OwnApp, Owner};
use yinz_types::{
    app_pane::{AppPane, AppPaneId, AppPaneRequest, MAX_APPS},
    render_negotiation::APP_PANES,
    session_destination::Destination,
    structured_render::AppPanePlace,
};

/// How long a window whose session ended waits until its apps know that.
const CLOSE_LIMIT: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct DetachedApps {
    /// The attachment and the session name for which the window looked for apps last.
    pub(super) followed: Option<(u64, String)>,
    /// The session whose apps the window has. None if it has none.
    owner: Option<Owner>,
    pub(super) running: BTreeMap<AppPaneId, Running>,
    /// Apps of the session that ended, while the session can still have a pane for them.
    ended: BTreeMap<AppPaneId, Ended>,
    /// What the window asked the session last.
    asked: Option<Question>,
    /// How many questions there were.
    questions: u64,
}

pub(super) struct Running {
    app: AppId,
    pub(super) program: String,
    /// The app is new enough for keys from the window.
    pub(super) takes_keys: bool,
    /// No window is still opening a pane for the app.
    pub(super) settled: bool,
    pub(super) pane: Pane,
    /// The attachment whose session last had a pane for the app.
    placed: Option<u64>,
    /// The app was asked to close.
    closing: bool,
}

/// What this window did for the pane of an app.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pane {
    /// Nothing. Another window started the app, or this one did before it was replaced.
    Found,
    /// The window started the app, and has to ask for the pane.
    Wanted,
    /// The session was asked for the pane. It is not asked again, whatever happens.
    Asked,
    Open,
}

struct Ended {
    app: AppId,
    /// The attachment whose session was asked to close the pane.
    told: Option<u64>,
}

struct Question {
    connection: u64,
    number: u64,
    /// The apps, and whether a session without a pane for one has lost the pane.
    apps: BTreeMap<AppPaneId, bool>,
}

/// The session as the records of its apps name it. None if the window does not know its host.
fn owner(machine: Destination, session: &str) -> Option<Owner> {
    let host = match machine {
        Destination::Local => None,
        Destination::Remote(host) => Some(host),
        Destination::CurrentServer => return None,
    };
    Some(Owner {
        host,
        session: session.to_owned(),
    })
}

/// The app as its session knows it. Both names have the same form.
fn id(app: &AppId) -> Option<AppPaneId> {
    app.as_str().parse().ok()
}

impl App {
    /// Look for the apps of the session that the window shows now, unless it did so already. A
    /// window that lost its session keeps the apps, as it comes back to them.
    pub(super) fn follow_detached_apps(&mut self) {
        for (machine, old, new) in self.bookmark_renames.take_seen() {
            self.rename_detached_apps(machine, &old, new);
        }
        let attached = session::interactive(&self.args)
            && self.sender.is_some()
            && self.connection_geometry.received_frame;
        let name = self.args.session_name.as_deref().unwrap_or_default();
        // An update gives the session's name to another server, and the apps stay with the name.
        if !attached || name.is_empty() || recovery::retired_name(name) {
            return;
        }
        let same = |(connection, followed): &(u64, String)| {
            *connection == self.connection_id && followed == name
        };
        if self.detached_apps.followed.as_ref().is_some_and(same) {
            return;
        }
        let owner = owner(self.endpoint.machine(), name);
        self.detached_apps.followed = Some((self.connection_id, name.to_owned()));
        if owner.is_some() {
            self.start_pane_apps();
        }
        let Some(apps) = self.pane_apps.running_mut() else {
            return;
        };
        if apps.follow(owner.clone()) {
            self.detached_apps.running.clear();
            self.detached_apps.ended.clear();
        }
        self.detached_apps.owner = owner;
    }

    /// A session of this window, in front or in the background, has a new name.
    fn rename_detached_apps(&mut self, machine: Destination, old: &str, new: String) {
        let (Some(from), Some(to)) = (owner(machine.clone(), old), owner(machine, &new)) else {
            return;
        };
        // Without one, the window has not been on any session that it could know apps of.
        let Some(apps) = self.pane_apps.running_mut() else {
            return;
        };
        apps.rename(from.clone(), to.clone());
        let detached = &mut self.detached_apps;
        if detached.owner.as_ref() == Some(&from) {
            detached.owner = Some(to);
            if let Some((_, name)) = &mut detached.followed {
                *name = new;
            }
        }
    }

    /// Take what happened to the apps.
    pub(super) fn receive_detached_apps(&mut self) {
        let Some(apps) = self.pane_apps.running_mut() else {
            return;
        };
        let events: Vec<_> = apps.events().collect();
        for event in events {
            #[cfg(feature = "attachment-test-support")]
            successor::hooks::observe(successor::hooks::Observed::DetachedApp(event.clone()));
            let DetachedApps { running, ended, .. } = &mut self.detached_apps;
            match event {
                Event::Started {
                    result: Ok(app), ..
                } => {
                    if let Some(id) = id(&app.id) {
                        running.insert(id, Running::new(app, Pane::Wanted));
                    }
                },
                Event::Found(app) => {
                    if let Some(id) = id(&app.id) {
                        running
                            .entry(id)
                            .or_insert_with(|| Running::new(app, Pane::Found));
                    }
                },
                // The reason is in the log.
                Event::Started { result: Err(_), .. } => {},
                Event::Settled(app) => {
                    if let Some(app) = id(&app).and_then(|id| running.get_mut(&id)) {
                        app.settled = true;
                    }
                },
                Event::Ended(app) => {
                    if let Some(id) = id(&app) {
                        running.remove(&id);
                        ended.entry(id).or_insert(Ended { app, told: None });
                    }
                },
            }
        }
    }

    /// Whether this app runs here, for the session that the window shows now.
    pub(super) fn has_detached_app(&self, app: AppPaneId) -> bool {
        self.follows_detached_apps() && self.detached_apps.running.contains_key(&app)
    }

    /// Whether the session has said that none of its tabs has a pane for this app.
    pub(super) fn lacks_pane(&self, app: AppPaneId) -> bool {
        let (Some(asked), Some(answer)) = (&self.detached_apps.asked, self.state.app_panes())
        else {
            return false;
        };
        asked.connection == self.connection_id
            && answer.question == asked.number
            && answer.apps.get(&app) == Some(&AppPanePlace::Missing)
    }

    pub(super) fn follows_detached_apps(&self) -> bool {
        let followed = self.detached_apps.followed.as_ref();
        followed.is_some_and(|(connection, _)| *connection == self.connection_id)
    }

    /// Ask the session for the panes of its apps, and do what follows from the answers.
    pub(super) fn sync_app_panes(&mut self) {
        // An answer from before the connection was lost says nothing about the session now.
        let attached = self.follows_detached_apps()
            && self.sender.is_some()
            && self.connection_geometry.received_frame
            && !self.opening_writes.pending()
            && self.lost.borrow().is_none();
        if !attached {
            return;
        }
        if !self.state.negotiated(APP_PANES) {
            // Such a session has never had a pane for an app.
            let ended = std::mem::take(&mut self.detached_apps.ended);
            if let Some(apps) = self.pane_apps.running_mut() {
                for app in ended.values() {
                    apps.forget(&app.app);
                }
            }
            return;
        }
        if let Err(error) = self.ask_for_app_panes() {
            // The connection is over. What the session still sent says whether the session is too.
            // If not, the next connection asks again.
            log::warn!("could not ask the session for the panes of apps: {error:#}");
            return;
        }
        self.take_app_panes();
    }

    fn ask_for_app_panes(&mut self) -> Result<()> {
        let connection = self.connection_id;
        let detached = &mut self.detached_apps;
        let mut requests = Vec::new();
        for (id, running) in &mut detached.running {
            if running.pane == Pane::Wanted {
                running.pane = Pane::Asked;
                requests.push(AppPaneRequest::Open(AppPane::new(*id, &running.program)));
            }
        }
        for (id, ended) in &mut detached.ended {
            if ended.told != Some(connection) {
                ended.told = Some(connection);
                requests.push(AppPaneRequest::Close(*id));
            }
        }
        let running = detached.running.iter().map(|(id, running)| {
            let lost = running.settled || running.pane != Pane::Found;
            (*id, lost)
        });
        let apps: BTreeMap<_, _> = running
            .chain(detached.ended.keys().map(|id| (*id, true)))
            .take(MAX_APPS)
            .collect();
        let same = match &detached.asked {
            Some(asked) if asked.connection == connection => asked.apps == apps,
            _ => apps.is_empty(),
        };
        if !same {
            detached.questions += 1;
            requests.push(AppPaneRequest::Find {
                question: detached.questions,
                apps: apps.keys().copied().collect(),
            });
            detached.asked = Some(Question {
                connection,
                number: detached.questions,
                apps,
            });
        }
        if requests.is_empty() {
            return Ok(());
        }
        for request in requests {
            self.send(ClientToServerMsg::AppPane(request))
                .context("send a request for an app's pane")?;
        }
        // The pane of a new app gets the focus.
        self.wait_for_app_panes()
    }

    /// Follow the session's latest answer. It is about the panes in all tabs, so a hidden pane is
    /// not a closed one.
    fn take_app_panes(&mut self) {
        let detached = &mut self.detached_apps;
        let (Some(asked), Some(answer), Some(apps)) = (
            &detached.asked,
            self.state.app_panes(),
            self.pane_apps.running_mut(),
        ) else {
            return;
        };
        if answer.question != asked.number {
            return;
        }
        let mut unexplained = Vec::new();
        for (id, lost) in &asked.apps {
            let Some(place) = answer.apps.get(id) else {
                // The pane is on its way.
                continue;
            };
            let missing = *place == AppPanePlace::Missing;
            if let Some(running) = detached.running.get_mut(id) {
                if !missing {
                    running.placed = Some(asked.connection);
                    if running.pane == Pane::Asked {
                        running.pane = Pane::Open;
                        apps.opened(&running.app);
                    }
                }
                if missing && *lost && !running.closing {
                    log::info!(
                        "closing {}, because its session has no pane for {id}",
                        running.program
                    );
                    running.closing = true;
                    apps.close(&running.app);
                    // Someone closed a pane that was here. Otherwise nobody asked for this.
                    if running.placed != Some(asked.connection) {
                        unexplained.push(AppPane::new(*id, &running.program));
                    }
                }
            } else if missing && let Some(ended) = detached.ended.remove(id) {
                apps.forget(&ended.app);
            }
        }
        for app in unexplained {
            self.show_closed_app(app.program());
        }
    }

    /// Say that the window, and not the user, ended an app. Without a pane, the app could not ask
    /// about unsaved work.
    fn show_closed_app(&mut self, program: &str) {
        let closed = format!(
            "Closed {program}, because this session has no pane for it{}",
            bookmarks::DISMISS_HINT
        );
        // One that nobody has dismissed yet can say how to recover an update.
        self.switch_notice = Some(match self.switch_notice.take() {
            Some(earlier) => format!("{earlier}\n{closed}"),
            None => closed,
        });
        self.pacer.schedule();
    }

    /// The attachment ended. If that is because the session is over, its apps have no panes any
    /// more, and no window can ask for them.
    pub(super) fn close_apps_of_ended_session(&mut self, ended: &Result<ExitReason>) {
        if !matches!(ended, Ok(ExitReason::SessionEnded)) || !self.follows_detached_apps() {
            return;
        }
        let running = std::mem::take(&mut self.detached_apps.running);
        let ended = std::mem::take(&mut self.detached_apps.ended);
        let Some(apps) = self.pane_apps.running_mut() else {
            return;
        };
        if running.is_empty() && ended.is_empty() {
            return;
        }
        for app in running.values() {
            apps.close(&app.app);
        }
        for app in ended.values() {
            apps.forget(&app.app);
        }
        // The window can be gone right after this.
        apps.flush(CLOSE_LIMIT);
    }
}

/// What #1662 and #1667 call.
#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "#1662 and #1667 call this")
)]
impl App {
    /// Start an app in a process of its own, for the session that the window shows, which then gets
    /// a pane for it. Returns the number that the app's [`Event::Started`] has.
    pub(super) fn start_detached_app(
        &mut self,
        program: OsString,
        args: Vec<OsString>,
    ) -> Result<u64> {
        if !self.state.negotiated(APP_PANES) {
            bail!(
                "this session runs a version of Yinz that has no panes for apps. Update it first"
            );
        }
        let launcher = Launcher {
            // Still the same program after an update has replaced the file.
            program: yinz_runtime::own_binary::running_image()
                .context("find the program of this window")?,
            args: vec![crate::DETACHED_APP_ARG.into()],
        };
        self.pane_apps
            .running_mut()
            .context("this window cannot show apps")?
            .launch(&launcher, program, args)
    }
}

impl DetachedApps {
    /// Whether the session of this connection was asked about the panes of the apps.
    pub(super) fn has_asked(&self, connection: u64) -> bool {
        let asked = self.asked.as_ref();
        asked.is_some_and(|asked| asked.connection == connection)
    }
}

impl Running {
    fn new(app: OwnApp, pane: Pane) -> Self {
        Self {
            app: app.id,
            program: app.program,
            takes_keys: app.takes_keys,
            settled: false,
            pane,
            placed: None,
            closing: false,
        }
    }
}

/// What tests ask for in place of #1662 and #1667.
#[cfg(feature = "attachment-test-support")]
impl App {
    pub(super) fn obey_app_requests(&mut self) {
        use successor::hooks::{self, AppRequest, Observed};
        // Until then the window does not know for which session it would start an app.
        if self.detached_apps.followed.is_none() {
            return;
        }
        for AppRequest { program, args } in hooks::take_app_requests(&self.wake_reader) {
            if let Err(error) = self.start_detached_app(program, args) {
                hooks::observe(Observed::DetachedApp(Event::Started {
                    start: 0,
                    result: Err(format!("{error:#}")),
                }));
            }
        }
    }
}
