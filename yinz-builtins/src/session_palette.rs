//! Session picker model. The caller supplies snapshots and dispatches intents.

mod actions;
mod excerpt;
mod switch;

pub use actions::SessionPalette;

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{hash_map::Entry as MapEntry, BTreeSet, HashMap, HashSet},
    ops::Range,
    rc::Rc,
};
use yinz_plugin_sdk::{
    palette::{escape_literal, sanitize, Reply, ResolvedError, Scope, View},
    types::{
        data::{ConnectToSession, PaneId, PaneInfo, SessionInfo, SessionListSnapshot, TabInfo},
        internal_ids::{SessionName, TabId, TabPosition},
        session_destination::{
            Bookmark, Destination, Entry, Inventory, SwitchRequest, SwitchTarget, LOADING,
            NO_SESSIONS,
        },
    },
    Actor, PluginCommand,
};

/// Two page rows must fit beside these in a reply of at most 100 actions.
const PAGE_SIZE: usize = 98;
const TEXT_BYTES: usize = 256;
/// What the palette's two label lines hold, in the units of [excerpt::cost].
const LABEL_COST: usize = TEXT_BYTES / 2;
/// The most an SSH alias takes of a label that cannot show it whole.
const HOST_COST: usize = 72;
const HOST_SEPARATOR: &str = " / ";
const STALE_PICKER: &str = "This session picker request is no longer active";
const STALE_SESSION: &str = "Session is no longer available as shown. Refresh and select again.";
const STILL_LOADING: &str = "Still checking this machine. Try again in a moment.";
const STALE_TAB: &str = "Tab no longer exists";
const UNCONFIRMED: &str =
    "Use Switch session instead. This session runs an older Yinz that cannot confirm a tab or pane.";
const SAVED: &str = "Saved";
const AMBIGUOUS_TAB: &str = "This tab cannot be identified uniquely";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sessions,
    RemoteHosts,
    Saved,
    Tabs,
    Panes,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Sessions => "Switch session",
            Self::RemoteHosts => "New remote session",
            Self::Saved => "Resurrect session",
            Self::Tabs => "Find tab",
            Self::Panes => "Find pane",
        }
    }

    fn uses_inventory(self) -> bool {
        matches!(self, Self::Sessions | Self::RemoteHosts)
    }
}

#[derive(Debug)]
struct Picker {
    actor: Actor,
    registration: String,
    opening: u64,
    kind: Kind,
    assignment: Option<Assignment>,
}

#[derive(Clone, Debug)]
struct Assignment {
    manager: u64,
    slot: u8,
    expected: Option<Bookmark>,
}

impl Picker {
    fn title(&self) -> String {
        match &self.assignment {
            Some(assignment) => format!("Choose session for bookmark {}", assignment.slot),
            None => self.kind.title().into(),
        }
    }
}

/// The rows that one list shows: a window into everything that matches its query.
#[derive(Debug, Default)]
pub(crate) struct Position {
    query: String,
    start: usize,
}

impl Position {
    fn at(query: &str, start: usize) -> Self {
        Self {
            query: query.into(),
            start,
        }
    }

    /// The window for `query` among `len` matches. It moves by the smallest amount that shows
    /// the `selected` match.
    fn window(&mut self, query: &str, len: usize, selected: Option<usize>) -> Range<usize> {
        if self.query != query {
            *self = Self::at(query, 0);
        }
        if self.start >= len {
            self.start = len.saturating_sub(1) / PAGE_SIZE * PAGE_SIZE;
        }
        if let Some(selected) = selected {
            self.start = self
                .start
                .clamp((selected + 1).saturating_sub(PAGE_SIZE), selected);
        }
        self.start..(self.start + PAGE_SIZE).min(len)
    }
}

/// The starts of the pages before and after `window`, with their rows' IDs and labels.
fn page_turns(
    window: &Range<usize>,
    len: usize,
) -> impl Iterator<Item = (&'static str, &'static str, usize)> {
    let previous = (window.start > 0).then(|| {
        let start = window.start.saturating_sub(PAGE_SIZE);
        ("page:previous", "Previous results…", start)
    });
    let next = (window.end < len).then_some(("page:next", "More results…", window.end));
    previous.into_iter().chain(next)
}

/// The first source owns discovery. Child sources keep their own query and window.
#[derive(Clone, Debug)]
pub struct Source {
    picker: Rc<Picker>,
    position: Rc<RefCell<Position>>,
    owner: bool,
}

impl Source {
    pub fn owns_picker(&self) -> bool {
        self.owner
    }
}

/// Bind one SDK invocation to its source. Keep this token with its reply, and
/// pass it to [Pickers::cancel_query] from the SDK invocation's cancellation hook.
#[derive(Clone, Debug)]
pub struct Invocation {
    source: Source,
    scope: Rc<Scope>,
}

#[derive(Debug)]
pub struct ScopedCommand {
    pub actor: Actor,
    pub command: PluginCommand,
}

/// The server-local snapshot and, for inventory sources, the result of this invocation's poll.
pub struct Observation<'a> {
    pub sessions: &'a SessionListSnapshot,
    pub inventory: Option<Result<&'a Inventory, String>>,
}

