//! Preparatory session picker model. The caller supplies snapshots and dispatches intents.

use std::{
    cell::RefCell,
    collections::{hash_map::Entry as MapEntry, BTreeMap, HashMap, HashSet},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};
use yinz_plugin_sdk::{
    palette::{escape_literal, sanitize, Reply, Scope, View},
    types::{
        data::{ConnectToSession, PaneId, PaneInfo, SessionInfo, SessionListSnapshot, TabInfo},
        internal_ids::{SessionName, TabId, TabPosition},
        session_destination::{Destination, Inventory, SwitchRequest, SwitchTarget},
    },
    Actor, PluginCommand,
};

const PAGE_SIZE: usize = 98;
const TEXT_BYTES: usize = 256;
const HOST_CONTEXT_BEFORE: usize = 8;
const HOST_CONTEXT_AFTER: usize = 24;
const HOST_SPAN_BYTES: usize = HOST_CONTEXT_BEFORE + HOST_CONTEXT_AFTER + 2 * '…'.len_utf8();
const HOST_SEPARATOR: &str = " / ";
const STALE_PICKER: &str = "This session picker request is no longer active";
const STALE_SESSION: &str = "Session is no longer available as shown. Refresh and select again.";
const CHANGED_KIND: &str =
    "Session changed between running and saved. Reopen Switch session and select it again.";
const AMBIGUOUS_TAB: &str = "This tab cannot be identified uniquely";
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sessions,
    Saved,
    Tabs,
    Panes,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Sessions => "Switch session",
            Self::Saved => "Resurrect session",
            Self::Tabs => "Find tab",
            Self::Panes => "Find pane",
        }
    }

    fn uses_inventory(self) -> bool {
        self == Self::Sessions
    }
}

#[derive(Debug)]
struct Picker {
    actor: Actor,
    registration: String,
    opening: u64,
    request_id: String,
    kind: Kind,
}

#[derive(Debug, Default)]
struct Position {
    query: String,
    page: usize,
}

/// The first source owns discovery. Child sources keep their own query and page position.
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
    AlreadyAttached,
    FocusTab(TabId),
    FocusPane(PaneId),
    ServerSwitch(ConnectToSession),
    /// Dispatch Prepare before handing off. For the saved-only picker, activation
    /// may fall back to a server switch after an explicit unsupported-client reply.
    PrepareCandidate(SwitchTarget),
}

#[derive(Clone, Debug)]
pub struct Selection {
    picker: Rc<Picker>,
    target: Target,
}

#[derive(Clone, Debug)]
pub struct PageLink {
    picker: Rc<Picker>,
    query: String,
    page: usize,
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
    pub action: Action,
}

struct ActivePicker {
    picker: Rc<Picker>,
    last_scope: Rc<Scope>,
    pending: Option<(Invocation, bool)>,
    dispatched: bool,
    ids: HashMap<RowKey, u64>,
    shown_server_summaries: HashMap<String, (bool, String)>,
    next_id: u64,
}

/// One live picker per client ID, with every operation bound to its full attachment identity.
#[derive(Default)]
pub struct Pickers {
    active: HashMap<u32, ActivePicker>,
}

impl Pickers {
    /// Open from an active SDK callback. Retire any previous instance before returning the
    /// new owner and the old instance's cleanup.
    pub fn open(
        &mut self,
        actor: &Actor,
        scope: &Scope,
        kind: Kind,
    ) -> (Source, Option<ScopedCommand>) {
        let picker = Rc::new(Picker {
            actor: actor.clone(),
            registration: scope.registration.clone(),
            opening: scope.opening,
            request_id: format!(
                "session-picker:{}",
                NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
            ),
            kind,
        });
        let replaced = self.active.insert(
            actor.id,
            ActivePicker {
                picker: picker.clone(),
                last_scope: Rc::new(scope.clone()),
                pending: None,
                dispatched: false,
                ids: HashMap::new(),
                shown_server_summaries: HashMap::new(),
                next_id: 0,
            },
        );
        let source = Source {
            picker,
            position: Rc::default(),
            owner: true,
        };
        (source, replaced.and_then(cleanup))
    }

