//! The graphical apps in the window's panes: those that `yinz open` runs there (#1393), and those
//! of this computer that a session only has a placeholder for (#1665, see `detached_apps.rs`).
//!
//! A window of a local session looks for the app of every pane that it shows. In a remote session
//! only a placeholder can have an app. The window tells the app the size of the pane and whether the
//! user types there, and takes the app's pictures. All of that runs on a thread of
//! [`yinz_display::Apps`]. Each frame draws the pictures that have exactly the size of their panes.
//! Every other pane shows its text.
//!
//! Every window also finds out at its start whether this computer can run such apps, whatever
//! session it shows. The result does not change what the window does.
use super::*;
use crate::render::{renderer::PanePicture, scene::PixelRect};
use std::collections::BTreeMap;
use std::sync::OnceLock;
use yinz_display::{Apps, Picture, View};
use yinz_types::{
    app_pane::AppPaneId,
    internal_ids::TerminalId,
    structured_render::{AppPanes, PaneAssociation},
};

/// How long a window that closes right after its start lets the check clean up after itself.
const CHECK_LIMIT: Duration = Duration::from_millis(500);

/// What a pane can show an app of. It is also what finds the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    /// The pane with this full reference, in which `yinz open` can run.
    Pane([u8; 12]),
    /// A placeholder for an app outside any pane.
    Detached(AppPaneId),
}

#[derive(Default)]
pub(super) struct PaneApps {
    support: Support,
    apps: Connections,
    /// What the apps know about the visible panes.
    shown: Vec<(Source, View)>,
    /// What the apps' thread knows about the window's focus.
    focused: bool,
    /// The latest picture of every connected app. An app whose pane comes back does not send it
    /// again.
    pictures: BTreeMap<String, Latest>,
    /// How many pictures came.
    received: u64,
}

/// Whether this computer can run Wayland apps, or why not. Empty while that is checked.
type Outcome = Arc<OnceLock<Result<(), String>>>;

#[derive(Default)]
struct Support {
    outcome: Outcome,
    checking: Option<Receiver<()>>,
}

#[derive(Default)]
enum Connections {
    /// The window has shown no local pane, and no session that can have apps outside a pane.
    #[default]
    None,
    Running(Apps),
    /// Their thread could not start.
    Failed,
}

pub(super) struct Latest {
    pub(super) connection: u64,
    /// The window has drawn a frame since this came.
    presented: bool,
    /// Which one of all pictures this is.
    number: u64,
    picture: Picture,
}

/// Where a pane of the current frame has room for an app. Positions are from the grid's origin.
pub(super) struct Space {
    /// The whole content, whatever covers it.
    size: (u32, u32),
    pub(super) origin: (i32, i32),
    /// What nothing covers.
    pub(super) regions: Vec<PixelRect>,
}

/// An app whose picture has exactly the size of its pane. Other panes can cover all of it.
pub(super) struct FittingApp<'a> {
    pub(super) pane: usize,
    pub(super) latest: &'a Latest,
    pub(super) space: Space,
}

impl App {
    /// Find out on a thread of its own whether this computer can run Wayland apps. This starts
    /// no app, and a failure changes nothing for the window.
    pub(super) fn check_app_support(&mut self) {
        let support = &mut self.pane_apps.support;
        let outcome = support.outcome.clone();
        let paths = self.paths.clone();
        let (done, checking) = mpsc::channel();
        let checked = std::thread::Builder::new()
            .name("native-app-support".into())
            .spawn(move || {
                let checked = yinz_display::check(paths.tmp_dir(), paths.keymap_dir());
                record_support(&outcome, checked);
                drop(done);
            })
            .context("check off the window thread whether apps can run");
        match checked {
            Ok(_) => support.checking = Some(checking),
            Err(error) => record_support(&support.outcome, Err(error)),
        }
    }

    /// Wait briefly for a check that still runs: the process exits without waiting for threads,
    /// and that would leave the check's socket behind.
    pub(super) fn finish_app_check(&mut self) {
        if let Some(checking) = self.pane_apps.support.checking.take()
            && checking.recv_timeout(CHECK_LIMIT) == Err(mpsc::RecvTimeoutError::Timeout)
        {
            log::warn!("closing while the check for Wayland apps still runs");
        }
    }

