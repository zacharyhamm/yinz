use super::*;
use std::time::Duration;
use yinz_plugin_sdk::{
    palette::{Action as Row, Command, Context, Field, Message, Reply, ResolvedError, Scope, View},
    testing::{parent, Harness},
    types::{
        command_palette::ActionViewport,
        data::{
            ClientId, DataRows, DataValue, EventType, LayoutMetadata, NotificationResolution,
            PaneManifest, TabInfo,
        },
        internal_ids::{DataRowId, NotificationId, PluginId, TabId, TabPosition, TerminalId},
        pick::{PickCommand, PickKind, PickOptions, PickResult},
        session_destination::{
            ClientReply, Destination, Entry as Place, Inventory, SwitchRequest, SwitchTarget,
            UNSUPPORTED_CLIENT,
        },
        units::{FractionalSeconds, UnixMillis},
    },
    Actor, Event, PluginCommand as C, PluginIds, TypedReply as T,
};

const UNAVAILABLE: &str = "Palette callback is no longer available";
const SHELL: PaneId = PaneId::Terminal(TerminalId::new(4));
const PLUGIN: PaneId = PaneId::Plugin(PluginId::new(4));
const ROOTS: [(&str, &str); 20] = [
    ("switch-session", "Switch session…"),
    ("find-tab", "Find tab…"),
    ("find-pane", "Find pane…"),
    ("new-session", "New session…"),
    ("new-remote-session", "New remote session…"),
    ("manage-bookmarks", "Manage session bookmarks…"),
    ("remove-bookmark", "Remove bookmark…"),
    ("resurrect", "Resurrect session…"),
    ("rename", "Rename current session…"),
    ("save", "Save current session"),
    ("kill", "Kill session…"),
    ("kill-others", "Kill all other sessions…"),
    ("delete", "Delete saved session…"),
    ("delete-all", "Delete all saved sessions…"),
    ("disconnect", "Disconnect other clients"),
    ("details", "Session details…"),
    ("notifications", "Notifications…"),
    ("update-yinz", "Update Yinz…"),
    (
        "update-yinz-prerelease",
        "Update Yinz including prereleases…",
    ),
    ("update-status", "Yinz update status"),
];

fn actor(id: u32) -> Actor {
    Actor {
        id,
        generation: None,
    }
}

fn pane(id: PaneId, title: &str) -> PaneInfo {
    let mut pane = PaneInfo {
        id,
        title: title.into(),
        ..Default::default()
    };
    pane.focus.is_selectable = true;
    pane
}

/// A session with one tab, which holds a shell.
fn session(name: &str, current: bool) -> SessionInfo {
    SessionInfo {
        name: SessionName::new(name),
        is_current_session: current,
        connected_clients: 1,
        creation_time: Duration::from_secs(12),
        tabs: vec![TabInfo {
            tab_id: TabId::new(7),
            name: "shell".into(),
            incarnation: Some(format!("{name}-7")),
            ..Default::default()
        }],
        panes: PaneManifest {
            panes: [(TabPosition::default(), vec![pane(SHELL, "shell")])].into(),
        },
        available_layouts: vec![
            LayoutInfo::BuiltIn("default".into()),
            LayoutInfo::File("custom".into(), LayoutMetadata::default()),
        ],
        ..Default::default()
    }
}

fn snapshot(live: Vec<SessionInfo>, saved: &[&str]) -> SessionListSnapshot {
    SessionListSnapshot {
        live_sessions: live,
        resurrectable_sessions: saved
            .iter()
            .map(|name| (SessionName::new(*name), Duration::from_secs(20)))
            .collect(),
    }
}

fn stocked() -> SessionListSnapshot {
    snapshot(
        vec![session("current", true), session("other", false)],
        &["saved"],
    )
}

fn many() -> SessionListSnapshot {
    let live = (0..205).map(|n| session(&format!("session-{n:03}"), n == 0));
    snapshot(live.collect(), &[])
}

/// What the host merges for a local client: this server's sessions.
fn places(sessions: &SessionListSnapshot) -> Inventory {
    let live = sessions.live_sessions.iter().map(|session| Place {
        destination: Destination::CurrentServer,
        name: Some(session.name.as_str().into()),
        status: "Running".into(),
        current: session.is_current_session,
        saved: false,
    });
    let saved = sessions
        .resurrectable_sessions
        .iter()
        .map(|(name, _)| Place {
            destination: Destination::CurrentServer,
            name: Some(name.as_str().into()),
            status: "Saved".into(),
            current: false,
            saved: true,
        });
    Inventory {
        current_machine: Destination::Local,
        entries: live.chain(saved).collect(),
        bookmarks: Vec::new(),
        current_server_only: false,
        supports_remote_session_listing: false,
        supports_reserved_local_bookmark: false,
    }
}

/// An expected action. The text is literal here and escaped Markdown in the reply.
fn item(id: &str, label: &str, description: &str) -> Row {
    Row {
        id: id.into(),
        label: escape_literal(label),
        description: escape_literal(description),
        aliases: vec![],
        cells: None,
        status: false,
        resolves: None,
        handle: String::new(),
    }
}

fn named(name: &str) -> Row {
    item(&format!("[\"{name}\"]"), name, "")
}

fn next() -> Row {
    item("page:next", "More results…", "")
}

fn previous() -> Row {
    item("page:previous", "Previous results…", "")
}

fn running(id: usize, name: &str) -> Row {
    item(
        &format!("row:{id}"),
        &format!("Local / {name}"),
        "Running · Tabs: 1 · Panes: 1 · Clients: 1 · Created 12s ago",
    )
}

fn switchable() -> Vec<Row> {
    vec![
        item(
            "row:1",
            "Local / current",
            "Current session · Running · Tabs: 1 · Panes: 1 · Clients: 1 · Created 12s ago",
        ),
        running(2, "other"),
        item("row:3", "Local / saved", "Saved · Created 20s ago"),
    ]
}

fn roots(source_update: bool) -> Vec<Row> {
    let mut rows: Vec<_> = ROOTS
        .iter()
        .map(|(id, label)| Row {
            aliases: match *id {
                "find-tab" => vec!["switch tab".into()],
                "find-pane" => vec!["focus pane".into()],
                "new-remote-session" => vec!["create remote session".into()],
                "remove-bookmark" => vec!["drop bookmark".into()],
                _ => vec![],
            },
            ..item(id, label, "")
        })
        .collect();
    if source_update {
        rows.push(item(
            "update-yinz-source",
            "Update Yinz from local main…",
            "",
        ));
    }
    rows
}

fn view(view: View) -> Reply {
    Reply::View { view }
}

fn listing(title: &str, query: &str) -> Reply {
    view(View::Actions {
        title: title.into(),
        description: match title {
            "New remote session" => "Choose a remembered SSH host. To add one, connect with `yinz attach --remote HOST`.".into(),
            _ => String::new(),
        },
        actions: vec![],
        columns: vec![],
        source: Some(String::new()),
        initial_query: query.into(),
    })
}

fn collision_view(name: &str, label: &str) -> Reply {
    view(View::Actions {
        title: format!("Session {name} already exists"),
        description: String::new(),
        actions: vec![item("existing", label, "")],
        columns: vec![],
        source: None,
        initial_query: String::new(),
    })
}

fn form_view(title: &str, submit: &str, fields: Vec<Field>, actions: Vec<Row>) -> Reply {
    view(View::Form {
        title: title.into(),
        description: String::new(),
        fields,
        submit_label: submit.into(),
        handle: String::new(),
        actions,
        confirmation: false,
    })
}

fn confirmation(title: &str, submit: &str) -> Reply {
    view(View::Form {
        title: title.into(),
        description: String::new(),
        fields: vec![],
        submit_label: submit.into(),
        handle: String::new(),
        actions: vec![],
        confirmation: true,
    })
}

fn kill_form(title: &str, names: &str) -> Reply {
    confirmation(
        &format!("{title}: {names} — Stops their processes and disconnects their clients"),
        title,
    )
}

fn delete_form(title: &str, names: &str) -> Reply {
    let consequences = "Permanently removes saved state; these sessions cannot be resurrected";
    confirmation(&format!("{title}: {names} — {consequences}"), title)
}

fn name_input(label: &str, initial_value: &str) -> Field {
    Field::Text {
        id: "name".into(),
        label: label.into(),
        initial_value: initial_value.into(),
    }
}

fn new_form() -> Reply {
    form_view(
        "New session",
        "Create and switch",
        vec![name_input("Name (optional)", "")],
        vec![item("configure", "Configure…", "")],
    )
}

fn configured(name: &str) -> Reply {
    let options = ["Default", "custom (custom)", "default (built-in)"];
    form_view(
        "Configure new session",
        "Create and switch",
        vec![
            name_input("Name (optional)", name),
            Field::Choice {
                id: "layout".into(),
                label: "Layout (type to search)".into(),
                options: options.map(String::from).into(),
                initial_value: Some("Default".into()),
            },
            palette::directory("directory", "Directory", Input::default()).unwrap(),
        ],
        vec![Row {
            label: "Browse… (Directory)".into(),
            ..item("browse:directory", "", "")
        }],
    )
}

fn rename_view() -> Reply {
    form_view(
        "Rename current session",
        "Rename",
        vec![name_input("Name", "current")],
        vec![],
    )
}

fn page(title: &str, text: &str) -> Reply {
    view(View::Text {
        title: title.into(),
        text: escape_literal(text),
    })
}

fn done(notification: &str) -> Reply {
    Reply::Complete {
        notification: notification.into(),
        view: None,
    }
}

fn target(name: &str, saved: bool) -> SwitchTarget {
    SwitchTarget {
        destination: Destination::CurrentServer,
        name: name.into(),
        saved,
    }
}

fn change(request: SwitchRequest) -> C {
    C::SwitchSessionDestination(request)
}

fn inventory_id(serial: u32) -> String {
    format!("session-picker:{serial}")
}

fn connect(name: &str) -> ConnectToSession {
    ConnectToSession {
        name: Some(SessionName::new(name)),
        ..Default::default()
    }
}

/// The handle of a named action, of the nested source, or of the form's submission.
fn handle(reply: &Reply, id: &str) -> String {
    let (actions, other) = match reply {
        Reply::Actions { actions } => (actions, None),
        Reply::View {
            view: View::Actions {
                actions, source, ..
            },
        } => (actions, source.clone()),
        Reply::View {
            view: View::Form {
                actions, handle, ..
            },
        } => (actions, Some(handle.clone())),
        _ => panic!("no handles in {reply:?}"),
    };
    if id.is_empty() {
        return other.unwrap();
    }
    let found = actions.iter().find(|action| action.id == id);
    found
        .unwrap_or_else(|| panic!("no {id} in {reply:?}"))
        .handle
        .clone()
}

