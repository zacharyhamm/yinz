use super::*;
use crate::project_store_tests::{
    apply, archived, cache, database, declaration, detail, fetch, import_writes, markers,
    payload_only, prompt, put, registry, timeline, Script,
};
use agent_proto::agents::rows;
use project_data::store::{self, Backend, Local};
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        data::PluginIds,
        internal_ids::ClientId,
        plugin_data::{DataWatchHandle, FetchRequest, Mutation, Pred, WatchMode, REV_ABSENT},
    },
    v1::Finished,
    Actor,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};
const HOST: &str = "local";
const SERVICE: u32 = 9;
const NOW: i64 = 1_000_000;

fn watched() -> FetchRequest {
    store::project_list_request()
}

fn unit_reply() -> TypedReply {
    TypedReply::Unit(())
}

fn timer() -> PluginCommand {
    PluginCommand::SetTimeout(FractionalSeconds::new(5.0))
}

fn subscribe_agents() -> PluginCommand {
    PluginCommand::MessageToPlugin(service_api::subscribe(None))
}

fn resolve() -> PluginCommand {
    PluginCommand::GetPluginIdsForUrl("yinz:agent-service".into())
}

/// The context of these projects: name, remote or folder, and panes.
fn publish(projects: &[(&str, &str, &[u32])]) -> PluginCommand {
    let mut panes: Vec<_> = projects
        .iter()
        .flat_map(|(name, _, panes)| panes.iter().map(move |pane| (*pane, name.to_string())))
        .collect();
    panes.sort();
    PluginCommand::SetProjectContext(
        projects.iter().map(|(name, ..)| name.to_string()).collect(),
        panes
            .into_iter()
            .map(|(id, name)| (PaneId::Terminal(TerminalId::new(id)), name))
            .collect(),
        projects
            .iter()
            .map(|(name, root, _)| (name.to_string(), root.to_string()))
            .collect(),
    )
}

fn tabs(names: &[(u64, &str)]) -> PluginCommand {
    PluginCommand::SetTabProjects(
        names
            .iter()
            .map(|(tab, name)| {
                (
                    serde_json::from_value(json!(tab)).unwrap(),
                    name.to_string(),
                )
            })
            .collect(),
    )
}

fn plugin_source(id: u32) -> PipeSource {
    PipeSource::Plugin(PluginId::new(id))
}

fn message(source: PipeSource, name: &str, payload: Option<String>) -> PipeMessage {
    PipeMessage {
        source,
        name: name.into(),
        payload,
        args: BTreeMap::new(),
        is_private: false,
        pane_id: None,
        call: None,
    }
}

fn hello(source: u32) -> PipeMessage {
    message(plugin_source(source), AGENT_HELLO, None)
}

fn snapshot(source: u32, seq: u64, reply: &Value) -> PipeMessage {
    let mut message = message(
        plugin_source(source),
        AGENT_SNAPSHOT,
        Some(reply.to_string()),
    );
    message.args.insert("seq".into(), seq.to_string());
    message
}

/// One pane in tab 1, in a checkout at `root`.
fn pane_in(root: &str, command: &str) -> Value {
    json!({
        "panes": [{"pane_id": 2, "title": "pane", "command": command, "cwd": root,
            "status": "Running", "tab": [1, "old"]}],
        "activity": {},
        "yinz_session_name": "main",
        "repositories": {root: {"root": root, "common_dir": format!("{root}/.git")}},
    })
}

fn agent_in(root: &str) -> Value {
    pane_in(root, "claude")
}

struct Rig {
    plugin: Harness<ProjectStorePlugin>,
    db: Local,
}

impl Rig {
    fn unloaded(db: Local) -> Self {
        let plugin = ProjectStorePlugin::with_clock(|| NOW);
        Self {
            plugin: Harness::start(plugin, parent()).unwrap(),
            db,
        }
    }

    /// Loaded on this machine, after an earlier start did the legacy import.
    fn new() -> Self {
        Self::over(database())
    }

    fn over(db: Local) -> Self {
        db.apply(vec![store::import_marker_mutation(
            &HostId::new(HOST),
            "projects",
        )])
        .unwrap();
        let mut pages = Script::new();
        let saved = projects::from_rows(&read_all(&db, &mut pages));
        let saved: Vec<_> = saved
            .values()
            .map(|project| {
                let source = project.remote.as_ref().unwrap_or(&project.root);
                (project.name.as_str(), source.as_str(), &[][..])
            })
            .collect();
        let mut rig = Self::unloaded(db);
        let mut script = rig.startup();
        script.read(&rig.db, markers(HOST));
        let watched = rig.watch_reply();
        let truncated = matches!(&watched, TypedReply::DataWatch(handle) if handle.rows.truncated);
        script.send(watch(), watched);
        if truncated {
            script.append(pages);
        }
        script.send(publish(&saved), unit_reply());
        script.send(subscribe_agents(), unit_reply());
        rig.load(script);
        rig
    }

