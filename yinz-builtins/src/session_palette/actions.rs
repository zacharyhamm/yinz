//! The palette's actions, lists and forms. Nothing here is cached: callbacks keep names and IDs,
//! and look them up again when they run.

use super::{
    page_turns, single_line, subsequence, switch, Action, Choice as Row, Intent, Invocation, Kind,
    Observation, Pickers, Position, ScopedCommand, Selection, Source as PickerSource, STALE_PICKER,
};
use project_data::{projects, store};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};
use yinz_plugin_sdk::{
    palette::{
        self, choice, directory, escape_literal, sanitize, text, ActionList, Choice, Form, Input,
        Outcome, Page, Request, Response, Root, Source,
    },
    types::{
        data::{
            ClientId, ConnectToSession, FetchRequest, LayoutInfo, NotificationInfo, PaneId,
            PaneInfo, Pred, SessionInfo, SessionListSnapshot,
        },
        internal_ids::SessionName,
        session_destination::{ClientReply, Destination, SwitchRequest},
    },
    Capabilities, Error, Host, Plugin, PluginCommand, TypedReply,
};

const LABEL_CHARS: usize = 180;
const DESCRIPTION_CHARS: usize = 256;
const NOTIFICATION_CHARS: usize = 160;
/// Escaping can grow each character to five bytes. This stays below the 256 KiB reply limit.
const DETAIL_CHARS: usize = 48_000;
const SWITCH_REQUESTED: &str = "Session switch requested";
const DEFAULT_LAYOUT: &str = "Default";