impl Observation<'_> {
    fn inventory(&self) -> Result<&Inventory, String> {
        match &self.inventory {
            Some(Ok(inventory)) => Ok(inventory),
            Some(Err(error)) => Err(display(error, "Session discovery failed")),
            None => Err("Session discovery returned no inventory".into()),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Intent {
    Connect,
    AlreadyAttached,
    AssignBookmark(Bookmark),
    FocusTab(TabId),
    FocusPane(PaneId),
    ServerSwitch(ConnectToSession),
    /// Dispatch Prepare before handing off. For a saved session, activation may fall
    /// back to a server switch after an explicit unsupported-client reply.
    PrepareCandidate(SwitchTarget),
    NewRemote(String),
    /// The machine could not be asked. Call [Pickers::restart_discovery] and show this message.
    DiscoverAgain(String),
}

#[derive(Clone, Debug)]
pub struct Selection {
    // A discarded refresh can omit a row whose callback is still on screen.
    _row_id: Rc<str>,
    picker: Rc<Picker>,
    target: Target,
}

#[derive(Clone, Debug)]
pub struct PageLink {
    picker: Rc<Picker>,
    query: String,
    start: usize,
}

#[derive(Clone, Debug)]
pub enum Action {
    Select(Selection),
    Navigate(PageLink),
}

#[derive(Clone, Debug)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub description: String,
    /// The row reports a machine's state and is not a destination.
    pub status: bool,
    /// The message that this reply makes out of date.
    pub resolves: Option<ResolvedError>,
    pub action: Action,
}

struct ActivePicker {
    picker: Rc<Picker>,
    request_id: String,
    last_scope: Rc<Scope>,
    pending: Option<(Invocation, bool)>,
    dispatched: bool,
    ids: HashMap<RowKey, Rc<str>>,
    next_run: u64,
    next_id: u64,
    /// The sessions that each machine reported when it last answered.
    discovered: Vec<Entry>,
    servers: HashMap<SessionName, Server>,
    /// The machine that the last choice has to wait for, and the message that says so.
    waiting: Option<(Destination, String)>,
}

/// One run of a session's server. A later run numbers its panes from zero again.
struct Server {
    run: u64,
    tabs: HashSet<Option<String>>,
}

impl ActivePicker {
    /// A new discovery reports every machine as loading first, and one that cannot be reached
    /// later. Neither says that a session is gone, so keep listing what the machine had.
    fn keep_unanswered(&mut self, inventory: &Inventory) -> Inventory {
        let mut shown = inventory.clone();
        self.discovered.retain(|entry| {
            entry.name.is_some() && unanswered(inventory, &entry.destination).is_some()
        });
        shown
            .entries
            .extend(self.discovered.iter().map(|entry| Entry {
                status: format!("{} · Not confirmed", entry.status),
                ..entry.clone()
            }));
        self.discovered.extend(inventory.entries.iter().cloned());
        shown
    }

    /// Number the server run behind each session. A run is the same one while any of its tabs is
    /// still open. If every tab was replaced between two snapshots, its panes become new rows.
    fn server_runs(&mut self, snapshot: &SessionListSnapshot) -> HashMap<SessionName, u64> {
        let mut previous = std::mem::take(&mut self.servers);
        for session in &snapshot.live_sessions {
            let tabs: HashSet<_> = session
                .tabs
                .iter()
                .map(|tab| tab.incarnation.clone())
                .collect();
            let run = match previous.remove(&session.name) {
                Some(old) if session.is_current_session || !old.tabs.is_disjoint(&tabs) => old.run,
                _ => {
                    // A session may disappear and return while its old callbacks are still live.
                    self.next_run += 1;
                    self.next_run
                },
            };
            self.servers
                .insert(session.name.clone(), Server { run, tabs });
        }
        self.servers
            .iter()
            .map(|(name, server)| (name.clone(), server.run))
            .collect()
    }
}

/// One live picker per client ID, with every operation bound to its full attachment identity.
#[derive(Default)]
pub struct Pickers {
    active: HashMap<u32, ActivePicker>,
    requests: u64,
}

impl Pickers {
    /// An ID for an inventory or a switch. The host adds the plugin's own identity to it.
    fn next_request(&mut self) -> String {
        self.requests += 1;
        format!("session-picker:{}", self.requests)
    }

    /// Open from an active SDK callback. Retire any previous instance before returning the
    /// new owner and the old instance's cleanup.
    pub fn open(
        &mut self,
        actor: &Actor,
        scope: &Scope,
        kind: Kind,
    ) -> (Source, Option<ScopedCommand>) {
        self.open_for(actor, scope, kind, None)
    }

    fn open_for(
        &mut self,
        actor: &Actor,
        scope: &Scope,
        kind: Kind,
        assignment: Option<Assignment>,
    ) -> (Source, Option<ScopedCommand>) {
        let picker = Rc::new(Picker {
            actor: actor.clone(),
            registration: scope.registration.clone(),
            opening: scope.opening,
            kind,
            assignment,
        });
        let request_id = self.next_request();
        let replaced = self.active.insert(
            actor.id,
            ActivePicker {
                picker: picker.clone(),
                request_id,
                last_scope: Rc::new(scope.clone()),
                pending: None,
                dispatched: false,
                ids: HashMap::new(),
                next_id: 0,
                next_run: 0,
                discovered: Vec::new(),
                servers: HashMap::new(),
                waiting: None,
            },
        );
        let source = Source {
            picker,
            position: Rc::default(),
            owner: true,
        };
        (source, replaced.as_ref().and_then(cleanup))
    }

    /// Owner release, dismissal and disconnect use the same exact-instance token.
    pub fn release(&mut self, actor: &Actor, source: &Source) -> Option<ScopedCommand> {
        if !source.owner || !self.is_live(actor, &source.picker) {
            return None;
        }
        self.active.remove(&actor.id).as_ref().and_then(cleanup)
    }

    /// Start a new discovery after a switch failed, so that the next poll asks every machine
    /// again. Until a machine answers, its sessions stay listed but cannot be chosen.
    pub fn restart_discovery(
        &mut self,
        actor: &Actor,
        selection: &Selection,
    ) -> Option<ScopedCommand> {
        if !self.is_live(actor, &selection.picker) {
            return None;
        }
        let request_id = self.next_request();
        let active = self.active.get_mut(&actor.id)?;
        let cleanup = cleanup(active);
        active.request_id = request_id;
        active.dispatched = false;
        cleanup
    }

    pub fn begin(&mut self, actor: &Actor, scope: &Scope, source: &Source) -> Option<Invocation> {
        if !self.accepts(actor, scope, &source.picker) {
            return None;
        }
        let active = self.active.get_mut(&actor.id)?;
        let invocation = Invocation {
            source: source.clone(),
            scope: Rc::new(scope.clone()),
        };
        active.last_scope = invocation.scope.clone();
        active.pending = Some((invocation.clone(), false));
        Some(invocation)
    }

    /// Call at the dispatch boundary. Even an uncertain delivery needs cleanup.
    pub fn poll(&mut self, invocation: &Invocation) -> Option<ScopedCommand> {
        let picker = &invocation.source.picker;
        if !picker.kind.uses_inventory() {
            return None;
        }
        let active = self.pending(invocation)?;
        let (_, polled) = active.pending.as_mut()?;
        if *polled {
            return None;
        }
        *polled = true;
        active.dispatched = true;
        Some(ScopedCommand {
            actor: picker.actor.clone(),
            command: PluginCommand::GetSessionInventory(active.request_id.clone()),
        })
    }

    pub fn cancel_query(&mut self, invocation: &Invocation) {
        if let Some(active) = self.pending(invocation) {
            active.pending = None;
        }
    }

    /// Replace the previous inventory. An obsolete invocation cannot change the page or its IDs.
    /// The page includes the row `selected_id` while that row still matches.
    pub fn page(
        &mut self,
        invocation: &Invocation,
        query: &str,
        selected_id: Option<&str>,
        observation: Observation<'_>,
    ) -> Result<Vec<Choice>, String> {
        let active = self.finish(invocation)?;
        let source = &invocation.source;
        let mut resolved = None;
        let rows = match source.picker.kind {
            Kind::Sessions => {
                let inventory = observation.inventory()?;
                // Every later page repeats this, because the palette can discard a reply.
                resolved = active.waiting.as_ref().and_then(|(machine, message)| {
                    let replacement = match unanswered(inventory, machine) {
                        Some(LOADING) => return None,
                        Some(reason) => Some(format!("Select again to retry: {}", failure(reason))),
                        None => None,
                    };
                    Some(ResolvedError {
                        error: message.clone(),
                        replacement,
                    })
                });
                inventory_rows(
                    &active.keep_unanswered(inventory),
                    observation.sessions,
                    source.picker.assignment.is_some(),
                )
            },
            Kind::RemoteHosts => remote_hosts(observation.inventory()?)
                .into_iter()
                .map(|host| new_remote_row(host, false))
                .collect(),
            Kind::Saved => saved_rows(observation.sessions),
            Kind::Tabs | Kind::Panes => {
                let runs = active.server_runs(observation.sessions);
                local_rows(observation.sessions, source.picker.kind, &runs)
            },
        };

        let mut labels = remote_labels(&rows);
        let mut previous = std::mem::take(&mut active.ids);
        let query_lower = query.to_lowercase();
        let mut matches = Vec::new();
        for (index, row) in rows.into_iter().enumerate() {
            let status =
                matches!(row.key, RowKey::Host(_)) && matches!(row.target, Target::Status(_));
            let MapEntry::Vacant(slot) = active.ids.entry(row.key) else {
                continue;
            };
            let key = slot.key();
            let id = previous.remove(key).unwrap_or_else(|| {
                active.next_id += 1;
                format!("row:{}", active.next_id).into()
            });
            let id = slot.insert(id);
            let full_label = single_line(&row.label);
            let label = labels.remove(&index).or_else(|| {
                row.tab_number
                    .filter(|_| full_label.trim().len() > TEXT_BYTES)
                    .map(|number| format!("Tab {number} · {full_label}"))
            });
            let display_label = label.as_deref().unwrap_or(&full_label);
            let label = clip_line(display_label, "Unnamed destination", TEXT_BYTES);
            let description = single_line(&row.description);
            // A pane is searched in the order that its row had before the tab number came first.
            let (description, pane_search) = if let Some((tab, status)) = row.pane_status {
                (
                    format!("Tab {tab} · {status} · {description}"),
                    Some(format!("{description} (tab {tab}) · {status}")),
                )
            } else {
                (description, None)
            };
            let matches_query = |label: &str, summary: &str| {
                query_lower.is_empty()
                    || subsequence(&query_lower, &format!("{label} {summary}").to_lowercase())
            };
            let searched = pane_search
                .as_deref()
                .or(row.search.as_deref())
                .unwrap_or(&description);
            if matches_query(&full_label, searched)
                || (display_label != full_label && matches_query(display_label, searched))
                || matches_query(&label, &clip_line(searched, "", TEXT_BYTES))
            {
                matches.push((id.clone(), label, description, status, row.target));
            }
        }

        active.ids.extend(
            previous
                .into_iter()
                .filter(|(_, id)| Rc::strong_count(id) > 1),
        );

        let len = matches.len();
        let selected =
            selected_id.and_then(|id| matches.iter().position(|row| row.0.as_ref() == id));
        let window = source.position.borrow_mut().window(query, len, selected);
        let mut choices: Vec<_> = matches
            .drain(window.clone())
            .map(|(row_id, label, description, status, target)| Choice {
                id: row_id.to_string(),
                label: escape_literal(&label),
                description: escape_literal(&clip_line(&description, "", TEXT_BYTES)),
                status,
                resolves: resolved.take(),
                action: Action::Select(Selection {
                    _row_id: row_id,
                    picker: source.picker.clone(),
                    target,
                }),
            })
            .collect();
        choices.extend(page_turns(&window, len).map(|(id, label, start)| Choice {
            id: id.into(),
            label: label.into(),
            description: String::new(),
            status: false,
            resolves: None,
            action: Action::Navigate(PageLink {
                picker: source.picker.clone(),
                query: query.into(),
                start,
            }),
        }));
        Ok(choices)
    }

    /// Open a borrowed source, preserving the query only if it fits the actual page envelope.
    pub fn navigate(
        &self,
        actor: &Actor,
        scope: &Scope,
        link: &PageLink,
    ) -> Result<(Source, String), String> {
        if !self.accepts(actor, scope, &link.picker) {
            return Err(STALE_PICKER.into());
        }
        let query = link.query.clone();
        Reply::View {
            view: View::Actions {
                title: link.picker.title(),
                description: String::new(),
                actions: vec![],
                columns: vec![],
                source: Some(format!("palette:{}", u64::MAX)),
                initial_query: query.clone(),
            },
        }
        .validate()
        .map_err(|error| format!("Cannot open results page: {error}"))?;
        Ok((
            Source {
                picker: link.picker.clone(),
                position: Rc::new(RefCell::new(Position::at(&query, link.start))),
                owner: false,
            },
            query,
        ))
    }

    /// Consume a selection-time observation. Inventory polls can confirm membership in
    /// the latest observed remote inventory. Prepare still owns connection validation.
    pub fn resolve(
        &mut self,
        invocation: &Invocation,
        selection: &Selection,
        observation: Observation<'_>,
    ) -> Result<Intent, String> {
        if !Rc::ptr_eq(&invocation.source.picker, &selection.picker) {
            return Err(STALE_PICKER.into());
        }
        let active = self.finish(invocation)?;
        active.waiting = None;
        match &selection.target {
            Target::Connect => {
                let inventory = observation.inventory()?;
                if !inventory.supports_remote_session_listing || inventory.current_server_only {
                    return Err(STALE_PICKER.into());
                }
                Ok(Intent::Connect)
            },
            Target::Named {
                target,
                machine,
                legacy,
            } => {
                if selection.picker.assignment.is_some()
                    && (*legacy || *machine == Destination::CurrentServer)
                {
                    return Err("A bookmark needs a known machine".into());
                }
                let intent = resolve_named(
                    observation.inventory()?,
                    observation.sessions,
                    target,
                    machine,
                    *legacy,
                );
                if let Some(assignment) = &selection.picker.assignment
                    && matches!(
                        intent,
                        Ok(Intent::AlreadyAttached | Intent::PrepareCandidate(_))
                    )
                {
                    return Ok(Intent::AssignBookmark(Bookmark {
                        destination: machine.clone(),
                        name: target.name.clone(),
                        slot: assignment.slot,
                    }));
                }
                active.waiting = match &intent {
                    Ok(Intent::DiscoverAgain(message)) => Some(message),
                    Err(message) if message == STILL_LOADING => Some(message),
                    _ => None,
                }
                .map(|message| (target.destination.clone(), message.clone()));
                intent
            },
            Target::NewRemote(host) => {
                let inventory = observation.inventory()?;
                let available = if selection.picker.kind == Kind::RemoteHosts {
                    remote_hosts(inventory).contains(host.as_str())
                } else {
                    inventory.entries.iter().any(|entry| {
                        matches!(&entry.destination, Destination::Remote(alias) if alias == host)
                            && entry.name.is_none()
                            && entry.status == NO_SESSIONS
                    })
                };
                if !available || inventory.current_server_only {
                    return Err(STALE_SESSION.into());
                }
                Ok(Intent::NewRemote(host.clone()))
            },
            Target::Saved(target) => resolve_server_session(observation.sessions, target, false),
            Target::Local {
                name,
                tab,
                incarnation,
                pane,
            } => resolve_local(
                observation.sessions,
                name,
                *tab,
                incarnation.as_deref(),
                *pane,
            ),
            Target::Status(status) => Err(display(status, "Session destination is unavailable")),
        }
    }

    fn is_live(&self, actor: &Actor, picker: &Rc<Picker>) -> bool {
        &picker.actor == actor
            && self
                .active
                .get(&actor.id)
                .is_some_and(|active| Rc::ptr_eq(&active.picker, picker))
    }

    fn accepts(&self, actor: &Actor, scope: &Scope, picker: &Rc<Picker>) -> bool {
        self.is_live(actor, picker)
            && scope.registration == picker.registration
            && scope.opening == picker.opening
            && self.active.get(&actor.id).is_some_and(|active| {
                let last = &active.last_scope;
                scope.revision > last.revision
                    || (scope.revision == last.revision && scope.view == last.view)
            })
    }

    fn pending(&mut self, invocation: &Invocation) -> Option<&mut ActivePicker> {
        let picker = &invocation.source.picker;
        self.active.get_mut(&picker.actor.id).filter(|active| {
            Rc::ptr_eq(&active.picker, picker)
                && active
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| Rc::ptr_eq(&invocation.scope, &pending.scope))
        })
    }

    fn finish(&mut self, invocation: &Invocation) -> Result<&mut ActivePicker, String> {
        let active = self
            .pending(invocation)
            .ok_or_else(|| STALE_PICKER.to_owned())?;
        let (_, polled) = active
            .pending
            .take()
            .ok_or_else(|| STALE_PICKER.to_owned())?;
        if active.picker.kind.uses_inventory() && !polled {
            return Err("Session inventory has not been polled for this request".into());
        }
        Ok(active)
    }
}