    /// Everything that load sends before the legacy import.
    fn startup(&self) -> Script {
        let mut script = Script::new();
        script.send(
            PluginCommand::Subscribe([EventType::AgentProvidersChanged].into()),
            unit_reply(),
        );
        script.send(
            PluginCommand::GetAgentProviders,
            TypedReply::AgentProviders(vec![]),
        );
        script.send(
            PluginCommand::GetPluginIds,
            TypedReply::PluginIds(identity()),
        );
        for def in store::shared_defs() {
            let schema = self.db.define(&def).unwrap();
            script.send(declaration(def), TypedReply::DataSchema(schema));
        }
        script.send(
            PluginCommand::Subscribe([EventType::Timer].into()),
            unit_reply(),
        );
        script.send(timer(), unit_reply());
        script
    }

    fn watch_reply(&self) -> TypedReply {
        TypedReply::DataWatch(DataWatchHandle {
            watch_id: DataWatchId::new(7),
            rows: self.db.fetch(&watched()).unwrap(),
        })
    }

    fn load(&mut self, script: Script) -> String {
        self.turn(script, |plugin| plugin.load(CLIENT, BTreeMap::new(), false))
    }

    /// Run one delivery that sends exactly these commands, and return what it logged.
    fn turn(
        &mut self,
        script: Script,
        deliver: impl FnOnce(&mut Harness<ProjectStorePlugin>) -> Result<Finished, Error>,
    ) -> String {
        script.queue(&mut self.plugin);
        let finished = deliver(&mut self.plugin).unwrap_or_else(|error| {
            let sent = &self.plugin.commands().last().unwrap().decoded;
            panic!("{error}\nsent {sent:?}");
        });
        self.plugin.verify().unwrap();
        assert!(!finished.render_requested, "the service has no pane");
        serde_json::to_value(finished.diagnostics)
            .unwrap()
            .to_string()
    }

    fn pipe(&mut self, message: PipeMessage, script: Script) -> String {
        self.turn(script, |plugin| plugin.pipe(CLIENT, message))
    }

    fn update(&mut self, event: Event, script: Script) -> String {
        self.turn(script, |plugin| plugin.update(CLIENT, event))
    }

    /// The timer fires, sends these commands and is set again.
    fn tick(&mut self, mut script: Script) -> String {
        script.send(timer(), unit_reply());
        self.update(Event::Timer(FractionalSeconds::new(5.0)), script)
    }

    fn changed(&mut self, watch: u64, script: Script) -> String {
        let rows = self.db.fetch(&watched()).unwrap();
        let event = Event::PluginDataChanged {
            watch_id: DataWatchId::new(watch),
            truncated: rows.truncated,
            rows,
        };
        self.update(event, script)
    }

    /// The first snapshot from a service, which the plugin has to look up.
    fn first_snapshot(&mut self, reply: &Value, after: Script) -> String {
        let mut script = Script::new();
        script.send(resolve(), TypedReply::Plugins(vec![PluginId::new(SERVICE)]));
        script.append(after);
        self.pipe(snapshot(SERVICE, 1, reply), script)
    }

    /// Discovery reads the registry. The caller may edit it before the returned writes apply.
    fn discovery(&self, script: &mut Script, root: &str) -> Vec<Mutation> {
        let rows = script.read(&self.db, registry());
        let repository = Repository {
            common_dir: Some(format!("{root}/.git")),
            ..Repository::folder(root)
        };
        projects::plan_discovery(&rows, &[repository]).unwrap().1
    }

    /// Send a CLI request and check its whole answer, which must also let the caller go.
    fn cli(&mut self, name: &str, payload: &str, mut script: Script, expected: &str) -> String {
        script.send(
            PluginCommand::CliPipeOutput("caller".into(), format!("{expected}\n")),
            unit_reply(),
        );
        script.send(
            PluginCommand::UnblockCliPipeInput("caller".into()),
            unit_reply(),
        );
        self.pipe(
            message(
                PipeSource::Cli("caller".into()),
                name,
                Some(payload.to_owned()),
            ),
            script,
        )
    }

    fn structured(
        &mut self,
        name: &str,
        op: &str,
        args: Value,
        script: Script,
        mut expected: Value,
    ) {
        expected.sort_all_objects();
        let payload = json!({"op": op, "args": args, "structured_reply": true});
        self.cli(name, &payload.to_string(), script, &expected.to_string());
    }

    fn projects(&self) -> Vec<(String, String)> {
        projects::from_rows(&self.db.fetch(&registry()).unwrap())
            .into_values()
            .map(|project| (project.name, project.root))
            .collect()
    }
}

fn watch() -> PluginCommand {
    PluginCommand::DataWatch {
        request: watched().in_namespace(store::SHARED),
        mode: WatchMode::Rows,
    }
}

fn identity() -> PluginIds {
    serde_json::from_value(
        json!({"plugin_id": 1, "client_id": ClientId::new(1), "yinz_pid": 12,
        "initial_cwd": "/work", "hostname": "host", "host_id": HOST, "max_session_name_bytes": 80}),
    )
    .unwrap()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(name, root)| (name.to_string(), root.to_string()))
        .collect()
}

// ---------------------------------------------------------------------------
// Startup
// ---------------------------------------------------------------------------