/// Scripts every host command and reply exactly, so a repeated or extra operation fails.
/// The SDK numbers handles in the order it stages them.
struct Test {
    harness: Harness<SessionPalette>,
    sessions: SessionListSnapshot,
    inventory: Option<Inventory>,
    projects: DataRows,
    tokens: usize,
    /// The requests that the plugin has numbered.
    requests: u32,
    actor: Actor,
    opening: u64,
    revision: u64,
    selected: Option<String>,
}

impl Test {
    fn start() -> Self {
        Self::with(stocked())
    }

    fn with(sessions: SessionListSnapshot) -> Self {
        let mut harness = Harness::start(SessionPalette::default(), parent()).unwrap();
        harness
            .expect(C::Subscribe([EventType::BeforeClose].into()), T::Unit(()))
            .unwrap();
        let register = Command::Register {
            id: "sessions".into(),
            title: "Sessions".into(),
            registration: "palette:1".into(),
            static_actions: false,
        };
        harness
            .expect(C::CommandPalette(register), T::Unit(()))
            .unwrap();
        let registration = harness.register_provider(actor(1), "sessions").unwrap();
        assert_eq!(registration, "palette:1");
        Self {
            harness,
            sessions,
            inventory: None,
            projects: project("", ""),
            tokens: 1,
            requests: 0,
            actor: actor(1),
            opening: 1,
            revision: 0,
            selected: None,
        }
    }

    fn scope(&self) -> Scope {
        Scope {
            registration: "palette:1".into(),
            opening: self.opening,
            view: 1,
            revision: self.revision,
        }
    }

    fn context(&self) -> Context {
        Context {
            client_id: self.actor.id,
            pane_id: SHELL,
            tab_id: 7,
            current_project: None,
            timezone: None,
            viewport: self.selected.as_ref().map(|id| ActionViewport {
                visible_ids: vec![id.clone()],
                selected_id: Some(id.clone()),
            }),
        }
    }

    fn host(&mut self, command: C, reply: T) {
        self.harness.expect(command, reply).unwrap();
    }

    fn unit(&mut self, command: C) {
        self.host(command, T::Unit(()));
    }

    fn refuse(&mut self, command: C, reason: &str) {
        let command = yinz_plugin_sdk::protocol::encode_command(command).unwrap();
        self.harness.expect_raw(command, Err(reason.into()));
    }

    fn change(&mut self, request: SwitchRequest, reply: ClientReply) {
        self.host(change(request), T::SessionSwitch(reply));
    }

    fn cancels(&mut self, serial: u32) {
        let request = SwitchRequest::Cancel(inventory_id(serial));
        self.change(request, ClientReply::Complete);
    }

    /// The next callback reads the session list once.
    fn lookup(&mut self) {
        let sessions = self.sessions.clone();
        self.host(C::GetSessionList, T::SessionList(sessions));
    }

    /// The next callback asks every machine for its sessions, and then reads the session list.
    fn poll(&mut self, serial: u32) {
        let inventory = self
            .inventory
            .clone()
            .unwrap_or_else(|| places(&self.sessions));
        let command = C::GetSessionInventory(inventory_id(serial));
        self.host(command, T::Inventory(inventory));
        self.lookup();
    }

    fn check_project(&mut self) {
        let request = FetchRequest::entity("project")
            .filter(Pred::eq("name", "yinz"))
            .limit(2)
            .in_namespace("shared:yinz");
        let rows = self.projects.clone();
        self.host(C::DataFetch { request }, T::DataFetch(rows));
    }

    fn limit(&mut self, bytes: usize) {
        let ids: PluginIds = serde_json::from_value(serde_json::json!({
            "plugin_id": 1, "yinz_pid": 1, "initial_cwd": "/", "client_id": self.actor.id,
            "hostname": "", "host_id": "", "max_session_name_bytes": bytes,
        }))
        .unwrap();
        self.host(C::GetPluginIds, T::PluginIds(ids));
    }

    fn identities(&mut self, query: fn(SessionName) -> C, names: &[&str], id: &str) {
        self.lookup();
        for name in names {
            self.host(query(SessionName::new(*name)), T::String(id.into()));
        }
    }

    fn targets(&mut self, clients: &[u32]) {
        let clients = clients.iter().copied().map(ClientId::new).collect();
        self.host(C::GetDisconnectTargets, T::Clients(clients));
    }

    fn token(&mut self) -> String {
        self.tokens += 1;
        format!("palette:{}", self.tokens)
    }

    fn expect_reply(&mut self, mut reply: Reply) -> Reply {
        let (actions, last) = match &mut reply {
            Reply::Actions { actions } => (Some(actions), None),
            Reply::View {
                view: View::Actions {
                    actions, source, ..
                },
            } => (Some(actions), source.as_mut()),
            Reply::View {
                view: View::Form {
                    actions, handle, ..
                },
            } => (Some(actions), Some(handle)),
            _ => (None, None),
        };
        for action in actions.into_iter().flatten() {
            action.handle = self.token();
        }
        if let Some(last) = last {
            *last = self.token();
        }
        self.expect_result(Ok(reply.clone()));
        reply
    }

    fn expect_result(&mut self, result: Result<Reply, String>) {
        let scope = self.scope();
        self.unit(C::CommandPalette(Command::Reply { scope, result }));
    }

    /// Every command since `start` ran as the acting client, and the script is exhausted.
    fn finish(&self, start: usize) {
        self.harness.verify().unwrap();
        for command in &self.harness.commands()[start..] {
            assert_eq!(command.call.actor, Some(Some(self.actor.clone())));
        }
    }

    fn message(&mut self, message: Message) {
        let start = self.harness.commands().len();
        self.harness.palette(self.actor.clone(), message).unwrap();
        self.finish(start);
    }

    fn send(&mut self, handle: String, values: &[(&str, &str)]) {
        let (scope, context) = (self.scope(), self.context());
        let values = values
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect();
        self.message(Message::Execute {
            scope,
            context,
            handle,
            values: Some(values),
        });
    }

    fn run(&mut self, from: &Reply, id: &str, with: &[(&str, &str)], expected: Reply) -> Reply {
        let reply = self.expect_reply(expected);
        self.send(handle(from, id), with);
        reply
    }

    fn fails(&mut self, from: &Reply, id: &str, with: &[(&str, &str)], reason: &str) {
        self.expect_result(Err(reason.into()));
        self.send(handle(from, id), with);
    }

    fn query(&mut self, source: Option<String>, query: &str) {
        let (scope, context) = (self.scope(), self.context());
        self.message(Message::Discover {
            scope,
            context,
            query: query.into(),
            source,
        });
    }

    fn find(&mut self, view: &Reply, query: &str, expected: Vec<Row>) -> Reply {
        let reply = self.expect_reply(Reply::Actions { actions: expected });
        self.query(Some(handle(view, "")), query);
        reply
    }

    fn roots(&mut self, source_update: bool) -> Reply {
        self.check_project();
        let reply = self.expect_reply(Reply::Actions {
            actions: roots(source_update),
        });
        self.query(None, "");
        reply
    }

    fn open(&mut self, root: &str, title: &str) -> Reply {
        let roots = self.roots(false);
        self.run(&roots, root, &[], listing(title, ""))
    }

    /// Open the sessions of every machine. Its discovery is the plugin's first request.
    fn switcher(&mut self) -> (Reply, Reply) {
        let view = self.open("switch-session", "Switch session");
        self.requests = 1;
        self.poll(1);
        let found = self.find(&view, "", switchable());
        (view, found)
    }

    /// Choose a row that the client prepares, and return the number of the switch.
    fn prepare(&mut self, target: SwitchTarget) -> u32 {
        self.poll(1);
        self.requests += 1;
        let id = inventory_id(self.requests);
        self.change(SwitchRequest::Prepare { id, target }, ClientReply::Pending);
        self.unit(C::Subscribe([EventType::Timer].into()));
        self.unit(C::SetTimeout(FractionalSeconds::new(0.1)));
        self.requests
    }

    fn wake(&mut self) {
        let start = self.harness.commands().len();
        self.harness.advance(Duration::from_millis(100)).unwrap();
        let event = Event::Timer(FractionalSeconds::new(0.1));
        self.harness.update(self.actor.clone(), event).unwrap();
        self.finish(start);
    }

    /// The client is still preparing the switch, so the plugin waits again.
    fn still_pending(&mut self, serial: u32) {
        let request = SwitchRequest::Status(inventory_id(serial));
        self.change(request, ClientReply::Pending);
        self.unit(C::SetTimeout(FractionalSeconds::new(0.1)));
        self.wake();
    }

    fn unsubscribe_timer(&mut self) {
        self.unit(C::Unsubscribe([EventType::Timer].into()));
    }
}

fn project(name: &str, remote: &str) -> DataRows {
    let row = [name, "/checkout", remote].map(|value| DataValue::Text(value.into()));
    DataRows {
        columns: ["name", "root", "remote"].map(String::from).into(),
        rows: if name.is_empty() {
            vec![]
        } else {
            vec![row.into()]
        },
        truncated: false,
        next_cursor: None,
    }
}

#[test]
fn every_root_action_is_listed_and_running_sessions_are_separate_from_saved_ones() {
    let mut t = Test::start();
    let (_, found) = t.switcher();
    t.poll(1);
    t.run(
        &found,
        "row:1",
        &[],
        done("Already attached to this session"),
    );
}

fn remote_form() -> Reply {
    view(View::Form {
        title: "New session on box".into(),
        description: "If you cancel, the session may already be running. Check Switch session before retrying.".into(),
        fields: vec![name_input("Name (optional)", "")],
        submit_label: "Create and switch".into(),
        handle: String::new(),
        actions: vec![],
        confirmation: false,
    })
}

#[test]
fn cancelling_remote_creation_refreshes_the_same_picker_before_retry() {
    let mut t = Test::start();
    let view = t.open("switch-session", "Switch session");
    let mut inventory = places(&SessionListSnapshot::default());
    inventory.entries.push(Place {
        destination: Destination::Remote("box".into()),
        name: None,
        saved: false,
        current: false,
        status: super::super::NO_SESSIONS.into(),
    });
    t.inventory = Some(inventory.clone());
    t.poll(1);
    let rows = t.find(
        &view,
        "box",
        vec![item(
            "row:1",
            "box",
            "no live sessions · Create a new session…",
        )],
    );
    t.poll(1);
    let form = t.run(&rows, "row:1", &[], remote_form());
    t.change(
        SwitchRequest::NewRemote {
            id: inventory_id(2),
            host: "box".into(),
            name: None,
        },
        ClientReply::Pending,
    );
    t.unit(C::Subscribe([EventType::Timer].into()));
    t.unit(C::SetTimeout(FractionalSeconds::new(0.1)));
    t.send(handle(&form, ""), &[("name", "")]);
    t.still_pending(2);
    let scope = t.scope();
    t.cancels(2);
    t.cancels(1);
    t.unsubscribe_timer();
    t.message(Message::Cancel { scope });
    t.wake();
    inventory.entries[0].name = Some("work".into());
    inventory.entries[0].status = "Running".into();
    t.inventory = Some(inventory);
    t.poll(3);
    t.find(&view, "box", vec![item("row:2", "box / work", "Running")]);
}

