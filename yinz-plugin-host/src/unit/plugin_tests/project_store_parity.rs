//! Replay the original project-store recordings against the Rust plugin.
//!
//! Each recorded command becomes the command that the plugin must send now. Every change made
//! on the way is counted by name, and each test states the counts it expects.
use super::{
    data_parity::DataHost,
    runtime_parity::{default_reply, json_reply, Responder, WasmReference},
};
use agent_proto::{agents, projects, run_history, store};
use project_store::ProjectStorePlugin;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
};
use yinz_plugin_sdk::{
    protocol,
    testing::{parent, Harness},
    v1::Finished,
    Actor, TypedReply,
};
use yinz_types::data::*;
use yinz_types::internal_ids::{HostId, PluginId, TerminalId};
use yinz_types::plugin_data::REV_ABSENT;
use yinz_types::units::FractionalSeconds;

const AGENT_SERVICE: u32 = 9;
const HOST: &str = "parity-host-id";
const NOW: u64 = 1_700_000_000_000;
const RETRY: FractionalSeconds = FractionalSeconds::new(5.0);
const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

/// Registry reads name their columns and include the row identity and revision.
const REGISTRY_COLUMNS: &str = "registry read columns";
/// Project rows gained the nullable provider identity after the recordings.
const PROVIDER_COLUMN: &str = "project provider column";
/// A discovery write asserts the rows it was decided from.
const DISCOVERY_GUARD: &str = "discovery guard";
/// The first import on a host asserts that no import marker exists.
const IMPORT_GUARD: &str = "import guard";
/// The original read the legacy file through WASI.
const LEGACY_FILE: &str = "legacy file access";
/// Entry rows gained worker and turn attribution, and then an index over it, in version 8.
const ENTRY_VERSION: &str = "agent_run_entry version 8";
/// The plugin also declares the rows that belong to a session rather than to its name.
const SESSION_ROWS: &str = "session row definitions";
/// Project context gained each project's remote or folder.
const CONTEXT_SOURCES: &str = "project context sources";
/// The original asked for the same identity twice while loading.
const ONE_IDENTITY: &str = "single identity read";
/// Snapshots count only when they come from the agent service in sequence.
const SNAPSHOT_SENDER: &str = "snapshot sender and sequence";
const SERVICE_LOOKUP: &str = "agent service lookup";
/// Reads of one run include its revision and owner columns.
const RUN_COLUMNS: &str = "run owner columns";
/// The recording attributed a different installation's run to a local project.
const RUN_PROJECT: &str = "project labels scoped to the recording host";
/// A search of one run first checks that the filters accept that run.
const RUN_CHECK: &str = "explicit run check";
/// Without that run, no entries are read.
const ABSENT_RUN: &str = "entry reads of an absent run";
/// Full-text searches and their substring fallback exclude legacy omission notices.
const SEARCH_VISIBILITY: &str = "archive text search visibility";
/// Listed panes gained the agent that their provider reports, apart from what they display.
const PROVIDER_AGENT: &str = "live pane provider agent";
/// The recordings answered the former panel plugin. Plugins now read shared data themselves.
const PLUGIN_REQUEST: &str = "ignored plugin request";

fn host(data: &Arc<DataHost>, root: &Path) -> Responder {
    let root = root.to_owned();
    data.responder(Arc::new(move |command| match command {
        PluginCommand::GetAgentProviders => Some(json_reply(json!([]))),
        PluginCommand::GetPluginIdsForUrl(url) if url == "yinz:agent-service" => {
            Some(json_reply([AGENT_SERVICE]))
        },
        // Only the recordings ask for this, to authorize a plugin's request.
        PluginCommand::GetSessionList => Some(session_list()),
        PluginCommand::FsList { path } => {
            assert_eq!(path, Path::new("/cache"));
            let entries: Vec<_> = std::fs::read_dir(&root)
                .unwrap()
                .map(|entry| {
                    let name = entry.unwrap().file_name().into_string().unwrap();
                    json!({"path": format!("/cache/{name}"), "metadata": null})
                })
                .collect();
            Some(json_reply(entries))
        },
        _ => default_reply(command),
    }))
}

fn session_list() -> super::runtime_parity::Reply {
    let mut session = SessionInfo::new("main".into());
    session.is_current_session = true;
    for (id, location) in [(7, "yinz:agents"), (8, "file:/untrusted.scm")] {
        session.plugins.insert(
            PluginId::new(id),
            PluginInfo {
                location: location.into(),
                configuration: BTreeMap::new(),
            },
        );
    }
    json_reply(SessionListSnapshot {
        live_sessions: vec![session],
        resurrectable_sessions: vec![],
    })
}
fn message(
    source: PipeSource,
    name: &str,
    payload: Option<String>,
    seq: Option<u64>,
) -> PipeMessage {
    PipeMessage {
        source,
        name: name.into(),
        payload,
        args: seq
            .map(|seq| BTreeMap::from([("seq".into(), seq.to_string())]))
            .unwrap_or_default(),
        is_private: false,
        pane_id: None,
        call: None,
    }
}
/// The plugin and the host services that answer it.
struct Live {
    plugin: Harness<ProjectStorePlugin>,
    data: Arc<DataHost>,
    responder: Responder,
    root: PathBuf,
}

impl Live {
    fn new(data: &Arc<DataHost>, responder: Responder, root: &Path) -> Self {
        let plugin = ProjectStorePlugin::with_clock(|| NOW as i64);
        Self {
            plugin: Harness::start(plugin, parent()).unwrap(),
            data: data.clone(),
            responder,
            root: root.to_owned(),
        }
    }