#[test]
fn a_first_start_records_the_import_and_a_restart_keeps_everything() {
    let mut rig = Rig::unloaded(database());
    rig.db.apply(vec![put("saved", "/saved")]).unwrap();
    let mut script = rig.startup();
    script.read(&rig.db, markers(HOST));
    script.cached(&[]);
    script.apply(&rig.db, import_writes(HOST, []));
    script.send(watch(), rig.watch_reply());
    script.send(publish(&[("saved", "/saved", &[])]), unit_reply());
    script.send(subscribe_agents(), unit_reply());
    assert!(!rig.load(script).contains("project-store"));
    let recorded = rig.db.fetch(&markers(HOST)).unwrap();
    assert_eq!(recorded.len(), 1);

    let rig = Rig::over(rig.db);
    assert_eq!(rig.projects(), pairs(&[("saved", "/saved")]));
    assert_eq!(rig.db.fetch(&markers(HOST)).unwrap().len(), 1);
}

#[test]
fn a_failed_import_or_watch_is_logged_and_the_service_still_answers() {
    let mut rig = Rig::unloaded(database());
    let mut script = rig.startup();
    script.read(&rig.db, markers(HOST));
    script.deny(cache(), "cache denied");
    script.deny(watch(), "watch denied");
    script.send(subscribe_agents(), unit_reply());
    let log = rig.load(script);
    assert!(log.contains("cache denied"), "{log}");
    assert!(log.contains("watch denied"), "{log}");
    assert!(rig.db.fetch(&markers(HOST)).unwrap().is_empty());

    let mut script = Script::new();
    script.read(&rig.db, registry());
    rig.structured(
        QUERY,
        "project_list",
        json!({}),
        script,
        json!({"ok": true, "data": {"live": null, "projects": []}}),
    );
}

// ---------------------------------------------------------------------------
// The agent service
// ---------------------------------------------------------------------------

#[test]
fn snapshots_wait_for_the_service_to_be_found() {
    let mut rig = Rig::new();
    // The service can send before the session lists it, and two services are ambiguous.
    for ids in [vec![], vec![PluginId::new(SERVICE), PluginId::new(8)]] {
        let mut script = Script::new();
        script.send(resolve(), TypedReply::Plugins(ids));
        rig.pipe(snapshot(SERVICE, 1, &agent_in("/early")), script);
    }
    let mut script = Script::new();
    script.send(resolve(), TypedReply::Plugins(vec![PluginId::new(SERVICE)]));
    script.send(subscribe_agents(), unit_reply());
    rig.pipe(hello(SERVICE), script);
    assert_eq!(rig.projects(), []);

    let mut script = Script::new();
    let writes = rig.discovery(&mut script, "/work");
    script.apply(&rig.db, writes);
    script.send(publish(&[("work", "/work", &[2])]), unit_reply());
    script.send(tabs(&[(1, "work")]), unit_reply());
    rig.pipe(snapshot(SERVICE, 1, &agent_in("/work")), script);
    assert_eq!(rig.projects(), pairs(&[("work", "/work")]));
}

#[test]
fn a_restarted_or_replaced_service_starts_a_new_sequence() {
    let mut rig = Rig::over({
        let db = database();
        db.apply(vec![put("work", "/work")]).unwrap();
        db
    });
    let shell = pane_in("/work", "sh");
    let mut script = Script::new();
    script.read(&rig.db, registry());
    script.send(publish(&[("work", "/work", &[2])]), unit_reply());
    script.send(tabs(&[(1, "work")]), unit_reply());
    rig.first_snapshot(&shell, script);

    let accepted = |rig: &Rig| {
        let mut script = Script::new();
        script.read(&rig.db, registry());
        script
    };
    for stale in [0, 1] {
        rig.pipe(snapshot(SERVICE, stale, &shell), Script::new());
    }
    // A snapshot that cannot be read does not use up its number.
    rig.pipe(snapshot(SERVICE, 5, &json!("bad")), Script::new());
    let script = accepted(&rig);
    rig.pipe(snapshot(SERVICE, 2, &shell), script);

    let mut script = Script::new();
    script.send(subscribe_agents(), unit_reply());
    rig.pipe(hello(SERVICE), script);
    let script = accepted(&rig);
    rig.pipe(snapshot(SERVICE, 1, &shell), script);

    let mut script = Script::new();
    script.send(resolve(), TypedReply::Plugins(vec![PluginId::new(43)]));
    script.append(accepted(&rig));
    rig.pipe(snapshot(43, 1, &shell), script);
    // The old service is no longer the one the session names.
    let mut script = Script::new();
    script.send(resolve(), TypedReply::Plugins(vec![PluginId::new(43)]));
    rig.pipe(snapshot(SERVICE, 100, &shell), script);
}

#[test]
fn unusable_snapshots_keep_the_last_panes() {
    let mut rig = Rig::new();
    let mut script = Script::new();
    script.read(&rig.db, registry());
    script.send(tabs(&[(1, "work")]), unit_reply());
    rig.first_snapshot(&pane_in("/work", "assistant"), script);

    let mut unnumbered = snapshot(SERVICE, 0, &agent_in("/unnumbered"));
    unnumbered.args.clear();
    rig.pipe(unnumbered, Script::new());
    // One byte or more over the limit on a pipe payload.
    const LIMIT: usize = 64 * 1024 * 1024;
    let mut oversized = agent_in("/oversized");
    oversized["padding"] = "x".repeat(LIMIT).into();
    rig.pipe(snapshot(SERVICE, 2, &oversized), Script::new());
    // A reply without panes is news about something else, but it uses its number.
    let mut without_panes = agent_in("/unlisted");
    without_panes["panes"] = Value::Null;
    rig.pipe(snapshot(SERVICE, 3, &without_panes), Script::new());
    rig.pipe(snapshot(SERVICE, 3, &agent_in("/reused")), Script::new());

    let provider = AgentProvider {
        kind: "assistant".into(),
        executable: "assistant".into(),
        ..AgentProvider::default()
    };
    let mut script = Script::new();
    let writes = rig.discovery(&mut script, "/work");
    script.apply(&rig.db, writes);
    script.send(publish(&[("work", "/work", &[2])]), unit_reply());
    rig.update(Event::AgentProvidersChanged(vec![provider]), script);
    assert_eq!(rig.projects(), pairs(&[("work", "/work")]));
}

