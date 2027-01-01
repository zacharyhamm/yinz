//! The graphical apps that run outside any pane, each in a process of its own (#1664).
//!
//! Such an app belongs to the session that shows it, which can be on another computer. Its process
//! goes on when the window closes, is updated or loses the session. The next window of the session
//! finds it through its record here, see [`yinz_display::Apps::follow`]. What a session says never
//! starts an app, and never leads to one of another session.
//!
//! Only the window's own code starts an app. #1665 shows it in a pane of the session, and tells
//! this module which panes the session has. Until then no production window has such an app.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use yinz_display::{AppId, Event, Launcher, Owner};
use yinz_types::session_destination::Destination;

#[derive(Default)]
pub(super) struct DetachedApps {
    /// The attachment and the session name for which the window looked for apps last.
    pub(super) followed: Option<(u64, String)>,
    /// The session whose apps the window has. None if it has none.
    owner: Option<Owner>,
    pub(super) running: BTreeMap<AppId, Running>,
}

pub(super) struct Running {
    pub(super) program: String,
    /// No window is still opening a pane for the app.
    pub(super) settled: bool,
}

/// The apps that need a pane, from before the session was asked which panes it has.
#[derive(Debug)]
pub(super) struct Expected {
    /// The attachment that is asked.
    connection: u64,
    apps: BTreeSet<AppId>,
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
            let running = &mut self.detached_apps.running;
            match event {
                Event::Started {
                    result: Ok((app, program)),
                    ..
                }
                | Event::Found(app, program) => {
                    running.entry(app).or_insert(Running {
                        program,
                        settled: false,
                    });
                },
                // The reason is in the log.
                Event::Started { result: Err(_), .. } => {},
                Event::Settled(app) => {
                    if let Some(app) = running.get_mut(&app) {
                        app.settled = true;
                    }
                },
                Event::Ended(app) => {
                    running.remove(&app);
                },
            }
        }
    }
}

/// What #1665 and #1667 call.
#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "#1665 and #1667 call these")
)]
impl App {
    /// Start an app in a process of its own, for the session that the window shows. Returns the
    /// number that the app's [`Event::Started`] has. The app then waits for
    /// [`Self::opened_app_pane`].
    pub(super) fn start_detached_app(
        &mut self,
        program: OsString,
        args: Vec<OsString>,
    ) -> Result<u64> {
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

    /// The session has a pane for the app that this window started, or will not get one. Until
    /// then no window misses the pane.
    pub(super) fn opened_app_pane(&mut self, app: &AppId) {
        if let Some(apps) = self.pane_apps.running_mut() {
            apps.opened(app);
        }
    }

    /// The app's pane was closed, so the app has to close as well.
    pub(super) fn close_detached_app(&mut self, app: &AppId) {
        if let Some(apps) = self.pane_apps.running_mut() {
            apps.close(app);
        }
    }

    /// The apps that should have a pane in the session. Take this before asking the session which
    /// panes it has in all tabs, and pass it to [`Self::close_apps_without_pane`] with the answer.
    /// It leaves out an app whose pane is still being opened, and is worth a question again when
    /// another one has settled.
    pub(super) fn expected_app_panes(&self) -> Expected {
        let running = self.detached_apps.running.iter();
        Expected {
            connection: self.connection_id,
            apps: running
                .filter(|(_, running)| running.settled)
                .map(|(app, _)| app.clone())
                .collect(),
        }
    }

    /// The session has confirmed that these are all of its panes for apps. Ask every expected app
    /// without one to close. The panes of a frame are not enough, as they are only the visible
    /// ones.
    pub(super) fn close_apps_without_pane(&mut self, expected: Expected, panes: &BTreeSet<AppId>) {
        // An answer from before the connection was lost says nothing about the session now.
        let attached = self.sender.is_some()
            && self.lost.borrow().is_none()
            && expected.connection == self.connection_id;
        if !attached {
            return;
        }
        for app in expected.apps.difference(panes) {
            if let Some(Running { program, .. }) = self.detached_apps.running.get(app) {
                log::info!("closing {program}, because its session has no pane for {app}");
                self.close_detached_app(app);
            }
        }
    }
}

/// What tests ask for in place of #1665 and #1667.
#[cfg(feature = "attachment-test-support")]
impl App {
    pub(super) fn obey_app_requests(&mut self) {
        use successor::hooks::{self, AppRequest, Observed};
        // Until then the window does not know for which session it would start an app.
        if self.detached_apps.followed.is_none() {
            return;
        }
        for request in hooks::take_app_requests(&self.wake_reader) {
            match request {
                AppRequest::Start(program, args) => {
                    if let Err(error) = self.start_detached_app(program, args) {
                        hooks::observe(Observed::DetachedApp(Event::Started {
                            start: 0,
                            result: Err(format!("{error:#}")),
                        }));
                    }
                },
                AppRequest::Opened(app) => self.opened_app_pane(&app),
                AppRequest::Close(app) => self.close_detached_app(&app),
                AppRequest::Panes(panes) => {
                    let expected = self.expected_app_panes();
                    let missing = expected.apps.difference(&panes);
                    hooks::observe(Observed::AppsWithoutPane(
                        missing.map(AppId::to_string).collect(),
                    ));
                    self.close_apps_without_pane(expected, &panes);
                },
            }
        }
    }
}