    /// Start without a recording and load.
    fn loaded(root: &Path) -> Self {
        let data = DataHost::new("project-store");
        let mut live = Self::new(&data, host(&data, root), root);
        for command in [
            PluginCommand::Subscribe([EventType::AgentProvidersChanged].into()),
            PluginCommand::GetAgentProviders,
            PluginCommand::GetPluginIds,
        ] {
            live.expect(command).unwrap();
        }
        for def in store::shared_defs() {
            live.expect(PluginCommand::DataDefineEntity {
                namespace: Some(store::SHARED.into()),
                def,
                allow_destructive: false,
            })
            .unwrap();
        }
        live.expect(PluginCommand::Subscribe([EventType::Timer].into()))
            .unwrap();
        live.expect(PluginCommand::SetTimeout(RETRY)).unwrap();
        // A legacy marker for every host means there is nothing to import.
        data.apply(
            store::SHARED,
            &[store::import_marker_mutation(
                &HostId::new(HOST),
                "projects",
            )],
        );
        live.expect_fetch(store::import_marker_request(&HostId::new(HOST), "projects"))
            .unwrap();
        live.expect(PluginCommand::DataWatch {
            request: store::project_list_request().in_namespace(store::SHARED),
            mode: WatchMode::Rows,
        })
        .unwrap();
        live.expect_context(&[]);
        live.expect(PluginCommand::MessageToPlugin(
            agent_proto::service_api::subscribe(None),
        ))
        .unwrap();
        let loaded = live.plugin.load(CLIENT, BTreeMap::new(), false);
        live.finish(loaded);
        live
    }

    /// The whole registry, with pane 2 in the first of these projects.
    fn expect_context(&mut self, projects: &[(&str, &str)]) {
        let panes = projects
            .iter()
            .take(1)
            .map(|(name, _)| (PaneId::Terminal(TerminalId::new(2)), name.to_string()));
        self.expect(PluginCommand::SetProjectContext(
            projects.iter().map(|(name, _)| name.to_string()).collect(),
            panes.collect(),
            projects
                .iter()
                .map(|(name, root)| (name.to_string(), root.to_string()))
                .collect(),
        ))
        .unwrap();
    }

    fn finish(&mut self, finished: Result<Finished, yinz_plugin_sdk::Error>) -> Finished {
        let finished = finished.unwrap_or_else(|error| {
            let sent = &self.plugin.commands().last().unwrap().decoded;
            panic!("{error}\nsent {sent:?}");
        });
        self.plugin.verify().unwrap();
        finished
    }

    /// Expect a command. It takes effect on the plugin's database right away, so the commands
    /// after it and the edits between them apply in the scripted order.
    fn expect(&mut self, command: PluginCommand) -> Result<Value, String> {
        let reply = match &command {
            // Event sets have no order, so the harness compares their members.
            PluginCommand::Subscribe(_) => {
                self.plugin.expect(command, TypedReply::Unit(())).unwrap();
                return Ok(Value::Null);
            },
            PluginCommand::FsRead { path, offset, .. } => {
                assert_eq!(
                    (path.as_path(), *offset),
                    (Path::new("/cache/projects.json"), Some(0))
                );
                let bytes = std::fs::read(self.root.join("projects.json")).unwrap();
                self.plugin
                    .expect(command, TypedReply::FsRead(bytes))
                    .unwrap();
                return Ok(Value::Null);
            },
            command => (self.responder)(command).map_or(Ok(Value::Null), |reply| {
                reply.map(|reply| reply.expect_json())
            }),
        };
        let command = protocol::encode_command(command).unwrap();
        self.plugin.expect_raw(command, reply.clone());
        reply
    }

    fn expect_fetch(&mut self, request: FetchRequest) -> Result<Value, String> {
        let request = request.in_namespace(store::SHARED);
        self.expect(PluginCommand::DataFetch { request })
    }

    fn registry_rows(&self) -> DataRows {
        self.data
            .fetch(&registry_request().in_namespace(store::SHARED))
    }

    fn deliver(&mut self, message: PipeMessage, redraw: Option<bool>) {
        let finished = self.plugin.pipe(CLIENT, message);
        let finished = self.finish(finished);
        assert_eq!(Some(finished.render_requested), redraw);
    }

    /// Send a request that has no recording. Its data commands are already scripted.
    fn unrecorded(&mut self, op: &str, args: Value, mut answer: Value) {
        answer.sort_all_objects();
        for command in [
            PluginCommand::CliPipeOutput("request".into(), format!("{answer}\n")),
            PluginCommand::UnblockCliPipeInput("request".into()),
        ] {
            self.expect(command).unwrap();
        }
        let message = message(
            PipeSource::Cli("request".into()),
            "store_query",
            Some(payload(op, &args)),
            None,
        );
        self.deliver(message, Some(false));
    }

    /// Search one run for "needle" and check the number of matches. The archive reader says
    /// which requests a search makes; the plugin must pass it exactly these filters.
    fn filtered_search(&mut self, mut args: Value, regex: bool, expected: usize) {
        let text = |key: &str| args[key].as_str().map(str::to_owned);
        let filter = run_history::Filter {
            yinz_session_name: text("run_session").map(Into::into),
            host_id: text("host_id").map(HostId::new),
            root: text("project")
                .map(|name| run_history::RootScope::new(format!("/{name}"), HOST.into())),
            kind: text("kind"),
            since_ms: args["since_ms"].as_i64(),
            active: args["active"].as_bool(),
        };
        let mut scope =
            text("run_session").map_or("all sessions".into(), |s| format!("session {s}"));
        for part in [
            text("host_id").map(|host| format!("host {host}")),
            text("project"),
        ] {
            scope.extend(part.map(|part| format!(" · {part}")));
        }
        let reader = Reader {
            data: self.data.clone(),
            requests: RefCell::default(),
        };
        let run = text("run_id");
        let found =
            run_history::search(&reader, &filter, run.as_deref(), "needle", regex, 25).unwrap();
        assert_eq!(found.hits.len(), expected, "{args}");
        let matches: Vec<_> = found
            .hits
            .iter()
            .map(|hit| {
                assert_eq!(Some(&hit.run_id), run.as_ref());
                json!({
                    "run_id": hit.run_id, "revision": hit.revision, "kind": "result",
                    "created_at_ms": hit.created_at_ms, "age": "3m", "snippet": hit.snippet,
                    "run_title": "agent run", "agent": "claude",
                })
            })
            .collect();
        self.expect_fetch(registry_request()).unwrap();
        for request in reader.requests.into_inner() {
            self.expect_fetch(request).unwrap();
        }
        args["query"] = json!("needle");
        args["regex"] = json!(regex);
        self.unrecorded(
            "agent_history_search",
            args,
            json!({"ok": true, "data": {"query": "needle", "scope": scope, "count": expected,
                "matches": matches, "truncated": false}}),
        );
    }