#[test]
fn snapshots_from_other_senders_change_nothing() {
    let mut rig = Rig::new();
    let mut forged = snapshot(8, 1, &agent_in("/forged"));
    let mut script = Script::new();
    script.send(resolve(), TypedReply::Plugins(vec![PluginId::new(SERVICE)]));
    rig.pipe(forged.clone(), script);
    for source in [PipeSource::Cli("forged".into()), PipeSource::Keybind] {
        forged.source = source;
        rig.pipe(forged.clone(), Script::new());
    }
    assert_eq!(rig.projects(), []);
}

#[test]
fn a_new_provider_can_turn_a_shell_into_an_agent() {
    let mut rig = Rig::new();
    let mut script = Script::new();
    script.read(&rig.db, registry());
    script.send(tabs(&[(1, "work")]), unit_reply());
    rig.first_snapshot(&pane_in("/work", "assistant --run"), script);
    assert_eq!(rig.projects(), []);

    let provider = AgentProvider {
        kind: "assistant".into(),
        executable: "assistant".into(),
        ..AgentProvider::default()
    };
    let mut script = Script::new();
    let writes = rig.discovery(&mut script, "/work");
    script.apply(&rig.db, writes);
    script.send(publish(&[("work", "/work", &[2])]), unit_reply());
    rig.update(Event::AgentProvidersChanged(vec![provider]), script);
    assert_eq!(rig.projects(), pairs(&[("work", "/work")]));
}

// ---------------------------------------------------------------------------
// Discovery and publication failures
// ---------------------------------------------------------------------------

#[test]
fn a_failed_read_keeps_the_published_context_until_a_retry_succeeds() {
    let mut rig = Rig::new();
    let mut script = Script::new();
    script.deny(fetch(registry()), "busy");
    let log = rig.first_snapshot(&agent_in("/work"), script);
    assert!(log.contains("busy"), "{log}");

    let mut script = Script::new();
    let writes = rig.discovery(&mut script, "/work");
    script.apply(&rig.db, writes);
    script.send(publish(&[("work", "/work", &[2])]), unit_reply());
    script.send(tabs(&[(1, "work")]), unit_reply());
    rig.tick(script);
    rig.tick(Script::new());
}

/// Rows that another writer adopted or added while discovery was deciding.
#[test]
fn a_conflict_keeps_the_context_and_discovers_again_from_fresh_rows() {
    for (edit, stored, published) in [
        (
            put("src", "/work/agent/src"),
            pairs(&[("agent", "/work/agent"), ("src", "/work/agent/src")]),
            publish(&[
                ("agent", "/work/agent", &[2]),
                ("src", "/work/agent/src", &[]),
            ]),
        ),
        (
            put("mine", "/work/agent"),
            pairs(&[("mine", "/work/agent"), ("src", "/work/agent/src")]),
            publish(&[
                ("mine", "/work/agent", &[2]),
                ("src", "/work/agent/src", &[]),
            ]),
        ),
    ] {
        for by_watch in [false, true] {
            let db = database();
            let mut src = projects::validate("src", "/work/agent/src").unwrap();
            src.discovered = true;
            src.common_dir = Some("/work/agent/src/.git".into());
            db.apply(vec![projects::to_mutation(&src)]).unwrap();
            let mut rig = Rig::over(db);

            let mut script = Script::new();
            let writes = rig.discovery(&mut script, "/work/agent");
            rig.db.apply(vec![edit.clone()]).unwrap();
            let edited = rig.db.fetch(&registry()).unwrap();
            script.apply(&rig.db, writes);
            let log = rig.first_snapshot(&agent_in("/work/agent"), script);
            assert!(log.contains("will retry"), "{log}");
            assert_eq!(rig.db.fetch(&registry()).unwrap(), edited);

            let mut script = Script::new();
            let writes = rig.discovery(&mut script, "/work/agent");
            script.apply(&rig.db, writes);
            script.send(published.clone(), unit_reply());
            let name = &stored[0].0;
            script.send(tabs(&[(1, name)]), unit_reply());
            if by_watch {
                rig.changed(7, script);
            } else {
                rig.tick(script);
            }
            assert_eq!(rig.projects(), stored);
            rig.tick(Script::new());
        }
    }
}