fn cleanup(active: &ActivePicker) -> Option<ScopedCommand> {
    active.dispatched.then(|| ScopedCommand {
        actor: active.picker.actor.clone(),
        command: PluginCommand::SwitchSessionDestination(SwitchRequest::Cancel(
            active.request_id.clone(),
        )),
    })
}

fn display(value: &str, fallback: &str) -> String {
    clip_line(&single_line(value), fallback, TEXT_BYTES)
}

pub(crate) fn single_line(value: &str) -> String {
    sanitize(value).replace(['\n', '\u{2028}', '\u{2029}'], " ")
}

fn clip_line(clean: &str, fallback: &str, max_bytes: usize) -> String {
    let clean = clean.trim();
    if clean.is_empty() {
        return fallback.into();
    }
    if clean.len() <= max_bytes {
        return clean.into();
    }
    let end = clean.floor_char_boundary(max_bytes - '…'.len_utf8());
    format!("{}…", &clean[..end])
}

/// Labels for remote rows that are too long to show whole. Every row of a host shows the same
/// excerpt of its alias.
fn remote_labels(rows: &[Row]) -> HashMap<usize, String> {
    let remote: Vec<_> = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let (alias, name) = match &row.key {
                RowKey::Session(Destination::Remote(alias), name, _) => (alias, Some(name)),
                RowKey::Host(Destination::Remote(alias)) => (alias, None),
                _ => return None,
            };
            Some((index, single_line(ssh_display_alias(alias)), name))
        })
        .collect();
    let hosts = excerpt::excerpts(
        remote
            .iter()
            .filter(|(_, host, _)| excerpt::cost(host) > HOST_COST)
            .map(|(_, host, _)| host.clone())
            .collect(),
        HOST_COST,
    );
    remote
        .into_iter()
        .filter(|(index, ..)| excerpt::cost(&single_line(&rows[*index].label)) > LABEL_COST)
        .map(|(index, host, name)| {
            let host = hosts.get(&host).cloned().unwrap_or(host);
            let Some(name) = name else {
                return (index, host);
            };
            let name = single_line(name);
            let name = match name.trim() {
                "" => "Unnamed session",
                name => name,
            };
            let left = LABEL_COST - excerpt::cost(&host) - HOST_SEPARATOR.len();
            let name = excerpt::head(name, left);
            (index, format!("{host}{HOST_SEPARATOR}{name}"))
        })
        .collect()
}