    fn update(&mut self, event: Event, redraw: bool) {
        let finished = self.plugin.update(CLIENT, event);
        let finished = self.finish(finished);
        assert_eq!(finished.render_requested, redraw);
    }
}

/// Builds the host services that a reloaded plugin runs against.
type MakeHost = Box<dyn Fn(&Arc<DataHost>, &Path) -> Responder>;

struct Pair {
    wasm: WasmReference,
    /// The plugin works on the second database.
    live: Live,
    databases: [Arc<DataHost>; 2],
    make_host: MakeHost,
    seq: u64,
    service_known: bool,
    differences: BTreeMap<&'static str, usize>,
    root: tempfile::TempDir,
}

impl Pair {
    fn new(legacy: Option<&str>) -> Self {
        Self::with_host(legacy, host)
    }

    fn with_host(
        legacy: Option<&str>,
        make_host: impl Fn(&Arc<DataHost>, &Path) -> Responder + 'static,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        if let Some(projects) = legacy {
            std::fs::write(root.path().join("projects.json"), projects).unwrap();
        }
        let clock = Arc::new(AtomicU64::new(NOW));
        let databases = [(); 2].map(|()| DataHost::with_clock("project-store", clock.clone()));
        let (wasm, live) = Self::start(&databases, root.path(), &make_host);
        let mut pair = Self {
            wasm,
            live,
            databases,
            make_host: Box::new(make_host),
            seq: 0,
            service_known: false,
            differences: BTreeMap::new(),
            root,
        };
        pair.load();
        pair
    }

    fn start(
        databases: &[Arc<DataHost>; 2],
        root: &Path,
        make_host: &dyn Fn(&Arc<DataHost>, &Path) -> Responder,
    ) -> (WasmReference, Live) {
        let wasm = WasmReference::new(
            "project-store",
            BTreeMap::new(),
            root,
            make_host(&databases[0], root),
        );
        let responder = make_host(&databases[1], root);
        (wasm, Live::new(&databases[1], responder, root))
    }

    fn reload(&mut self) {
        (self.wasm, self.live) = Self::start(&self.databases, self.root.path(), &self.make_host);
        self.service_known = false;
        self.load();
    }

    fn load(&mut self) {
        let mut recorded = self.wasm.take_commands();
        let ids = json!("GetPluginIds");
        let repeated = recorded
            .iter()
            .rposition(|command| *command == ids)
            .unwrap();
        assert!(recorded[..repeated].contains(&ids));
        recorded.remove(repeated);
        self.differ(ONE_IDENTITY);
        self.script(recorded);
        let loaded = self.live.plugin.load(CLIENT, BTreeMap::new(), false);
        self.live.finish(loaded);
    }

    fn differ(&mut self, what: &'static str) {
        *self.differences.entry(what).or_default() += 1;
    }

    /// Check both databases, and that nothing else differed from the recordings.
    fn finish_test(&self, differences: &[(&str, usize)]) {
        self.rows();
        assert_eq!(
            self.differences,
            differences.iter().copied().collect::<BTreeMap<_, _>>(),
            "every intended difference is named and counted"
        );
    }

    /// Script these recorded commands, as the plugin must send them now.
    fn script(&mut self, recorded: Vec<Value>) {
        for command in recorded {
            self.current(command);
        }
    }

    /// Expect the current form of one recorded command.
    fn current(&mut self, mut command: Value) {
        if let Some(recorded) = command.pointer("/DataDefineEntity/def") {
            let def = store::shared_defs()
                .into_iter()
                .find(|def| recorded["name"] == def.name)
                .unwrap();
            let current = PluginCommand::DataDefineEntity {
                namespace: Some(store::SHARED.into()),
                def,
                allow_destructive: false,
            };
            let mut original = serde_json::to_value(&current).unwrap();
            super::reference_trace::legacy_project_fields(&mut original);
            if recorded["name"] == "project" {
                self.differ(PROVIDER_COLUMN);
            }
            if recorded["name"] == agents::rows::ENTRY_ENTITY {
                // This also checks the complete current declaration.
                super::reference_trace::legacy_entry_definition(&mut original);
                self.differ(ENTRY_VERSION);
            }
            assert_eq!(
                original, command,
                "the rest of the declaration is unchanged"
            );
            self.live.expect(current).unwrap();
            if recorded["name"] == "agent_assignment" {
                for def in session_row_defs() {
                    self.live
                        .expect(PluginCommand::DataDefineEntity {
                            namespace: Some(store::SHARED.into()),
                            def,
                            allow_destructive: false,
                        })
                        .unwrap();
                }
                self.differ(SESSION_ROWS);
            }
            return;
        }
        if let Some(request) = command.pointer_mut("/DataFetch/request") {
            if request["entity"] == "project" {
                let recorded = store::project_list_request().in_namespace(store::SHARED);
                assert_eq!(*request, json!(recorded));
                self.differ(REGISTRY_COLUMNS);
                let _ = self.live.expect_fetch(registry_request());
                return;
            }
            if request["entity"] == agents::rows::RUN_ENTITY
                && request["select"] == json!(["payload"])
            {
                self.differ(RUN_COLUMNS);
                request["select"] = if request["filter"].get("Eq").is_some() {
                    json!(["uid", "rev", "payload", "host_id", "yinz_session_name"])
                } else {
                    json!(["payload", "host_id", "yinz_session_name"])
                };
            }
        }
        if let Some(context) = command
            .get_mut("SetProjectContext")
            .and_then(Value::as_array_mut)
        {
            let sources: BTreeMap<_, _> = projects::from_rows(&self.live.registry_rows())
                .into_values()
                .map(|project| (project.name, project.remote.unwrap_or(project.root)))
                .collect();
            context.push(json!(sources));
            self.differ(CONTEXT_SOURCES);
        }
        if let Some(output) = command.get_mut("CliPipeOutput") {
            let text = output[1].as_str().unwrap().strip_suffix('\n').unwrap();
            // The order of object keys is unspecified. The plugin sorts them.
            if let Ok(mut answer) = serde_json::from_str::<Value>(text) {
                let panes = answer.pointer_mut("/data/live/panes");
                for pane in panes.and_then(Value::as_array_mut).into_iter().flatten() {
                    pane["provider_agent"] = pane["agent"].clone();
                    self.differ(PROVIDER_AGENT);
                }
                let runs = answer.pointer_mut("/data/runs");
                for run in runs.and_then(Value::as_array_mut).into_iter().flatten() {
                    if run["host_id"] == "remote-host" && run["project"] == "work" {
                        run["project"] = Value::Null;
                        self.differ(RUN_PROJECT);
                    }
                }
                answer.sort_all_objects();
                output[1] = json!(format!("{answer}\n"));
            }
        }
        let mut command: PluginCommand = serde_json::from_value(command).unwrap();
        if let PluginCommand::DataFetch { request } = &mut command
            && request.entity == agents::rows::ENTRY_ENTITY
            && (request.search.is_some()
                || matches!(&request.filter, Some(Pred::Contains(column, _)) if column == "text"))
        {
            let visible = Pred::is_null("event_id").or(!Pred::prefix("event_id", "omitted:"));
            request.filter = Some(match request.filter.take() {
                Some(recorded) => visible.and(recorded),
                None => visible,
            });
            self.differ(SEARCH_VISIBILITY);
        }
        if let PluginCommand::DataApply { mutations, .. } = &mut command {
            self.current_writes(mutations);
        }
        let _ = self.live.expect(command);
    }

    fn current_writes(&mut self, mutations: &mut Vec<Mutation>) {
        let provider = projects::to_mutation(&projects::validate("p", "/p").unwrap());
        let Mutation::Put {
            values: columns, ..
        } = provider
        else {
            unreachable!()
        };
        let at = columns
            .iter()
            .position(|(name, _)| name == "provider_identity")
            .unwrap();
        for mutation in mutations.iter_mut() {
            if let Mutation::Put { entity, values, .. } = mutation
                && entity == "project"
            {
                values.insert(at, columns[at].clone());
                self.differ(PROVIDER_COLUMN);
            }
        }

        let imports = matches!(mutations.last(), Some(Mutation::Put { entity, .. }) if entity == "import_marker");
        if imports {
            let markers = store::import_marker_request(&HostId::new(HOST), "projects");
            let filter = markers.filter.clone().unwrap();
            if !self.databases[1]
                .fetch(&markers.in_namespace(store::SHARED))
                .is_empty()
            {
                // Another host's marker only has to be claimed.
                return;
            }
            self.live
                .expect(PluginCommand::FsList {
                    path: "/cache".into(),
                })
                .unwrap();
            if self.root.path().join("projects.json").exists() {
                self.live
                    .expect(PluginCommand::FsRead {
                        path: "/cache/projects.json".into(),
                        max_bytes: Some(4_194_304),
                        offset: Some(0),
                    })
                    .unwrap();
            }
            self.differ(LEGACY_FILE);
            let guard = Mutation::AssertRows {
                entity: "import_marker".into(),
                filter,
                rows: vec![],
            };
            mutations.insert(0, guard);
            self.differ(IMPORT_GUARD);
        } else if !matches!(mutations[0], Mutation::AssertRows { .. }) {
            let rows = self.live.registry_rows();
            assert!(
                rows.is_empty(),
                "the recordings discover into an empty registry"
            );
            for mutation in mutations.iter_mut() {
                let Mutation::Put { expect_rev, .. } = mutation else {
                    panic!("{mutation:?}");
                };
                assert_eq!(expect_rev.replace(REV_ABSENT), None);
            }
            let guard = Mutation::AssertRows {
                entity: "project".into(),
                filter: Pred::not_null("root"),
                rows: vec![],
            };
            mutations.insert(0, guard);
            self.differ(DISCOVERY_GUARD);
        }
    }

    /// Returns the recorded commands.
    fn request(&mut self, name: &str, payload: Option<String>) -> Vec<Value> {
        let request = payload
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let run = request
            .as_ref()
            .filter(|request| request["op"] == "agent_history_search")
            .and_then(|request| request["args"]["run_id"].as_str());
        let message = message(PipeSource::Cli("request".into()), name, payload, None);
        let redraw = self.wasm.pipe(&message);
        let recorded = self.wasm.take_commands();
        let mut commands = recorded.clone();
        let searches = commands
            .iter()
            .any(|command| command["DataFetch"]["request"]["entity"] == agents::rows::ENTRY_ENTITY);
        if let Some(run) = run.filter(|_| searches) {
            self.current(commands.remove(0));
            let found = self
                .live
                .expect_fetch(agents::rows::run_by_id_request(run))
                .unwrap();
            self.differ(RUN_CHECK);
            if found["rows"] == json!([]) {
                let scope = json!({"In":["run_id",[{"Text":run}]]});
                commands.retain(|command| {
                    let request = &command["DataFetch"]["request"];
                    if request["entity"] != agents::rows::ENTRY_ENTITY {
                        return true;
                    }
                    let parts = request["filter"]["And"].as_array();
                    assert!(
                        request["filter"] == scope
                            || parts.is_some_and(|parts| parts.contains(&scope))
                    );
                    *self.differences.entry(ABSENT_RUN).or_default() += 1;
                    false
                });
            }
        }
        self.script(commands);
        self.live.deliver(message, redraw);
        recorded
    }

    /// The original trusted snapshots from any sender. The plugin gets them from the agent
    /// service, with increasing numbers, and looks that service up once.
    fn snapshot(&mut self, payload: String) -> Vec<Value> {
        let original = message(
            PipeSource::Cli("request".into()),
            "agent_snapshot",
            Some(payload.clone()),
            None,
        );
        let redraw = self.wasm.pipe(&original);
        let recorded = self.wasm.take_commands();
        if !self.service_known {
            let lookup = PluginCommand::GetPluginIdsForUrl("yinz:agent-service".into());
            self.live.expect(lookup).unwrap();
            self.service_known = true;
            self.differ(SERVICE_LOOKUP);
        }
        self.script(recorded.clone());
        self.seq += 1;
        self.differ(SNAPSHOT_SENDER);
        let trusted = message(
            PipeSource::Plugin(PluginId::new(AGENT_SERVICE)),
            "agent_snapshot",
            Some(payload),
            Some(self.seq),
        );
        self.live.deliver(trusted, redraw);
        recorded
    }

    fn mutate(&mut self, op: &str, args: Value) {
        self.op("store_mutate", op, args);
    }

    fn query(&mut self, op: &str, args: Value) {
        self.op("store_query", op, args);
    }

    fn op(&mut self, name: &str, op: &str, args: Value) {
        self.request(name, Some(payload(op, &args)));
    }

    fn watches(&mut self) {
        let changes = self.databases[0].changed();
        assert_eq!(self.databases[1].changed(), changes);
        for event in changes {
            self.event(event);
        }
    }

    fn event(&mut self, event: Event) -> Vec<Value> {
        let redraw = self.wasm.update(&event);
        let recorded = self.wasm.take_commands();
        self.script(recorded.clone());
        self.live.update(event, redraw);
        recorded
    }

    fn rows(&self) {
        let added = session_row_defs();
        for def in store::shared_defs()
            .into_iter()
            .filter(|def| !added.contains(def))
        {
            let request = FetchRequest::entity(def.name)
                .in_namespace(store::SHARED)
                .select(
                    ["id", "uid", "created_at", "updated_at", "rev"]
                        .into_iter()
                        .map(str::to_owned)
                        .chain(
                            def.attrs
                                .iter()
                                .filter(|a| {
                                    !matches!(
                                        a.name.as_str(),
                                        "worker_id"
                                            | "conversation_turn_id"
                                            | "attribution_resolved"
                                    )
                                })
                                .map(|a| a.name.clone()),
                        ),
                )
                .limit(1000);
            assert_eq!(
                self.databases[1].fetch(&request),
                self.databases[0].fetch(&request)
            );
        }
    }
}