#[test]
fn a_write_that_fails_otherwise_still_publishes_what_was_found() {
    let mut rig = Rig::new();
    let mut script = Script::new();
    let writes = rig.discovery(&mut script, "/work");
    script.deny(apply(writes), "disk full");
    script.send(publish(&[("work", "/work", &[2])]), unit_reply());
    script.send(tabs(&[(1, "work")]), unit_reply());
    let log = rig.first_snapshot(&agent_in("/work"), script);
    assert!(log.contains("could not save"), "{log}");
    assert!(log.contains("disk full"), "{log}");
    assert_eq!(rig.projects(), []);

    // The timer does not repeat the write. The next snapshot does, and finds names to change.
    rig.tick(Script::new());
    let mut script = Script::new();
    let writes = rig.discovery(&mut script, "/moved");
    script.deny(apply(writes), "disk full");
    script.send(publish(&[("moved", "/moved", &[2])]), unit_reply());
    script.send(tabs(&[(1, "moved")]), unit_reply());
    rig.pipe(snapshot(SERVICE, 2, &agent_in("/moved")), script);

    let mut script = Script::new();
    let writes = rig.discovery(&mut script, "/moved");
    script.apply(&rig.db, writes);
    rig.pipe(snapshot(SERVICE, 3, &agent_in("/moved")), script);
    assert_eq!(rig.projects(), pairs(&[("moved", "/moved")]));
}

#[test]
fn only_the_refused_part_of_a_publication_is_sent_again() {
    let db = database();
    db.apply(vec![put("work", "/work")]).unwrap();
    let mut rig = Rig::over(db);
    let context = publish(&[("work", "/work", &[2])]);
    let mut script = Script::new();
    script.read(&rig.db, registry());
    script.deny(context.clone(), "screen busy");
    rig.first_snapshot(&pane_in("/work", "sh"), script);

    let mut script = Script::new();
    script.read(&rig.db, registry());
    script.send(context, unit_reply());
    script.deny(tabs(&[(1, "work")]), "screen busy");
    rig.tick(script);

    let mut script = Script::new();
    script.read(&rig.db, registry());
    script.send(tabs(&[(1, "work")]), unit_reply());
    rig.tick(script);
    rig.tick(Script::new());
}

// ---------------------------------------------------------------------------
// Watches
// ---------------------------------------------------------------------------

#[test]
fn one_watch_result_publishes_every_edit_it_coalesced() {
    let mut rig = Rig::new();
    rig.db
        .apply(vec![put("first", "/first"), put("second", "/second")])
        .unwrap();
    rig.db
        .apply(vec![projects::delete_mutation("first")])
        .unwrap();
    rig.changed(8, Script::new());
    let mut script = Script::new();
    script.send(publish(&[("second", "/second", &[])]), unit_reply());
    rig.changed(7, script);
    rig.changed(7, Script::new());
}

#[test]
fn blank_remotes_fall_back_to_the_project_folder() {
    let mut rig = Rig::new();
    let mut project = projects::validate("notes", "/home/[notes]").unwrap();
    let mut last = None;
    for remote in [
        Some(" git@github.com:owner/雪.git "),
        None,
        Some(""),
        Some("  "),
    ] {
        project.remote = remote.map(str::to_owned);
        rig.db.apply(vec![projects::to_mutation(&project)]).unwrap();
        let source = remote
            .filter(|remote| !remote.trim().is_empty())
            .unwrap_or("/home/[notes]");
        let mut script = Script::new();
        if last != Some(source) {
            script.send(publish(&[("notes", source, &[])]), unit_reply());
        }
        rig.changed(7, script);
        last = Some(source);
    }
}

#[test]
fn a_truncated_watch_result_never_drops_projects() {
    let mut rig = Rig::new();
    let names: Vec<_> = (0..=1000).map(|n| format!("p{n:04}")).collect();
    rig.db
        .apply(names.iter().map(|name| put(name, "/shared")).collect())
        .unwrap();

    let mut script = Script::new();
    script.deny(fetch(registry()), "busy");
    rig.changed(7, script);

    let whole: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), "/shared", &[][..]))
        .collect();
    let mut script = Script::new();
    let page = script.read(&rig.db, registry());
    script.read(&rig.db, registry().after_id(page.next_cursor.unwrap()));
    script.send(publish(&whole), unit_reply());
    rig.tick(script);
    rig.tick(Script::new());
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

#[test]
fn plugins_get_no_answer_and_cannot_edit() {
    let mut rig = Rig::new();
    let edit = json!({"op": "project_remember", "args": {"name": "forged", "root": "/forged"},
        "request_id": "1", "structured_reply": true})
    .to_string();
    for (name, payload) in [
        (MUTATE, Some(edit.clone())),
        (QUERY, Some(json!({"op": "project_list"}).to_string())),
        (QUERY, None),
        ("arrange_panes_by_project", None),
        ("arrange_projects_snapshot", None),
    ] {
        rig.pipe(message(plugin_source(8), name, payload), Script::new());
    }
    // The end of a CLI caller's input is not a request either.
    rig.pipe(
        message(PipeSource::Cli("caller".into()), QUERY, None),
        Script::new(),
    );
    assert_eq!(rig.projects(), []);

    // A key binding may edit, but nothing waits for its answer.
    let mut script = Script::new();
    let rows = script.read(&rig.db, registry());
    let (_, writes) = projects::plan_remember(&rows, "forged", Some("/forged"), None).unwrap();
    script.apply(&rig.db, writes);
    rig.pipe(message(PipeSource::Keybind, MUTATE, Some(edit)), script);
    assert_eq!(rig.projects(), pairs(&[("forged", "/forged")]));
}