#[test]
fn both_remote_creation_paths_prepare_a_fresh_session_on_the_chosen_host() {
    for (action, title, name, description) in [
        (
            "new-remote-session",
            "New remote session",
            "current",
            "Create a new session…",
        ),
        (
            "switch-session",
            "Switch session",
            "",
            "no live sessions · Create a new session…",
        ),
    ] {
        let mut t = Test::start();
        let view = t.open(action, title);
        let mut inventory = places(&SessionListSnapshot::default());
        inventory.entries.push(Place {
            destination: Destination::Remote("box".into()),
            name: None,
            saved: false,
            current: false,
            status: super::super::NO_SESSIONS.into(),
        });
        t.inventory = Some(inventory);
        t.poll(1);
        let rows = t.find(&view, "box", vec![item("row:1", "box", description)]);
        t.poll(1);
        let form = t.run(&rows, "row:1", &[], remote_form());
        t.fails(
            &form,
            "",
            &[("name", "a/b")],
            "Enter a valid session name without slashes or controls",
        );
        t.change(
            SwitchRequest::NewRemote {
                id: inventory_id(2),
                host: "box".into(),
                name: (!name.is_empty()).then(|| name.into()),
            },
            ClientReply::Ready,
        );
        t.change(
            SwitchRequest::Commit(inventory_id(2)),
            ClientReply::Complete,
        );
        t.run(
            &form,
            "",
            &[("name", name)],
            done("Session switch requested"),
        );
    }
}

#[test]
fn bookmark_picker_refresh_clears_the_last_removed_bookmark() {
    let mut t = Test::start();
    let view = t.open("remove-bookmark", "Remove bookmark");
    let mut inventory = places(&SessionListSnapshot::default());
    inventory
        .bookmarks
        .push(yinz_plugin_sdk::types::session_destination::Bookmark {
            destination: Destination::Remote("box".into()),
            name: "old".into(),
            slot: 3,
        });
    t.change(
        SwitchRequest::ListBookmarks,
        ClientReply::Inventory(inventory),
    );
    t.find(&view, "", vec![item("3", "3 · box / old", "")]);
    t.change(
        SwitchRequest::ListBookmarks,
        ClientReply::Inventory(places(&SessionListSnapshot::default())),
    );
    t.find(&view, "", vec![]);
}

#[test]
fn long_bookmark_hosts_keep_the_session_visible_and_confirm_the_full_target() {
    let mut t = Test::start();
    let view = t.open("remove-bookmark", "Remove bookmark");
    let prefix = format!("{}.", "a".repeat(60)).repeat(3);
    let mut inventory = places(&SessionListSnapshot::default());
    for (slot, suffix, name) in [(3, "east", "ops"), (2, "west", "dev")] {
        inventory
            .bookmarks
            .push(yinz_plugin_sdk::types::session_destination::Bookmark {
                destination: Destination::Remote(format!("{prefix}{suffix}")),
                name: name.into(),
                slot,
            });
    }
    t.change(
        SwitchRequest::ListBookmarks,
        ClientReply::Inventory(inventory),
    );
    let rows = t.find(
        &view,
        &prefix,
        vec![
            item("2", "2 · …aaaaaaa.west / dev", ""),
            item("3", "3 · …aaaaaaa.east / ops", ""),
        ],
    );
    let target = escape_literal(&format!("2 · {prefix}west / dev"));
    t.run(
        &rows,
        "2",
        &[],
        confirmation(&format!("Remove bookmark {target}?"), "Remove bookmark"),
    );
}

#[test]
fn removing_an_offline_bookmark_confirms_its_slot_machine_and_name() {
    for reserved in [false, true] {
        check_offline_removal(reserved);
    }
}

fn check_offline_removal(reserved: bool) {
    let mut t = Test::start();
    let view = t.open("remove-bookmark", "Remove bookmark");
    let bookmark = yinz_plugin_sdk::types::session_destination::Bookmark {
        destination: Destination::Remote("box".into()),
        name: "old".into(),
        slot: 3,
    };
    let mut inventory = places(&SessionListSnapshot::default());
    inventory.supports_reserved_local_bookmark = reserved;
    inventory.bookmarks.push(bookmark.clone());
    inventory
        .bookmarks
        .push(yinz_plugin_sdk::types::session_destination::Bookmark {
            slot: 1,
            name: "home".into(),
            destination: Destination::Local,
        });
    t.change(
        SwitchRequest::ListBookmarks,
        ClientReply::Inventory(inventory),
    );
    let mut expected = vec![item("3", "3 · box / old", "")];
    if !reserved {
        expected.insert(0, item("1", "1 · Local / home", ""));
    }
    let rows = t.find(&view, "", expected);
    let confirm = t.run(
        &rows,
        "3",
        &[],
        confirmation(r"Remove bookmark 3 · box \/ old?", "Remove bookmark"),
    );
    t.change(
        SwitchRequest::RemoveBookmark(bookmark),
        ClientReply::Complete,
    );
    t.run(&confirm, "", &[], done("Bookmark removed"));
}

#[test]
fn a_source_update_is_offered_only_while_the_canonical_project_is_registered() {
    let mut t = Test::start();
    for remote in [
        "https://github.com/zacharyhamm/yinz",
        "git@github.com:zacharyhamm/yinz.git",
        "ssh://git@GITHUB.COM:22/zacharyhamm/yinz.git/",
    ] {
        t.projects = project("yinz", remote);
        let roots = t.roots(true);
        t.check_project();
        t.unit(C::UpdateYinzFromSource);
        let notification =
            "Source update requested. Compilation and progress will appear in this session.";
        t.run(&roots, "update-yinz-source", &[], done(notification));
    }
    let eligible = t.projects.clone();
    let offered = t.roots(true);
    let truncated = DataRows {
        truncated: true,
        next_cursor: Some(DataRowId::new(2)),
        ..eligible.clone()
    };
    for rows in [
        project("yinz", "https://github.com/someone/yinz"),
        project("renamed", "https://github.com/zacharyhamm/yinz"),
        project("yinz", "https://github.com:8443/zacharyhamm/yinz"),
        project("", ""),
        truncated,
    ] {
        t.projects = rows;
        t.roots(false);
        t.check_project();
        let reason = "The canonical yinz project is no longer registered";
        t.fails(&offered, "update-yinz-source", &[], reason);
    }
    t.projects = eligible;
    t.roots(true);

    // A failed lookup hides this action and no other.
    let request = FetchRequest::entity("project")
        .filter(Pred::eq("name", "yinz"))
        .limit(2)
        .in_namespace("shared:yinz");
    t.refuse(C::DataFetch { request }, "registry is unavailable");
    let actions = roots(false);
    t.expect_reply(Reply::Actions { actions });
    t.query(None, "");
}

#[test]
fn updates_report_the_request_or_the_hosts_refusal() {
    let mut t = Test::start();
    let roots = t.roots(false);
    for (id, command, notification) in [
        (
            "update-yinz",
            C::UpdateYinz,
            "Update requested. Progress will appear in session notifications.",
        ),
        (
            "update-yinz-prerelease",
            C::UpdateYinzPrerelease,
            "Update including prereleases requested. Progress will appear in session notifications.",
        ),
        (
            "update-status",
            C::YinzUpdateStatus,
            "Update status will appear in session notifications.",
        ),
    ] {
        t.unit(command.clone());
        t.run(&roots, id, &[], done(notification));
        t.refuse(command, "update dispatch failed");
        t.fails(&roots, id, &[], "update dispatch failed");
    }
}

#[test]
fn a_prepared_session_is_committed_when_the_client_is_ready() {
    let mut t = Test::start();
    let (view, found) = t.switcher();
    // The client is ready at once.
    t.poll(1);
    let (id, other) = (inventory_id(2), target("other", false));
    t.requests = 2;
    t.change(
        SwitchRequest::Prepare { id, target: other },
        ClientReply::Ready,
    );
    t.change(
        SwitchRequest::Commit(inventory_id(2)),
        ClientReply::Complete,
    );
    t.run(&found, "row:2", &[], done("Session switch requested"));

    // It has to connect first.
    let serial = t.prepare(target("saved", true));
    t.send(handle(&found, "row:3"), &[]);
    t.still_pending(serial);
    t.change(
        SwitchRequest::Status(inventory_id(serial)),
        ClientReply::Ready,
    );
    t.change(
        SwitchRequest::Commit(inventory_id(serial)),
        ClientReply::Complete,
    );
    t.expect_reply(done("Session switch requested"));
    t.unsubscribe_timer();
    t.wake();

    // Nothing is left to cancel but the discovery.
    t.cancels(1);
    let handles = vec![handle(&view, "")];
    t.message(Message::Release { handles });
}

#[test]
fn every_failed_switch_is_cancelled_and_starts_a_new_discovery() {
    let unexpected = "Unexpected session switch result";
    for stage in [
        "prepare",
        "status",
        "commit",
        "commit reply",
        "status reply",
        "timer",
    ] {
        let mut t = Test::start();
        let (view, found) = t.switcher();
        let reason = if stage.ends_with("reply") {
            unexpected
        } else {
            "SSH unavailable"
        };
        let finish = |t: &mut Test| {
            t.cancels(2);
            t.cancels(1);
            t.expect_result(Err(reason.into()));
        };
        let id = inventory_id(2);
        let prepare = SwitchRequest::Prepare {
            id: id.clone(),
            target: target("other", false),
        };
        match stage {
            "prepare" => {
                t.poll(1);
                t.refuse(change(prepare), reason);
                finish(&mut t);
                t.send(handle(&found, "row:2"), &[]);
            },
            "timer" => {
                t.poll(1);
                t.change(prepare, ClientReply::Pending);
                t.unit(C::Subscribe([EventType::Timer].into()));
                t.refuse(C::SetTimeout(FractionalSeconds::new(0.1)), reason);
                finish(&mut t);
                t.unsubscribe_timer();
                t.send(handle(&found, "row:2"), &[]);
            },
            _ => {
                assert_eq!(t.prepare(target("other", false)), 2);
                t.send(handle(&found, "row:2"), &[]);
                let status = SwitchRequest::Status(id.clone());
                match stage {
                    "status" => t.refuse(change(status), reason),
                    "status reply" => t.change(status, ClientReply::Complete),
                    _ => {
                        t.change(status, ClientReply::Ready);
                        let commit = SwitchRequest::Commit(id);
                        if stage == "commit" {
                            t.refuse(change(commit), reason);
                        } else {
                            t.change(commit, ClientReply::Pending);
                        }
                    },
                }
                finish(&mut t);
                t.unsubscribe_timer();
                t.wake();
            },
        }
        t.poll(3);
        t.find(&view, "", switchable());
    }
}