pub(super) type Model = Rc<RefCell<Pickers>>;
type Collect = Rc<dyn Fn(&mut Host<'_>) -> Result<Vec<Entry>, Error>>;
type Targets = BTreeMap<SessionName, String>;
type ReadTargets = Rc<dyn Fn(&mut Host<'_>) -> Result<Targets, Error>>;

/// Switches, finds, creates and removes sessions, and lists this session's notifications.
#[derive(Default)]
pub struct SessionPalette {
    pickers: Model,
}

struct Entry {
    /// The full text. The displayed label and description can be clipped.
    search: String,
    choice: Choice,
}

impl Plugin for SessionPalette {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let roots = root_actions(&self.pickers);
        let root = Root::Dynamic(source(move |host, _| {
            let mut actions = roots.clone();
            // A missing registry or an unavailable database hides only this action.
            if source_update_eligible(host).unwrap_or(false) {
                actions.push(source_update());
            }
            Ok(Outcome::Actions(actions))
        }));
        if let Err(error) = palette::register(host, "sessions", "Sessions", root) {
            host.log(&error.to_string());
        }
    }
}

fn root_actions(pickers: &Model) -> Vec<Choice> {
    let picker = |id, label, kind| {
        let pickers = pickers.clone();
        action(id, label, move |host, request| {
            open_picker(host, &request, &pickers, kind)
        })
    };
    let mut find_tab = picker("find-tab", "Find tab…", Kind::Tabs);
    find_tab.aliases = vec!["switch tab".into()];
    let mut find_pane = picker("find-pane", "Find pane…", Kind::Panes);
    find_pane.aliases = vec!["focus pane".into()];
    let mut new_remote = picker(
        "new-remote-session",
        "New remote session…",
        Kind::RemoteHosts,
    );
    new_remote.aliases = vec!["create remote session".into()];
    let mut remove_bookmark = action("remove-bookmark", "Remove bookmark…", |_, _| {
        Ok(list("Remove bookmark", Rc::new(bookmarks)))
    });
    remove_bookmark.aliases = vec!["drop bookmark".into()];
    let updates = [
        (
            "update-yinz",
            "Update Yinz…",
            PluginCommand::UpdateYinz,
            "Update requested. Progress will appear in session notifications.",
        ),
        (
            "update-yinz-prerelease",
            "Update Yinz including prereleases…",
            PluginCommand::UpdateYinzPrerelease,
            "Update including prereleases requested. Progress will appear in session notifications.",
        ),
        (
            "update-status",
            "Yinz update status",
            PluginCommand::YinzUpdateStatus,
            "Update status will appear in session notifications.",
        ),
    ];
    let mut actions = vec![
        picker("switch-session", "Switch session…", Kind::Sessions),
        find_tab,
        find_pane,
        action("new-session", "New session…", |_, _| new_session()),
        new_remote,
        remove_bookmark,
        picker("resurrect", "Resurrect session…", Kind::Saved),
        action("rename", "Rename current session…", |host, _| {
            rename_form(host)
        }),
        action("save", "Save current session", |host, _| {
            succeed(host, PluginCommand::SaveSession)?;
            complete("Session saved")
        }),
        action("kill", "Kill session…", |_, _| {
            Ok(list("Kill session", Rc::new(killable)))
        }),
        action("kill-others", "Kill all other sessions…", |host, _| {
            kill(host, None)
        }),
        action("delete", "Delete saved session…", |_, _| {
            Ok(list("Delete saved session", Rc::new(deletable)))
        }),
        action("delete-all", "Delete all saved sessions…", |host, _| {
            delete(host, None)
        }),
        action("disconnect", "Disconnect other clients", |host, _| {
            let targets = disconnect_targets(host, PluginCommand::GetDisconnectTargets)?;
            disconnect(targets, false)
        }),
        action("details", "Session details…", |_, _| {
            Ok(list("Session details", Rc::new(detailed)))
        }),
        action("notifications", "Notifications…", |_, _| {
            Ok(list("Notifications", Rc::new(notifications)))
        }),
    ];
    actions.extend(updates.map(|(id, label, command, notification)| {
        action(id, label, move |host, _| {
            acknowledge(host, command.clone())?;
            complete(notification)
        })
    }));
    actions
}

fn source_update() -> Choice {
    action(
        "update-yinz-source",
        "Update Yinz from local main…",
        |host, _| {
            if !source_update_eligible(host).unwrap_or(false) {
                return Err(message(
                    "The canonical yinz project is no longer registered",
                ));
            }
            acknowledge(host, PluginCommand::UpdateYinzFromSource)?;
            complete(
                "Source update requested. Compilation and progress will appear in this session.",
            )
        },
    )
}

fn source_update_eligible(host: &mut Host<'_>) -> Result<bool, Error> {
    let request = FetchRequest::entity("project")
        .filter(Pred::eq("name", "yinz"))
        .limit(2)
        .in_namespace(store::SHARED);
    let rows = host.call(PluginCommand::DataFetch { request }, |reply| match reply {
        TypedReply::DataFetch(rows) => Some(rows),
        _ => None,
    })?;
    let registry = projects::from_rows(&rows);
    Ok(!rows.truncated
        && registry
            .get("yinz")
            .is_some_and(projects::source_update_project))
}

// Destinations.

fn open_picker(host: &mut Host<'_>, request: &Request, pickers: &Model, kind: Kind) -> Response {
    let (source, replaced) = pickers
        .borrow_mut()
        .open(host.actor(), request.scope(), kind);
    cancel_discovery(host, replaced);
    Ok(Outcome::View(Page::Actions(destinations(
        pickers, source, "",
    ))))
}

fn destinations(pickers: &Model, picker: PickerSource, query: &str) -> ActionList {
    let title = picker.picker.kind.title().into();
    let description = match picker.picker.kind {
        Kind::RemoteHosts => {
            "Choose a remembered SSH host. To add one, connect with `yinz attach --remote HOST`."
                .into()
        },
        _ => String::new(),
    };
    let owner = picker.owns_picker().then(|| picker.clone());
    let model = pickers.clone();
    let mut source = source(move |host, request| discover(host, &request, &model, &picker));
    if let Some(owner) = owner {
        let model = pickers.clone();
        source = source.on_close(move |host| {
            let cleanup = model.borrow_mut().release(host.actor(), &owner);
            cancel_discovery(host, cleanup);
            Ok(())
        });
    }
    ActionList {
        title,
        description,
        initial_query: query.into(),
        source: Some(source),
        ..Default::default()
    }
}

/// Read what one discovery or selection needs. The invocation ends with the read if that fails.
fn observe<T>(
    host: &mut Host<'_>,
    request: &Request,
    pickers: &Model,
    picker: &PickerSource,
    use_observation: impl FnOnce(&mut Pickers, &Invocation, Observation<'_>) -> Result<T, String>,
) -> Result<T, Error> {
    let invocation = pickers
        .borrow_mut()
        .begin(host.actor(), request.scope(), picker)
        .ok_or_else(|| message(STALE_PICKER))?;
    let poll = pickers.borrow_mut().poll(&invocation);
    let inventory = poll.map(|poll| {
        host.call(poll.command, |reply| match reply {
            TypedReply::Inventory(inventory) => Some(inventory),
            _ => None,
        })
        .map_err(|error| error.into_user().to_string())
    });
    let sessions = match sessions(host) {
        Ok(sessions) => sessions,
        Err(error) => {
            pickers.borrow_mut().cancel_query(&invocation);
            return Err(error);
        },
    };
    let observation = Observation {
        sessions: &sessions,
        inventory: inventory
            .as_ref()
            .map(|inventory| inventory.as_ref().map_err(String::clone)),
    };
    use_observation(&mut pickers.borrow_mut(), &invocation, observation).map_err(Error::Message)
}

fn discover(
    host: &mut Host<'_>,
    request: &Request,
    pickers: &Model,
    picker: &PickerSource,
) -> Response {
    let rows = observe(
        host,
        request,
        pickers,
        picker,
        |model, invocation, observation| {
            model.page(invocation, &request.query, selected(request), observation)
        },
    )?;
    let choices = rows
        .into_iter()
        .map(|row| destination(pickers, picker, row))
        .collect();
    Ok(Outcome::Actions(choices))
}

fn destination(pickers: &Model, picker: &PickerSource, row: Row) -> Choice {
    let (pickers, picker) = (pickers.clone(), picker.clone());
    let Row {
        id,
        label,
        description,
        status,
        resolves,
        action,
    } = row;
    // The model has bounded and escaped the text.
    let mut choice = Choice::new(&id, &label, move |host, request| {
        match &action {
            Action::Select(selection) => activate(host, &request, &pickers, &picker, selection),
            Action::Navigate(link) => pickers
                .borrow()
                .navigate(host.actor(), request.scope(), link)
                .map(|(source, query)| {
                    Outcome::View(Page::Actions(destinations(&pickers, source, &query)))
                })
                .map_err(Error::Message),
        }
        .map_err(Error::into_user)
    });
    choice.description = description;
    choice.status = status;
    choice.resolves = resolves;
    choice
}

fn activate(
    host: &mut Host<'_>,
    request: &Request,
    pickers: &Model,
    picker: &PickerSource,
    selection: &Selection,
) -> Response {
    let intent = observe(
        host,
        request,
        pickers,
        picker,
        |model, invocation, observation| model.resolve(invocation, selection, observation),
    )?;
    match intent {
        Intent::AlreadyAttached => complete("Already attached to this session"),
        Intent::FocusTab(tab) => {
            acknowledge(host, PluginCommand::GoToTabWithId(tab))?;
            complete("Focus requested")
        },
        Intent::FocusPane(pane) => {
            let command = match pane {
                PaneId::Terminal(id) => PluginCommand::FocusTerminalPane(id, true, false),
                PaneId::Plugin(id) => PluginCommand::FocusPluginPane(id, true, false),
            };
            acknowledge(host, command)?;
            complete("Focus requested")
        },
        Intent::ServerSwitch(destination) => server_switch(host, destination),
        Intent::PrepareCandidate(target) => {
            switch::start(host, request, pickers, selection, |id| {
                SwitchRequest::Prepare { id, target }
            })
        },
        Intent::NewRemote(alias) => new_remote_session(alias, pickers.clone(), selection.clone()),
        Intent::DiscoverAgain(message) => {
            discover_again(host, pickers, selection);
            Err(Error::Message(message))
        },
    }
}

pub(super) fn server_switch(host: &mut Host<'_>, destination: ConnectToSession) -> Response {
    acknowledge(host, PluginCommand::SwitchSession(destination))?;
    complete(SWITCH_REQUESTED)
}

pub(super) fn switch_requested() -> Response {
    complete(SWITCH_REQUESTED)
}

/// What was discovered led to a failure, so the next poll asks every machine again.
pub(super) fn discover_again(host: &mut Host<'_>, pickers: &Model, selection: &Selection) {
    let discovery = pickers
        .borrow_mut()
        .restart_discovery(host.actor(), selection);
    cancel_discovery(host, discovery);
}

/// A client that has gone took its own discovery with it.
fn cancel_discovery(host: &mut Host<'_>, cleanup: Option<ScopedCommand>) {
    let Some(cleanup) = cleanup.filter(|cleanup| &cleanup.actor == host.actor()) else {
        return;
    };
    let cancelled = host.command(cleanup.command);
    if let Err(error) = cancelled {
        host.log(&format!("Session discovery cleanup failed: {error}"));
    }
}

// Lists. They keep the highlighted row on the page in the same way as the destinations.

fn list(title: &'static str, collect: Collect) -> Outcome {
    Outcome::View(Page::Actions(results(title, &collect, Position::default())))
}

fn results(title: &'static str, collect: &Collect, position: Position) -> ActionList {
    let collect = collect.clone();
    ActionList {
        title: title.into(),
        initial_query: position.query.clone(),
        source: Some({
            let position = RefCell::new(position);
            source(move |host, request| entries(host, title, &collect, &position, &request))
        }),
        ..Default::default()
    }
}

fn entries(
    host: &mut Host<'_>,
    title: &'static str,
    collect: &Collect,
    position: &RefCell<Position>,
    request: &Request,
) -> Response {
    let query = &request.query;
    let wanted = query.to_lowercase();
    let mut found = collect(host)?;
    found.retain(|entry| subsequence(&wanted, &entry.search.to_lowercase()));
    let len = found.len();
    let highlighted =
        selected(request).and_then(|id| found.iter().position(|entry| entry.choice.id == id));
    let window = position.borrow_mut().window(query, len, highlighted);
    let mut actions: Vec<_> = found
        .drain(window.clone())
        .map(|entry| entry.choice)
        .collect();
    actions.extend(page_turns(&window, len).map(|(id, label, start)| {
        let (collect, query) = (collect.clone(), query.clone());
        action(id, label, move |_, _| {
            let position = Position::at(&query, start);
            Ok(Outcome::View(Page::Actions(results(
                title, &collect, position,
            ))))
        })
    }));
    Ok(Outcome::Actions(actions))
}

fn selected(request: &Request) -> Option<&str> {
    request.context.viewport.as_ref()?.selected_id.as_deref()
}

fn entry(id: &str, label: &str, run: impl Fn(&mut Host<'_>) -> Response + 'static) -> Entry {
    Entry {
        search: label.into(),
        choice: action(id, label, move |host, _| run(host)),
    }
}

/// Names are compared as text, because a cleaned name can be blank or the same as another one.
fn session_entry(
    name: &SessionName,
    run: impl Fn(&mut Host<'_>, &SessionName) -> Response + 'static,
) -> Entry {
    let label = single_line(name.as_str());
    let label = if label.trim().is_empty() {
        "Unnamed session"
    } else {
        &label
    };
    let target = name.clone();
    entry(&name_id(name), label, move |host| run(host, &target))
}

/// The host rejects IDs with controls, and JSON leaves DEL and C1 controls raw.
fn name_id(name: &SessionName) -> String {
    let mut id = String::new();
    for c in serde_json::json!([name.as_str()]).to_string().chars() {
        if c.is_control() {
            id.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            id.push(c);
        }
    }
    id
}

fn bookmarks(host: &mut Host<'_>) -> Result<Vec<Entry>, Error> {
    let ClientReply::Inventory(mut inventory) = switch::send(host, SwitchRequest::ListBookmarks)?
    else {
        return Err(message("Unexpected bookmark list result"));
    };
    inventory.bookmarks.sort_by_key(|bookmark| bookmark.slot);
    let hosts = super::excerpt::excerpts(
        inventory
            .bookmarks
            .iter()
            .filter_map(|bookmark| {
                let Destination::Remote(alias) = &bookmark.destination else {
                    return None;
                };
                let host = super::ssh_display_alias(alias);
                (super::excerpt::cost(host) > super::HOST_COST).then(|| host.to_owned())
            })
            .collect(),
        super::HOST_COST,
    );
    Ok(inventory
        .bookmarks
        .into_iter()
        .map(|bookmark| {
            let machine = match &bookmark.destination {
                Destination::Remote(alias) => super::ssh_display_alias(alias),
                other => other.label(),
            };
            let slot = bookmark.slot;
            let full = format!("{slot} · {machine} / {}", bookmark.name);
            let title = format!("Remove bookmark {}?", escape_literal(&single_line(&full)));
            let host = hosts.get(machine).map_or(machine, String::as_str);
            let label = format!("{slot} · {host} / {}", bookmark.name);
            let mut row = entry(&slot.to_string(), &label, move |_| {
                let expected = bookmark.clone();
                let mut form = form(&title, vec![], "Remove bookmark", move |host, _| {
                    let request = SwitchRequest::RemoveBookmark(expected.clone());
                    match switch::send(host, request)? {
                        ClientReply::Complete => complete("Bookmark removed"),
                        _ => Err(message("Unexpected bookmark removal result")),
                    }
                });
                form.confirmation = true;
                Ok(Outcome::View(Page::Form(form)))
            });
            row.search = full;
            row
        })
        .collect())
}

fn killable(host: &mut Host<'_>) -> Result<Vec<Entry>, Error> {
    let entries = live_names(&sessions(host)?, |_| true)
        .iter()
        .map(|name| session_entry(name, |host, name| kill(host, Some(name.clone()))))
        .collect();
    Ok(entries)
}

fn deletable(host: &mut Host<'_>) -> Result<Vec<Entry>, Error> {
    let entries = saved_names(&sessions(host)?)
        .iter()
        .map(|name| session_entry(name, |host, name| delete(host, Some(name.clone()))))
        .collect();
    Ok(entries)
}

fn detailed(host: &mut Host<'_>) -> Result<Vec<Entry>, Error> {
    let entries = live_names(&sessions(host)?, |_| true)
        .iter()
        .map(|name| {
            session_entry(name, |host, name| {
                let sessions = sessions(host)?;
                let session = live(&sessions, name.as_str())
                    .ok_or_else(|| message("Session no longer exists"))?;
                details(host, session)
            })
        })
        .collect();
    Ok(entries)
}

fn details(host: &mut Host<'_>, session: &SessionInfo) -> Response {
    let mut lines = vec![
        format!("Age: {}s", session.creation_time.as_secs()),
        format!("Connected clients: {}", session.connected_clients),
    ];
    if session.is_current_session {
        let command = PluginCommand::CurrentSessionLastSavedTime;
        let saved = host.call(command, |reply| match reply {
            TypedReply::NullableUnsigned(saved) => Some(saved),
            _ => None,
        })?;
        lines.push(saved.map_or_else(
            || "Last save: Never".into(),
            |ms| format!("Last save: {}s ago", ms / 1000),
        ));
    }
    let mut tabs: Vec<_> = session.tabs.iter().collect();
    tabs.sort_by_key(|tab| tab.position);
    for tab in tabs {
        let number = tab.position.get().saturating_add(1);
        lines.push(format!("\nTab {number}: {}", tab.name));
        let panes = session.panes.panes.get(&tab.position);
        lines.extend(panes.into_iter().flatten().map(|pane| {
            let (id, plugin) = pane.id.legacy_parts();
            let kind = if plugin { "Plugin" } else { "Terminal" };
            format!("  {kind} {id}: {} — {}", pane.title, pane_status(pane))
        }));
    }
    let name = single_line(session.name.as_str());
    text_page(
        format!("Session details: {}", escape_literal(&name)),
        &lines.join("  \n"),
    )
}

pub(super) fn pane_status(pane: &PaneInfo) -> String {
    match (pane.process.exited, pane.process.exit_status) {
        (true, Some(code)) => format!("Exited ({code})"),
        (true, None) => "Exited (unknown status)".into(),
        (false, _) => "Running".into(),
    }
}

/// Newest first.
fn notifications(host: &mut Host<'_>) -> Result<Vec<Entry>, Error> {
    let mut notifications = host.call(PluginCommand::ListNotifications, |reply| match reply {
        TypedReply::Notifications(notifications) => Some(notifications),
        _ => None,
    })?;
    notifications.sort_by_key(|shown| std::cmp::Reverse((shown.received_at_unix_ms, shown.id)));
    Ok(notifications.into_iter().map(notification).collect())
}

fn notification(shown: NotificationInfo) -> Entry {
    let label = single_line(&shown.message);
    let label = match clip(&label, NOTIFICATION_CHARS) {
        label if label.trim().is_empty() => "Notification",
        label => label,
    };
    let message = shown.browser_message();
    let received = shown.received_at_unix_ms.get();
    let description = format!("Received {} · {}", age(received), single_line(&message));
    let mut entry = entry(&shown.id.to_string(), label, move |_| {
        let title = format!("Notification · received {}", age(received));
        text_page(title, &message)
    });
    entry.search = format!("{label} {description}");
    entry.choice.description = display(&description, DESCRIPTION_CHARS);
    entry
}

fn age(received_ms: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| u64::try_from(now.as_millis()).ok())
        .unwrap_or_default();
    match now.saturating_sub(received_ms) / 1000 {
        ..60 => "just now".into(),
        seconds @ ..3_600 => format!("{}m ago", seconds / 60),
        seconds @ ..86_400 => format!("{}h ago", seconds / 3_600),
        seconds => format!("{}d ago", seconds / 86_400),
    }
}

// New and renamed sessions.

fn new_remote_session(alias: String, pickers: Model, selection: Selection) -> Response {
    let title = format!(
        "New session on {}",
        display(super::ssh_display_alias(&alias), LABEL_CHARS)
    );
    let mut form = form(
        &title,
        vec![name_field("Name (optional)", "")?],
        "Create and switch",
        move |host, request| {
            let name = value(&request, "name");
            if !name.is_empty() {
                validate_name_syntax(name)?;
            }
            switch::start(host, &request, &pickers, &selection, |id| {
                SwitchRequest::NewRemote {
                    id,
                    host: alias.clone(),
                    name: (!name.is_empty()).then(|| name.into()),
                }
            })
        },
    );
    form.description =
        "If you cancel, the session may already be running. Check Switch session before retrying."
            .into();
    Ok(Outcome::View(Page::Form(form)))
}

fn new_session() -> Response {
    let mut form = form(
        "New session",
        vec![name_field("Name (optional)", "")?],
        "Create and switch",
        create,
    );
    form.actions = vec![action("configure", "Configure…", configure)];
    Ok(Outcome::View(Page::Form(form)))
}

fn configure(host: &mut Host<'_>, request: Request) -> Response {
    let sessions = sessions(host)?;
    let mut layouts: Vec<_> = current(&sessions)?
        .available_layouts
        .iter()
        .map(layout_label)
        .collect();
    layouts.sort();
    layouts.insert(0, DEFAULT_LAYOUT.into());
    let initial_directory = Input {
        initial_value: value(&request, "directory").into(),
        ..Default::default()
    };
    let fields = vec![
        name_field("Name (optional)", value(&request, "name"))?,
        field(choice(
            "layout",
            "Layout (type to search)",
            layouts,
            Some(DEFAULT_LAYOUT.into()),
        ))?,
        field(directory("directory", "Directory", initial_directory))?,
    ];
    Ok(Outcome::View(Page::Form(form(
        "Configure new session",
        fields,
        "Create and switch",
        create,
    ))))
}

fn create(host: &mut Host<'_>, request: Request) -> Response {
    let name = value(&request, "name");
    if !name.is_empty() {
        validate_name(host, name)?;
    }
    let sessions = sessions(host)?;
    if let Some(page) = collision(&sessions, name) {
        return Ok(page);
    }
    let layout = match value(&request, "layout") {
        "" | DEFAULT_LAYOUT => None,
        selected => Some(
            current(&sessions)?
                .available_layouts
                .iter()
                .find(|layout| layout_label(layout) == selected)
                .cloned()
                .ok_or_else(|| message("Layout no longer exists"))?,
        ),
    };
    let directory = value(&request, "directory");
    let command = PluginCommand::SwitchSession(ConnectToSession {
        name: (!name.is_empty()).then(|| SessionName::new(name)),
        layout,
        cwd: (!directory.is_empty()).then(|| directory.into()),
        ..Default::default()
    });
    acknowledge(host, command)?;
    complete("Session creation requested")
}

fn rename_form(host: &mut Host<'_>) -> Response {
    let sessions = sessions(host)?;
    let name = current(&sessions)?.name.as_str();
    let form = form(
        "Rename current session",
        vec![name_field("Name", name)?],
        "Rename",
        |host, request| {
            let name = value(&request, "name");
            validate_name(host, name)?;
            let sessions = self::sessions(host)?;
            if current(&sessions)?.name.as_str() == name {
                return Ok(Outcome::Close);
            }
            if let Some(page) = collision(&sessions, name) {
                return Ok(page);
            }
            acknowledge(host, PluginCommand::RenameSession(SessionName::new(name)))?;
            complete("Session rename requested")
        },
    );
    Ok(Outcome::View(Page::Form(form)))
}

fn validate_name_syntax(name: &str) -> Result<(), Error> {
    if name.trim().is_empty()
        || matches!(
            name,
            "." | ".." | ".session-locks" | ".session-creation-locks"
        )
        || name.contains('/')
        || single_line(name) != name
        || (name.starts_with("pty-broker-v") && name.ends_with(".sock"))
    {
        return Err(message(
            "Enter a valid session name without slashes or controls",
        ));
    }
    Ok(())
}

fn validate_name(host: &mut Host<'_>, name: &str) -> Result<(), Error> {
    validate_name_syntax(name)?;
    match host.get_plugin_ids()?.max_session_name_bytes {
        Some(maximum) if name.len() > maximum => Err(Error::Message(format!(
            "Session name must be at most {maximum} bytes"
        ))),
        _ => Ok(()),
    }
}

/// Offer the session that already has this name.
fn collision(sessions: &SessionListSnapshot, name: &str) -> Option<Outcome> {
    let running = live(sessions, name).is_some();
    let label = if running {
        "Switch to this session"
    } else if is_saved(sessions, name) {
        "Resurrect this session"
    } else {
        return None;
    };
    let target = SessionName::new(name);
    let existing = action("existing", label, move |host, _| {
        switch_by_name(host, &target, running)
    });
    Some(Outcome::View(Page::Actions(ActionList {
        title: format!(
            "Session {} already exists",
            escape_literal(&single_line(name))
        ),
        actions: vec![existing],
        ..Default::default()
    })))
}

fn switch_by_name(host: &mut Host<'_>, name: &SessionName, running: bool) -> Response {
    let sessions = sessions(host)?;
    let session = live(&sessions, name.as_str());
    if session.is_some() != running {
        return collision(&sessions, name.as_str())
            .ok_or_else(|| message("Session no longer exists"));
    }
    match session {
        Some(session) if session.is_current_session => complete("Focus requested"),
        None if !is_saved(&sessions, name.as_str()) => Err(message("Session no longer exists")),
        _ => server_switch(
            host,
            ConnectToSession {
                name: Some(name.clone()),
                ..Default::default()
            },
        ),
    }
}

fn layout_label(layout: &LayoutInfo) -> String {
    match layout {
        LayoutInfo::BuiltIn(name) => format!("{name} (built-in)"),
        LayoutInfo::File(name, _) => format!("{name} (custom)"),
        LayoutInfo::Stringified(_) => "Inline layout".into(),
    }
}

// Confirmations. Each reads its targets again and asks again if they changed.

struct Confirmation {
    consequences: &'static str,
    read: ReadTargets,
    mutate: fn(&mut Host<'_>, Targets) -> Result<(), Error>,
}

/// Kill the named session, or every session but this one.
fn kill(host: &mut Host<'_>, name: Option<SessionName>) -> Response {
    let confirmation = Confirmation {
        consequences: "Stops their processes and disconnects their clients",
        read: Rc::new(move |host| {
            let sessions = sessions(host)?;
            let included = sessions
                .live_sessions
                .into_iter()
                .filter(|session| match &name {
                    Some(name) => session.name == *name,
                    None => !session.is_current_session,
                });
            identify(
                host,
                included.map(|session| session.name),
                PluginCommand::GetSessionRun,
            )
        }),
        mutate: |host, targets| {
            succeed(
                host,
                PluginCommand::KillConfirmedSessions(targets.into_iter().collect()),
            )
        },
    };
    let targets = (confirmation.read)(host)?;
    confirm("Kill sessions", targets, Rc::new(confirmation))
}

/// Delete the named saved session, or every one.
fn delete(host: &mut Host<'_>, name: Option<SessionName>) -> Response {
    let confirmation = Confirmation {
        consequences: "Permanently removes saved state; these sessions cannot be resurrected",
        read: Rc::new(move |host| {
            let mut names = saved_names(&sessions(host)?);
            names.retain(|saved| name.as_ref().is_none_or(|name| saved == name));
            identify(host, names, PluginCommand::GetSavedGeneration)
        }),
        mutate: |host, targets| {
            targets.into_iter().try_for_each(|(name, generation)| {
                succeed(
                    host,
                    PluginCommand::DeleteConfirmedSession(name, generation),
                )
            })
        },
    };
    let targets = (confirmation.read)(host)?;
    confirm("Delete saved sessions", targets, Rc::new(confirmation))
}

fn identify(
    host: &mut Host<'_>,
    names: impl IntoIterator<Item = SessionName>,
    query: fn(SessionName) -> PluginCommand,
) -> Result<Targets, Error> {
    names
        .into_iter()
        .map(|name| {
            let identity = host.call(query(name.clone()), |reply| match reply {
                TypedReply::String(id) if !id.is_empty() => Some(id),
                _ => None,
            })?;
            Ok((name, identity))
        })
        .collect()
}

fn confirm(title: &str, targets: Targets, confirmation: Rc<Confirmation>) -> Response {
    if targets.is_empty() {
        return Err(message("No matching targets remain"));
    }
    let names: Vec<_> = targets
        .keys()
        .map(|name| escape_literal(&single_line(name.as_str())))
        .collect();
    let heading = format!(
        "{title}: {} — {}",
        names.join(", "),
        confirmation.consequences
    );
    let mut form = form(&heading, vec![], title, move |host, _| {
        let now = (confirmation.read)(host)?;
        if now != targets {
            let title = "Targets changed — confirm again";
            return confirm(title, now, confirmation.clone());
        }
        (confirmation.mutate)(host, now)?;
        Ok(Outcome::Close)
    });
    form.confirmation = true;
    Ok(Outcome::View(Page::Form(form)))
}

fn disconnect_targets(host: &mut Host<'_>, command: PluginCommand) -> Result<Vec<ClientId>, Error> {
    let mut clients = host.call(command, |reply| match reply {
        TypedReply::Clients(clients) => Some(clients),
        _ => None,
    })?;
    clients.sort();
    Ok(clients)
}

fn disconnect(targets: Vec<ClientId>, changed: bool) -> Response {
    if targets.is_empty() {
        return Err(message("No other clients are connected"));
    }
    let title = format!(
        "{}Disconnect clients {}? Their sessions and processes keep running.",
        if changed {
            "Clients changed — confirm again. "
        } else {
            ""
        },
        targets
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut form = form(
        &title,
        vec![],
        "Disconnect other clients",
        move |host, _| {
            let now = disconnect_targets(
                host,
                PluginCommand::DisconnectConfirmedClients(targets.clone()),
            )?;
            if now != targets {
                return disconnect(now, true);
            }
            complete("Client disconnection requested")
        },
    );
    form.confirmation = true;
    Ok(Outcome::View(Page::Form(form)))
}

// Host state.

fn sessions(host: &mut Host<'_>) -> Result<SessionListSnapshot, Error> {
    host.call(PluginCommand::GetSessionList, |reply| match reply {
        TypedReply::SessionList(sessions) => Some(sessions),
        _ => None,
    })
}

fn current(sessions: &SessionListSnapshot) -> Result<&SessionInfo, Error> {
    sessions
        .live_sessions
        .iter()
        .find(|session| session.is_current_session)
        .ok_or_else(|| message("Current session is no longer available"))
}

fn live<'a>(sessions: &'a SessionListSnapshot, name: &str) -> Option<&'a SessionInfo> {
    super::live_session(sessions, name)
}

fn is_saved(sessions: &SessionListSnapshot, name: &str) -> bool {
    super::saved_age(sessions, name).is_some()
}

fn live_names(
    sessions: &SessionListSnapshot,
    include: impl Fn(&SessionInfo) -> bool,
) -> Vec<SessionName> {
    let included = sessions.live_sessions.iter().filter(|s| include(s));
    let mut names: Vec<_> = included.map(|session| session.name.clone()).collect();
    names.sort();
    names
}

fn saved_names(sessions: &SessionListSnapshot) -> Vec<SessionName> {
    let saved = sessions.resurrectable_sessions.iter().map(|(name, _)| name);
    let mut names: Vec<_> = saved
        .filter(|name| live(sessions, name.as_str()).is_none())
        .cloned()
        .collect();
    names.sort();
    names
}

// SDK wrappers.

/// Every callback goes through here, [source] or [form], so users see the host's own words.
fn action(
    id: &str,
    label: &str,
    run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
) -> Choice {
    Choice::new(id, &display(label, LABEL_CHARS), move |host, request| {
        run(host, request).map_err(Error::into_user)
    })
}

fn source(run: impl Fn(&mut Host<'_>, Request) -> Response + 'static) -> Source {
    Source::new(move |host, request| run(host, request).map_err(Error::into_user))
}

fn form(
    title: &str,
    fields: Vec<palette::Field>,
    submit_label: &str,
    submit: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
) -> Form {
    let mut form = Form::new(title, fields, move |host, request| {
        submit(host, request).map_err(Error::into_user)
    });
    form.submit_label = submit_label.into();
    form
}

fn name_field(label: &str, name: &str) -> Result<palette::Field, Error> {
    let settings = Input {
        initial_value: name.into(),
        ..Default::default()
    };
    field(text("name", label, settings))
}

fn field(field: Result<palette::Field, String>) -> Result<palette::Field, Error> {
    field.map_err(Error::Message)
}

/// A submitted value, or nothing if the form has no such field.
fn value<'a>(request: &'a Request, id: &str) -> &'a str {
    let values = request.values.as_ref();
    values
        .and_then(|values| values.get(id))
        .map_or("", String::as_str)
}

fn text_page(title: String, text: &str) -> Response {
    let text = sanitize(text);
    let shown = clip(&text, DETAIL_CHARS);
    let text = if shown.len() == text.len() {
        escape_literal(shown)
    } else {
        escape_literal(&format!("{shown}\n\n[Text truncated]"))
    };
    Ok(Outcome::View(Page::Text { title, text }))
}

fn clip(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

fn display(text: &str, chars: usize) -> String {
    escape_literal(clip(&single_line(text), chars))
}

pub(super) fn message(text: &str) -> Error {
    Error::Message(text.into())
}

fn acknowledge(host: &mut Host<'_>, command: PluginCommand) -> Result<(), Error> {
    host.call(command, |reply| match reply {
        TypedReply::Unit(()) => Some(()),
        _ => None,
    })
}

fn succeed(host: &mut Host<'_>, command: PluginCommand) -> Result<(), Error> {
    let done = host.call(command, |reply| match reply {
        TypedReply::Boolean(done) => Some(done),
        _ => None,
    })?;
    if done {
        Ok(())
    } else {
        Err(message("Host did not complete the operation"))
    }
}

/// Most of these commands only acknowledge dispatch, so notifications say `requested`.
fn complete(notification: &str) -> Response {
    Ok(Outcome::Complete {
        notification: notification.into(),
        view: None,
    })
}

#[cfg(test)]
#[path = "../unit/session_palette_actions.rs"]
mod tests;