#[test]
fn malformed_requests_are_answered_without_reading_anything() {
    let mut rig = Rig::new();
    for payload in [
        "",
        "{",
        "null",
        "[\"project_list\",{}]",
        "{}",
        "{\"op\":1}",
        "{\"op\":\"project_list\",\"request_id\":7}",
        "{\"op\":\"project_list\",\"structured_reply\":null}",
        "{\"op\":\"project_list\",\"structured_reply\":\"yes\"}",
    ] {
        rig.cli(QUERY, payload, Script::new(), "could not parse query");
        rig.cli(MUTATE, payload, Script::new(), "could not parse mutation");
    }
    rig.cli(
        QUERY,
        "{\"op\":\"project_list\",\"args\":[]}",
        Script::new(),
        "query args must be an object",
    );
}

#[test]
fn every_refused_request_says_why() {
    let mut rig = Rig::over({
        let db = database();
        db.apply(vec![put("work", "/work"), put("other", "/other")])
            .unwrap();
        db
    });
    for (name, op, args, error) in [
        (QUERY, "bogus", json!({}), "unknown op bogus"),
        (
            QUERY,
            "agent_bogus",
            json!(null),
            "unknown archive operation agent_bogus",
        ),
        (
            QUERY,
            "agent_runs",
            json!({"project": " absent "}),
            "unknown project absent; use project-list",
        ),
        (
            QUERY,
            "agent_run",
            json!({"run_id": " "}),
            "run_id is required",
        ),
        (
            QUERY,
            "agent_predecessors",
            json!({"run_id": 1}),
            "run_id is required",
        ),
        (
            QUERY,
            "agent_history_search",
            json!({"query": "x", "regex": null}),
            "regex must be a boolean",
        ),
        (
            QUERY,
            "agent_history_search",
            json!({}),
            "query is required",
        ),
        (
            QUERY,
            "agent_history_search",
            json!({"query": " "}),
            "query is required",
        ),
        (MUTATE, "bogus", json!({}), "unknown op bogus"),
        (
            MUTATE,
            "project_remember",
            json!(["work"]),
            "name is required",
        ),
        (
            MUTATE,
            "project_remember",
            json!({"name": "new"}),
            "unknown project new; root is required for a new project",
        ),
        (
            MUTATE,
            "project_remember",
            json!({"name": "new", "root": "relative"}),
            "project root must be an absolute path without . or ..",
        ),
        (
            MUTATE,
            "project_forget",
            json!({"name": "absent"}),
            "unknown project absent; call project_list",
        ),
        (
            MUTATE,
            "project_rename",
            json!({"name": "absent", "new_name": "new"}),
            "unknown project absent; call project_list",
        ),
        (
            MUTATE,
            "project_rename",
            json!({"name": "work"}),
            "new_name is required",
        ),
        (
            MUTATE,
            "project_rename",
            json!({"name": "work", "new_name": "other"}),
            "project other already exists",
        ),
        (
            MUTATE,
            "project_merge",
            json!({"source": "work"}),
            "target is required",
        ),
        (
            MUTATE,
            "project_merge",
            json!({"source": "work", "target": "other"}),
            "projects must have equivalent nonempty origins",
        ),
    ] {
        let mut script = Script::new();
        script.read(&rig.db, registry());
        rig.structured(name, op, args, script, json!({"ok": false, "error": error}));
    }
    let mut script = Script::new();
    script.deny(fetch(registry()), "read denied");
    rig.cli(QUERY, "{\"op\":\"project_list\"}", script, "read denied");
}

#[test]
fn edits_answer_with_text_or_the_edited_project() {
    let mut rig = Rig::new();
    let mut found = projects::validate("found", "/work").unwrap();
    found.discovered = true;
    rig.db.apply(vec![projects::to_mutation(&found)]).unwrap();

    let mut script = Script::new();
    let rows = script.read(&rig.db, registry());
    let (_, writes) = projects::plan_remember(&rows, "work", Some("/work"), Some("")).unwrap();
    script.apply(&rig.db, writes);
    rig.cli(
        MUTATE,
        &json!({"op": "project_remember",
            "args": {"name": " work ", "root": "/work", "worktree_dir": ""}})
        .to_string(),
        script,
        "remembered work, replacing discovered found",
    );

    let mut script = Script::new();
    let rows = script.read(&rig.db, registry());
    let change = projects::plan_rename(&rows, "work", "new").unwrap();
    script.apply(&rig.db, change.mutations);
    rig.structured(
        MUTATE,
        "project_rename",
        json!({"name": "work", "new_name": "new"}),
        script,
        json!({"ok": true, "data": {"project": change.project, "replaced": "work"}}),
    );

    let mut script = Script::new();
    let rows = script.read(&rig.db, registry());
    script.apply(
        &rig.db,
        vec![
            projects::assert_projects(&rows, "name", &["new"]).unwrap(),
            projects::delete_mutation("new"),
        ],
    );
    rig.structured(
        MUTATE,
        "project_forget",
        json!({"name": "new"}),
        script,
        json!({"ok": true, "data": "forgot new"}),
    );
    assert_eq!(rig.projects(), []);
}

