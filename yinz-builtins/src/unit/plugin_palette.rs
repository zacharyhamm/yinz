use super::*;
use yinz_plugin_sdk::{
    palette::{Action, Command, Context, Field, InputOptions, Message, Reply, Scope, View},
    testing::{parent, Harness},
    types::{
        data::{EventType, PaneInfo, PaneManifest, SessionListSnapshot, TabInfo},
        internal_ids::{TabPosition, TerminalId},
        pick::{PickCommand, PickKind, PickOptions, PickResult},
    },
    Actor, Event, PluginCommand as C, TypedReply as T,
};

const UNAVAILABLE: &str = "Palette callback is no longer available";
const GONE: &str = "Plugin no longer exists";
const EXAMPLE: &str = "file:/plugins/example.scm";
const TERMINAL: PaneId = PaneId::Terminal(TerminalId::new(4));

fn actor(id: u32) -> Actor {
    Actor {
        id,
        generation: None,
    }
}

fn strings(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| ((*key).into(), (*value).into()))
        .collect()
}

fn info(location: &str, configuration: &[(&str, &str)]) -> PluginInfo {
    PluginInfo {
        location: location.into(),
        configuration: strings(configuration),
    }
}

/// The current session, listed after another one. Only the plugins in `paned` have a pane.
fn sessions(plugins: &[(u32, PluginInfo)], paned: &[u32]) -> SessionListSnapshot {
    let session = |plugins: &[(u32, PluginInfo)], paned: &[u32], current| SessionInfo {
        is_current_session: current,
        plugins: plugins
            .iter()
            .map(|(id, info)| (PluginId::new(*id), info.clone()))
            .collect(),
        tabs: vec![TabInfo {
            name: "work".into(),
            ..Default::default()
        }],
        panes: PaneManifest {
            panes: [(
                TabPosition::default(),
                paned
                    .iter()
                    .map(|id| PaneInfo {
                        id: PaneId::Plugin(PluginId::new(*id)),
                        ..Default::default()
                    })
                    .collect(),
            )]
            .into(),
        },
        ..Default::default()
    };
    SessionListSnapshot {
        live_sessions: vec![
            session(&[(77, info("file:/other-session.scm", &[]))], &[77], false),
            session(plugins, paned, true),
        ],
        resurrectable_sessions: vec![],
    }
}

/// One plugin with a pane and one headless plugin, whose IDs sort differently as text.
fn stocked() -> SessionListSnapshot {
    sessions(
        &[
            (3, info(EXAMPLE, &[("theme", "dark")])),
            (20, info("yinz:status-bar", &[])),
        ],
        &[3],
    )
}