/// The highlighted session stays listed while its machine is asked again, so the palette keeps
/// the highlight and the reason, and the switch can be tried again.
#[test]
fn a_failed_switch_to_another_machine_can_be_tried_again() {
    let mut t = Test::start();
    let host = || Destination::Remote("box".into());
    let on_box = |name: Option<&str>, status: &str| Inventory {
        current_machine: Destination::Local,
        entries: vec![Place {
            destination: host(),
            name: name.map(str::to_owned),
            status: status.into(),
            current: false,
            saved: false,
        }],
        bookmarks: Vec::new(),
        current_server_only: false,
        supports_remote_session_listing: false,
        supports_reserved_local_bookmark: false,
    };
    let machine = |status: &str| Row {
        status: true,
        ..item("row:2", "box", status)
    };
    let work = |status: &str| item("row:1", "box / work", status);
    let target = || SwitchTarget {
        destination: host(),
        ..target("work", false)
    };
    let failure = "discovery failed; check SSH and Yinz versions";

    let view = t.open("switch-session", "Switch session");
    t.inventory = Some(on_box(Some("work"), "Running"));
    t.poll(1);
    let found = t.find(&view, "", vec![work("Running")]);
    t.poll(1);
    let prepare = SwitchRequest::Prepare {
        id: inventory_id(2),
        target: target(),
    };
    t.refuse(change(prepare), "SSH unavailable");
    t.cancels(2);
    t.cancels(1);
    t.fails(&found, "row:1", &[], "SSH unavailable");

    t.selected = Some("row:1".into());
    t.inventory = Some(on_box(None, "loading…"));
    t.poll(3);
    let kept = vec![machine("loading…"), work("Running · Not confirmed")];
    let found = t.find(&view, "", kept);
    t.poll(3);
    let reason = "Still checking this machine. Try again in a moment.";
    t.fails(&found, "row:1", &[], reason);

    t.inventory = Some(on_box(None, failure));
    t.poll(3);
    let failed = Row {
        resolves: Some(ResolvedError {
            error: reason.into(),
            replacement: Some(format!("Select again to retry: {failure}")),
        }),
        ..machine(failure)
    };
    let found = t.find(&view, "", vec![failed, work("Running · Not confirmed")]);
    t.poll(3);
    t.cancels(3);
    let reason = format!("Checking again: {failure}");
    t.fails(&found, "row:1", &[], &reason);

    t.inventory = Some(on_box(Some("work"), "Running"));
    t.poll(4);
    let back = Row {
        resolves: Some(ResolvedError {
            error: reason,
            replacement: None,
        }),
        ..work("Running")
    };
    let found = t.find(&view, "", vec![back]);
    t.poll(4);
    let prepare = SwitchRequest::Prepare {
        id: inventory_id(5),
        target: target(),
    };
    t.change(prepare, ClientReply::Ready);
    t.change(
        SwitchRequest::Commit(inventory_id(5)),
        ClientReply::Complete,
    );
    t.run(&found, "row:1", &[], done("Session switch requested"));
}

/// The palette removes or replaces the message that `resolves` repeats. The reason for a failed
/// switch stays.
#[test]
fn a_message_about_waiting_for_a_machine_ends_when_the_check_does() {
    let failure = "discovery failed; check SSH and Yinz versions";
    let on_box = |name: Option<&str>, status: &str| Inventory {
        current_machine: Destination::Local,
        entries: vec![Place {
            destination: Destination::Remote("box".into()),
            name: name.map(str::to_owned),
            status: status.into(),
            current: false,
            saved: false,
        }],
        bookmarks: Vec::new(),
        current_server_only: false,
        supports_remote_session_listing: false,
        supports_reserved_local_bookmark: false,
    };
    let machine = |status: &str| Row {
        status: true,
        ..item("row:2", "box", status)
    };
    let resolves = |error: &str, replacement: Option<&str>| {
        Some(ResolvedError {
            error: error.into(),
            replacement: replacement.map(str::to_owned),
        })
    };
    let work = |status: &str, resolves: Option<ResolvedError>| Row {
        resolves,
        ..item("row:1", "box / work", status)
    };
    let kept = || work("Running · Not confirmed", None);
    let retry = format!("Select again to retry: {failure}");
    let again = format!("Checking again: {failure}");
    for (status, message) in [
        (
            "loading…",
            "Still checking this machine. Try again in a moment.",
        ),
        (failure, again.as_str()),
    ] {
        let mut t = Test::start();
        let view = t.open("switch-session", "Switch session");
        t.selected = Some("row:1".into());
        t.inventory = Some(on_box(Some("work"), "Running"));
        t.poll(1);
        let found = t.find(&view, "", vec![work("Running", None)]);
        let prepare = |serial| {
            change(SwitchRequest::Prepare {
                id: inventory_id(serial),
                target: SwitchTarget {
                    destination: Destination::Remote("box".into()),
                    ..target("work", false)
                },
            })
        };
        t.poll(1);
        t.refuse(prepare(2), "SSH unavailable");
        t.cancels(2);
        t.cancels(1);
        t.fails(&found, "row:1", &[], "SSH unavailable");

        // The machine answers before anything else is chosen, so the reason stays.
        t.poll(3);
        t.find(&view, "", vec![work("Running", None)]);

        t.inventory = Some(on_box(None, status));
        t.poll(3);
        let found = t.find(&view, "", vec![machine(status), kept()]);
        t.poll(3);
        let mut discovery = 3;
        if status == failure {
            t.cancels(3);
            discovery = 4;
        }
        t.fails(&found, "row:1", &[], message);
        t.inventory = Some(on_box(None, "loading…"));
        t.poll(discovery);
        t.find(&view, "", vec![machine("loading…"), kept()]);

        // The palette can discard a reply, so each one repeats the message.
        t.inventory = Some(on_box(None, failure));
        for _ in 0..2 {
            t.poll(discovery);
            let failed = Row {
                resolves: resolves(message, Some(&retry)),
                ..machine(failure)
            };
            t.find(&view, "", vec![failed, kept()]);
        }

        t.inventory = Some(on_box(Some("work"), "Running"));
        let mut found = None;
        for _ in 0..2 {
            t.poll(discovery);
            let back = work("Running", resolves(message, None));
            found = Some(t.find(&view, "", vec![back]));
        }
        let switch = discovery + 1;
        t.poll(discovery);
        t.refuse(prepare(switch), "SSH unavailable");
        t.cancels(switch);
        t.cancels(discovery);
        t.fails(&found.unwrap(), "row:1", &[], "SSH unavailable");
        t.poll(switch + 1);
        t.find(&view, "", vec![work("Running", None)]);
    }
}

#[test]
fn leaving_the_palette_cancels_a_pending_switch_and_its_discovery() {
    for leave in [Message::Dismiss { opening: 1 }, Message::Disconnect] {
        let mut t = Test::start();
        let (_, found) = t.switcher();
        let serial = t.prepare(target("other", false));
        t.send(handle(&found, "row:2"), &[]);
        t.cancels(serial);
        t.cancels(1);
        t.unsubscribe_timer();
        t.message(leave);
        // A late wake has nothing to ask, commit or show.
        t.wake();
        t.fails(&found, "row:2", &[], UNAVAILABLE);
    }
}

#[test]
fn another_choice_cancels_only_the_pending_switch() {
    let mut t = Test::start();
    let (_, found) = t.switcher();
    let serial = t.prepare(target("other", false));
    t.send(handle(&found, "row:2"), &[]);
    let scope = t.scope();
    t.cancels(serial);
    t.unsubscribe_timer();
    t.message(Message::Cancel { scope });
    t.poll(1);
    t.run(
        &found,
        "row:1",
        &[],
        done("Already attached to this session"),
    );
}

#[test]
fn closing_the_plugin_cancels_its_discovery() {
    let mut t = Test::start();
    let (view, _) = t.switcher();
    t.cancels(1);
    t.unit(C::Unsubscribe([EventType::BeforeClose].into()));
    t.harness
        .update(t.actor.clone(), Event::BeforeClose)
        .unwrap();
    t.harness.verify().unwrap();
    t.expect_result(Err(UNAVAILABLE.into()));
    t.query(Some(handle(&view, "")), "");
}

#[test]
fn a_client_without_preparation_switches_through_the_server() {
    let mut t = Test::start();
    let mut inventory = places(&t.sessions);
    inventory.current_machine = Destination::CurrentServer;
    inventory.current_server_only = true;
    t.inventory = Some(inventory);
    let view = t.open("switch-session", "Switch session");
    t.poll(1);
    let rows = switchable().into_iter().map(|row| Row {
        label: row.label.replace("Local", "Current server"),
        ..row
    });
    let found = t.find(&view, "", rows.collect());
    for (id, name) in [("row:2", "other"), ("row:3", "saved")] {
        t.poll(1);
        t.unit(C::SwitchSession(connect(name)));
        t.run(&found, id, &[], done("Session switch requested"));
    }
}

#[test]
fn a_saved_session_is_resurrected_by_the_client_or_else_by_the_server() {
    let mut t = Test::start();
    let view = t.open("resurrect", "Resurrect session");
    t.requests = 1;
    t.lookup();
    let row = item("row:1", "saved", "Saved · Created 20s ago");
    let found = t.find(&view, "", vec![row]);
    let prepare = |serial| SwitchRequest::Prepare {
        id: inventory_id(serial),
        target: target("saved", true),
    };
    t.lookup();
    t.change(prepare(2), ClientReply::Ready);
    t.change(
        SwitchRequest::Commit(inventory_id(2)),
        ClientReply::Complete,
    );
    t.run(&found, "row:1", &[], done("Session switch requested"));

    t.lookup();
    t.refuse(change(prepare(3)), UNSUPPORTED_CLIENT);
    t.unit(C::SwitchSession(connect("saved")));
    t.run(&found, "row:1", &[], done("Session switch requested"));

    // Any other failure leaves the saved session alone.
    t.lookup();
    t.refuse(change(prepare(4)), "client did not answer session request");
    t.cancels(4);
    let reason = "client did not answer session request";
    t.fails(&found, "row:1", &[], reason);

    // It is running by now.
    t.sessions.live_sessions.push(session("saved", false));
    t.lookup();
    let reason = "Session is no longer available as shown. Refresh and select again.";
    t.fails(&found, "row:1", &[], reason);
}