/// Another client edits the project between this request's read and its write.
#[test]
fn a_conflicting_edit_is_reported_and_changes_nothing() {
    let changed = "the rows of `project` changed; reload and retry";
    let decide = "the row was written by somebody else first; read it again and decide";
    for (op, args, error) in [
        (
            "project_remember",
            json!({"name": "work", "root": "/moved"}),
            decide.to_owned(),
        ),
        ("project_forget", json!({"name": "work"}), decide.to_owned()),
        (
            "project_rename",
            json!({"name": "work", "new_name": "new"}),
            format!("data conflict: {changed}"),
        ),
    ] {
        let mut rig = Rig::new();
        rig.db.apply(vec![put("work", "/work")]).unwrap();
        let mut script = Script::new();
        let rows = script.read(&rig.db, registry());
        let writes = match op {
            "project_remember" => {
                projects::plan_remember(&rows, "work", Some("/moved"), None)
                    .unwrap()
                    .1
            },
            "project_forget" => vec![
                projects::assert_projects(&rows, "name", &["work"]).unwrap(),
                projects::delete_mutation("work"),
            ],
            _ => {
                projects::plan_rename(&rows, "work", "new")
                    .unwrap()
                    .mutations
            },
        };
        rig.db.apply(vec![put("work", "/edited")]).unwrap();
        script.apply(&rig.db, writes);
        rig.structured(
            MUTATE,
            op,
            args,
            script,
            json!({"ok": false, "error": error}),
        );
        assert_eq!(rig.projects(), pairs(&[("work", "/edited")]), "{op}");
    }
}

#[test]
fn the_project_list_includes_the_live_session() {
    let mut rig = Rig::new();
    let mut script = Script::new();
    let writes = rig.discovery(&mut script, "/work");
    script.apply(&rig.db, writes);
    script.send(publish(&[("work", "/work", &[2])]), unit_reply());
    script.send(tabs(&[(1, "work")]), unit_reply());
    let reply = agent_in("/work");
    rig.first_snapshot(&reply, script);

    let live: PollReply = serde_json::from_value(reply).unwrap();
    let mut script = Script::new();
    script.read(&rig.db, registry());
    rig.structured(
        QUERY,
        "project_list",
        json!(null),
        script,
        json!({"ok": true, "data": {
            "projects": [{"name": "work", "root": "/work", "remote": null,
                "worktree_status": null, "discovered": true}],
            "live": {"session": "main", "tab_projects": {}, "panes": live.panes,
                "suppressed_panes": [], "repositories": live.repositories},
        }}),
    );
}

#[test]
fn a_caller_is_released_even_when_its_answer_cannot_be_printed() {
    let mut rig = Rig::new();
    let mut script = Script::new();
    script.read(&rig.db, registry());
    script.deny(
        PluginCommand::CliPipeOutput("caller".into(), "unknown op bogus\n".into()),
        "too large",
    );
    script.send(
        PluginCommand::UnblockCliPipeInput("caller".into()),
        unit_reply(),
    );
    let log = rig.pipe(
        message(
            PipeSource::Cli("caller".into()),
            QUERY,
            Some("{\"op\":\"bogus\"}".into()),
        ),
        script,
    );
    assert!(log.contains("too large"), "{log}");
}

// ---------------------------------------------------------------------------
// Answers that intentionally differ from the Scheme service this plugin replaced
// ---------------------------------------------------------------------------

/// `agent run` on the run `history`, which `archived` made with these entries.
fn run_answer(title: &str, page: Value) -> Value {
    let mut data = json!({
        "run_id": "history", "kind": "codex", "title": title, "pane_id": 1, "session": "main",
        "host_id": HOST, "cwd": "/work/tree", "project": null, "active": true,
        "outcome": "active", "started_at_ms": 0, "ended_at_ms": 1, "age": "16m",
        "summary": null,
    });
    for (key, value) in page.as_object().unwrap() {
        data[key] = value.clone();
    }
    json!({"ok": true, "data": data})
}

fn entry(revision: u64, text: &str) -> Value {
    json!({"revision": revision, "kind": "prompt", "created_at_ms": revision, "age": "16m",
        "text": text})
}

fn unreadable(db: &Local, revision: i64) {
    db.apply(vec![Mutation::put(rows::ENTRY_ENTITY)
        .uid(format!("history#{revision}"))
        .set("run_id", "history")
        .set("revision", revision)
        .set("kind", "future-kind")
        .set("text", "unreadable")
        .build()])
        .unwrap();
}

/// Difference (a): the Scheme service showed these runs with no entries.
#[test]
fn a_legacy_run_shows_the_timeline_kept_in_its_payload() {
    let mut rig = Rig::new();
    let mut run = archived("history", HOST, "main", 0);
    run.entries = vec![prompt(2, "first"), prompt(7, "last")];
    payload_only(&rig.db, &run);

    let mut script = Script::new();
    script.read(&rig.db, registry());
    detail(&mut script, &rig.db, "history", None, 20, None, None);
    rig.structured(
        QUERY,
        "agent_run",
        json!({"run_id": "history"}),
        script,
        run_answer(
            "first",
            json!({"shown": 2, "entries": [entry(2, "first"), entry(7, "last")],
                "entry_count": 2, "earlier": false, "next_revision": null, "more": false}),
        ),
    );
}