pub(crate) fn subsequence(query: &str, text: &str) -> bool {
    let mut chars = text.chars();
    query.chars().all(|wanted| chars.any(|c| c == wanted))
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum RowKey {
    Connect,
    /// A running session and a saved one are different rows.
    Session(Destination, String, bool),
    Host(Destination),
    /// The incarnation, or the position of a tab that its ID does not identify.
    Tab(SessionName, TabId, Option<String>, Option<TabPosition>),
    /// The server run identifies the pane, because a later run can reuse its ID. The tab does
    /// not, because a pane can move to another one.
    Pane(SessionName, PaneId, u64),
}

#[derive(Clone, Debug)]
enum Target {
    Connect,
    NewRemote(String),
    Named {
        target: SwitchTarget,
        machine: Destination,
        legacy: bool,
    },
    Saved(SwitchTarget),
    Local {
        name: SessionName,
        tab: TabId,
        incarnation: Option<String>,
        pane: Option<PaneId>,
    },
    Status(String),
}

struct Row {
    key: RowKey,
    label: String,
    tab_number: Option<usize>,
    description: String,
    /// What a query matches in addition to the label, if that is not the whole description.
    /// Counts and ages are only shown: their words contain the letters of many names in order.
    search: Option<Cow<'static, str>>,
    pane_status: Option<(usize, String)>,
    target: Target,
}

/// Why the sessions of a machine are not known, if it has not answered this discovery.
fn unanswered<'a>(inventory: &'a Inventory, destination: &Destination) -> Option<&'a str> {
    inventory
        .entries
        .iter()
        .find(|entry| entry.name.is_none() && entry.destination == *destination)
        .map(|entry| entry.status.as_str())
        .filter(|status| *status != NO_SESSIONS)
}