    /// Owner release, dismissal and disconnect use the same exact-instance token.
    pub fn release(&mut self, actor: &Actor, source: &Source) -> Option<ScopedCommand> {
        if !source.owner || !self.is_live(actor, &source.picker) {
            return None;
        }
        self.active.remove(&actor.id).and_then(cleanup)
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
            command: PluginCommand::GetSessionInventory(picker.request_id.clone()),
        })
    }

    pub fn cancel_query(&mut self, invocation: &Invocation) {
        if let Some(active) = self.pending(invocation) {
            active.pending = None;
        }
    }

    /// Replace the previous inventory. An obsolete invocation cannot change the page or its IDs.
    pub fn page(
        &mut self,
        invocation: &Invocation,
        query: &str,
        observation: Observation<'_>,
    ) -> Result<Vec<Choice>, String> {
        let active = self.finish(invocation)?;
        let source = &invocation.source;
        let rows = match source.picker.kind {
            Kind::Sessions => inventory_rows(observation.inventory()?, observation.sessions),
            Kind::Saved => saved_rows(observation.sessions),
            Kind::Tabs | Kind::Panes => local_rows(observation.sessions, source.picker.kind),
        };

        let mut labels = disambiguate_remote_labels(&rows);
        let mut previous = std::mem::take(&mut active.ids);
        let query_lower = query.to_lowercase();
        let mut matches = Vec::new();
        for (index, row) in rows.into_iter().enumerate() {
            let MapEntry::Vacant(slot) = active.ids.entry(row.key) else {
                continue;
            };
            let key = slot.key();
            let id = previous.remove(key).unwrap_or_else(|| {
                active.next_id += 1;
                active.next_id
            });
            slot.insert(id);
            let full_label = single_line(&row.label);
            let label = labels.remove(&index).or_else(|| {
                row.tab_number
                    .filter(|_| full_label.trim().len() > TEXT_BYTES)
                    .map(|number| format!("Tab {number} · {full_label}"))
            });
            let label = clip_line(
                label.as_deref().unwrap_or(&full_label),
                "Unnamed destination",
                TEXT_BYTES,
            );
            let description = single_line(&row.description);
            let (mut description, pane_search) = if let Some((tab, status)) = row.pane_status {
                (
                    clip_line(
                        &format!("Tab {tab} · {status} · {description}"),
                        "",
                        TEXT_BYTES,
                    ),
                    Some(format!("{description} (tab {tab}) · {status}")),
                )
            } else {
                (description, None)
            };
            let mut target = row.target;
            // A changed row can still match the last ordinary summary the user saw.
            let changed_from = match &target {
                Target::Named { target: named, .. }
                    if named.destination == Destination::CurrentServer =>
                {
                    active
                        .shown_server_summaries
                        .get(&named.name)
                        .filter(|(saved, _)| *saved != named.saved)
                },
                _ => None,
            };
            let matches_query = |label: &str, summary: &str| {
                query_lower.is_empty()
                    || subsequence(&query_lower, &format!("{label} {summary}").to_lowercase())
            };
            if matches_query(&full_label, &description)
                || pane_search.is_some_and(|summary| matches_query(&full_label, &summary))
                || matches_query(&label, &clip_line(&description, "", TEXT_BYTES))
                || changed_from.is_some_and(|(_, summary)| {
                    matches_query(&full_label, summary)
                        || matches_query(&label, &clip_line(summary, "", TEXT_BYTES))
                })
            {
                if changed_from.is_some() {
                    description = format!("{CHANGED_KIND} · {description}");
                    target = Target::Status(CHANGED_KIND.into());
                }
                matches.push((id, label, description, target));
            }
        }

        let mut position = source.position.borrow_mut();
        if position.query != query {
            position.query = query.into();
            position.page = 0;
        }
        let last = matches.len().saturating_sub(1) / PAGE_SIZE;
        position.page = position.page.min(last);
        let page = position.page;
        let mut choices: Vec<_> = matches
            .into_iter()
            .skip(page * PAGE_SIZE)
            .take(PAGE_SIZE)
            .map(|(id, label, description, target)| {
                if let Target::Named { target: named, .. } = &target
                    && named.destination == Destination::CurrentServer
                {
                    active
                        .shown_server_summaries
                        .insert(named.name.clone(), (named.saved, description.clone()));
                }
                Choice {
                    id: format!("row:{id}"),
                    label: escape_literal(&label),
                    description: escape_literal(&clip_line(&description, "", TEXT_BYTES)),
                    action: Action::Select(Selection {
                        picker: source.picker.clone(),
                        target,
                    }),
                }
            })
            .collect();
        if page > 0 {
            choices.push(page_choice(
                source,
                query,
                page - 1,
                "previous",
                "Previous results…",
            ));
        }
        if page < last {
            choices.push(page_choice(
                source,
                query,
                page + 1,
                "next",
                "More results…",
            ));
        }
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
                title: link.picker.kind.title().into(),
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
                position: Rc::new(RefCell::new(Position {
                    query: query.clone(),
                    page: link.page,
                })),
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
        self.finish(invocation)?;
        match &selection.target {
            Target::Named {
                target,
                machine,
                legacy,
            } => resolve_named(
                observation.inventory()?,
                observation.sessions,
                target,
                machine,
                *legacy,
            ),
            Target::Saved(target) => resolve_server_session(observation.sessions, target, false),
            Target::Local { name, tab, pane } => {
                resolve_local(observation.sessions, name, *tab, *pane)
            },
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

fn cleanup(active: ActivePicker) -> Option<ScopedCommand> {
    active.dispatched.then(|| ScopedCommand {
        actor: active.picker.actor.clone(),
        command: PluginCommand::SwitchSessionDestination(SwitchRequest::Cancel(
            active.picker.request_id.clone(),
        )),
    })
}

fn page_choice(source: &Source, query: &str, page: usize, id: &str, label: &str) -> Choice {
    Choice {
        id: format!("page:{id}"),
        label: label.into(),
        description: String::new(),
        action: Action::Navigate(PageLink {
            picker: source.picker.clone(),
            query: query.into(),
            page,
        }),
    }
}

fn display(value: &str, fallback: &str) -> String {
    clip_line(&single_line(value), fallback, TEXT_BYTES)
}

fn single_line(value: &str) -> String {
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

fn disambiguate_remote_labels(rows: &[Row]) -> HashMap<usize, String> {
    // Keep completed aliases available when a status row has no other status peer.
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (index, row) in rows.iter().enumerate() {
        let (name, alias) = match &row.key {
            RowKey::Session(Destination::Remote(alias), name) => (Some(name.as_str()), alias),
            RowKey::Host(Destination::Remote(alias)) => (None, alias),
            _ => continue,
        };
        if alias.trim().len() > TEXT_BYTES {
            groups
                .entry(None)
                .or_default()
                .push((alias.as_str(), index));
        }
        if name.is_some() && row.label.trim().len() > TEXT_BYTES {
            groups
                .entry(name)
                .or_default()
                .push((alias.as_str(), index));
        }
    }
    let mut labels = HashMap::new();
    let mut used = HashSet::new();
    for (name, mut group) in groups {
        // Inventory order puts a host's status row before its named rows.
        group.dedup_by_key(|row| row.0);
        let (suffix, host_bytes) = match name {
            Some(name) => {
                let name = clip_line(
                    &single_line(name),
                    "Unnamed session",
                    TEXT_BYTES - HOST_SEPARATOR.len() - HOST_SPAN_BYTES,
                );
                (format!("{HOST_SEPARATOR}{name}"), HOST_SPAN_BYTES)
            },
            None => (String::new(), TEXT_BYTES),
        };
        let mut clipped_hosts = BTreeMap::<_, Vec<_>>::new();
        for (alias, index) in group {
            let host = clip_line(&single_line(ssh_display_alias(alias)), "", host_bytes);
            clipped_hosts.entry(host).or_default().push((alias, index));
        }
        for (clipped, mut hosts) in clipped_hosts {
            let is_status =
                |&(_, index): &(&str, usize)| matches!(rows[index].key, RowKey::Host(_));
            if name.is_none() {
                if hosts.len() == 1 {
                    continue;
                }
                if hosts.iter().copied().filter(is_status).nth(1).is_some() {
                    hosts.retain(is_status);
                }
            }
            // Nameless inventory rows report loading, no sessions, or a discovery problem.
            let failed: Vec<_> = hosts
                .iter()
                .copied()
                .filter(|host| {
                    let status = &rows[host.1].description;
                    name.is_none()
                        && is_status(host)
                        && !status.trim_end_matches('…').eq_ignore_ascii_case("loading")
                        && !status.eq_ignore_ascii_case("no live sessions")
                })
                .collect();
            for (i, host_row @ &(_, index)) in hosts.iter().enumerate() {
                if name.is_none() && !is_status(host_row) {
                    continue;
                }
                let host = if failed.len() > 1
                    && let Ok(peer) = failed.binary_search_by_key(&index, |&(_, index)| index)
                {
                    host_excerpt(&failed, peer)
                } else if hosts.len() == 1 {
                    clipped.clone()
                } else {
                    host_excerpt(&hosts, i)
                };
                let mut label = format!("{host}{suffix}");
                if !used.insert((name.is_none(), label.clone())) {
                    // Different collisions can repeat the same excerpt.
                    let prefix = format!("{}: ", index + 1);
                    let host_bytes = TEXT_BYTES - suffix.len() - prefix.len();
                    let host = clip_line(&host, "", host_bytes);
                    label = format!("{prefix}{host}{suffix}");
                }
                labels.insert(index, label);
            }
        }
    }
    labels
}

fn host_excerpt(hosts: &[(&str, usize)], i: usize) -> String {
    let alias = hosts[i].0;
    // Inventory order puts the longest shared prefixes next to each distinct alias.
    let shared = hosts
        .get(i + 1)
        .into_iter()
        .chain(i.checked_sub(1).and_then(|prev| hosts.get(prev)))
        .map(|(other, _)| {
            alias
                .bytes()
                .zip(other.bytes())
                .take_while(|(a, b)| a == b)
                .count()
        })
        .max()
        .unwrap_or_default();
    let difference = alias.floor_char_boundary(shared);
    let start = alias.ceil_char_boundary(difference.saturating_sub(HOST_CONTEXT_BEFORE));
    let end = alias.floor_char_boundary((difference + HOST_CONTEXT_AFTER).min(alias.len()));
    let before = if start > 0 { "…" } else { "" };
    let after = if end < alias.len() { "…" } else { "" };
    let excerpt = single_line(&alias[start..end]);
    format!("{before}{excerpt}{after}")
}

fn subsequence(query: &str, text: &str) -> bool {
    let mut chars = text.chars();
    query.chars().all(|wanted| chars.any(|c| c == wanted))
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum RowKey {
    Session(Destination, String),
    Host(Destination),
    Tab(SessionName, TabId, Option<TabPosition>),
    Pane(SessionName, PaneId),
}

#[derive(Clone, Debug)]
enum Target {
    Named {
        target: SwitchTarget,
        machine: Destination,
        legacy: bool,
    },
    Saved(SwitchTarget),
    Local {
        name: SessionName,
        tab: TabId,
        pane: Option<PaneId>,
    },
    Status(String),
}

struct Row {
    key: RowKey,
    label: String,
    tab_number: Option<usize>,
    description: String,
    pane_status: Option<(usize, String)>,
    target: Target,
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

fn saved_summary(age: u64) -> String {
    format!("Saved · Created {age}s ago")
}

fn saved_rows(snapshot: &SessionListSnapshot) -> Vec<Row> {
    let mut saved: Vec<_> = snapshot.resurrectable_sessions.iter().collect();
    saved.sort_by_key(|(name, _)| name);
    saved
        .into_iter()
        .filter(|(name, _)| live_session(snapshot, name.as_str()).is_none())
        .map(|(name, age)| Row {
            key: RowKey::Session(Destination::CurrentServer, name.as_str().into()),
            label: name.as_str().into(),
            tab_number: None,
            description: saved_summary(age.as_secs()),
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

fn inventory_rows(inventory: &Inventory, snapshot: &SessionListSnapshot) -> Vec<Row> {
    let running: HashSet<_> = inventory
        .entries
        .iter()
        .filter(|entry| entry.destination == Destination::CurrentServer && !entry.saved)
        .filter_map(|entry| entry.name.as_deref())
        .collect();
    let mut entries: Vec<_> = inventory.entries.iter().collect();
    entries.sort_by_cached_key(|entry| {
        let machine = effective_machine(inventory, &entry.destination);
        let order = match machine {
            Destination::CurrentServer => 0,
            Destination::Local => 1,
            Destination::Remote(_) => 2,
        };
        (machine.label(), order, entry.name.as_deref(), entry.saved)
    });

    entries
        .into_iter()
        .filter_map(|entry| {
            let machine = effective_machine(inventory, &entry.destination);
            let host = match machine {
                Destination::Remote(alias) => ssh_display_alias(alias),
                _ => machine.label(),
            };
            let Some(name) = &entry.name else {
                return Some(Row {
                    key: RowKey::Host(machine.clone()),
                    label: host.into(),
                    tab_number: None,
                    description: entry.status.clone(),
                    pane_status: None,
                    target: Target::Status(entry.status.clone()),
                });
            };
            let mut description = entry.status.clone();
            if entry.destination == Destination::CurrentServer {
                let live = live_session(snapshot, name);
                if entry.saved {
                    if running.contains(name.as_str())
                        || (inventory.current_server_only && live.is_some())
                    {
                        return None;
                    }
                    if let Some(age) = saved_age(snapshot, name) {
                        description = saved_summary(age);
                    }
                } else if let Some(live) = live {
                    description = session_summary(live, entry.current);
                }
            }
            Some(Row {
                key: RowKey::Session(machine.clone(), name.clone()),
                label: format!("{host}{HOST_SEPARATOR}{name}"),
                tab_number: None,
                description,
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
        .collect()
}

fn session_summary(session: &SessionInfo, current: bool) -> String {
    let state = if current {
        "Running · Current session"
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

fn local_rows(snapshot: &SessionListSnapshot, kind: Kind) -> Vec<Row> {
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
                    Some(id) => RowKey::Pane(session.name.clone(), id),
                    None => RowKey::Tab(
                        session.name.clone(),
                        tab.tab_id,
                        ambiguous.then_some(tab.position),
                    ),
                },
                label,
                tab_number: pane.is_none().then_some(tab_number),
                description,
                pane_status,
                target: if ambiguous && pane.is_none() {
                    Target::Status(AMBIGUOUS_TAB.into())
                } else {
                    Target::Local {
                        name: session.name.clone(),
                        tab: tab.tab_id,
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
                let status = match (pane.process.exited, pane.process.exit_status) {
                    (true, Some(code)) => format!("Exited ({code})"),
                    (true, None) => "Exited (unknown status)".into(),
                    (false, _) => "Running".into(),
                };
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
        .filter(|entry| entry.saved == target.saved)
        .ok_or_else(|| STALE_SESSION.to_owned())?;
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
    pane: Option<PaneId>,
) -> Result<Intent, String> {
    let session = live_session(snapshot, name.as_str()).ok_or_else(|| STALE_SESSION.to_owned())?;
    let mut tabs = session
        .tabs
        .iter()
        .filter(|candidate| candidate.tab_id == tab);
    let tab = tabs
        .next()
        .ok_or_else(|| "Tab no longer exists".to_owned())?;
    let ambiguous = tabs.next().is_some();
    if ambiguous && pane.is_none() {
        return Err(AMBIGUOUS_TAB.into());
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
        // shortcut: sibling snapshots use checkpoints, validate in the destination at activation
        Ok(Intent::ServerSwitch(ConnectToSession {
            name: Some(name.clone()),
            tab_position: (!ambiguous).then_some(tab.position),
            pane_id: pane,
            ..Default::default()
        }))
    }
}

#[cfg(test)]
#[path = "unit/session_palette.rs"]
mod tests;