pub(super) fn session_row_defs() -> [EntityDef; 2] {
    [
        store::session_agent_kind_def(),
        store::session_tab_project_def(),
    ]
}

/// Reads the plugin's database and keeps the requests.
struct Reader {
    data: Arc<DataHost>,
    requests: RefCell<Vec<FetchRequest>>,
}

impl store::Backend for Reader {
    fn fetch(&self, request: &FetchRequest) -> Result<DataRows, String> {
        self.requests.borrow_mut().push(request.clone());
        Ok(self
            .data
            .fetch(&request.clone().in_namespace(store::SHARED)))
    }
    fn define(&self, _: &EntityDef) -> Result<DataSchemaInfo, String> {
        unreachable!("searches only fetch")
    }
    fn count(&self, _: &FetchRequest) -> Result<u64, String> {
        unreachable!("searches only fetch")
    }
    fn apply(&self, _: Vec<Mutation>) -> Result<ApplyReport, yinz_types::plugin_data::WriteError> {
        unreachable!("searches only fetch")
    }
    fn watch(&self, _: &FetchRequest, _: WatchMode) -> Result<DataWatchHandle, String> {
        unreachable!("searches only fetch")
    }
}

fn payload(op: &str, args: &Value) -> String {
    json!({"op":op,"args":args,"structured_reply":true}).to_string()
}