fn failure(reason: &str) -> String {
    display(reason, "No answer")
}

fn effective_machine<'a>(
    inventory: &'a Inventory,
    destination: &'a Destination,
) -> &'a Destination {
    if *destination == Destination::CurrentServer {
        &inventory.current_machine
    } else {
        destination
    }
}

fn ssh_display_alias(alias: &str) -> &str {
    if alias == "Local" {
        "SSH Local"
    } else {
        alias
    }
}

fn live_session<'a>(snapshot: &'a SessionListSnapshot, name: &str) -> Option<&'a SessionInfo> {
    snapshot
        .live_sessions
        .iter()
        .find(|session| session.name.as_str() == name)
}

fn saved_age(snapshot: &SessionListSnapshot, name: &str) -> Option<u64> {
    snapshot
        .resurrectable_sessions
        .iter()
        .find_map(|(saved, age)| (saved.as_str() == name).then_some(age.as_secs()))
}

fn saved_summary(age: u64, status: &str) -> String {
    format!("{status} · Created {age}s ago")
}

fn saved_rows(snapshot: &SessionListSnapshot) -> Vec<Row> {
    let mut saved: Vec<_> = snapshot.resurrectable_sessions.iter().collect();
    saved.sort_by_key(|(name, _)| name);
    saved
        .into_iter()
        .filter(|(name, _)| live_session(snapshot, name.as_str()).is_none())
        .map(|(name, age)| Row {
            key: RowKey::Session(Destination::CurrentServer, name.as_str().into(), true),
            label: name.as_str().into(),
            tab_number: None,
            description: saved_summary(age.as_secs(), SAVED),
            search: Some(SAVED.into()),
            pane_status: None,
            target: Target::Saved(SwitchTarget {
                destination: Destination::CurrentServer,
                name: name.as_str().into(),
                saved: true,
            }),
        })
        .collect()
}