    /// The panes of the current frame that can have an app, by their index. Only a local session
    /// has those of `yinz open`: another machine's panes can have the same references as this
    /// one's. A placeholder counts only if its app runs here for this session.
    fn app_panes(&self) -> impl Iterator<Item = (Source, usize)> + '_ {
        let attached = session::interactive(&self.args)
            && self.sender.is_some()
            && self.connection_geometry.received_frame;
        let local = attached && matches!(self.endpoint, session::Endpoint::Local);
        let sources = if local {
            self.state.pane_associations()
        } else {
            &[]
        };
        let opened = sources.iter().filter_map(|source| {
            let same = |other: &&PaneAssociation| other.supervisor == source.supervisor;
            (sources.iter().filter(same).count() == 1)
                .then_some((Source::Pane(source.supervisor), usize::from(source.pane)))
        });
        let placeholders = self.state.app_panes().filter(|_| attached);
        let detached = placeholders
            .into_iter()
            .flat_map(AppPanes::visible)
            .filter(|(app, ..)| self.has_detached_app(*app))
            .map(|(app, pane, _)| (Source::Detached(app), usize::from(pane)));
        opened.chain(detached)
    }

    /// What this pane of the current frame can show an app of, and its terminal.
    pub(super) fn pane_source(&self, pane: usize) -> Option<(Source, TerminalId)> {
        let opened = self
            .state
            .pane_associations()
            .iter()
            .find(|source| usize::from(source.pane) == pane)
            .map(|source| (Source::Pane(source.supervisor), source.terminal));
        opened.or_else(|| {
            self.state
                .app_panes()?
                .visible()
                .find(|(_, at, _)| usize::from(*at) == pane)
                .map(|(app, _, terminal)| (Source::Detached(app), terminal))
        })
    }

    /// The room for an app in this pane, which has to be drawn whole. `None` if the pane has none,
    /// or has rows of its own above its content, or the server cannot say whether it has.
    fn app_space(&self, pane: usize) -> Option<Space> {
        if self.state.pane_has_header(pane)? {
            return None;
        }
        let cell = self.cache.metrics();
        let held = HeldOut::of(self.state.geometry(), pane)?;
        let content = held.content.pixels(cell);
        (!content.is_empty()).then(|| Space {
            size: (
                (content.right - content.left) as u32,
                (content.bottom - content.top) as u32,
            ),
            origin: (content.left, content.top),
            regions: held.regions(cell),
        })
    }

    /// The panes that an app can be in, with their space.
    pub(super) fn visible_app_panes(&self) -> Vec<(Source, View)> {
        let focused = self.user_is_here();
        let panes = &self.state.geometry().panes;
        self.app_panes()
            .filter_map(|(source, pane)| {
                let (width, height) = self.app_space(pane)?.size;
                let view = View {
                    width,
                    height,
                    focused: focused && panes.get(pane)?.focused(),
                };
                Some((source, view))
            })
            .collect()
    }

    /// The apps of the current frame. One that has not drawn the size of its pane yet is not
    /// there. Drawing and the pointer both use this, so they agree on where an app is.
    pub(super) fn fitting_apps(&self) -> Vec<FittingApp<'_>> {
        if self.pane_apps.pictures.is_empty() {
            return Vec::new();
        }
        self.app_panes()
            .filter_map(|(source, pane)| {
                let latest = self.pane_apps.pictures.get(&source.name())?;
                let space = self.app_space(pane)?;
                let drawn = (latest.picture.width(), latest.picture.height());
                let fits = drawn == (space.size.0 as usize, space.size.1 as usize);
                fits.then_some(FittingApp {
                    pane,
                    latest,
                    space,
                })
            })
            .collect()
    }

    /// What to draw of the apps in the current frame. One that is covered is not there.
    pub(super) fn app_pictures(&self) -> Vec<PanePicture<'_>> {
        self.fitting_apps()
            .into_iter()
            .filter(|app| !app.space.regions.is_empty())
            .map(|app| PanePicture {
                source: app.latest.connection,
                revision: app.latest.number,
                size: app.space.size,
                pixels: app.latest.picture.pixels(),
                origin: app.space.origin,
                regions: app.space.regions,
            })
            .collect()
    }

    /// Whether the desktop has given this window the focus. `focused` alone is also true for a new
    /// window that opened behind another one and has not heard of any focus.
    fn user_is_here(&self) -> bool {
        self.focused
            && self
                .surfaces
                .as_ref()
                .is_none_or(|surfaces| surfaces.window.has_focus())
    }

    /// Tell the apps what changed for their panes since the last turn of the event loop.
    pub(super) fn follow_pane_apps(&mut self) {
        self.follow_detached_apps();
        #[cfg(feature = "attachment-test-support")]
        self.obey_app_requests();
        self.sync_app_panes();
        if let Err(error) = self.follow_app_keys() {
            log::warn!("could not send what the user typed: {error:#}");
        }
        // The pointer leaves an app before the app's pane does.
        self.follow_app_pointer();
        self.show_pane_apps();
    }

    /// Tell the apps which panes are visible, and which of them the user is in.
    pub(super) fn show_pane_apps(&mut self) {
        let shown = self.visible_app_panes();
        let focused = self.user_is_here();
        if !shown.is_empty() {
            self.start_pane_apps();
        }
        let Connections::Running(apps) = &self.pane_apps.apps else {
            return;
        };
        let changed = shown != self.pane_apps.shown;
        if changed {
            let panes = shown.iter().map(|(source, view)| (source.name(), *view));
            apps.show(panes.collect());
        }
        // After the panes, so that an app that comes here gets its space here at once.
        if focused != self.pane_apps.focused {
            apps.focus(focused);
            self.pane_apps.focused = focused;
        }
        if changed {
            self.pane_apps.shown = shown;
            self.schedule_for_apps();
        }
    }

    /// Start the thread for apps, unless it runs or could not start.
    pub(super) fn start_pane_apps(&mut self) {
        if !matches!(self.pane_apps.apps, Connections::None) {
            return;
        }
        let wake = self.wake_reader.clone();
        let started = Apps::start(self.paths.app_socket_dir(), move || wake(APPS_WAKE));
        self.pane_apps.apps = match started {
            Ok(apps) => Connections::Running(apps),
            Err(error) => {
                log::error!("the apps in panes stay hidden: {error:#}");
                Connections::Failed
            },
        };
    }

    /// Take what the apps sent.
    pub(super) fn receive_pane_apps(&mut self) {
        self.receive_detached_apps();
        self.sync_app_panes();
        let Connections::Running(apps) = &self.pane_apps.apps else {
            return;
        };
        for news in apps.news() {
            #[cfg(feature = "attachment-test-support")]
            successor::hooks::observe(successor::hooks::Observed::App {
                pane: news.pane.clone(),
                picture: news.picture.as_ref().map(|picture| {
                    let first = picture.pixels().first().copied().unwrap_or_default();
                    (picture.width(), picture.height(), first)
                }),
            });
            match news.picture {
                Some(picture) => {
                    self.pane_apps.received += 1;
                    let latest = Latest {
                        connection: news.connection,
                        presented: false,
                        number: self.pane_apps.received,
                        picture,
                    };
                    self.pane_apps.pictures.insert(news.pane, latest);
                },
                None => {
                    // The text of the pane has to come back.
                    if self.pane_apps.pictures.remove(&news.pane).is_some() {
                        self.pacer.schedule();
                    }
                },
            }
        }
        let cursors: Vec<_> = apps.cursors().collect();
        self.app_pointer.receive(cursors);
        self.follow_app_pointer();
        self.schedule_for_apps();
    }

    /// Draw a frame if a visible app waits for one.
    fn schedule_for_apps(&mut self) {
        if self.pane_apps.waiting().next().is_some() {
            self.pacer.schedule();
        }
    }

    /// A frame of the session is on the screen. Each app whose picture came before it can draw
    /// the next one, so none draws more often than the window does.
    pub(super) fn pane_apps_presented(&mut self) {
        let waiting: Vec<_> = self.pane_apps.waiting().map(str::to_owned).collect();
        let Connections::Running(apps) = &self.pane_apps.apps else {
            return;
        };
        for pane in waiting {
            if let Some(latest) = self.pane_apps.pictures.get_mut(&pane) {
                latest.presented = true;
                apps.presented(latest.connection);
            }
        }
    }
}