fn registry_request() -> FetchRequest {
    store::project_list_request().select(
        ["id", "rev"]
            .into_iter()
            .chain(projects::ROW_COLUMNS.iter().copied()),
    )
}

#[test]
fn project_store_rust_plugin_matches_recorded_project_commands() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "project_store_actual_runtimes_match_project_commands",
    );
    let mut pair = Pair::new(None);
    assert!(pair.request("store_query", None).is_empty());
    pair.request("store_query", Some("".into()));
    pair.query("project_list", json!({}));
    for args in [
        json!({}),
        json!({"name":"work","root":"relative"}),
        json!({"name":"work","root":"/work"}),
    ] {
        pair.mutate("project_remember", args);
    }
    pair.watches();
    pair.mutate(
        "project_rename",
        json!({"name":"work","new_name":"renamed"}),
    );
    pair.mutate(
        "project_remember",
        json!({"name":"second","root":"/second"}),
    );
    pair.mutate(
        "project_merge",
        json!({"source":"second","target":"renamed"}),
    );
    pair.query("project_list", json!({}));
    pair.watches();
    pair.finish_test(&[
        (CONTEXT_SOURCES, 3),
        (ENTRY_VERSION, 1),
        (SESSION_ROWS, 1),
        (IMPORT_GUARD, 1),
        (LEGACY_FILE, 1),
        (ONE_IDENTITY, 1),
        (PROVIDER_COLUMN, 4),
        (REGISTRY_COLUMNS, 8),
    ]);
}

#[test]
fn project_store_rust_plugin_matches_recorded_archive_empty_and_invalid_requests() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "project_store_actual_runtimes_match_archive_empty_and_invalid_requests",
    );
    let mut pair = Pair::new(None);
    for op in [
        "agent_runs",
        "agent_run",
        "agent_predecessors",
        "agent_history_search",
    ] {
        for args in [
            json!({}),
            json!({"run_id":"absent","query":"needle"}),
            json!({"query":"[","regex":true}),
            json!({"query":"x","regex":"bad"}),
        ] {
            pair.query(op, args);
        }
    }
    for payload in [
        "{}",
        "{\"op\":1}",
        "{\"op\":\"project_list\",\"args\":[]}",
        "{\"op\":\"project_list\",\"structured_reply\":null}",
    ] {
        pair.request("store_query", Some(payload.into()));
    }
    pair.finish_test(&[
        (ABSENT_RUN, 3),
        (CONTEXT_SOURCES, 1),
        (ENTRY_VERSION, 1),
        (SESSION_ROWS, 1),
        (IMPORT_GUARD, 1),
        (LEGACY_FILE, 1),
        (ONE_IDENTITY, 1),
        (PROVIDER_COLUMN, 1),
        (REGISTRY_COLUMNS, 16),
        (RUN_CHECK, 1),
        (RUN_COLUMNS, 2),
    ]);
}