fn eligible_panes<'a>(
    session: &'a SessionInfo,
    tab: &TabInfo,
) -> impl Iterator<Item = &'a PaneInfo> {
    session
        .panes
        .panes
        .get(&tab.position)
        .into_iter()
        .flatten()
        .filter(|pane| pane.focus.is_selectable && !pane.focus.is_suppressed)
}

fn remote_hosts(inventory: &Inventory) -> BTreeSet<&str> {
    std::iter::once(&inventory.current_machine)
        .chain(inventory.entries.iter().map(|entry| &entry.destination))
        .filter_map(|machine| match machine {
            Destination::Remote(alias) => Some(alias.as_str()),
            _ => None,
        })
        .collect()
}

fn new_remote_row(host: &str, empty: bool) -> Row {
    Row {
        key: RowKey::Host(Destination::Remote(host.into())),
        label: ssh_display_alias(host).into(),
        tab_number: None,
        description: if empty {
            format!("{NO_SESSIONS} · Create a new session…")
        } else {
            "Create a new session…".into()
        },
        search: None,
        pane_status: None,
        target: Target::NewRemote(host.into()),
    }
}

fn inventory_rows(
    inventory: &Inventory,
    snapshot: &SessionListSnapshot,
    assigning: bool,
) -> Vec<Row> {
    let running: HashSet<_> = inventory
        .entries
        .iter()
        .filter(|entry| entry.destination == Destination::CurrentServer && !entry.saved)
        .filter_map(|entry| entry.name.as_deref())
        .collect();
    let shortcut = |entry: &Entry| {
        let machine = effective_machine(inventory, &entry.destination);
        let name = entry.name.as_ref()?;
        inventory
            .bookmarks
            .iter()
            .find(|bookmark| {
                bookmark.destination == *machine
                    && bookmark.name == *name
                    && (1..=9).contains(&bookmark.slot)
            })
            .map(|bookmark| bookmark.slot)
    };
    let mut entries: Vec<_> = inventory.entries.iter().collect();
    entries.sort_by_cached_key(|entry| {
        let machine = effective_machine(inventory, &entry.destination);
        let order = match machine {
            Destination::CurrentServer => 0,
            Destination::Local => 1,
            Destination::Remote(_) => 2,
        };
        (
            shortcut(entry).unwrap_or(u8::MAX),
            machine.label(),
            order,
            entry.name.as_deref(),
            entry.saved,
        )
    });

    let connect =
        !assigning && inventory.supports_remote_session_listing && !inventory.current_server_only;
    entries
        .into_iter()
        .filter_map(|entry| {
            let machine = effective_machine(inventory, &entry.destination);
            let host = match machine {
                Destination::Remote(alias) => ssh_display_alias(alias),
                _ => machine.label(),
            };
            let Some(name) = &entry.name else {
                if !inventory.current_server_only
                    && entry.status == NO_SESSIONS
                    && let Destination::Remote(alias) = &entry.destination
                {
                    return (!assigning).then(|| new_remote_row(alias, true));
                }
                return Some(Row {
                    key: RowKey::Host(machine.clone()),
                    label: host.into(),
                    tab_number: None,
                    description: entry.status.clone(),
                    search: None,
                    pane_status: None,
                    target: Target::Status(entry.status.clone()),
                });
            };
            let slot = shortcut(entry);
            if assigning && inventory.supports_reserved_local_bookmark && slot == Some(1) {
                return None;
            }
            let mut description = match slot {
                Some(slot) if entry.saved && assigning => format!("{SAVED} · Bookmark {slot}"),
                Some(slot) if entry.saved => {
                    format!("{SAVED} · Enter to restore · Bookmark {slot}")
                },
                _ => entry.status.clone(),
            };
            if entry.destination == Destination::CurrentServer {
                let live = live_session(snapshot, name);
                if entry.saved {
                    if running.contains(name.as_str())
                        || (inventory.current_server_only && live.is_some())
                    {
                        return None;
                    }
                    if let Some(age) = saved_age(snapshot, name) {
                        description = saved_summary(age, &description);
                    }
                } else if let Some(live) = live {
                    description = session_summary(live, entry.current);
                }
            }
            let status = match (entry.saved, entry.current) {
                (true, _) => SAVED,
                (false, true) => "Running Current session",
                (false, false) => "Running",
            };
            let search = match slot {
                Some(slot) if entry.saved => Cow::Owned(format!("{SAVED} Bookmark {slot}")),
                Some(slot) => {
                    let shortcut = format!("Bookmark · Ctrl+Shift+{slot}");
                    description = format!("{shortcut} · {description}");
                    Cow::Owned(format!("{shortcut} {status}"))
                },
                None => Cow::Borrowed(status),
            };
            Some(Row {
                key: RowKey::Session(machine.clone(), name.clone(), entry.saved),
                label: format!("{host}{HOST_SEPARATOR}{name}"),
                tab_number: None,
                description,
                search: Some(search),
                pane_status: None,
                target: Target::Named {
                    target: SwitchTarget {
                        destination: entry.destination.clone(),
                        name: name.clone(),
                        saved: entry.saved,
                    },
                    machine: machine.clone(),
                    legacy: inventory.current_server_only,
                },
            })
        })
        .chain(connect.then(|| Row {
            key: RowKey::Connect,
            label: "Connect to host…".into(),
            description: "List sessions on an SSH host".into(),
            tab_number: None,
            search: None,
            pane_status: None,
            target: Target::Connect,
        }))
        .collect()
}