impl PaneApps {
    /// Whether any app has drawn something.
    pub(super) fn drawn(&self) -> bool {
        !self.pictures.is_empty()
    }

    /// Tell an app what the pointer did over it.
    pub(super) fn point(&self, connection: u64, input: yinz_display::Input) {
        if let Connections::Running(apps) = &self.apps {
            apps.point(connection, input);
        }
    }

    /// Type a key into an app that runs outside any pane.
    pub(super) fn type_key(&self, app: AppPaneId, key: &yinz_types::keys::KeyWithModifier) {
        if let Connections::Running(apps) = &self.apps {
            apps.type_key(&Source::Detached(app).name(), key);
        }
    }

    /// The connections to apps, once there can be any.
    pub(super) fn running_mut(&mut self) -> Option<&mut Apps> {
        match &mut self.apps {
            Connections::Running(apps) => Some(apps),
            Connections::None | Connections::Failed => None,
        }
    }

    /// The visible panes with a picture that no frame followed.
    fn waiting(&self) -> impl Iterator<Item = &str> {
        self.shown.iter().filter_map(|(source, _)| {
            let (pane, latest) = self.pictures.get_key_value(source.name().as_str())?;
            (!latest.presented).then_some(pane.as_str())
        })
    }

    /// Whether this computer can run Wayland apps, or why not. `None` while that is checked.
    #[cfg_attr(
        not(all(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "the palette of #1662 shows it")
    )]
    pub(super) fn support(&self) -> Option<&Result<(), String>> {
        self.support.outcome.get()
    }
}

impl Source {
    /// The name of the app's socket. Frames carry only ASCII references.
    fn name(&self) -> String {
        match self {
            Self::Pane(reference) => String::from_utf8_lossy(reference).into_owned(),
            Self::Detached(app) => app.to_string(),
        }
    }
}

fn record_support(outcome: &Outcome, checked: Result<()>) {
    let checked = outcome.get_or_init(|| checked.map_err(|error| format!("{error:#}")));
    match checked {
        Ok(()) => log::info!("this computer can run Wayland apps for the terminal"),
        Err(reason) => log::warn!("the terminal cannot run Wayland apps: {reason}"),
    }
    #[cfg(feature = "attachment-test-support")]
    successor::hooks::observe(successor::hooks::Observed::AppSupport {
        refusal: checked.clone().err(),
    });
}