#[test]
fn project_store_rust_plugin_matches_recorded_archive_pages_scopes_and_search() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "project_store_actual_runtimes_match_archive_pages_scopes_and_search",
    );
    let mut pair = Pair::new(None);
    let project = projects::validate("work", "/work").unwrap();
    for (index, data) in pair.databases.iter().enumerate() {
        data.apply(store::SHARED, &[projects::to_mutation(&project)]);
        for (id, host, session, cwd, previous) in [
            (
                "claude:first",
                "parity-host-id",
                "main",
                "/work/sub",
                Some("claude:second"),
            ),
            (
                "claude:second",
                "parity-host-id",
                "other",
                "/work",
                Some("claude:first"),
            ),
            (
                "claude:third",
                "remote-host",
                "main",
                "/work",
                Some("missing"),
            ),
            ("claude:legacy", "", "main", "/outside", None),
        ] {
            let mut run: agents::AgentRun = serde_json::from_value(json!({"id":id,"pane_id":7,"host_id":host,"yinz_session_name":session,
                "kind":"claude","title":id,"started_at_ms":1_699_999_800_000i64,"cwd":cwd,"previous_run_id":previous})).unwrap();
            run.entries = (1..=18)
                .map(|revision| agents::RunEntry {
                    worker_id: None,
                    conversation_turn_id: None,
                    tool: None,
                    revision,
                    event_id: Some(format!("event-{revision}")),
                    kind: agents::RunEntryKind::Result,
                    text: if revision == 4 {
                        "雪 long needle text ".repeat(250)
                    } else {
                        format!("result needle {revision}")
                    },
                    created_at_ms: Some(1_699_999_800_000 + revision as i64 * 1000),
                })
                .collect();
            run.revision = 18;
            let mut mutations = agents::rows::run_mutations(&run, REV_ABSENT);
            if index == 0 {
                // Seed the retained Wasm database using only its v4 entry attributes.
                for mutation in &mut mutations {
                    if let Mutation::Put { entity, values, .. } = mutation
                        && entity == agents::rows::ENTRY_ENTITY
                    {
                        values.retain(|(name, _)| {
                            !matches!(
                                name.as_str(),
                                "worker_id" | "conversation_turn_id" | "attribution_resolved"
                            )
                        });
                    }
                }
            }
            data.apply(store::SHARED, &mutations);
        }
    }
    for args in [
        json!({"limit":2}),
        json!({"limit":2,"offset":2}),
        json!({"project":"work"}),
        json!({"run_session":"main","host_id":"parity-host-id"}),
        json!({"host_id":"parity-host-id"}),
        json!({"kind":"claude","active":true}),
        json!({"since_ms":1_700_000_000_001i64}),
    ] {
        pair.query("agent_runs", args);
    }
    for args in [
        json!({"limit":3}),
        json!({"from_revision":1,"limit":3}),
        json!({"from_revision":4,"limit":1}),
        json!({"revision":5}),
        json!({"from_revision":100}),
    ] {
        let mut args = args;
        args["run_id"] = json!("claude:first");
        pair.query("agent_run", args);
    }
    for id in ["claude:first", "claude:third", "claude:legacy"] {
        pair.query("agent_predecessors", json!({"run_id":id}));
    }
    for args in [
        json!({"query":"needle","limit":3}),
        json!({"query":"needle","project":"work"}),
        json!({"query":"needle","run_id":"claude:first"}),
        json!({"query":"needle [123]$","regex":true,"limit":2}),
        json!({"query":"absent"}),
        json!({"query":"needle","run_session":"other"}),
    ] {
        pair.query("agent_history_search", args);
    }
    // Legacy rows can have a valid payload and timeline without a listing header.
    for data in &pair.databases {
        data.apply(
            store::SHARED,
            &[
                Mutation::update(agents::rows::RUN_ENTITY, Pred::eq("uid", "claude:legacy"))
                    .set("header", DataValue::Null)
                    .build(),
            ],
        );
    }
    // Filters of an explicit run have no recording: the original ignored them.
    for regex in [false, true] {
        for (args, expected) in [
            (
                json!({"run_id":"claude:first","run_session":"main","host_id":HOST,"project":"work"}),
                18,
            ),
            (
                json!({"run_id":"claude:legacy","run_session":"main","host_id":HOST}),
                18,
            ),
            (json!({"run_id":"claude:first","run_session":"other"}), 0),
            (json!({"run_id":"claude:third","host_id":HOST}), 0),
            (json!({"run_id":"claude:legacy","project":"work"}), 0),
            (json!({"run_id":"claude:first","kind":"codex"}), 0),
            (json!({"run_id":"claude:first","active":false}), 0),
            (
                json!({"run_id":"claude:first","since_ms":1_700_000_000_001i64}),
                0,
            ),
            (json!({"run_id":"missing"}), 0),
        ] {
            pair.live.filtered_search(args, regex, expected);
        }
    }
    pair.finish_test(&[
        (CONTEXT_SOURCES, 1),
        (ENTRY_VERSION, 1),
        (SESSION_ROWS, 1),
        (IMPORT_GUARD, 1),
        (LEGACY_FILE, 1),
        (ONE_IDENTITY, 1),
        (PROVIDER_COLUMN, 1),
        (REGISTRY_COLUMNS, 21),
        (RUN_CHECK, 1),
        (RUN_COLUMNS, 15),
        (RUN_PROJECT, 2),
        (SEARCH_VISIBILITY, 6),
    ]);
}