/// A native window prepares running sessions and refuses saved ones with this reason.
#[test]
fn a_saved_session_in_the_switch_list_is_resurrected_by_the_server_if_the_client_refuses() {
    let mut t = Test::start();
    let (view, found) = t.switcher();
    let prepare = |serial, target| SwitchRequest::Prepare {
        id: inventory_id(serial),
        target,
    };
    t.poll(1);
    t.refuse(
        change(prepare(2, target("saved", true))),
        UNSUPPORTED_CLIENT,
    );
    t.unit(C::SwitchSession(connect("saved")));
    t.run(&found, "row:3", &[], done("Session switch requested"));

    // The server is not asked after any other failure, or for a running session.
    let failures = [
        (
            "row:3",
            target("saved", true),
            "client did not answer session request",
        ),
        ("row:2", target("other", false), UNSUPPORTED_CLIENT),
    ];
    let (mut discovery, mut serial, mut found) = (1, 3, found);
    for (row, target, reason) in failures {
        t.poll(discovery);
        t.refuse(change(prepare(serial, target)), reason);
        t.cancels(serial);
        t.cancels(discovery);
        t.fails(&found, row, &[], reason);
        // A new discovery starts, and the next switch comes after it.
        (discovery, serial) = (serial + 1, serial + 2);
        t.poll(discovery);
        found = t.find(&view, "", switchable());
    }
}

#[test]
fn discarded_refresh_keeps_the_restored_panes_callback_id() {
    let mut current = session("current", true);
    let mut plugin = pane(PLUGIN, "bar");
    current
        .panes
        .panes
        .values_mut()
        .next()
        .unwrap()
        .push(plugin.clone());
    let mut t = Test::with(snapshot(vec![current], &[]));
    let panes = t.open("find-pane", "Find pane");
    let description = "Tab 1 · Running · current · shell";
    let shell = item("row:1", "[terminal_4] shell", description);
    let rows = vec![shell.clone(), item("row:2", "[plugin_4] bar", description)];
    t.lookup();
    t.find(&panes, "", rows.clone());

    // The highlight moves to the plugin while the request for the shell is in flight.
    let shown = t.sessions.clone();
    t.selected = Some("row:1".into());
    plugin.focus.is_suppressed = true;
    t.sessions.live_sessions[0]
        .panes
        .panes
        .values_mut()
        .next()
        .unwrap()[1] = plugin;
    t.lookup();
    let discarded = t.find(&panes, "", vec![shell]);
    t.message(Message::Release {
        handles: vec![handle(&discarded, "row:1")],
    });

    t.selected = Some("row:2".into());
    t.sessions = shown;
    t.lookup();
    let retry = t.find(&panes, "", rows);
    t.lookup();
    t.unit(C::FocusPluginPane(PluginId::new(4), true, false));
    t.run(&retry, "row:2", &[], done("Focus requested"));
}

#[test]
fn tabs_and_panes_are_focused_here_and_confirmed_in_another_session() {
    let mut t = Test::start();
    let (live, plugin) = (&mut t.sessions.live_sessions, pane(PLUGIN, "bar"));
    for session in live.iter_mut() {
        let panes = session.panes.panes.values_mut();
        panes.for_each(|panes| panes.push(plugin.clone()));
    }
    live[1].panes.panes.values_mut().for_each(|panes| {
        panes[0].process.exited = true;
        panes[0].process.exit_status = Some(17);
    });
    let tabs = t.open("find-tab", "Find tab");
    t.lookup();
    let tab = |id: usize, name: &str| {
        let label = format!("{name} · shell (tab 1)");
        item(&format!("row:{id}"), &label, "Panes: 2")
    };
    let found = t.find(&tabs, "", vec![tab(1, "current"), tab(2, "other")]);
    t.lookup();
    t.unit(C::GoToTabWithId(TabId::new(7)));
    t.run(&found, "row:1", &[], done("Focus requested"));

    let other = |pane_id| {
        C::SwitchSession(ConnectToSession {
            tab_position: Some(TabPosition::default()),
            pane_id,
            tab_incarnation: Some("other-7".into()),
            ..connect("other")
        })
    };
    t.lookup();
    t.unit(other(None));
    t.run(&found, "row:2", &[], done("Session switch requested"));
    // The host's words stay in the open view.
    let reason = "Tab no longer exists in session other. Select again";
    t.lookup();
    t.refuse(other(None), reason);
    t.fails(&found, "row:2", &[], reason);

    let panes = t.open("find-pane", "Find pane");
    t.lookup();
    let pane = |id: usize, label: &str, description: &str| {
        item(
            &format!("row:{id}"),
            label,
            &format!("Tab 1 · {description} · shell"),
        )
    };
    let rows = vec![
        pane(1, "[terminal_4] shell", "Running · current"),
        pane(2, "[plugin_4] bar", "Running · current"),
        pane(3, "[terminal_4] shell", "Exited (17) · other"),
        pane(4, "[plugin_4] bar", "Running · other"),
    ];
    let exited = rows[2].clone();
    let listed = t.find(&panes, "", rows);
    for (id, command) in [
        (
            "row:1",
            C::FocusTerminalPane(TerminalId::new(4), true, false),
        ),
        ("row:2", C::FocusPluginPane(PluginId::new(4), true, false)),
    ] {
        t.lookup();
        t.unit(command);
        t.run(&listed, id, &[], done("Focus requested"));
    }
    t.lookup();
    t.unit(other(Some(PLUGIN)));
    t.run(&listed, "row:4", &[], done("Session switch requested"));
    t.lookup();
    t.find(&panes, "Exited (17)", vec![exited]);

    // The tab was replaced, and then its session ended.
    t.sessions.live_sessions[1].tabs[0].incarnation = Some("replacement".into());
    for id in ["row:3", "row:4"] {
        t.lookup();
        t.fails(&listed, id, &[], "Tab no longer exists");
    }
    t.sessions.live_sessions.pop();
    t.lookup();
    let reason = "Session is no longer available as shown. Refresh and select again.";
    t.fails(&listed, "row:4", &[], reason);
}

#[test]
fn destinations_search_every_page_and_keep_the_query() {
    let mut t = Test::with(many());
    let view = t.open("switch-session", "Switch session");
    let row = |n: usize| match n {
        0 => item(
            "row:1",
            "Local / session-000",
            "Current session · Running · Tabs: 1 · Panes: 1 · Clients: 1 · Created 12s ago",
        ),
        n => running(n + 1, &format!("session-{n:03}")),
    };
    t.poll(1);
    let rows = (0..98).map(row).chain([next()]);
    let found = t.find(&view, "LOCAL", rows.collect());
    let expected = listing("Switch session", "LOCAL");
    let second = t.run(&found, "page:next", &[], expected.clone());
    t.poll(1);
    let rows = (98..196).map(row).chain([previous(), next()]);
    let found = t.find(&second, "LOCAL", rows.collect());
    let third = t.run(&found, "page:next", &[], expected);
    t.poll(1);
    let rows = (196..205).map(row).chain([previous()]);
    t.find(&third, "LOCAL", rows.collect());
    // Clearing the query searches everything from the first page.
    t.poll(1);
    let rows = (0..98).map(row).chain([next()]);
    t.find(&third, "", rows.collect());
}

#[test]
fn new_sessions_take_a_name_or_open_the_one_that_has_it() {
    let mut t = Test::start();
    let roots = t.roots(false);
    let form = t.run(&roots, "new-session", &[], new_form());
    for (name, label) in [
        ("saved", "Resurrect this session"),
        ("other", "Switch to this session"),
    ] {
        t.limit(80);
        t.lookup();
        let found = t.run(&form, "", &[("name", name)], collision_view(name, label));
        t.lookup();
        t.unit(C::SwitchSession(connect(name)));
        t.run(&found, "existing", &[], done("Session switch requested"));
        // It was deleted or killed in the meantime.
        let before = std::mem::replace(
            &mut t.sessions,
            snapshot(vec![session("current", true)], &[]),
        );
        t.lookup();
        t.fails(&found, "existing", &[], "Session no longer exists");
        t.sessions = before;
    }
    t.limit(80);
    t.lookup();
    let label = "Switch to this session";
    let found = t.run(
        &form,
        "",
        &[("name", "current")],
        collision_view("current", label),
    );
    t.lookup();
    t.run(&found, "existing", &[], done("Focus requested"));

    let created = |name: Option<&str>| {
        C::SwitchSession(ConnectToSession {
            name: name.map(SessionName::new),
            ..Default::default()
        })
    };
    t.lookup();
    t.unit(created(None));
    t.run(
        &form,
        "",
        &[("name", "")],
        done("Session creation requested"),
    );
    t.limit(80);
    t.lookup();
    t.unit(created(Some("雪")));
    let values = [("name", "雪")];
    t.run(&form, "", &values, done("Session creation requested"));
}

#[test]
fn session_names_are_checked_before_anything_happens() {
    let mut t = Test::start();
    let roots = t.roots(false);
    let created = t.run(&roots, "new-session", &[], new_form());
    t.lookup();
    let renamed = t.run(&roots, "rename", &[], rename_view());
    for form in [&created, &renamed] {
        for name in [
            " ",
            ".",
            "..",
            ".session-locks",
            ".session-creation-locks",
            "bad/name",
            "line\nname",
            "bell\u{7}",
            "pty-broker-v1.sock",
        ] {
            let reason = "Enter a valid session name without slashes or controls";
            t.fails(form, "", &[("name", name)], reason);
        }
        t.limit(4);
        let reason = "Session name must be at most 4 bytes";
        t.fails(form, "", &[("name", "雪雪")], reason);
    }
    let reason = "Enter a valid session name without slashes or controls";
    t.fails(&renamed, "", &[("name", "")], reason);
}

#[test]
fn new_sessions_can_choose_a_layout_and_a_directory() {
    let mut t = Test::start();
    let roots = t.roots(false);
    let form = t.run(&roots, "new-session", &[], new_form());
    t.lookup();
    let values = [("name", "chosen")];
    let form = t.run(&form, "configure", &values, configured("chosen"));
    for (selected, layout) in [
        ("Default", None),
        (
            "default (built-in)",
            Some(LayoutInfo::BuiltIn("default".into())),
        ),
        (
            "custom (custom)",
            Some(LayoutInfo::File("custom".into(), LayoutMetadata::default())),
        ),
    ] {
        for directory in ["", "/tmp/雪"] {
            t.limit(80);
            t.lookup();
            t.unit(C::SwitchSession(ConnectToSession {
                layout: layout.clone(),
                cwd: (!directory.is_empty()).then(|| directory.into()),
                ..connect("chosen")
            }));
            let values = [
                ("name", "chosen"),
                ("layout", selected),
                ("directory", directory),
            ];
            t.run(&form, "", &values, done("Session creation requested"));
        }
    }
    t.limit(80);
    t.sessions.live_sessions[0].available_layouts.pop();
    t.lookup();
    let values = [("name", "chosen"), ("layout", "custom (custom)")];
    t.fails(&form, "", &values, "Layout no longer exists");
}

