//! Session publication ownership and per-incarnation request slots.
use std::collections::{BTreeMap, HashMap};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use yinz_bus::web::ReplySlot;
use yinz_runtime::errors::prelude::*;
use yinz_types::data::WebSection;
use yinz_types::internal_ids::PluginId;
use yinz_types::web::{Site, SiteHandle, StaticFile, WebReply};

mod cards;
pub(crate) use cards::PublishedCard;

pub(crate) type WebPending = HashMap<u64, ReplySlot>;
pub(crate) fn unavailable() -> WebReply {
    WebReply::Unavailable {
        reason: "web plugin unavailable".into(),
        retry_after_s: 5,
    }
}

/// A queued executor closure can disappear without running (for example at shutdown).
/// Resolve explicitly even when a bus instruction still holds another slot clone.
pub(crate) struct QueuedReply(Option<ReplySlot>);
impl QueuedReply {
    pub fn new(reply: ReplySlot) -> Self {
        Self(Some(reply))
    }
    pub fn delivered(&mut self) {
        self.0.take();
    }
}
impl Drop for QueuedReply {
    fn drop(&mut self) {
        if let Some(reply) = self.0.take() {
            reply.send(unavailable());
        }
    }
}

#[derive(Clone, Default, Debug)]
pub(crate) struct WebHost(Arc<Mutex<State>>);
#[derive(Debug)]
struct Instance {
    id: PluginId,
    pending: Arc<Mutex<WebPending>>,
    unavailable: Arc<AtomicBool>,
    loaded: bool,
}

/// The builtin app lists at most this many sections, counting the reserved ones.
const MAX_SECTIONS: usize = 8;

/// A section ID and the plugin it is reserved for. The first plugin to register an ID keeps it
/// until it unloads, so a reload or a crash cannot hand its routes to another plugin.
#[derive(Debug)]
struct Section {
    id: String,
    // IDs and module URLs can both be reused while an old tab still has the module cached.
    registration: String,
    plugin: PluginId,
    /// Kept while the section is not live, so the app still lists it. Its page then says that it
    /// cannot be shown, and links to it work again once the plugin is back.
    label: String,
    module: String,
    /// `None` while the plugin has no running instance that registered it.
    live: Option<LiveSection>,
    /// The ticket of the reload that retired this section, until its replacement registers it.
    reload: Option<u64>,
}
#[derive(Debug)]
struct LiveSection {
    generation: u64,
    files: BTreeMap<String, StaticFile>,
}

/// One `HttpSection` call whose ID, label and module passed [`SectionRequest::new`].
#[derive(Debug)]
pub(crate) struct SectionRequest {
    id: String,
    label: String,
    module: String,
}
impl SectionRequest {
    /// The rules of the frontend's `normalizeSections`, which drops a section that fails them.
    pub fn new(id: String, label: String, module: String) -> Result<Self> {
        anyhow::ensure!(
            valid_section_id(&id),
            "invalid section ID: use 1 to 32 lowercase letters, digits and hyphens, starting \
             with a letter"
        );
        anyhow::ensure!(
            valid_label(&label),
            "invalid section label: use 1 to 32 characters without control characters"
        );
        let component = |part: &str| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
        };
        anyhow::ensure!(
            module.ends_with(".js")
                && module.split('/').all(component)
                && section_prefix(&id).len() + module.len() <= 256,
            "invalid section module: name a .js file inside the section directory"
        );
        Ok(Self { id, label, module })
    }
}
// JavaScript's trim also removes U+FEFF.
pub(crate) fn nonblank_label(text: &str) -> bool {
    !text.chars().all(|c| c.is_whitespace() || c == '\u{feff}')
}

fn valid_label(label: &str) -> bool {
    nonblank_label(label) && label.chars().count() <= 32 && !label.chars().any(char::is_control)
}