/// An expected action. The text is literal here and escaped Markdown in the reply.
fn item(id: &str, label: &str, description: &str) -> Action {
    Action {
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

fn example() -> Action {
    item("3", &format!("[plugin_3] {EXAMPLE}"), "Tab: work")
}

fn status_bar() -> Action {
    item("20", "[plugin_20] yinz:status-bar", "Background / no tab")
}

fn list(title: &str, query: &str) -> Reply {
    Reply::View {
        view: View::Actions {
            title: title.into(),
            description: if title == "Plugin configuration" {
                "Changes apply when you load the plugin. Esc returns to the load form.".into()
            } else {
                String::new()
            },
            actions: vec![],
            columns: vec![],
            source: Some(String::new()),
            initial_query: query.into(),
        },
    }
}

/// The actions of one plugin.
fn menu(label: &str, pane: bool) -> Reply {
    let mut actions = vec![
        item("reload", "Reload plugin", ""),
        item("close", "Close plugin…", ""),
        item("details", "Plugin details…", ""),
    ];
    if pane {
        actions.insert(0, item("focus", "Focus plugin", ""));
    }
    Reply::View {
        view: View::Actions {
            title: escape_literal(label),
            description: String::new(),
            actions,
            columns: vec![],
            source: None,
            initial_query: String::new(),
        },
    }
}

fn detail_view(id: u32, text: &str) -> Reply {
    Reply::View {
        view: View::Text {
            title: format!("Plugin {id}"),
            text: text.into(),
        },
    }
}

fn form_view(
    title: &str,
    description: &str,
    fields: Vec<Field>,
    submit: &str,
    actions: Vec<Action>,
) -> Reply {
    Reply::View {
        view: View::Form {
            title: title.into(),
            description: description.into(),
            fields,
            submit_label: submit.into(),
            handle: String::new(),
            actions,
            confirmation: submit == "Close plugin",
        },
    }
}

fn close_view(id: u32, location: &str) -> Reply {
    form_view(
        &format!("Close plugin {id}?"),
        &escape_literal(location),
        vec![],
        "Close plugin",
        vec![],
    )
}

fn load_view(from_file: bool, location: &str, placement: &str) -> Reply {
    let (id, initial_value) = ("location".into(), location.into());
    let location = if from_file {
        Field::Input {
            id,
            label: "Plugin file".into(),
            initial_value,
            options: InputOptions {
                kind: "file".into(),
                ..Default::default()
            },
        }
    } else {
        Field::Text {
            id,
            label: "Plugin URL or alias".into(),
            initial_value,
        }
    };
    let placement = Field::Choice {
        id: "placement".into(),
        label: "Placement".into(),
        options: vec!["Foreground".into(), "Background".into()],
        initial_value: Some(placement.into()),
    };
    let mut actions = vec![item("configuration", "Edit configuration…", "")];
    actions.push(if from_file {
        Action {
            label: "Browse… (Plugin file)".into(),
            ..item("browse:location", "", "")
        }
    } else {
        item("file", "Load from file…", "")
    });
    form_view(
        if from_file {
            "Load plugin from file"
        } else {
            "Load plugin"
        },
        "Foreground opens a pane only for plugins that declare one.",
        vec![location, placement],
        "Load plugin",
        actions,
    )
}

/// The form that adds an entry, or edits the given key and value.
fn entry_view(edited: Option<(&str, &str)>) -> Reply {
    let (key, value) = edited.unwrap_or_default();
    let fields = vec![
        Field::Text {
            id: "key".into(),
            label: "Key".into(),
            initial_value: key.into(),
        },
        Field::Input {
            id: "value".into(),
            label: "Value".into(),
            initial_value: value.into(),
            options: InputOptions {
                kind: "multiline".into(),
                help: "Shift+Enter inserts a newline.".into(),
                ..Default::default()
            },
        },
    ];
    let (title, actions) = if edited.is_some() {
        (
            "Edit plugin configuration",
            vec![item("remove", "Remove entry", "")],
        )
    } else {
        ("Add plugin configuration", vec![])
    };
    form_view(title, "", fields, "Save entry", actions)
}

fn add_entry() -> Action {
    item("add", "Add entry…", "")
}

fn done(notification: &str) -> Reply {
    Reply::Complete {
        notification: notification.into(),
        view: None,
    }
}

fn focus(id: u32) -> C {
    C::FocusPluginPane(PluginId::new(id), true, false)
}

fn reload(id: u32) -> C {
    C::ReloadPlugin(PluginId::new(id))
}

fn close(id: u32) -> C {
    C::ClosePluginPane(PluginId::new(id))
}

fn directory() -> C {
    C::GetPaneCwd { pane_id: TERMINAL }
}

fn load(url: &str, config: &[(&str, &str)], background: bool, cwd: Option<&str>) -> C {
    C::LoadNewPlugin {
        url: url.into(),
        config: strings(config),
        load_in_background: background,
        skip_plugin_cache: true,
        cwd: cwd.map(PathBuf::from),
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
    harness: Harness<PluginPalette>,
    sessions: SessionListSnapshot,
    next: usize,
    picks: usize,
    actor: Actor,
    pane: PaneId,
    opening: u64,
}

impl Test {
    fn start() -> Self {
        let mut harness = Harness::start(PluginPalette, parent()).unwrap();
        harness
            .expect(C::Subscribe([EventType::BeforeClose].into()), T::Unit(()))
            .unwrap();
        let register = Command::Register {
            id: "plugins".into(),
            title: "Plugins".into(),
            registration: "palette:1".into(),
            static_actions: true,
        };
        harness
            .expect(C::CommandPalette(register), T::Unit(()))
            .unwrap();
        let registration = harness.register_provider(actor(1), "plugins").unwrap();
        assert_eq!(registration, "palette:1");
        Self {
            harness,
            sessions: stocked(),
            next: 2,
            picks: 0,
            actor: actor(1),
            pane: TERMINAL,
            opening: 1,
        }
    }

    fn scope(&self) -> Scope {
        Scope {
            registration: "palette:1".into(),
            opening: self.opening,
            view: 1,
            revision: 1,
        }
    }

    fn context(&self) -> Context {
        Context {
            client_id: self.actor.id,
            pane_id: self.pane,
            tab_id: 7,
            current_project: None,
            timezone: None,
            viewport: None,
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

    /// The next callback reads the plugin list once.
    fn lookup(&mut self) {
        let sessions = self.sessions.clone();
        self.host(C::GetSessionList, T::SessionList(sessions));
    }

    fn cwd(&mut self, path: &str) {
        self.host(directory(), T::String(path.into()));
    }

    fn token(&mut self) -> String {
        self.next += 1;
        format!("palette:{}", self.next - 1)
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

    fn send(&mut self, handle: String, values: &[(&str, &str)]) {
        let start = self.harness.commands().len();
        let (actor, scope, context) = (self.actor.clone(), self.scope(), self.context());
        let values = (!values.is_empty()).then(|| strings(values));
        self.harness
            .execute(actor, scope, context, handle, values)
            .unwrap();
        self.finish(start);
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

    fn discover(&mut self, source: Option<String>, query: &str) {
        let start = self.harness.commands().len();
        let (actor, scope, context) = (self.actor.clone(), self.scope(), self.context());
        self.harness
            .discover(actor, scope, context, query, source)
            .unwrap();
        self.finish(start);
    }

    fn find(&mut self, view: &Reply, query: &str, expected: Vec<Action>) -> Reply {
        let reply = self.expect_reply(Reply::Actions { actions: expected });
        self.discover(Some(handle(view, "")), query);
        reply
    }

    fn roots(&mut self) -> Reply {
        let reply = self.expect_reply(Reply::Actions {
            actions: vec![
                item("plugins", "Plugins…", ""),
                item("focus", "Focus plugin…", ""),
                item("reload", "Reload plugin…", ""),
                item("close", "Close plugin…", ""),
                item("load", "Load plugin…", ""),
            ],
        });
        self.discover(None, "");
        reply
    }

    fn open(&mut self, root: &str, title: &str) -> Reply {
        let roots = self.roots();
        self.run(&roots, root, &[], list(title, ""))
    }

    fn listed(&mut self, root: &str, title: &str, expected: Vec<Action>) -> Reply {
        let view = self.open(root, title);
        self.lookup();
        self.find(&view, "", expected)
    }

    fn load_form(&mut self) -> Reply {
        let roots = self.roots();
        self.run(&roots, "load", &[], load_view(false, "", "Foreground"))
    }

    fn file_form(&mut self, form: &Reply) -> Reply {
        self.run(form, "file", &[], load_view(true, "", "Foreground"))
    }

    fn configuration(&mut self, form: &Reply) -> Reply {
        self.run(form, "configuration", &[], list("Plugin configuration", ""))
    }

    /// Submit an entry form and return the configuration list it opens.
    fn save(&mut self, form: &Reply, key: &str, value: &str) -> Reply {
        let values = [("key", key), ("value", value)];
        self.run(form, "", &values, list("Plugin configuration", ""))
    }

    /// Submit a load form and expect exactly this command.
    fn loads(&mut self, form: &Reply, values: &[(&str, &str)], command: C) {
        self.cwd("/current/雪");
        self.unit(command);
        self.run(form, "", values, done("Plugin load requested"));
    }

    fn suspend(&mut self, suspended: bool) {
        let scope = self.scope();
        self.unit(C::CommandPalette(Command::Suspend { scope, suspended }));
    }

    /// Expect Browse to start a picker and return its request ID.
    fn pick(&mut self, root: Option<&str>, refusal: Option<&str>) -> String {
        self.picks += 1;
        let request_id = format!("yinz.sdk:1:{}", self.picks);
        self.suspend(true);
        self.unit(C::Subscribe([EventType::PickResult].into()));
        let start = C::Pick(PickCommand::Start {
            request_id: request_id.clone(),
            options: PickOptions {
                kind: PickKind::File,
                roots: root.map(|root| vec![root.into()]),
                extensions: None,
                hidden: None,
                timeout_ms: None,
            },
        });
        match refusal {
            Some(reason) => self.refuse(start, reason),
            None => self.host(start, T::Pick(None)),
        }
        request_id
    }

    fn picked(
        &mut self,
        request_id: String,
        result: Result<Option<String>, String>,
        expected: Result<Reply, String>,
    ) {
        self.suspend(false);
        self.expect_result(expected);
        self.unit(C::Unsubscribe([EventType::PickResult].into()));
        let start = self.harness.commands().len();
        let event = Event::PickResult(PickResult { request_id, result });
        self.harness.update(self.actor.clone(), event).unwrap();
        self.finish(start);
    }
}

#[test]
fn plugins_list_their_tab_and_open_details_and_actions() {
    let mut t = Test::start();
    let found = t.listed("plugins", "Plugins…", vec![example(), status_bar()]);
    t.lookup();
    let label = format!("[plugin_3] {EXAMPLE}");
    let actions = t.run(&found, "3", &[], menu(&label, true));
    t.lookup();
    let text = escape_literal(&format!(
        "{EXAMPLE}  \nTab: work  \n  \nConfiguration:  \ntheme: dark"
    ));
    t.run(&actions, "details", &[], detail_view(3, &text));
    for (id, command, notification) in [
        ("focus", focus(3), "Plugin focus requested"),
        ("reload", reload(3), "Plugin reload requested"),
    ] {
        t.lookup();
        t.unit(command);
        t.run(&actions, id, &[], done(notification));
    }

    t.lookup();
    let headless = t.run(
        &found,
        "20",
        &[],
        menu("[plugin_20] yinz:status-bar", false),
    );
    t.lookup();
    let text =
        escape_literal("yinz:status-bar  \nBackground / no tab  \n  \nConfiguration:  \n(none)");
    t.run(&headless, "details", &[], detail_view(20, &text));
}

#[test]
fn only_plugins_with_a_pane_can_be_focused() {
    let mut t = Test::start();
    let found = t.listed("focus", "Focus plugin…", vec![example()]);
    t.listed("reload", "Reload plugin…", vec![example(), status_bar()]);
    t.lookup();
    t.unit(focus(3));
    t.run(&found, "3", &[], done("Plugin focus requested"));

    t.sessions.live_sessions[1].panes = PaneManifest::default();
    t.lookup();
    let reason = "This plugin runs headless: it has no pane to focus";
    t.fails(&found, "3", &[], reason);
}

#[test]
fn searches_cover_every_page_and_clipped_text() {
    let mut t = Test::start();
    let mut plugins: Vec<_> = (0..205)
        .map(|id| (id, info(&format!("file:/plugin-{id}.scm"), &[])))
        .collect();
    let long = format!("file:/{}needle.scm", "x".repeat(300));
    plugins.push((900, info(&long, &[])));
    t.sessions = sessions(&plugins, &[]);
    let row = |id: u32| {
        item(
            &id.to_string(),
            &format!("[plugin_{id}] file:/plugin-{id}.scm"),
            "Background / no tab",
        )
    };
    let clipped: String = format!("[plugin_900] {long}").chars().take(180).collect();
    let last = item("900", &clipped, "Background / no tab");
    let more = item("page:next", "More results…", "");
    let previous = item("page:previous", "Previous results…", "");

    let view = t.open("reload", "Reload plugin…");
    t.lookup();
    let first = t.find(&view, "", (0..98).map(row).chain([more.clone()]).collect());
    let second = t.run(&first, "page:next", &[], list("Reload plugin…", ""));
    t.lookup();
    let expected = (98..196).map(row).chain([previous.clone(), more.clone()]);
    let found = t.find(&second, "", expected.collect());
    let third = t.run(&found, "page:next", &[], list("Reload plugin…", ""));
    t.lookup();
    let expected = (196..205).map(row).chain([last.clone(), previous.clone()]);
    t.find(&third, "", expected.collect());

    // A new query searches everything from its first page and stays with later pages.
    t.lookup();
    let found = t.find(&third, "PLUGIN_204", vec![row(204)]);
    t.lookup();
    t.unit(reload(204));
    t.run(&found, "204", &[], done("Plugin reload requested"));
    t.lookup();
    t.find(&view, "needle", vec![last]);
    t.lookup();
    let expected = (0..98).map(row).chain([more]).collect();
    let found = t.find(&third, "scm", expected);
    t.run(&found, "page:next", &[], list("Reload plugin…", "scm"));

    // The last page follows a list that shrank, and later searches see the new plugins.
    t.sessions = stocked();
    t.lookup();
    t.find(&third, "", vec![example(), status_bar()]);
}

#[test]
fn only_displayed_details_are_truncated() {
    let huge = "🔔 [value]\\\n".repeat(30_000);
    let mut t = Test::start();
    t.sessions = sessions(&[(3, info(EXAMPLE, &[("description", &huge)]))], &[3]);
    let found = t.listed("plugins", "Plugins…", vec![example()]);
    t.lookup();
    let actions = t.run(
        &found,
        "3",
        &[],
        menu(&format!("[plugin_3] {EXAMPLE}"), true),
    );
    let full = format!("{EXAMPLE}  \nTab: work  \n  \nConfiguration:  \ndescription: {huge}");
    let shown: String = full.chars().take(16_384).collect();
    let text = escape_literal(&format!(
        "{shown}\n\n[Details truncated; plugin configuration is unchanged.]"
    ));
    let view = detail_view(3, &text);
    view.validate().unwrap();
    t.lookup();
    t.run(&actions, "details", &[], view);

    let form = t.load_form();
    let configuration = t.configuration(&form);
    let found = t.find(&configuration, "", vec![add_entry()]);
    let add = t.run(&found, "add", &[], entry_view(None));
    let configuration = t.save(&add, "description", &huge);
    let preview: String = single_line(&huge).chars().take(256).collect();
    let id = r#"["description"]"#;
    let found = t.find(
        &configuration,
        "",
        vec![add_entry(), item(id, "description", &preview)],
    );
    // A form cannot hold this much text. It refuses instead of cutting the value.
    t.fails(&found, id, &[], "Palette display data exceeds 256 KiB");
    // The refused form had already used a handle for Remove entry and one for Save entry.
    t.next += 2;
    let command = load(
        "example",
        &[("description", &huge)],
        false,
        Some("/current/雪"),
    );
    t.loads(&form, &[("location", "example")], command);

    let long = "🔔 [value]\\\n".repeat(10_000);
    t.save(&add, "long", &long);
    let second = item(r#"["long"]"#, "long", &preview);
    let found = t.find(&configuration, "long", vec![second]);
    let edit = entry_view(Some(("long", &long)));
    t.run(&found, r#"["long"]"#, &[], edit);
}

#[test]
fn details_stay_below_the_reply_limit_at_the_worst_expansion() {
    let session = SessionInfo::default();
    let text = details(
        &session,
        PluginId::new(3),
        &info(&"\n".repeat(DETAIL_CHARS + 1), &[]),
    );
    assert!(text.contains("Details truncated"));
    detail_view(3, &text).validate().unwrap();
}

#[test]
fn closing_needs_confirmation_of_an_unchanged_plugin() {
    let mut t = Test::start();
    let found = t.listed("close", "Close plugin…", vec![example(), status_bar()]);
    t.lookup();
    let confirmation = t.run(&found, "3", &[], close_view(3, EXAMPLE));
    for changed in [
        info("file:/changed.scm", &[("theme", "dark")]),
        info(EXAMPLE, &[("theme", "light")]),
    ] {
        t.sessions = sessions(&[(3, changed)], &[3]);
        t.lookup();
        t.fails(&confirmation, "", &[], "Plugin changed; select it again");
    }
    t.sessions = stocked();
    t.lookup();
    t.unit(close(3));
    t.run(&confirmation, "", &[], done("Plugin close requested"));
}

#[test]
fn instances_of_one_location_stay_distinct() {
    let mut t = Test::start();
    let instances = [
        (5, info(EXAMPLE, &[("name", "first")])),
        (6, info(EXAMPLE, &[("name", "second")])),
    ];
    t.sessions = sessions(&instances, &[5, 6]);
    let label = |id| format!("[plugin_{id}] {EXAMPLE}");
    let rows = || {
        vec![
            item("5", &label(5), "Tab: work"),
            item("6", &label(6), "Tab: work"),
        ]
    };
    let found = t.listed("plugins", "Plugins…", rows());
    for (id, name) in [(5, "first"), (6, "second")] {
        t.lookup();
        let actions = t.run(&found, &id.to_string(), &[], menu(&label(id), true));
        t.lookup();
        let text = escape_literal(&format!(
            "{EXAMPLE}  \nTab: work  \n  \nConfiguration:  \nname: {name}"
        ));
        t.run(&actions, "details", &[], detail_view(id, &text));
        t.lookup();
        t.unit(focus(id));
        t.run(&actions, "focus", &[], done("Plugin focus requested"));
        t.lookup();
        t.unit(reload(id));
        t.run(&actions, "reload", &[], done("Plugin reload requested"));
    }
    t.lookup();
    let actions = t.run(&found, "6", &[], menu(&label(6), true));
    t.lookup();
    let confirmation = t.run(&actions, "close", &[], close_view(6, EXAMPLE));
    t.lookup();
    t.unit(close(6));
    t.run(&confirmation, "", &[], done("Plugin close requested"));
}

#[test]
fn removed_plugins_are_refused_before_every_operation() {
    let mut t = Test::start();
    let found = t.listed("plugins", "Plugins…", vec![example(), status_bar()]);
    t.lookup();
    let label = format!("[plugin_3] {EXAMPLE}");
    let actions = t.run(&found, "3", &[], menu(&label, true));
    t.lookup();
    let confirmation = t.run(&actions, "close", &[], close_view(3, EXAMPLE));

    t.sessions = sessions(&[(20, info("yinz:status-bar", &[]))], &[]);
    t.lookup();
    t.fails(&found, "3", &[], GONE);
    for id in ["focus", "reload", "close", "details"] {
        t.lookup();
        t.fails(&actions, id, &[], GONE);
    }
    t.lookup();
    t.fails(&confirmation, "", &[], GONE);
}

#[test]
fn host_failures_show_bare_text_without_retrying() {
    let mut t = Test::start();
    let found = t.listed("plugins", "Plugins…", vec![example(), status_bar()]);
    t.lookup();
    let label = format!("[plugin_3] {EXAMPLE}");
    let actions = t.run(&found, "3", &[], menu(&label, true));
    t.lookup();
    let confirmation = t.run(&actions, "close", &[], close_view(3, EXAMPLE));
    let form = t.load_form();
    for (view, id, command) in [
        (&actions, "focus", focus(3)),
        (&actions, "reload", reload(3)),
        (&confirmation, "", close(3)),
    ] {
        t.lookup();
        t.refuse(command, "plugin thread unavailable");
        t.fails(view, id, &[], "plugin thread unavailable");
        t.refuse(C::GetSessionList, "session list unavailable");
        t.fails(view, id, &[], "session list unavailable");
    }
    t.cwd("/here");
    t.refuse(
        load("example", &[], false, Some("/here")),
        "unknown plugin alias",
    );
    t.fails(
        &form,
        "",
        &[("location", "example")],
        "unknown plugin alias",
    );

    let view = t.open("plugins", "Plugins…");
    t.refuse(C::GetSessionList, "session list unavailable");
    t.expect_result(Err("session list unavailable".into()));
    t.discover(Some(handle(&view, "")), "");
    t.sessions.live_sessions.truncate(1);
    t.lookup();
    t.expect_result(Err("Current session is no longer available".into()));
    t.discover(Some(handle(&view, "")), "");
}

#[test]
fn configuration_entries_are_added_renamed_and_removed() {
    let mut t = Test::start();
    let form = t.load_form();
    let values = [("location", "example"), ("placement", "Background")];
    let title = "Plugin configuration";
    let configuration = t.run(&form, "configuration", &values, list(title, ""));
    let found = t.find(&configuration, "", vec![add_entry()]);
    let add = t.run(&found, "add", &[], entry_view(None));
    let configured = t.save(&add, "theme", "dark\nmode");
    let theme = item(r#"["theme"]"#, "theme", "dark mode");
    let found = t.find(&configured, "", vec![add_entry(), theme.clone()]);
    // Search covers the value.
    t.find(&configured, "mode", vec![theme]);
    let edit = t.run(
        &found,
        r#"["theme"]"#,
        &[],
        entry_view(Some(("theme", "dark\nmode"))),
    );
    t.save(&edit, "renamed", "light");
    let taken = [("key", "renamed"), ("value", "overwrite")];
    let reason = "This configuration key already exists";
    t.fails(&add, "", &taken, reason);
    let command = load(
        "example",
        &[("renamed", "light")],
        true,
        Some("/current/雪"),
    );
    t.loads(&form, &values, command);

    let renamed = item(r#"["renamed"]"#, "renamed", "light");
    let found = t.find(&configured, "", vec![add_entry(), renamed]);
    let edit = t.run(
        &found,
        r#"["renamed"]"#,
        &[],
        entry_view(Some(("renamed", "light"))),
    );
    // Renaming onto another entry keeps both.
    t.save(&add, "other", "kept");
    t.fails(&edit, "", &[("key", "other"), ("value", "lost")], reason);
    let command = load(
        "example",
        &[("other", "kept"), ("renamed", "light")],
        false,
        Some("/current/雪"),
    );
    t.loads(&form, &[("location", "example")], command);
    t.run(&edit, "remove", &[], list(title, ""));
    let command = load(
        "file:/plugin.scm",
        &[("other", "kept")],
        false,
        Some("/current/雪"),
    );
    let values = [
        ("location", "file:/plugin.scm"),
        ("placement", "Foreground"),
    ];
    t.loads(&form, &values, command);
}

#[test]
fn unprintable_keys_stay_visible_and_editable() {
    let mut t = Test::start();
    let form = t.load_form();
    let configuration = t.configuration(&form);
    let found = t.find(&configuration, "", vec![add_entry()]);
    let add = t.run(&found, "add", &[], entry_view(None));
    for (key, label, id) in [
        ("", "(empty key)", r#"[""]"#.to_owned()),
        (" \t\n", "(blank key)", r#"[" \t\n"]"#.into()),
        ("\u{2003}", "(blank key)", "[\"\u{2003}\"]".into()),
        (
            &format!("{}hidden", " ".repeat(180)),
            "(blank key)",
            format!("[\"{}hidden\"]", " ".repeat(180)),
        ),
    ] {
        let value = format!("value for {}", key.len());
        t.save(&add, key, &value);
        let found = t.find(
            &configuration,
            "",
            vec![add_entry(), item(&id, label, &value)],
        );
        let edit = t.run(&found, &id, &[], entry_view(Some((key, &value))));
        t.save(&edit, key, "edited\nvalue");
        let command = load(
            "example",
            &[(key, "edited\nvalue")],
            false,
            Some("/current/雪"),
        );
        t.loads(&form, &[("location", "example")], command);
        let found = t.find(
            &configuration,
            "",
            vec![add_entry(), item(&id, label, "edited value")],
        );
        let edit = t.run(&found, &id, &[], entry_view(Some((key, "edited\nvalue"))));
        t.run(&edit, "remove", &[], list("Plugin configuration", ""));
        t.find(&configuration, "", vec![add_entry()]);
    }
}

#[test]
fn control_characters_never_make_an_entry_id_invalid() {
    for key in ["\u{1b}", "\u{7f}", "\u{9b}", "\r"] {
        let id = key_id(key);
        assert!(!id.chars().any(char::is_control), "{id:?}");
        assert_eq!(serde_json::from_str::<Vec<String>>(&id).unwrap(), [key]);
    }
}

#[test]
fn file_picker_keeps_form_values_and_encodes_absolute_paths() {
    let mut t = Test::start();
    let form = t.load_form();
    let values = [("location", "example"), ("placement", "Background")];
    let file = t.run(&form, "file", &values, load_view(true, "", "Background"));
    let before = [
        ("location", "/tmp/original.scm"),
        ("placement", "Background"),
    ];
    for selected in [Some("/tmp/plugin#?%.scm"), None] {
        let request = t.pick(Some("/tmp/"), None);
        t.send(handle(&file, "browse:location"), &before);
        let after = [
            ("location", selected.unwrap_or("/tmp/original.scm")),
            ("placement", "Background"),
        ];
        let expected = Reply::Fields {
            values: strings(&after),
        };
        t.picked(request, Ok(selected.map(String::from)), Ok(expected));
    }
    for (path, url) in [
        ("/tmp/plugin#?%.scm", "file:/tmp/plugin%23%3F%25.scm"),
        ("relative#?%.scm", "file:relative#?%.scm"),
        ("~/plugin#?%.scm", "file:~/plugin#?%.scm"),
    ] {
        let command = load(url, &[], true, Some("/current/雪"));
        let values = [("location", path), ("placement", "Background")];
        t.loads(&file, &values, command);
    }
}

#[test]
fn picker_failures_show_the_host_text_and_leave_the_form_usable() {
    let mut t = Test::start();
    let form = t.load_form();
    let file = t.file_form(&form);
    let values = [("location", "/tmp/a.scm"), ("placement", "Foreground")];

    let busy = "picker is busy for this client";
    let request_id = t.pick(Some("/tmp/"), Some(busy));
    t.suspend(false);
    t.expect_result(Err(busy.into()));
    let timeout = false;
    let cancel = C::Pick(PickCommand::Cancel {
        request_id,
        timeout,
    });
    t.host(cancel, T::Pick(None));
    t.unit(C::Unsubscribe([EventType::PickResult].into()));
    t.send(handle(&file, "browse:location"), &values);

    let request = t.pick(Some("/tmp/"), None);
    t.send(handle(&file, "browse:location"), &values);
    let unloaded = "picker or caller was unloaded or reloaded";
    t.picked(request, Err(unloaded.into()), Err(unloaded.into()));

    let command = load("file:/tmp/a.scm", &[], false, Some("/current/雪"));
    t.loads(&file, &values, command);
}

#[test]
fn loading_resolves_against_the_terminal_directory_or_refuses() {
    let mut t = Test::start();
    let form = t.load_form();
    let file = t.file_form(&form);
    for (view, url) in [(&form, "./plugin.scm"), (&file, "file:./plugin.scm")] {
        let location = [("location", "./plugin.scm")];
        for blank in [vec![], vec![("location", " \t")]] {
            t.fails(view, "", &blank, "Enter a plugin location");
        }
        t.refuse(directory(), "pane disappeared");
        t.fails(view, "", &location, "pane disappeared");
        t.cwd("");
        let reason = "The terminal's current directory is unavailable";
        t.fails(view, "", &location, reason);
        for placement in ["Foreground", "Background"] {
            let background = placement == "Background";
            let command = load(url, &[], background, Some("/current/雪"));
            let values = [location[0], ("placement", placement)];
            t.loads(view, &values, command);
        }
    }
}

#[test]
fn loading_from_a_plugin_pane_sends_no_directory() {
    let mut t = Test::start();
    t.pane = PaneId::Plugin(PluginId::new(27));
    let form = t.load_form();
    let file = t.file_form(&form);
    for (view, url) in [(&form, "example"), (&file, "file:example")] {
        t.unit(load(url, &[], false, None));
        let values = [("location", "example")];
        t.run(view, "", &values, done("Plugin load requested"));
    }
}

#[test]
fn load_forms_keep_separate_drafts_and_dismissed_forms_cannot_load() {
    let mut t = Test::start();
    let form = t.load_form();
    let configuration = t.configuration(&form);
    let found = t.find(&configuration, "", vec![add_entry()]);
    let add = t.run(&found, "add", &[], entry_view(None));
    t.save(&add, "private", "draft");
    let other = t.load_form();
    let command = load("other", &[], false, Some("/current/雪"));
    t.loads(&other, &[("location", "other")], command);
    // The file form shares the draft of the form that opened it.
    let file = t.file_form(&form);
    let command = load(
        "file:a.scm",
        &[("private", "draft")],
        false,
        Some("/current/雪"),
    );
    t.loads(&file, &[("location", "a.scm")], command);

    let dismiss = Message::Dismiss { opening: 1 };
    t.harness.palette(actor(1), dismiss).unwrap();
    for view in [&form, &file, &other] {
        t.fails(view, "", &[("location", "unexpected")], UNAVAILABLE);
    }
}

#[test]
fn clients_run_their_own_handles_as_themselves() {
    let mut t = Test::start();
    let form = t.load_form();
    let configuration = t.configuration(&form);
    let found = t.find(&configuration, "", vec![add_entry()]);
    let add = t.run(&found, "add", &[], entry_view(None));
    t.save(&add, "private", "first");
    let listed = t.listed("reload", "Reload plugin…", vec![example(), status_bar()]);

    t.actor = actor(2);
    t.pane = PaneId::Terminal(TerminalId::new(9));
    for (view, id) in [(&form, ""), (&add, ""), (&listed, "3")] {
        t.fails(view, id, &[("location", "stolen")], UNAVAILABLE);
    }
    let second = t.load_form();
    let pane_id = t.pane;
    t.host(C::GetPaneCwd { pane_id }, T::String("/second".into()));
    t.unit(load("second", &[], false, Some("/second")));
    let values = [("location", "second")];
    t.run(&second, "", &values, done("Plugin load requested"));
    let listed_second = t.listed("reload", "Reload plugin…", vec![example(), status_bar()]);
    t.lookup();
    t.unit(reload(20));
    t.run(&listed_second, "20", &[], done("Plugin reload requested"));

    t.actor = actor(1);
    t.pane = TERMINAL;
    t.fails(&second, "", &values, UNAVAILABLE);
    let command = load("first", &[("private", "first")], false, Some("/current/雪"));
    t.loads(&form, &[("location", "first")], command);
    t.lookup();
    t.unit(reload(3));
    t.run(&listed, "3", &[], done("Plugin reload requested"));
}