#[test]
fn project_store_rust_plugin_matches_recorded_real_legacy_import_files() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "project_store_actual_runtimes_match_real_legacy_import_files",
    );
    let registry = BTreeMap::from([("work", projects::validate("work", "/work").unwrap())]);
    let projects = serde_json::to_string(&registry).unwrap();
    let mut pair = Pair::new(Some(&projects));
    pair.query("project_list", json!({}));
    pair.rows();
    let before =
        pair.databases[0].fetch(&FetchRequest::entity("project").in_namespace(store::SHARED));
    std::fs::write(pair.root.path().join("projects.json"), "{}").unwrap();
    pair.reload();
    assert_eq!(
        pair.databases[0].fetch(&FetchRequest::entity("project").in_namespace(store::SHARED)),
        before
    );
    for data in &pair.databases {
        data.apply(
            store::SHARED,
            &[
                Mutation::delete("import_marker", Pred::eq("host_id", "parity-host-id")),
                store::import_marker_mutation(&HostId::new(""), "projects"),
            ],
        );
    }
    pair.reload();
    assert_eq!(
        pair.databases[0].fetch(&FetchRequest::entity("project").in_namespace(store::SHARED)),
        before
    );
    assert_eq!(
        pair.databases[0]
            .fetch(
                &FetchRequest::entity("import_marker")
                    .in_namespace(store::SHARED)
                    .filter(Pred::eq("host_id", ""))
            )
            .len(),
        1,
        "claiming this host's import must preserve legacy markers for other hosts"
    );
    pair.finish_test(&[
        (CONTEXT_SOURCES, 3),
        (ENTRY_VERSION, 3),
        (SESSION_ROWS, 3),
        (IMPORT_GUARD, 1),
        (LEGACY_FILE, 1),
        (ONE_IDENTITY, 3),
        (PROVIDER_COLUMN, 4),
        (REGISTRY_COLUMNS, 1),
    ]);
}

#[test]
fn project_store_rust_plugin_matches_recorded_discovery_context() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "project_store_actual_runtimes_match_discovery_context_arrangement_and_rpc_authority",
    );
    let mut pair = Pair::new(None);
    let mut snapshot = json!({"panes":[
        {"pane_id":2,"title":"agent","command":"claude","cwd":"/work","status":"Running","tab":[1,"old"]},
        {"pane_id":1,"title":"shell","cwd":"/work/tree","status":"Running","tab":[1,"old"]},
        {"pane_id":3,"title":"unknown","cwd":"/unprobed","status":"Running","tab":[2,"other"]}],
        "activity":{},"manual_kinds":{"2":"claude"},"yinz_session_name":"main","repositories":{
            "/work":{"root":"/work","common_dir":"/work/.git","remote":"https://example.com/repo.git","branch":"main","worktree_status":"primary"},
            "/work/tree":{"root":"/work/tree","common_dir":"/work/.git","remote":"git@example.com:repo","branch":"feature","worktree_status":"linked"}}});
    pair.request("agent_hello", None);
    pair.snapshot("bad".into());
    pair.snapshot(snapshot.to_string());
    pair.watches();
    pair.query("project_list", json!({}));
    pair.snapshot(snapshot.to_string());
    snapshot["panes"] = json!([]);
    pair.snapshot(snapshot.to_string());
    let payload = json!({"op":"project_list","structured_reply":true,"request_id":"correlated-1"})
        .to_string();
    for id in [8, 7] {
        let message = message(
            PipeSource::Plugin(PluginId::new(id)),
            "store_query",
            Some(payload.clone()),
            None,
        );
        let redraw = pair.wasm.pipe(&message);
        assert!(!pair.wasm.take_commands().is_empty());
        pair.live.deliver(message, redraw);
        pair.differ(PLUGIN_REQUEST);
    }
    pair.finish_test(&[
        (CONTEXT_SOURCES, 3),
        (DISCOVERY_GUARD, 1),
        (ENTRY_VERSION, 1),
        (SESSION_ROWS, 1),
        (IMPORT_GUARD, 1),
        (LEGACY_FILE, 1),
        (ONE_IDENTITY, 1),
        (PLUGIN_REQUEST, 2),
        (PROVIDER_AGENT, 3),
        (PROVIDER_COLUMN, 2),
        (REGISTRY_COLUMNS, 4),
        (SERVICE_LOOKUP, 1),
        (SNAPSHOT_SENDER, 4),
    ]);
}

#[test]
fn project_store_rust_plugin_retries_failed_discovery_without_clearing_context() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "project_store_actual_runtimes_retry_failed_discovery_without_clearing_context",
    );
    let fail = Arc::new(AtomicBool::new(false));
    let failing = fail.clone();
    let mut pair = Pair::with_host(None, move |data, root| {
        let responder = host(data, root);
        let fail = failing.clone();
        Arc::new(move |command| {
            if matches!(command,PluginCommand::DataFetch {request} if request.entity == "project")
                && fail.load(Ordering::SeqCst)
            {
                Some(Err("fixture busy database".into()))
            } else {
                responder(command)
            }
        })
    });
    pair.mutate("project_remember", json!({"name":"work","root":"/work"}));
    pair.watches();
    let snapshot = json!({"panes":[{"pane_id":1,"title":"shell","cwd":"/work","status":"Running","tab":[1,"old"]}],"activity":{}});
    fail.store(true, Ordering::SeqCst);
    let commands = pair.snapshot(snapshot.to_string());
    assert_eq!(
        commands.len(),
        1,
        "failed read must not replace published project names"
    );
    fail.store(false, Ordering::SeqCst);
    let commands = pair.event(Event::Timer(yinz_types::units::FractionalSeconds::new(5.0)));
    assert!(commands
        .iter()
        .any(|command| command.get("SetTabProjects").is_some()));
    let commands = pair.event(Event::Timer(yinz_types::units::FractionalSeconds::new(5.0)));
    assert_eq!(
        commands,
        vec![json!({"SetTimeout":5.0})],
        "successful retry stops rereading unchanged snapshots"
    );
    pair.finish_test(&[
        (CONTEXT_SOURCES, 3),
        (ENTRY_VERSION, 1),
        (SESSION_ROWS, 1),
        (IMPORT_GUARD, 1),
        (LEGACY_FILE, 1),
        (ONE_IDENTITY, 1),
        (PROVIDER_COLUMN, 2),
        (REGISTRY_COLUMNS, 3),
        (SERVICE_LOOKUP, 1),
        (SNAPSHOT_SENDER, 1),
    ]);
}