fn session_summary(session: &SessionInfo, current: bool) -> String {
    // A long host and session name can leave room for only the first words.
    let state = if current {
        "Current session · Running"
    } else {
        "Running"
    };
    let panes: usize = session
        .tabs
        .iter()
        .map(|tab| eligible_panes(session, tab).count())
        .sum();
    let mut summary = format!(
        "{state} · Tabs: {} · Panes: {panes} · Clients: {}",
        session.tabs.len(),
        session.connected_clients
    );
    if !session.creation_time.is_zero() {
        summary.push_str(&format!(
            " · Created {}s ago",
            session.creation_time.as_secs()
        ));
    }
    summary
}

fn local_rows(
    snapshot: &SessionListSnapshot,
    kind: Kind,
    runs: &HashMap<SessionName, u64>,
) -> Vec<Row> {
    let mut sessions: Vec<_> = snapshot.live_sessions.iter().collect();
    sessions.sort_by_key(|session| &session.name);
    let mut rows = Vec::new();
    for session in sessions {
        let mut tabs: Vec<_> = session.tabs.iter().collect();
        tabs.sort_by_key(|tab| tab.position);
        let mut seen = HashSet::new();
        let ambiguous: HashSet<_> = tabs
            .iter()
            .filter_map(|tab| (!seen.insert(tab.tab_id)).then_some(tab.tab_id))
            .collect();
        for tab in tabs {
            let ambiguous = ambiguous.contains(&tab.tab_id);
            let tab_number = tab.position.get().saturating_add(1);
            let context = format!("{} · {}", session.name, tab.name);
            let row = |pane: Option<PaneId>, label, description, pane_status| Row {
                key: match pane {
                    Some(id) => RowKey::Pane(
                        session.name.clone(),
                        id,
                        runs.get(&session.name).copied().unwrap_or_default(),
                    ),
                    None => RowKey::Tab(
                        session.name.clone(),
                        tab.tab_id,
                        tab.incarnation.clone(),
                        ambiguous.then_some(tab.position),
                    ),
                },
                label,
                tab_number: pane.is_none().then_some(tab_number),
                description,
                search: pane.is_none().then_some("".into()),
                pane_status,
                target: if ambiguous && pane.is_none() {
                    Target::Status(AMBIGUOUS_TAB.into())
                } else {
                    Target::Local {
                        name: session.name.clone(),
                        tab: tab.tab_id,
                        incarnation: tab.incarnation.clone(),
                        pane,
                    }
                },
            };
            if kind == Kind::Tabs {
                rows.push(row(
                    None,
                    format!("{context} (tab {tab_number})"),
                    format!("Panes: {}", eligible_panes(session, tab).count()),
                    None,
                ));
                continue;
            }
            let mut panes: Vec<_> = eligible_panes(session, tab).collect();
            panes.sort_by_key(|pane| pane.id);
            for pane in panes {
                let mut title = pane
                    .display_title
                    .as_deref()
                    .map(single_line)
                    .unwrap_or_default();
                if title.trim().is_empty() {
                    title = single_line(&pane.title);
                }
                let (number, plugin) = pane.id.legacy_parts();
                let kind = if plugin { "plugin" } else { "terminal" };
                let title = if title.trim().is_empty() {
                    "Untitled pane"
                } else {
                    title.trim()
                };
                let status = actions::pane_status(pane);
                rows.push(row(
                    Some(pane.id),
                    format!("[{kind}_{number}] {title}"),
                    context.clone(),
                    Some((tab_number, status)),
                ));
            }
        }
    }
    rows
}