fn valid_section_id(id: &str) -> bool {
    let mut letters = id.bytes();
    id.len() <= 32
        && letters.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && letters.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn section_prefix(id: &str) -> String {
    format!("/static/plugins/{id}/")
}

#[derive(Default, Debug)]
struct State {
    target: Option<PluginId>,
    configured: Option<yinz_types::input::layout::RunPlugin>,
    startup: Option<super::web_startup::Startup>,
    permission_generation: Option<u64>,
    site: Option<SiteHandle>,
    instances: BTreeMap<u64, Instance>,
    /// In registration order, which a reload keeps.
    sections: Vec<Section>,
    cards: Vec<cards::Registration>,
    /// Counts the changes to the listed sections. A section that only stops running is still listed.
    section_revision: u64,
    /// The app generation that last read the sections, and the revision it was given.
    sections_read: Option<(u64, u64)>,
    /// The app generation and revision of the last change notice.
    sections_noticed: Option<(u64, u64)>,
    last_section_reload: u64,
}
impl WebHost {
    pub fn new(site: Option<SiteHandle>) -> Self {
        Self(Arc::new(Mutex::new(State {
            site,
            ..Default::default()
        })))
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn configure(&self, params: &yinz_bus::web::WebPluginParams) {
        let mut state = self.state();
        state.configured = params.plugin.get_run_plugin();
        state.startup = Some(super::web_startup::Startup::new(params.application.clone()));
    }
    pub fn configured(&self) -> Option<yinz_types::input::layout::RunPlugin> {
        self.state().configured.clone()
    }
    pub fn target(&self) -> Option<PluginId> {
        self.state().target
    }
    pub fn reserve(&self, id: PluginId) {
        let mut state = self.state();
        if state.target.is_none() && !state.startup.as_ref().is_some_and(|s| s.stopped()) {
            state.target = Some(id);
            if let Some(startup) = &mut state.startup {
                startup.reserve(id);
            }
        }
    }
    pub fn begin_load(&self, id: PluginId, load: u64) {
        let mut state = self.state();
        if state.target == Some(id)
            && let Some(startup) = &mut state.startup
        {
            startup.begin(id, load, std::time::Instant::now());
        }
    }
    pub fn loaded(&self, id: PluginId, generation: u64) {
        let mut state = self.state();
        if state.target == Some(id)
            && let Some(instance) = state.instances.get_mut(&generation)
        {
            instance.loaded = true;
        }
        Self::refresh_in(&mut state, std::time::Instant::now());
    }
    fn refresh_in(state: &mut State, now: std::time::Instant) {
        let generation = state.target.and_then(|id| Self::selected_in(state, id));
        // A selected parent can disappear on an executor before its cancellation message
        // arrives. Its permission clock must never remain attached to the next parent.
        if state.permission_generation.is_some() && state.permission_generation != generation {
            state.permission_generation = None;
            if let Some(startup) = &mut state.startup {
                startup.permission(false, now);
            }
        }
        let published = generation.is_some_and(|generation| {
            state.instances.get(&generation).is_some_and(|i| i.loaded)
                && state
                    .site
                    .as_ref()
                    .and_then(SiteHandle::current)
                    .is_some_and(|site| {
                        site.generation == generation
                            && (!site.pages.is_empty()
                                || site.assets.values().any(|files| !files.is_empty()))
                    })
        });
        if let Some(startup) = &mut state.startup {
            startup.refresh(generation, published, now);
        }
    }
    pub fn pulse(&self, now: std::time::Instant) -> super::web_startup::Action {
        let mut state = self.state();
        Self::refresh_in(&mut state, now);
        state
            .startup
            .as_mut()
            .map_or(super::web_startup::Action::None, |s| s.pulse(now))
    }
    pub fn failed(
        &self,
        id: PluginId,
        load: Option<u64>,
        generation: Option<u64>,
        failure: yinz_types::web::ApplicationFailure,
    ) {
        let mut state = self.state();
        if state.target == Some(id)
            && let Some(startup) = &mut state.startup
        {
            startup.fail(load, generation, failure, std::time::Instant::now());
        }
    }
    pub fn start_failed(&self, failure: yinz_types::web::ApplicationFailure) {
        let mut state = self.state();
        if let Some(startup) = &mut state.startup {
            startup.start_failed(failure, std::time::Instant::now());
        }
    }
    pub fn paused(&self, paused: bool) {
        if let Some(startup) = &mut self.state().startup {
            startup.pause(paused, std::time::Instant::now());
        }
    }
    /// Permission recipients identify their parent even for worker requests. Validate both
    /// incarnation and load here, atomically with publication/retirement, never by plugin ID alone.
    pub fn permissions_pending(
        &self,
        id: PluginId,
        load: u64,
        generations: &std::collections::HashSet<u64>,
    ) {
        let mut state = self.state();
        if state.target != Some(id)
            || !state
                .startup
                .as_ref()
                .is_some_and(|s| s.status().load == Some(load) && !s.stopped())
        {
            return;
        }
        let selected = Self::selected_in(&state, id);
        let waiting = selected.filter(|generation| generations.contains(generation));
        state.permission_generation = waiting;
        if let Some(startup) = &mut state.startup {
            startup.permission(waiting.is_some(), std::time::Instant::now());
        }
    }
    pub fn permission_denied(&self, id: PluginId, load: u64, generation: u64) {
        let mut state = self.state();
        if state.target != Some(id) || Self::selected_in(&state, id) != Some(generation) {
            return;
        }
        if let Some(startup) = &mut state.startup {
            startup.fail(
                Some(load),
                Some(generation),
                yinz_types::web::ApplicationFailure::PermissionDenied,
                std::time::Instant::now(),
            );
        }
    }
    pub fn reset(&self, id: PluginId) {
        let mut state = self.state();
        if state.target == Some(id) {
            state.permission_generation = None;
        }
        if state.target == Some(id)
            && let Some(startup) = &mut state.startup
        {
            startup.reset();
        }
    }
    pub fn stop(&self, id: PluginId) {
        let mut state = self.state();
        if state.target == Some(id) {
            state.permission_generation = None;
        }
        if state.target == Some(id)
            && let Some(startup) = &mut state.startup
        {
            startup.stop();
        }
    }
    pub fn status(&self) -> Option<yinz_types::web::ApplicationStatus> {
        self.state().startup.as_ref().map(|s| s.status())
    }
    pub fn set_target(&self, id: Option<PluginId>) {
        let mut state = self.state();
        if state.target != id
            && let Some(site) = &state.site
        {
            site.set(None);
        }
        state.target = id;
    }
    pub fn is_target(&self, id: PluginId) -> bool {
        self.state().target == Some(id)
    }
    pub fn register(
        &self,
        id: PluginId,
        generation: u64,
        pending: Arc<Mutex<WebPending>>,
        unavailable: Arc<AtomicBool>,
    ) {
        self.state().instances.insert(
            generation,
            Instance {
                id,
                pending,
                unavailable,
                loaded: false,
            },
        );
        Self::refresh_in(&mut self.state(), std::time::Instant::now());
    }
    /// First live parent instance; workers never register publication or reply authority.
    pub fn selected(&self, id: PluginId) -> Option<u64> {
        let state = self.state();
        (state.target == Some(id))
            .then(|| Self::selected_in(&state, id))
            .flatten()
    }
    fn selected_in(state: &State, id: PluginId) -> Option<u64> {
        state
            .instances
            .iter()
            .find(|(_, instance)| {
                instance.id == id && !instance.unavailable.load(Ordering::Acquire)
            })
            .map(|(generation, _)| *generation)
    }
    /// The instance that answers a request with these decoded path segments: a section's plugin
    /// below `/api/plugins/<id>`, otherwise the app. `None` while that instance is unavailable,
    /// so a reserved section's requests never reach the app or another plugin.
    pub fn owner(&self, segments: &[String]) -> Option<(PluginId, u64)> {
        Self::owner_in(&self.state(), segments, None)
    }
    fn owner_in(
        state: &State,
        segments: &[String],
        registration: Option<&str>,
    ) -> Option<(PluginId, u64)> {
        if let [api, plugins, id, ..] = segments
            && api == "api"
            && plugins == "plugins"
            && let Some(section) = state.sections.iter().find(|section| section.id == *id)
        {
            if registration.is_some_and(|expected| expected != section.registration) {
                return None;
            }
            return Self::live_in(state, section).map(|live| (section.plugin, live.generation));
        }
        // A retired Inspector request must never fall through to the app.
        if registration.is_some() {
            return None;
        }
        let target = state.target?;
        Self::selected_in(state, target).map(|generation| (target, generation))
    }
    fn live_in<'a>(state: &State, section: &'a Section) -> Option<&'a LiveSection> {
        section
            .live
            .as_ref()
            .filter(|live| Self::instance_available(state, section.plugin, live.generation))
    }
    fn instance_available(state: &State, id: PluginId, generation: u64) -> bool {
        state.instances.get(&generation).is_some_and(|instance| {
            instance.id == id && !instance.unavailable.load(Ordering::Acquire)
        })
    }
    /// Admit under the same lock as retirement, so an unload cannot miss a new slot. The owner
    /// is resolved again here, because a reload can retire it while the request is queued.
    pub fn admit(
        &self,
        id: PluginId,
        generation: u64,
        segments: &[String],
        registration: Option<&str>,
        request_id: u64,
        slot: ReplySlot,
    ) -> std::result::Result<(), WebReply> {
        let state = self.state();
        if Self::owner_in(&state, segments, registration) != Some((id, generation)) {
            return Err(unavailable());
        }
        let instance = state.instances.get(&generation).ok_or_else(unavailable)?;
        let mut pending = instance.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, slot| !slot.is_closed());
        if pending.len() >= 64 || pending.contains_key(&request_id) {
            return Err(WebReply::Unavailable {
                reason: "busy".into(),
                retry_after_s: 2,
            });
        }
        pending.insert(request_id, slot);
        Ok(())
    }

    /// Refuse a command that only the selected instance of the configured app can use.
    fn require_selected(state: &mut State, id: PluginId, generation: u64) -> Result<()> {
        use yinz_types::web::{PublicationRejection, PublicationRejectionReason as Reason};
        let selected = state
            .target
            .and_then(|target| Self::selected_in(state, target));
        let reason = if state.target.is_none() {
            Reason::UnsetTarget
        } else if state.target != Some(id) {
            Reason::DifferentTarget
        } else {
            Reason::UnavailableOrNonselectedGeneration
        };
        if state.target != Some(id) || selected != Some(generation) {
            let rejection = PublicationRejection {
                reason,
                target: state.target,
                attempted_plugin: id,
                attempted_generation: generation,
                selected_generation: selected,
            };
            // Other plugins' rejected commands cannot alter configured-app readiness/failure.
            if state.target == Some(id)
                && let Some(startup) = &mut state.startup
            {
                startup.publication_rejected(rejection.clone());
            }
            bail!("only the live configured web plugin can publish the site: {rejection:?}; load={:?}", state.startup.as_ref().and_then(|s| s.status().load));
        }
        Ok(())
    }

    fn edit_site(
        &self,
        id: PluginId,
        generation: u64,
        edit: impl FnOnce(&mut Site) -> Result<()>,
    ) -> Result<()> {
        let mut state = self.state();
        Self::require_selected(&mut state, id, generation)?;
        let handle = state
            .site
            .as_ref()
            .context("the web interface is not enabled in this session")?;
        let mut site = match handle.current() {
            Some(site) if site.generation == generation && site.plugin_id == Some(id) => {
                Site::clone(&site)
            },
            _ => Site {
                plugin_id: Some(id),
                generation,
                section_assets: Self::section_assets(&state),
                ..Default::default()
            },
        };
        edit(&mut site)?;
        handle.set(Some(Arc::new(site)));
        Self::refresh_in(&mut state, std::time::Instant::now());
        Ok(())
    }
    pub fn publish_assets(
        &self,
        id: PluginId,
        generation: u64,
        prefix: String,
        files: BTreeMap<String, StaticFile>,
    ) -> Result<()> {
        validate_path(&prefix, true)?;
        self.edit_site(id, generation, |site| {
            anyhow::ensure!(
                site.assets.contains_key(&prefix) || site.assets.len() < 4,
                "too many asset prefixes"
            );
            anyhow::ensure!(
                !site.pages.keys().any(|path| path.starts_with(&prefix)),
                "asset prefix contains a page"
            );
            site.assets.insert(prefix, files);
            Ok(())
        })
    }
    pub fn publish_page(
        &self,
        id: PluginId,
        generation: u64,
        path: String,
        file: StaticFile,
    ) -> Result<()> {
        validate_path(&path, false)?;
        anyhow::ensure!(file.bytes.len() <= 512 * 1024, "page exceeds 512 KiB");
        self.edit_site(id, generation, |site| {
            anyhow::ensure!(
                site.pages.contains_key(&path) || site.pages.len() < 16,
                "too many pages"
            );
            anyhow::ensure!(
                !site.assets.keys().any(|prefix| path.starts_with(prefix)),
                "page is under an asset prefix"
            );
            site.pages.insert(path, file);
            Ok(())
        })
    }

    /// Only the builtin app shows registered sections. A custom app supplies its own.
    pub fn sections_active(&self) -> bool {
        Self::sections_active_in(&self.state())
    }
    fn sections_active_in(state: &State) -> bool {
        use yinz_types::input::layout::RunPluginLocation;
        state.configured.as_ref().is_some_and(
            |run| matches!(&run.location, RunPluginLocation::Yinz(tag) if tag.to_string() == "web"),
        )
    }
    /// Register or replace one section of a running plugin. A refusal changes nothing.
    pub fn register_section(
        &self,
        plugin: PluginId,
        generation: u64,
        request: SectionRequest,
        files: BTreeMap<String, StaticFile>,
    ) -> Result<()> {
        let SectionRequest { id, label, module } = request;
        anyhow::ensure!(
            files.contains_key(&module),
            "the section directory has no module {module}"
        );
        let mut state = self.state();
        // A reload or unload retires the instance before its last callbacks run.
        anyhow::ensure!(
            Self::instance_available(&state, plugin, generation),
            "only a running plugin can register a section"
        );
        let module = format!("{}{module}", section_prefix(&id));
        let registration = uuid::Uuid::new_v4().simple().to_string();
        let live = Some(LiveSection { generation, files });
        if let Some(section) = state.sections.iter_mut().find(|section| section.id == id) {
            anyhow::ensure!(
                section.plugin == plugin,
                "section {id} belongs to another plugin"
            );
            section.registration = registration;
            section.label = label;
            section.module = module;
            section.live = live;
            section.reload = None;
        } else {
            anyhow::ensure!(
                state.sections.len() < MAX_SECTIONS,
                "the web app has room for only {MAX_SECTIONS} sections"
            );
            state.sections.push(Section {
                id,
                registration,
                plugin,
                label,
                module,
                live,
                reload: None,
            });
        }
        Self::sections_changed(&mut state);
        Ok(())
    }
    /// The registered sections, for the selected app instance, including those reserved for a
    /// plugin that is not running. Remembers what that instance was told.
    pub fn sections(&self, id: PluginId, generation: u64) -> Result<Vec<WebSection>> {
        let mut state = self.state();
        Self::require_selected(&mut state, id, generation)?;
        state.sections_read = Some((generation, state.section_revision));
        Ok(Self::section_directory(&state))
    }

    fn section_directory(state: &State) -> Vec<WebSection> {
        state
            .sections
            .iter()
            .map(|section| WebSection {
                id: section.id.clone(),
                label: section.label.clone(),
                module: section.module.clone(),
                registration: section.registration.clone(),
            })
            .collect()
    }
    /// The app to tell that its sections are stale, at most once for each revision.
    pub fn take_section_notice(&self) -> Option<PluginId> {
        let mut state = self.state();
        let id = state.target?;
        let generation = Self::selected_in(&state, id)?;
        // An app still loading reads the sections itself.
        if !state.instances.get(&generation)?.loaded {
            return None;
        }
        let read = state
            .sections_read
            .filter(|(reader, _)| *reader == generation)
            .map_or(0, |(_, revision)| revision);
        let current = Some((generation, state.section_revision));
        if read == state.section_revision || state.sections_noticed == current {
            return None;
        }
        state.sections_noticed = current;
        Some(id)
    }
    /// Release every ID of a plugin that unloaded.
    pub fn release_sections(&self, plugin: PluginId) {
        self.forget_sections(|section| section.plugin == plugin);
    }
    /// Retire a plugin that is about to be replaced, keeping its section IDs reserved. Pass the
    /// returned ticket to [`Self::finish_section_reload`] once the replacement has loaded.
    pub fn retire_for_reload(&self, plugin: PluginId) -> u64 {
        let mut state = self.state();
        Self::retire_plugin_in(&mut state, plugin);
        state.last_section_reload += 1;
        let ticket = state.last_section_reload;
        for section in &mut state.sections {
            if section.plugin == plugin {
                section.reload = Some(ticket);
            }
        }
        ticket
    }
    /// Release the IDs that a successful reload did not register again. The caller must be that
    /// reload: callbacks of the retired instance can still return after it was retired.
    pub fn finish_section_reload(&self, plugin: PluginId, ticket: u64) {
        self.forget_sections(|section| section.plugin == plugin && section.reload == Some(ticket));
    }
    fn forget_sections(&self, forget: impl Fn(&Section) -> bool) {
        let mut state = self.state();
        let before = state.sections.len();
        state.sections.retain(|section| !forget(section));
        if state.sections.len() != before {
            cards::prune(&mut state);
            Self::sections_changed(&mut state);
        }
    }
    fn section_assets(state: &State) -> BTreeMap<String, BTreeMap<String, StaticFile>> {
        state
            .sections
            .iter()
            .filter_map(|section| Self::live_in(state, section).map(|live| (section, live)))
            .flat_map(|(section, live)| {
                // A delayed Inspector import (and its relative imports) must never
                // load another registration's files at the same section URL.
                let scoped = format!("/static/plugins/_/{}/{}/", section.registration, section.id);
                [
                    (section_prefix(&section.id), live.files.clone()),
                    (scoped, live.files.clone()),
                ]
            })
            .collect()
    }
    fn sections_changed(state: &mut State) {
        state.section_revision += 1;
        Self::serve_section_assets(state);
    }
    /// Serve the live sections with the site the app already published, if there is one.
    fn serve_section_assets(state: &State) {
        if let Some(handle) = &state.site
            && let Some(site) = handle.current()
        {
            let mut site = Site::clone(&site);
            site.section_assets = Self::section_assets(state);
            handle.set(Some(Arc::new(site)));
        }
    }

    pub fn retire_plugin(&self, id: PluginId) {
        let mut state = self.state();
        Self::retire_plugin_in(&mut state, id);
    }
    fn retire_plugin_in(state: &mut State, id: PluginId) {
        let generations: Vec<_> = state
            .instances
            .iter()
            .filter(|(_, instance)| instance.id == id)
            .map(|(generation, _)| *generation)
            .collect();
        for generation in generations {
            Self::retire_in(state, generation);
        }
        Self::refresh_in(state, std::time::Instant::now());
    }
    pub fn retire(&self, generation: u64) {
        let mut state = self.state();
        Self::retire_in(&mut state, generation);
        Self::refresh_in(&mut state, std::time::Instant::now());
    }
    fn retire_in(state: &mut State, generation: u64) {
        state.cards.retain(|card| card.generation != generation);
        if let Some(instance) = state.instances.remove(&generation) {
            instance.unavailable.store(true, Ordering::Release);
            for (_, slot) in instance
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
            {
                slot.send(unavailable());
            }
        }
        if let Some(handle) = &state.site
            && handle
                .current()
                .is_some_and(|site| site.generation == generation)
        {
            handle.set(None);
        }
        let mut retired = false;
        for section in &mut state.sections {
            retired |= section
                .live
                .take_if(|live| live.generation == generation)
                .is_some();
        }
        if retired {
            Self::serve_section_assets(state);
        }
    }
}
fn validate_path(path: &str, prefix: bool) -> Result<()> {
    anyhow::ensure!(
        path.starts_with('/') && !path.starts_with("/api/") && path != "/api",
        "invalid public path"
    );
    anyhow::ensure!(
        path.bytes().all(|byte| byte.is_ascii_lowercase()
            || byte.is_ascii_digit()
            || b"/_-".contains(&byte)
            || (!prefix && byte == b'.')),
        "invalid public path characters"
    );
    let components = path[1..].strip_suffix('/').unwrap_or(&path[1..]);
    anyhow::ensure!(
        path == "/"
            || !components
                .split('/')
                .any(|part| part == "." || part == ".." || part.is_empty()),
        "noncanonical public path"
    );
    anyhow::ensure!(
        !path.contains("//") && (!prefix || (path.len() > 1 && path.ends_with('/'))),
        "invalid asset prefix"
    );
    Ok(())
}
#[cfg(test)]
#[path = "unit/web_host.rs"]
mod tests;