// The cases below have no recording. They run against the real plugin data store.

fn agent_snapshot(root: &str) -> Value {
    json!({"panes":[{"pane_id":2,"title":"agent","command":"claude","cwd":root,
            "status":"Running","tab":[1,"old"]}],
        "activity":{},"yinz_session_name":"main",
        "repositories":{root:{"root":root,"common_dir":format!("{root}/.git")}}})
}

#[test]
fn project_store_shows_a_legacy_timeline_that_only_its_payload_holds() {
    let root = tempfile::tempdir().unwrap();
    let mut live = Live::loaded(root.path());
    let run = json!({"id":"legacy","pane_id":7,"kind":"claude","started_at_ms":NOW - 60_000,
        "cwd":"/work","revision":2,"entries":[
            {"revision":1,"kind":"prompt","text":"fix it","created_at_ms":NOW - 60_000},
            {"revision":2,"kind":"result","text":"fixed","created_at_ms":NOW}]});
    live.data.apply(
        store::SHARED,
        &[Mutation::put(agents::rows::RUN_ENTITY)
            .uid("legacy")
            .set("pane_id", 7_i64)
            .set("kind", "claude")
            .set("started_at_ms", NOW as i64 - 60_000)
            .set("payload", run.to_string())
            .build()],
    );
    let stored = live
        .data
        .fetch(&agents::rows::run_by_id_request("legacy").in_namespace(store::SHARED));

    let entries =
        FetchRequest::entity(agents::rows::ENTRY_ENTITY).filter(Pred::eq("run_id", "legacy"));
    live.expect_fetch(registry_request()).unwrap();
    live.expect_fetch(agents::rows::run_by_id_request("legacy"))
        .unwrap();
    live.expect(PluginCommand::DataCount {
        request: entries.clone().in_namespace(store::SHARED),
    })
    .unwrap();
    live.expect_fetch(entries.sort_by("revision", SortDir::Desc).limit(20))
        .unwrap();
    live.unrecorded(
        "agent_run",
        json!({"run_id":"legacy"}),
        json!({"ok":true,"data":{
            "run_id":"legacy","kind":"claude","title":"fix it","pane_id":7,"session":"",
            "host_id":"","cwd":"/work","project":null,"active":true,"outcome":"active",
            "started_at_ms":NOW - 60_000,"ended_at_ms":null,"age":"1m","summary":null,
            "shown":2,"entry_count":2,"earlier":false,"next_revision":null,"more":false,
            "entries":[
                {"revision":1,"kind":"prompt","created_at_ms":NOW - 60_000,"age":"1m","text":"fix it"},
                {"revision":2,"kind":"result","created_at_ms":NOW,"age":"now","text":"fixed"}]}}),
    );
    assert_eq!(
        live.data
            .fetch(&agents::rows::run_by_id_request("legacy").in_namespace(store::SHARED)),
        stored,
        "reading a legacy run leaves it as it was"
    );
}

/// `yinz action project-remember` adopts a discovered project while discovery decides to absorb it.
#[test]
fn project_store_discovery_never_deletes_a_project_remembered_meanwhile() {
    let root = tempfile::tempdir().unwrap();
    let mut live = Live::loaded(root.path());
    let mut src = projects::validate("src", "/work/agent/src").unwrap();
    src.discovered = true;
    live.data
        .apply(store::SHARED, &[projects::to_mutation(&src)]);
    let found = projects::Repository {
        common_dir: Some("/work/agent/.git".into()),
        ..projects::Repository::folder("/work/agent")
    };
    let discovery = |live: &mut Live, remember: bool| {
        let rows = live.registry_rows();
        live.expect_fetch(registry_request()).unwrap();
        let mutations = projects::plan_discovery(&rows, std::slice::from_ref(&found))
            .unwrap()
            .1;
        if remember {
            let (_, edit) =
                projects::plan_remember(&rows, "src", Some("/work/agent/src"), None).unwrap();
            live.data.apply(store::SHARED, &edit);
        }
        live.expect(PluginCommand::DataApply {
            namespace: Some(store::SHARED.into()),
            mutations,
        })
    };

    live.expect(PluginCommand::GetPluginIdsForUrl(
        "yinz:agent-service".into(),
    ))
    .unwrap();
    let refused = discovery(&mut live, true).unwrap_err();
    assert!(refused.starts_with("data conflict: "), "{refused}");
    let snapshot = message(
        PipeSource::Plugin(PluginId::new(AGENT_SERVICE)),
        "agent_snapshot",
        Some(agent_snapshot("/work/agent").to_string()),
        Some(1),
    );
    live.deliver(snapshot, Some(false));
    let registry = projects::from_rows(&live.registry_rows());
    assert_eq!(registry.keys().collect::<Vec<_>>(), ["src"]);
    assert!(!registry["src"].discovered);

    discovery(&mut live, false).unwrap();
    live.expect_context(&[("agent", "/work/agent"), ("src", "/work/agent/src")]);
    live.expect(PluginCommand::SetTabProjects(
        serde_json::from_value(json!({"1":"agent"})).unwrap(),
    ))
    .unwrap();
    live.expect(PluginCommand::SetTimeout(RETRY)).unwrap();
    live.update(Event::Timer(RETRY), false);
    let registry = projects::from_rows(&live.registry_rows());
    assert_eq!(registry.keys().collect::<Vec<_>>(), ["agent", "src"]);
}