#[test]
fn browsing_for_a_directory_keeps_the_other_values() {
    for (result, directory) in [
        (Ok(Some("/chosen".to_owned())), Some("/chosen")),
        (Ok(None), Some("/original")),
        (Err("picker unavailable".to_owned()), None),
    ] {
        let mut t = Test::start();
        let roots = t.roots(false);
        let form = t.run(&roots, "new-session", &[], new_form());
        t.lookup();
        let form = t.run(&form, "configure", &[], configured(""));
        let suspend = |t: &mut Test, suspended| {
            let scope = t.scope();
            t.unit(C::CommandPalette(Command::Suspend { scope, suspended }));
        };
        suspend(&mut t, true);
        t.unit(C::Subscribe([EventType::PickResult].into()));
        let request_id = "yinz.sdk:1:1".to_owned();
        let start = C::Pick(PickCommand::Start {
            request_id: request_id.clone(),
            options: PickOptions {
                kind: PickKind::Directory,
                roots: Some(vec!["/original".into()]),
                extensions: None,
                hidden: None,
                timeout_ms: None,
            },
        });
        t.host(start, T::Pick(None));
        let edited = [
            ("name", "edited"),
            ("layout", "custom (custom)"),
            ("directory", "/original"),
        ];
        t.send(handle(&form, "browse:directory"), &edited);

        suspend(&mut t, false);
        t.expect_result(match (directory, &result) {
            (Some(directory), _) => Ok(Reply::Fields {
                values: edited
                    .iter()
                    .map(|(id, value)| match *id {
                        "directory" => ((*id).into(), directory.into()),
                        _ => ((*id).into(), (*value).into()),
                    })
                    .collect(),
            }),
            (None, Err(reason)) => Err(reason.clone()),
            (None, Ok(_)) => unreachable!(),
        });
        t.unit(C::Unsubscribe([EventType::PickResult].into()));
        let event = Event::PickResult(PickResult { request_id, result });
        t.harness.update(t.actor.clone(), event).unwrap();
        t.harness.verify().unwrap();
    }
}

#[test]
fn renaming_needs_a_new_name_that_no_session_has() {
    let mut t = Test::start();
    let roots = t.roots(false);
    t.lookup();
    let form = t.run(&roots, "rename", &[], rename_view());
    t.limit(80);
    t.lookup();
    t.run(&form, "", &[("name", "current")], Reply::Close);
    t.limit(80);
    t.lookup();
    let expected = collision_view("saved", "Resurrect this session");
    t.run(&form, "", &[("name", "saved")], expected);
    t.limit(80);
    t.lookup();
    t.unit(C::RenameSession(SessionName::new("renamed")));
    let values = [("name", "renamed")];
    t.run(&form, "", &values, done("Session rename requested"));
}

#[test]
fn saving_succeeds_only_when_the_host_says_so() {
    let mut t = Test::start();
    let roots = t.roots(false);
    t.host(C::SaveSession, T::Boolean(true));
    t.run(&roots, "save", &[], done("Session saved"));
    t.host(C::SaveSession, T::Boolean(false));
    let reason = "Host did not complete the operation";
    t.fails(&roots, "save", &[], reason);
    let reason = "Failed to save session: No space left on device";
    t.refuse(C::SaveSession, reason);
    t.fails(&roots, "save", &[], reason);
}

#[test]
fn collision_changes_require_selecting_the_new_offer() {
    for rename in [false, true] {
        let mut t = Test::start();
        let roots = t.roots(false);
        let form = if rename {
            t.lookup();
            t.run(&roots, "rename", &[], rename_view())
        } else {
            t.run(&roots, "new-session", &[], new_form())
        };
        t.limit(80);
        t.lookup();
        let switch = collision_view("other", "Switch to this session");
        let found = t.run(&form, "", &[("name", "other")], switch.clone());
        t.sessions = snapshot(vec![session("current", true)], &["other"]);
        t.lookup();
        let resurrect = collision_view("other", "Resurrect this session");
        let saved = t.run(&found, "existing", &[], resurrect);
        t.sessions = stocked();
        t.lookup();
        let running = t.run(&saved, "existing", &[], switch);
        t.lookup();
        t.unit(C::SwitchSession(connect("other")));
        t.run(&running, "existing", &[], done("Session switch requested"));
    }
}