fn resolve_named(
    inventory: &Inventory,
    snapshot: &SessionListSnapshot,
    target: &SwitchTarget,
    machine: &Destination,
    legacy: bool,
) -> Result<Intent, String> {
    if legacy != inventory.current_server_only
        || (legacy || target.saved) && target.destination != Destination::CurrentServer
        || effective_machine(inventory, &target.destination) != machine
    {
        return Err(STALE_SESSION.into());
    }
    let entry = inventory
        .entries
        .iter()
        .filter(|entry| {
            entry.destination == target.destination
                && entry.name.as_deref() == Some(target.name.as_str())
        })
        .min_by_key(|entry| entry.saved)
        .filter(|entry| entry.saved == target.saved);
    let Some(entry) = entry else {
        return match unanswered(inventory, &target.destination) {
            Some(LOADING) => Err(STILL_LOADING.into()),
            Some(reason) => Ok(Intent::DiscoverAgain(format!(
                "Checking again: {}",
                failure(reason)
            ))),
            None => Err(STALE_SESSION.into()),
        };
    };
    if legacy {
        return resolve_server_session(snapshot, target, legacy);
    }
    if entry.current && !entry.saved {
        Ok(Intent::AlreadyAttached)
    } else {
        Ok(Intent::PrepareCandidate(target.clone()))
    }
}

fn resolve_server_session(
    snapshot: &SessionListSnapshot,
    target: &SwitchTarget,
    legacy: bool,
) -> Result<Intent, String> {
    let name = target.name.as_str();
    let live = live_session(snapshot, name);
    let still_eligible = if target.saved {
        live.is_none() && saved_age(snapshot, name).is_some()
    } else {
        live.is_some()
    };
    if !still_eligible {
        return Err(STALE_SESSION.into());
    }
    if live.is_some_and(|session| session.is_current_session) {
        return Ok(Intent::AlreadyAttached);
    }
    if legacy {
        Ok(Intent::ServerSwitch(ConnectToSession {
            name: Some(SessionName::new(name)),
            ..Default::default()
        }))
    } else {
        Ok(Intent::PrepareCandidate(target.clone()))
    }
}

fn resolve_local(
    snapshot: &SessionListSnapshot,
    name: &SessionName,
    tab: TabId,
    incarnation: Option<&str>,
    pane: Option<PaneId>,
) -> Result<Intent, String> {
    let session = live_session(snapshot, name.as_str()).ok_or_else(|| STALE_SESSION.to_owned())?;
    let mut tabs = session
        .tabs
        .iter()
        .filter(|candidate| candidate.tab_id == tab);
    let tab = tabs.next().ok_or_else(|| STALE_TAB.to_owned())?;
    let ambiguous = tabs.next().is_some();
    if ambiguous && pane.is_none() {
        return Err(AMBIGUOUS_TAB.into());
    }
    // A later tab can have the ID of the tab that was listed.
    if !ambiguous && tab.incarnation.as_deref() != incarnation {
        return Err(STALE_TAB.into());
    }
    if let Some(id) = pane {
        let mut eligible = session
            .tabs
            .iter()
            .flat_map(|tab| eligible_panes(session, tab))
            .filter(|pane| pane.id == id);
        if eligible.next().is_none() {
            return Err("Pane is no longer selectable in this session".into());
        }
        if eligible.next().is_some() {
            return Err("This pane cannot be identified uniquely".into());
        }
    }
    if session.is_current_session {
        Ok(pane.map_or(Intent::FocusTab(tab.tab_id), Intent::FocusPane))
    } else {
        // The snapshot of another session is a checkpoint. Its host confirms the choice with the
        // live session, which needs the incarnation.
        let incarnation = incarnation.ok_or_else(|| UNCONFIRMED.to_owned())?;
        Ok(Intent::ServerSwitch(ConnectToSession {
            name: Some(name.clone()),
            tab_position: (!ambiguous).then_some(tab.position),
            pane_id: pane,
            tab_incarnation: Some(incarnation.into()),
            ..Default::default()
        }))
    }
}

#[cfg(test)]
#[path = "unit/session_palette.rs"]
mod tests;