/// Difference (b): the Scheme service said that nothing else was there.
#[test]
fn a_page_of_unreadable_entries_still_points_to_the_rest() {
    let mut rig = Rig::new();
    let mut run = archived("history", HOST, "main", 0);
    run.entries = vec![prompt(2, "readable")];
    rig.db.apply(rows::run_mutations(&run, REV_ABSENT)).unwrap();
    unreadable(&rig.db, 1);
    unreadable(&rig.db, 3);

    let mut script = Script::new();
    script.read(&rig.db, registry());
    detail(&mut script, &rig.db, "history", None, 1, Some(3), None);
    rig.structured(
        QUERY,
        "agent_run",
        json!({"run_id": "history", "limit": 1}),
        script,
        run_answer(
            "agent run",
            json!({"shown": 0, "entries": [], "entry_count": 3, "earlier": true,
                "next_revision": null, "more": false}),
        ),
    );

    let mut script = Script::new();
    script.read(&rig.db, registry());
    detail(&mut script, &rig.db, "history", Some(1), 1, None, None);
    script.count(
        &rig.db,
        timeline("history").filter(Pred::gt("revision", 1_i64)),
    );
    rig.structured(
        QUERY,
        "agent_run",
        json!({"run_id": "history", "from_revision": 1, "limit": 1}),
        script,
        run_answer(
            "agent run",
            json!({"shown": 0, "entries": [], "entry_count": 3, "earlier": false,
                "next_revision": 2, "more": true}),
        ),
    );
}

/// Difference (c): the store keeps signed revisions, so it can hold none of these.
#[test]
fn revisions_beyond_the_store_are_out_of_range() {
    let mut rig = Rig::new();
    for revision in [1_u64 << 63, u64::MAX] {
        for key in ["from_revision", "revision"] {
            let mut script = Script::new();
            script.read(&rig.db, registry());
            rig.structured(
                QUERY,
                "agent_run",
                json!({"run_id": "history", key: revision}),
                script,
                json!({"ok": false,
                    "error": format!("archive revision {revision} is out of range")}),
            );
        }
    }
}

/// Read every project, as a request does: a full page, then the rest.
fn read_all(db: &Local, script: &mut Script) -> DataRows {
    let mut rows = script.read(db, registry());
    if let Some(cursor) = rows.next_cursor.take() {
        let rest = script.read(db, registry().after_id(cursor));
        rows.rows.extend(rest.rows);
        rows.truncated = rest.truncated;
    }
    rows
}

/// Difference (d): the Scheme service refused every request past one page of projects.
#[test]
fn more_than_a_page_of_projects_can_be_listed_and_edited() {
    let db = database();
    let origin = "https://example.com/owner/repo";
    let all: Vec<_> = (0..=1000)
        .map(|n| {
            let mut project =
                projects::validate(&format!("p{n:04}"), &format!("/p{n:04}")).unwrap();
            project.remote = (n >= 999).then(|| origin.to_owned());
            project
        })
        .collect();
    db.apply(all.iter().map(projects::to_mutation).collect())
        .unwrap();
    let mut rig = Rig::over(db);

    let mut script = Script::new();
    read_all(&rig.db, &mut script);
    let listed: Vec<_> = all
        .iter()
        .map(|project| {
            json!({"name": project.name, "root": project.root, "remote": project.remote,
                "worktree_status": null, "discovered": false})
        })
        .collect();
    rig.structured(
        QUERY,
        "project_list",
        json!({}),
        script,
        json!({"ok": true, "data": {"live": null, "projects": listed}}),
    );

    let mut script = Script::new();
    read_all(&rig.db, &mut script);
    let filter = Filter {
        root: Some(run_history::RootScope::new("/p1000", HOST.into())),
        ..Filter::default()
    };
    script.read(&rig.db, run_history::list_runs_request(&filter, 20, 0));
    rig.structured(
        QUERY,
        "agent_runs",
        json!({"project": "p1000"}),
        script,
        json!({"ok": true, "data": {"count": 0, "runs": [], "offset": 0, "more": false,
            "next_offset": null, "scope": "all sessions · p1000"}}),
    );

    for (op, args) in [
        (
            "project_merge",
            json!({"source": "p0999", "target": "p1000"}),
        ),
        (
            "project_remember",
            json!({"name": "p1000", "root": "/moved"}),
        ),
        (
            "project_rename",
            json!({"name": "p1000", "new_name": "renamed"}),
        ),
        ("project_forget", json!({"name": "renamed"})),
    ] {
        let mut script = Script::new();
        let rows = read_all(&rig.db, &mut script);
        let (writes, answer) = match op {
            "project_remember" => (
                projects::plan_remember(&rows, "p1000", Some("/moved"), None)
                    .unwrap()
                    .1,
                json!("remembered p1000"),
            ),
            "project_forget" => (
                vec![
                    projects::assert_projects(&rows, "name", &["renamed"]).unwrap(),
                    projects::delete_mutation("renamed"),
                ],
                json!("forgot renamed"),
            ),
            _ => {
                let change = match op {
                    "project_merge" => projects::plan_merge(&rows, "p0999", "p1000"),
                    _ => projects::plan_rename(&rows, "p1000", "renamed"),
                }
                .unwrap();
                let answer = json!({"project": change.project, "replaced": change.replaced});
                (change.mutations, answer)
            },
        };
        script.apply(&rig.db, writes);
        rig.structured(
            MUTATE,
            op,
            args,
            script,
            json!({"ok": true, "data": answer}),
        );
    }
    assert_eq!(read_all(&rig.db, &mut Script::new()).len(), 999);
}