#[test]
fn killing_a_replacement_requires_fresh_confirmation() {
    for all in [false, true] {
        let mut t = Test::start();
        let expected = kill_form("Kill sessions", "other");
        let form = if all {
            let roots = t.roots(false);
            t.identities(C::GetSessionRun, &["other"], "first");
            t.run(&roots, "kill-others", &[], expected)
        } else {
            let view = t.open("kill", "Kill session");
            t.lookup();
            let found = t.find(&view, "other", vec![named("other")]);
            t.identities(C::GetSessionRun, &["other"], "first");
            t.run(&found, r#"["other"]"#, &[], expected)
        };
        // The replacement has not yet published new tab metadata.
        t.identities(C::GetSessionRun, &["other"], "second");
        let changed = kill_form("Targets changed — confirm again", "other");
        let revised = t.run(&form, "", &[], changed);
        t.identities(C::GetSessionRun, &["other"], "second");
        t.host(
            C::KillConfirmedSessions(vec![(SessionName::new("other"), "second".into())]),
            T::Boolean(true),
        );
        t.run(&revised, "", &[], Reply::Close);
        t.lookup();
        t.refuse(
            C::GetSessionRun("other".into()),
            "Cannot verify session identity for kill",
        );
        t.fails(&revised, "", &[], "Cannot verify session identity for kill");
    }
}

#[test]
fn killing_sessions_asks_again_when_the_targets_change() {
    let mut t = Test::start();
    let roots = t.roots(false);
    t.identities(C::GetSessionRun, &["other"], "run");
    let form = t.run(
        &roots,
        "kill-others",
        &[],
        kill_form("Kill sessions", "other"),
    );
    t.sessions = snapshot(
        vec![
            session("new", false),
            session("current", true),
            session("added", false),
        ],
        &[],
    );
    t.identities(C::GetSessionRun, &["new", "added"], "run");
    let changed = "Targets changed — confirm again";
    let revised = t.run(&form, "", &[], kill_form(changed, "added, new"));
    let kill = C::KillConfirmedSessions(
        ["added", "new"]
            .map(|name| (SessionName::new(name), "run".into()))
            .into(),
    );
    t.identities(C::GetSessionRun, &["new", "added"], "run");
    t.host(kill.clone(), T::Boolean(true));
    t.run(&revised, "", &[], Reply::Close);
    t.identities(C::GetSessionRun, &["new", "added"], "run");
    t.host(kill, T::Boolean(false));
    t.fails(&revised, "", &[], "Host did not complete the operation");
    t.sessions = snapshot(vec![session("current", true)], &[]);
    t.lookup();
    t.fails(&revised, "", &[], "No matching targets remain");
    t.lookup();
    t.fails(&roots, "kill-others", &[], "No matching targets remain");

    // One session, which can be this one.
    let view = t.open("kill", "Kill session");
    t.lookup();
    let found = t.find(&view, "", vec![named("current")]);
    t.identities(C::GetSessionRun, &["current"], "run");
    let expected = kill_form("Kill sessions", "current");
    let form = t.run(&found, "[\"current\"]", &[], expected);
    t.identities(C::GetSessionRun, &["current"], "run");
    let kill = C::KillConfirmedSessions(vec![(SessionName::new("current"), "run".into())]);
    t.host(kill, T::Boolean(true));
    t.run(&form, "", &[], Reply::Close);
}

#[test]
fn deleting_saved_sessions_leaves_running_and_new_ones_alone() {
    let mut t = Test::start();
    let running = vec![session("current", true), session("other", false)];
    t.sessions = snapshot(running.clone(), &["saved-b", "other", "saved-a"]);
    let roots = t.roots(false);
    t.identities(C::GetSavedGeneration, &["saved-a", "saved-b"], "generation");
    let title = "Delete saved sessions";
    let expected = delete_form(title, r"saved\-a, saved\-b");
    let form = t.run(&roots, "delete-all", &[], expected);
    t.identities(
        C::GetSavedGeneration,
        &["saved-a", "saved-b"],
        "replacement",
    );
    t.run(
        &form,
        "",
        &[],
        delete_form("Targets changed — confirm again", r"saved\-a, saved\-b"),
    );
    let delete = |name| C::DeleteConfirmedSession(SessionName::new(name), "generation".into());
    t.identities(C::GetSavedGeneration, &["saved-a", "saved-b"], "generation");
    t.host(delete("saved-a"), T::Boolean(true));
    t.host(delete("saved-b"), T::Boolean(true));
    t.run(&form, "", &[], Reply::Close);
    // The first failure stops the rest.
    t.identities(C::GetSavedGeneration, &["saved-a", "saved-b"], "generation");
    t.refuse(delete("saved-a"), "Permission denied");
    t.fails(&form, "", &[], "Permission denied");

    let view = t.open("delete", "Delete saved session");
    t.lookup();
    let rows = ["saved-a", "saved-b"].map(named);
    let found = t.find(&view, "", rows.into());
    t.identities(C::GetSavedGeneration, &["saved-b"], "generation");
    let expected = delete_form(title, r"saved\-b");
    let form = t.run(&found, "[\"saved-b\"]", &[], expected);
    t.identities(C::GetSavedGeneration, &["saved-b"], "replacement");
    t.run(
        &form,
        "",
        &[],
        delete_form("Targets changed — confirm again", r"saved\-b"),
    );
    t.sessions = snapshot(running, &["saved-a"]);
    t.lookup();
    t.fails(&form, "", &[], "No matching targets remain");
}

#[test]
fn disconnecting_affects_only_the_clients_that_were_confirmed() {
    let title = |clients: &str| {
        format!("Disconnect clients {clients}? Their sessions and processes keep running.")
    };
    let submit = "Disconnect other clients";
    let mut t = Test::start();
    let roots = t.roots(false);
    t.targets(&[2]);
    let form = t.run(&roots, "disconnect", &[], confirmation(&title("2"), submit));
    let check = |ids: &[u32]| {
        C::DisconnectConfirmedClients(ids.iter().copied().map(ClientId::new).collect())
    };
    let both = || T::Clients(vec![ClientId::new(2), ClientId::new(3)]);
    t.host(check(&[2]), both());
    let changed = format!("Clients changed — confirm again. {}", title("2, 3"));
    let revised = t.run(&form, "", &[], confirmation(&changed, submit));
    for (form, ids) in [(&form, vec![2]), (&revised, vec![2, 3])] {
        t.host(check(&ids), T::Clients(vec![]));
        t.fails(form, "", &[], "No other clients are connected");
        t.refuse(check(&ids), "query failed");
        t.fails(form, "", &[], "query failed");
    }
    t.host(check(&[2, 3]), both());
    let expected = done("Client disconnection requested");
    t.run(&revised, "", &[], expected);

    // Leaving the form ends it. The next one reads the clients again.
    let handles = vec![handle(&revised, "")];
    t.message(Message::Release { handles });
    t.fails(&revised, "", &[], UNAVAILABLE);
    t.targets(&[4]);
    t.run(&roots, "disconnect", &[], confirmation(&title("4"), submit));
}

#[test]
fn session_details_show_its_tabs_and_panes() {
    let mut t = Test::start();
    let current = &mut t.sessions.live_sessions[0];
    current.tabs.push(TabInfo {
        tab_id: TabId::new(8),
        position: TabPosition::new(1),
        name: "[logs]".into(),
        ..Default::default()
    });
    let mut exited = pane(PLUGIN, "tail");
    exited.process.exited = true;
    let panes = vec![exited];
    current.panes.panes.insert(TabPosition::new(1), panes);
    let view = t.open("details", "Session details");
    t.lookup();
    let found = t.find(&view, "", ["current", "other"].map(named).into());
    let tab = "  \n\nTab 1: shell  \n  Terminal 4: shell — Running";
    for (saved, line) in [
        (Some(1_999), "Last save: 1s ago"),
        (None, "Last save: Never"),
    ] {
        t.lookup();
        let command = C::CurrentSessionLastSavedTime;
        t.host(command, T::NullableUnsigned(saved));
        let text = format!(
            "Age: 12s  \nConnected clients: 1  \n{line}{tab}  \n\nTab 2: [logs]  \n  \
             Plugin 4: tail — Exited (unknown status)"
        );
        let expected = page("Session details: current", &text);
        t.run(&found, "[\"current\"]", &[], expected);
    }
    t.lookup();
    let text = format!("Age: 12s  \nConnected clients: 1{tab}");
    let expected = page("Session details: other", &text);
    t.run(&found, "[\"other\"]", &[], expected);
    t.sessions.live_sessions.pop();
    t.lookup();
    t.fails(&found, "[\"other\"]", &[], "Session no longer exists");
}

fn notice(id: u64, age: Duration, message: &str) -> NotificationInfo {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    NotificationInfo {
        id: NotificationId::new(id),
        message: message.into(),
        received_at_unix_ms: UnixMillis::new((now - age).as_millis().try_into().unwrap()),
        outcome: None,
    }
}

#[test]
fn notifications_are_newest_first_and_searched_in_full() {
    let mut t = Test::start();
    let view = t.open("notifications", "Notifications");
    let hour = Duration::from_secs(3_630);
    let shown = vec![
        notice(1, 50 * hour, "old"),
        notice(3, hour, "second\nfull message"),
        notice(2, hour, " \n"),
    ];
    let mut shown = shown;
    shown[2].received_at_unix_ms = shown[1].received_at_unix_ms;
    t.host(C::ListNotifications, T::Notifications(shown.clone()));
    let second = item(
        "3",
        "second full message",
        "Received 1h ago · second full message",
    );
    let rows = vec![
        second.clone(),
        item("2", "Notification", "Received 1h ago ·   "),
        item("1", "old", "Received 2d ago · old"),
    ];
    let found = t.find(&view, "", rows);
    let expected = page("Notification · received 1h ago", "second\nfull message");
    t.run(&found, "3", &[], expected);
    t.host(C::ListNotifications, T::Notifications(shown));
    t.find(&view, "FULL message", vec![second]);

    // Each visit reads the list again.
    let shown = vec![notice(4, Duration::ZERO, "new arrival")];
    t.host(C::ListNotifications, T::Notifications(shown));
    let row = item("4", "new arrival", "Received just now · new arrival");
    t.find(&view, "", vec![row]);
}

#[test]
fn notifications_show_their_source_and_suppression() {
    let mut t = Test::start();
    let mut shown = notice(1, Duration::from_secs(150), "finished");
    let outcome = serde_json::json!({
        "original": {
            "id": 1, "received_at_unix_ms": 0, "source": "Osc99", "pane_id": null,
            "plugin_id": null, "title": "", "body": "finished", "delivery": "Toast",
        },
        "title": "", "body": "finished", "delivery": "Toast",
        "suppressed": true, "fallback_reason": null,
    });
    let outcome: NotificationResolution = serde_json::from_value(outcome).unwrap();
    shown.outcome = Some(outcome);
    let view = t.open("notifications", "Notifications");
    t.host(C::ListNotifications, T::Notifications(vec![shown]));
    let message = "[Osc99, suppressed] finished";
    let description = format!("Received 2m ago · {message}");
    let row = item("1", "finished", &description);
    let found = t.find(&view, "suppressed", vec![row]);
    let expected = page("Notification · received 2m ago", message);
    t.run(&found, "1", &[], expected);
}

#[test]
fn long_notifications_are_clipped_in_the_list_and_whole_when_opened() {
    let message = format!("{}searchable ending", "🔔 long notification ".repeat(220));
    let received = notice(0, Duration::from_secs(90), "").received_at_unix_ms;
    let shown: Vec<_> = (0..205)
        .map(|id| NotificationInfo {
            id: NotificationId::new(id),
            message: message.clone(),
            received_at_unix_ms: received,
            outcome: None,
        })
        .collect();
    let clipped = |text: &str, chars| text.chars().take(chars).collect::<String>();
    let description = format!("Received 1m ago · {message}");
    let row = |id: u64| {
        item(
            &id.to_string(),
            &clipped(&message, 160),
            &clipped(&description, 256),
        )
    };
    let mut t = Test::start();
    let view = t.open("notifications", "Notifications");
    t.host(C::ListNotifications, T::Notifications(shown));
    let rows = (0..98).map(|n| row(204 - n)).chain([next()]);
    let found = t.find(&view, "searchable ending", rows.collect());
    let expected = page("Notification · received 1m ago", &message);
    t.run(&found, "204", &[], expected);
}

#[test]
fn an_arriving_notification_keeps_the_highlighted_one_on_a_full_page() {
    let received = notice(0, Duration::from_secs(90), "").received_at_unix_ms;
    let list = |count: u64| {
        let shown = (0..count).map(|id| NotificationInfo {
            id: NotificationId::new(id),
            message: format!("message {id}"),
            received_at_unix_ms: received,
            outcome: None,
        });
        T::Notifications(shown.collect())
    };
    let row = |id: u64| {
        let message = format!("message {id}");
        let description = format!("Received 1m ago · {message}");
        item(&id.to_string(), &message, &description)
    };
    let mut t = Test::start();
    let view = t.open("notifications", "Notifications");
    t.host(C::ListNotifications, list(100));
    let rows = (2..100).rev().map(row).chain([next()]);
    let found = t.find(&view, "", rows.collect());

    // The oldest row on the page is highlighted when another notification arrives above it.
    t.selected = Some("2".into());
    t.host(C::ListNotifications, list(101));
    let rows = (2..100).rev().map(row).chain([previous(), next()]);
    t.find(&view, "", rows.collect());
    // The highlight can move again, and the page stays where it is.
    t.selected = None;
    t.host(C::ListNotifications, list(101));
    let rows = (2..100).rev().map(row).chain([previous(), next()]);
    t.find(&view, "", rows.collect());

    let older = t.run(&found, "page:next", &[], listing("Notifications", ""));
    t.selected = Some("1".into());
    t.host(C::ListNotifications, list(101));
    let rows = [2, 1, 0].into_iter().map(row).chain([previous()]);
    t.find(&older, "", rows.collect());
}

#[test]
fn session_lists_keep_the_highlighted_session_on_a_full_page() {
    for (root, title, saved) in [
        ("kill", "Kill session", false),
        ("details", "Session details", false),
        ("delete", "Delete saved session", true),
    ] {
        let sessions = |names: std::ops::Range<usize>| {
            let mut list = snapshot(vec![], &[]);
            for name in names.map(|n| format!("s{n:03}")) {
                if saved {
                    let name = SessionName::new(name);
                    list.resurrectable_sessions.push((name, Duration::ZERO));
                } else {
                    list.live_sessions.push(session(&name, false));
                }
            }
            list
        };
        let row = |n: usize| named(&format!("s{n:03}"));
        let mut t = Test::with(sessions(1..100));
        let view = t.open(root, title);
        t.lookup();
        let rows = (1..99).map(row).chain([next()]);
        t.find(&view, "", rows.collect());

        // A session that sorts first would push the last row to the next page.
        t.selected = Some("[\"s098\"]".into());
        t.sessions = sessions(0..100);
        t.lookup();
        let rows = (1..99).map(row).chain([previous(), next()]);
        t.find(&view, "", rows.collect());
        // Without a highlighted row, a new query starts at its first match.
        t.selected = None;
        t.lookup();
        let rows = (0..98).map(row).chain([next()]);
        t.find(&view, "s", rows.collect());
    }
}

#[test]
fn callbacks_belong_to_one_client_and_one_opening() {
    let mut t = Test::start();
    let roots = t.roots(false);
    let form = t.run(&roots, "new-session", &[], new_form());
    let (view, found) = t.switcher();
    t.opening = 2;
    t.fails(&form, "", &[("name", "unexpected")], UNAVAILABLE);
    t.fails(&found, "row:2", &[], UNAVAILABLE);
    t.opening = 1;
    t.actor = actor(2);
    t.fails(&form, "", &[("name", "unexpected")], UNAVAILABLE);
    t.fails(&found, "row:2", &[], UNAVAILABLE);
    // Another client leaves this one's discovery alone.
    t.message(Message::Dismiss { opening: 1 });
    t.message(Message::Disconnect);
    t.actor = actor(1);
    t.poll(1);
    t.find(&view, "", switchable());
}

fn bookmark_actions(title: &str, actions: Vec<Row>) -> Reply {
    view(View::Actions {
        title: escape_literal(title),
        description: String::new(),
        actions,
        columns: vec![],
        source: None,
        initial_query: String::new(),
    })
}

fn back_to_bookmarks(notification: &str) -> Reply {
    Reply::Return {
        to: 1,
        notification: notification.into(),
        view: None,
    }
}

#[test]
fn bookmark_manager_lists_editable_slots_and_assigns_the_current_session_without_switching() {
    for reserved in [false, true] {
        check_assignment(reserved);
    }
}

fn check_assignment(reserved: bool) {
    use yinz_plugin_sdk::types::session_destination::Bookmark;
    let mut t = Test::start();
    let manager = t.open("manage-bookmarks", "Manage session bookmarks");
    let mut inventory = places(&SessionListSnapshot::default());
    inventory.supports_reserved_local_bookmark = reserved;
    let slot = if reserved { 7 } else { 1 };
    if reserved {
        inventory.bookmarks.push(Bookmark {
            slot: 1,
            name: "home".into(),
            destination: Destination::Local,
        });
    }
    let empty = |slot: u8| item(&slot.to_string(), &format!("{slot} · Empty"), "");
    t.change(
        SwitchRequest::ManageBookmarks { refresh: true },
        ClientReply::Inventory(inventory.clone()),
    );
    let rows = t.find(
        &manager,
        "",
        ((if reserved { 2 } else { 1 })..=9).map(empty).collect(),
    );
    let menu = t.run(
        &rows,
        &slot.to_string(),
        &[],
        bookmark_actions(
            &format!("Bookmark {slot}"),
            vec![item("assign", "Assign session…", "")],
        ),
    );
    let picker = t.run(
        &menu,
        "assign",
        &[],
        listing(&format!("Choose session for bookmark {slot}"), ""),
    );
    let mut places = places(&t.sessions);
    places.supports_reserved_local_bookmark = reserved;
    places.bookmarks.clone_from(&inventory.bookmarks);
    if reserved {
        places.entries.push(Place {
            destination: Destination::CurrentServer,
            name: Some("home".into()),
            status: "Running".into(),
            saved: false,
            current: false,
        });
    }
    places.entries.push(Place {
        destination: Destination::Remote("empty".into()),
        name: None,
        status: super::super::NO_SESSIONS.into(),
        saved: false,
        current: false,
    });
    t.inventory = Some(places);
    t.poll(1);
    let rows = t.find(&picker, "", switchable());
    t.poll(1);
    let bookmark = Bookmark {
        destination: Destination::Local,
        name: "current".into(),
        slot,
    };
    t.change(
        SwitchRequest::AssignBookmark {
            bookmark: bookmark.clone(),
            expected: None,
        },
        ClientReply::Complete,
    );
    t.run(&rows, "row:1", &[], back_to_bookmarks("Bookmark saved"));
    inventory.bookmarks.push(bookmark);
    inventory.entries.push(Place {
        destination: Destination::Local,
        name: Some("current".into()),
        status: "Current".into(),
        current: true,
        saved: false,
    });
    t.change(
        SwitchRequest::ManageBookmarks { refresh: false },
        ClientReply::Inventory(inventory),
    );
    t.find(
        &manager,
        &slot.to_string(),
        vec![item(
            &slot.to_string(),
            &format!("{slot} · Local / current"),
            "Current",
        )],
    );
}

#[test]
fn bookmark_manager_swaps_offline_targets_and_confirms_removal_before_returning() {
    for reserved in [false, true] {
        check_move(reserved, false);
        check_move(reserved, true);
    }
}

fn check_move(reserved: bool, swap: bool) {
    use yinz_plugin_sdk::types::session_destination::Bookmark;
    let mut t = Test::start();
    let manager = t.open("manage-bookmarks", "Manage session bookmarks");
    let mut inventory = places(&SessionListSnapshot::default());
    inventory.supports_reserved_local_bookmark = reserved;
    let first = if reserved { 2 } else { 1 };
    let destination = if reserved { 8 } else { 1 };
    let id = destination.to_string();
    let label = format!("{destination} · Local / saved");
    let remote = Bookmark {
        destination: Destination::Remote("box".into()),
        name: "old".into(),
        slot: 3,
    };
    let local = Bookmark {
        destination: Destination::Local,
        name: "saved".into(),
        slot: destination,
    };
    inventory.bookmarks.push(remote.clone());
    if swap {
        inventory.bookmarks.push(local.clone());
    }
    inventory.entries.push(Place {
        destination: Destination::Local,
        name: Some("saved".into()),
        status: "Saved".into(),
        current: false,
        saved: true,
    });
    t.change(
        SwitchRequest::ManageBookmarks { refresh: true },
        ClientReply::Inventory(inventory.clone()),
    );
    let rows = t.find(
        &manager,
        "",
        (first..=9)
            .map(|slot| match slot {
                3 => item("3", "3 · box / old", "Offline"),
                n if swap && n == destination => item(&id, &label, "Saved"),
                _ => item(&slot.to_string(), &format!("{slot} · Empty"), ""),
            })
            .collect(),
    );
    let actions = |slot| {
        bookmark_actions(
            &format!("{slot} · box / old"),
            vec![
                item("assign", "Change session…", ""),
                item("move", "Move to…", ""),
                item("remove", "Remove…", ""),
            ],
        )
    };
    let menu = t.run(&rows, "3", &[], actions(3));
    let slots = (first..=9)
        .filter(|slot| *slot != 3)
        .map(|slot| match slot {
            n if swap && n == destination => item(&id, &label, "Swap with bookmark 3"),
            _ => item(&slot.to_string(), &format!("{slot} · Empty"), ""),
        })
        .collect();
    let moves = t.run(
        &menu,
        "move",
        &[],
        bookmark_actions("Move bookmark 3 to", slots),
    );
    t.change(
        SwitchRequest::MoveBookmark {
            bookmark: remote,
            slot: destination,
            expected: swap.then_some(local),
        },
        ClientReply::Complete,
    );
    let notice = if swap {
        "Bookmarks swapped"
    } else {
        "Bookmark moved"
    };
    t.run(&moves, &id, &[], back_to_bookmarks(notice));
    if swap {
        inventory.bookmarks[1].slot = 3;
    }
    inventory.bookmarks[0].slot = destination;
    let moved = inventory.bookmarks[0].clone();
    t.change(
        SwitchRequest::ManageBookmarks { refresh: false },
        ClientReply::Inventory(inventory),
    );
    let rows = t.find(
        &manager,
        "offline",
        vec![item(&id, &format!("{destination} · box / old"), "Offline")],
    );
    let menu = t.run(&rows, &id, &[], actions(destination));
    let confirm = t.run(
        &menu,
        "remove",
        &[],
        confirmation(
            &format!(r"Remove bookmark {destination} · box \/ old?"),
            "Remove bookmark",
        ),
    );
    t.change(SwitchRequest::RemoveBookmark(moved), ClientReply::Complete);
    t.run(&confirm, "", &[], back_to_bookmarks("Bookmark removed"));
}

fn connect_form(t: &mut Test) -> Reply {
    let switcher = t.open("switch-session", "Switch session");
    let mut inventory = places(&SessionListSnapshot::default());
    t.inventory = Some(inventory.clone());
    t.poll(1);
    t.find(&switcher, "", vec![]);
    inventory.supports_remote_session_listing = true;
    t.inventory = Some(inventory);
    t.poll(1);
    let rows = t.find(
        &switcher,
        "",
        vec![item(
            "row:1",
            "Connect to host…",
            "List sessions on an SSH host",
        )],
    );
    t.poll(1);
    t.run(
        &rows,
        "row:1",
        &[],
        view(View::Form {
            title: "Connect to host".into(),
            description: "Confirm the host in your native window before SSH starts.".into(),
            fields: vec![Field::Text {
                id: "host".into(),
                label: "SSH host".into(),
                initial_value: String::new(),
            }],
            submit_label: "List sessions".into(),
            handle: String::new(),
            actions: vec![],
            confirmation: false,
        }),
    )
}

fn list_remote(serial: u32) -> SwitchRequest {
    SwitchRequest::ListRemote {
        id: inventory_id(serial),
        host: "box".into(),
    }
}

#[test]
fn named_listing_polls_the_same_host_and_stops_on_cancellation() {
    let mut t = Test::start();
    let form = connect_form(&mut t);
    let loading = ClientReply::RemoteSessions {
        id: inventory_id(2),
        host: "box".into(),
        entries: vec![Place {
            destination: Destination::Remote("box".into()),
            name: None,
            status: super::super::LOADING.into(),
            current: false,
            saved: false,
        }],
    };
    t.change(list_remote(2), loading.clone());
    t.unit(C::Subscribe([EventType::Timer].into()));
    t.unit(C::SetTimeout(FractionalSeconds::new(0.1)));
    t.send(handle(&form, ""), &[("host", "box")]);
    t.change(list_remote(2), loading);
    t.unit(C::SetTimeout(FractionalSeconds::new(0.1)));
    t.wake();
    let scope = t.scope();
    t.cancels(2);
    t.unsubscribe_timer();
    t.message(Message::Cancel { scope });
    t.wake();
}

#[test]
fn named_listing_rejects_stale_or_foreign_results_and_retries_empty_hosts() {
    let mut t = Test::start();
    let form = connect_form(&mut t);
    let values = &[("host", "box")];
    for (serial, id, host, destination) in [
        (2, 1, "box", "box"),
        (3, 3, "other", "box"),
        (4, 4, "box", "other"),
    ] {
        t.change(
            list_remote(serial),
            ClientReply::RemoteSessions {
                id: inventory_id(id),
                host: host.into(),
                entries: vec![Place {
                    destination: Destination::Remote(destination.into()),
                    name: Some("work".into()),
                    status: "Running".into(),
                    current: false,
                    saved: false,
                }],
            },
        );
        t.cancels(serial);
        t.fails(&form, "", values, "Remote session listing changed. Retry.");
    }
    t.change(
        list_remote(5),
        ClientReply::RemoteSessions {
            id: inventory_id(5),
            host: "box".into(),
            entries: vec![],
        },
    );
    t.cancels(5);
    t.fails(
        &form,
        "",
        values,
        "No live sessions on this host. Edit or retry.",
    );
}

#[test]
fn named_listing_keeps_long_hosts_out_of_session_labels() {
    let host = "dev@production-build-worker-0123456789.us-east-1.corp.example.com";
    let mut t = Test::start();
    let form = connect_form(&mut t);
    t.change(
        SwitchRequest::ListRemote {
            id: inventory_id(2),
            host: host.into(),
        },
        ClientReply::RemoteSessions {
            id: inventory_id(2),
            host: host.into(),
            entries: ["work", "review"]
                .into_iter()
                .map(|name| Place {
                    destination: Destination::Remote(host.into()),
                    name: Some(name.into()),
                    status: "Running".into(),
                    current: false,
                    saved: false,
                })
                .collect(),
        },
    );
    let results = t.run(&form, "", &[("host", host)], listing("Remote sessions", ""));
    t.find(
        &results,
        "",
        vec![
            item("remote:0", "work", host),
            item("remote:1", "review", host),
        ],
    );
}

#[test]
fn backing_out_of_remote_results_releases_the_confirmed_listing() {
    let mut t = Test::start();
    let form = connect_form(&mut t);
    t.change(
        list_remote(2),
        ClientReply::RemoteSessions {
            id: inventory_id(2),
            host: "box".into(),
            entries: vec![Place {
                destination: Destination::Remote("box".into()),
                name: Some("work".into()),
                status: "Running".into(),
                current: false,
                saved: false,
            }],
        },
    );
    let results = t.run(
        &form,
        "",
        &[("host", "box")],
        listing("Remote sessions", ""),
    );
    let rows = t.find(&results, "", vec![item("remote:0", "work", "box")]);
    t.cancels(2);
    t.message(Message::Release {
        handles: vec![handle(&rows, "remote:0"), handle(&results, "")],
    });
}
