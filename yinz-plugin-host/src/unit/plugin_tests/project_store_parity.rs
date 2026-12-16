use super::agent_service_parity::{deliver, pipe_sends};
use super::runtime_parity::json_reply;
use super::{
    data_parity::DataHost,
    runtime_parity::{default_reply, Responder, SteelReference, WasmReference},
};
use agent_proto::{agents, projects, service_api, store, wire};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc,
    },
};
use yinz_types::data::*;
use yinz_types::internal_ids::{HostId, PluginId};
use yinz_types::plugin_data::REV_ABSENT;

const AGENT_SERVICE: u32 = 9;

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
fn host(data: &Arc<DataHost>, root: &Path) -> Responder {
    let root = root.to_owned();
    data.responder(Arc::new(move |command| match command {
        PluginCommand::GetAgentProviders => Some(json_reply(serde_json::json!([]))),
        PluginCommand::GetSessionList => Some(session_list()),
        PluginCommand::FsRead {
            path,
            offset,
            max_bytes,
        } => Some(
            std::fs::read(root.join(path.strip_prefix("/cache").unwrap()))
                .map(|bytes| {
                    crate::response::DecodedResponse::Bytes(
                        bytes
                            .into_iter()
                            .skip(offset.unwrap_or(0) as usize)
                            .take(max_bytes.unwrap_or(4194304))
                            .collect(),
                    )
                })
                .map_err(|e| e.to_string()),
        ),
        _ => default_reply(command),
    }))
}
/// Scheme accepts snapshots only from the session's agent service, so its host runs one.
fn with_agent_service(responder: Responder) -> Responder {
    Arc::new(move |command| match command {
        PluginCommand::GetPluginIdsForUrl(url) if url == "yinz:agent-service" => {
            Some(json_reply(vec![AGENT_SERVICE]))
        },
        _ => responder(command),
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
    }
}
struct Pair {
    wasm: WasmReference,
    steel: SteelReference,
    databases: [Arc<DataHost>; 2],
    seq: u64,
    _root: tempfile::TempDir,
}
impl Pair {
    fn new(legacy: Option<&str>) -> Self {
        Self::with_host(legacy, host)
    }
    fn with_host(
        legacy: Option<&str>,
        make_host: impl Fn(&Arc<DataHost>, &Path) -> Responder,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        if let Some(projects) = legacy {
            std::fs::write(root.path().join("projects.json"), projects).unwrap();
        }
        let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
        let databases = [
            DataHost::with_clock("project-store", clock.clone()),
            DataHost::with_clock("project-store", clock.clone()),
        ];
        let mut pair = Self {
            wasm: WasmReference::with_clock(
                "project-store",
                BTreeMap::new(),
                root.path(),
                make_host(&databases[0], root.path()),
                Some(clock.clone()),
            ),
            steel: SteelReference::with_clock(
                "project-store",
                BTreeMap::new(),
                root.path(),
                with_agent_service(make_host(&databases[1], root.path())),
                Some(clock),
            ),
            databases,
            seq: 0,
            _root: root,
        };
        pair.commands();
        pair
    }
    fn commands(&mut self) -> Vec<Value> {
        self.commands_with(|_| false)
    }
    /// Compares commands after dropping those only Scheme sends.
    fn commands_with(&mut self, steel_only: fn(&Value) -> bool) -> Vec<Value> {
        self.commands_for_search(steel_only, None)
    }
    fn commands_for_search(
        &mut self,
        steel_only: fn(&Value) -> bool,
        exact_run: Option<&str>,
    ) -> Vec<Value> {
        // The original reads through WASI; Scheme uses the permission-checked FS command.
        let app = |commands: Vec<Value>| {
            commands
                .into_iter()
                .filter(|command| command.get("FsRead").is_none())
                .collect::<Vec<_>>()
        };
        let expected = app(self.wasm.take_commands());
        let mut comparable = expected.clone();
        let normalize = |mut commands: Vec<Value>| {
            for command in &mut commands {
                if let Some(def) = command.pointer_mut("/DataDefineEntity/def")
                    && def["name"] == agents::rows::ENTRY_ENTITY
                    && def["version"] == 7
                {
                    // The retained Wasm reference predates nullable worker/turn
                    // attribution and its resolution marker. Assert the complete new
                    // schema before comparing the unchanged declaration and archive
                    // paging trace.
                    assert_eq!(
                        *def,
                        serde_json::to_value(store::agent_run_entry_def()).unwrap()
                    );
                    def["version"] = json!(4);
                    def["attrs"].as_array_mut().unwrap().retain(|attr| {
                        !matches!(
                            attr["name"].as_str(),
                            Some("worker_id" | "conversation_turn_id" | "attribution_resolved")
                        )
                    });
                }
                if let Some(request) = command.pointer_mut("/DataFetch/request")
                    && request["entity"] == agents::rows::RUN_ENTITY
                    && (request["select"]
                        == json!(["uid", "rev", "payload", "host_id", "yinz_session_name"])
                        || request["select"] == json!(["payload", "host_id", "yinz_session_name"]))
                {
                    // Original by-ID reads predate revision and owner-column restoration.
                    request["select"] = json!(["payload"]);
                }
                // Original traces predate source descriptions; the publisher test checks those.
                if let Some(context) = command
                    .get_mut("SetProjectContext")
                    .and_then(Value::as_array_mut)
                {
                    context.truncate(2);
                }
                if let Some(output) = command.get_mut("CliPipeOutput") {
                    let text = output[1].as_str().unwrap();
                    assert!(text.ends_with('\n'), "CLI replies terminate with a newline");
                    // JSON object order is unspecified; raw text and array order remain exact.
                    if let Ok(value) = serde_json::from_str::<Value>(text) {
                        output[1] = value;
                    }
                }
                if let Some(message) = command.get_mut("MessageToPlugin")
                    && message["message_name"] == "yinz_rpc_reply"
                {
                    message["message_payload"] =
                        serde_json::from_str(message["message_payload"].as_str().unwrap()).unwrap();
                }
            }
            for command in &mut commands {
                super::runtime_parity::legacy_provider_agents(command);
            }
            commands
        };
        let mut actual = app(self.steel.take_commands());
        actual.retain(|command| !steel_only(command));
        if let Some(run) = exact_run {
            // Explicit searches now check the run before reading its entries.
            let request = agents::rows::run_by_id_request(run).in_namespace(store::SHARED);
            assert_eq!(actual[1], json!({"DataFetch":{"request":request}}));
            actual.remove(1);
            if self.databases[1].fetch(&request).is_empty() {
                let scope = json!({"In":["run_id",[{"Text":run}]]});
                comparable.retain(|command| {
                    let request = &command["DataFetch"]["request"];
                    if request["entity"] != agents::rows::ENTRY_ENTITY {
                        return true;
                    }
                    assert!(
                        request["filter"] == scope
                            || request["filter"]["And"]
                                .as_array()
                                .is_some_and(|parts| parts.contains(&scope))
                    );
                    false
                });
            }
        }
        assert_eq!(
            normalize(actual),
            normalize(comparable),
            "project-store runtime command mismatch"
        );
        expected
    }
    fn request(&mut self, name: &str, payload: Option<String>) -> Vec<Value> {
        self.send(PipeSource::Cli("request".into()), name, payload)
    }
    fn send(&mut self, source: PipeSource, name: &str, payload: Option<String>) -> Vec<Value> {
        let request = payload
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let exact_run = request
            .as_ref()
            .filter(|request| request["op"] == "agent_history_search")
            .and_then(|request| request["args"]["run_id"].as_str());
        let message = message(source, name, payload, None);
        assert_eq!(self.steel.pipe(&message), self.wasm.pipe(&message));
        self.commands_for_search(|_| false, exact_run)
    }
    /// Intended divergence: the recorded original trusted snapshots from any sender.
    /// Scheme receives them from the agent service with an increasing sequence number.
    fn snapshot(&mut self, name: &str, payload: Option<String>) -> Vec<Value> {
        self.seq += 1;
        let original = message(
            PipeSource::Cli("request".into()),
            name,
            payload.clone(),
            None,
        );
        let trusted = message(
            PipeSource::Plugin(PluginId::new(AGENT_SERVICE)),
            name,
            payload,
            Some(self.seq),
        );
        assert_eq!(self.steel.pipe(&trusted), self.wasm.pipe(&original));
        // Scheme resolves the service id before trusting it.
        self.commands_with(|command| command.get("GetPluginIdsForUrl").is_some())
    }
    fn op(&mut self, name: &str, op: &str, args: Value) -> Value {
        let commands = self.request(
            name,
            Some(json!({"op":op,"args":args,"structured_reply":true}).to_string()),
        );
        let output = commands
            .iter()
            .find_map(|command| command.get("CliPipeOutput"))
            .unwrap()[1]
            .as_str()
            .unwrap();
        serde_json::from_str(output).unwrap()
    }
    fn mutate(&mut self, op: &str, args: Value) -> Value {
        self.op("store_mutate", op, args)
    }
    fn query(&mut self, op: &str, args: Value) -> Value {
        self.op("store_query", op, args)
    }
    fn current_query(&mut self, op: &str, args: Value) -> Value {
        let message = message(
            PipeSource::Cli("request".into()),
            "store_query",
            Some(json!({"op":op,"args":args,"structured_reply":true}).to_string()),
            None,
        );
        self.steel.pipe(&message);
        let commands = self.steel.take_commands();
        let output = commands
            .iter()
            .find_map(|command| command.get("CliPipeOutput"))
            .unwrap();
        serde_json::from_str(output[1].as_str().unwrap()).unwrap()
    }
    fn watches(&mut self) {
        let left = self.databases[0].changed();
        assert_eq!(self.databases[1].changed(), left);
        for event in left {
            assert_eq!(self.steel.update(&event), self.wasm.update(&event));
            self.commands();
        }
    }
    fn event(&mut self, event: Event) -> Vec<Value> {
        assert_eq!(self.steel.update(&event), self.wasm.update(&event));
        self.commands()
    }
    fn rows(&self) {
        for def in store::shared_defs() {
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
    fn reload(&mut self) {
        let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
        self.wasm = WasmReference::with_clock(
            "project-store",
            BTreeMap::new(),
            self._root.path(),
            host(&self.databases[0], self._root.path()),
            Some(clock.clone()),
        );
        self.steel = SteelReference::with_clock(
            "project-store",
            BTreeMap::new(),
            self._root.path(),
            with_agent_service(host(&self.databases[1], self._root.path())),
            Some(clock),
        );
        self.commands();
    }
}

#[test]
fn project_store_actual_runtimes_match_project_commands() {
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
    pair.rows();
}

#[test]
fn project_store_actual_runtimes_match_archive_empty_and_invalid_requests() {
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
    pair.rows();
}

#[test]
fn project_store_actual_runtimes_match_archive_pages_scopes_and_search() {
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
    for regex in [false, true] {
        for (args, expected) in [
            (
                json!({"run_id":"claude:first","run_session":"main","host_id":"parity-host-id","project":"work"}),
                18,
            ),
            (
                json!({"run_id":"claude:legacy","run_session":"main","host_id":"parity-host-id"}),
                18,
            ),
            (json!({"run_id":"claude:first","run_session":"other"}), 0),
            (
                json!({"run_id":"claude:third","host_id":"parity-host-id"}),
                0,
            ),
            (json!({"run_id":"claude:legacy","project":"work"}), 0),
            (json!({"run_id":"claude:first","kind":"codex"}), 0),
            (json!({"run_id":"claude:first","active":false}), 0),
            (
                json!({"run_id":"claude:first","since_ms":1_700_000_000_001i64}),
                0,
            ),
            (json!({"run_id":"missing"}), 0),
        ] {
            let mut args = args;
            args["query"] = json!("needle");
            args["regex"] = json!(regex);
            // These corrected filter semantics have no counterpart in the historical recording.
            let result = pair.current_query("agent_history_search", args);
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(result["data"]["count"], expected, "{result}");
        }
    }
    pair.rows();
}

#[test]
fn project_store_actual_runtimes_match_real_legacy_import_files() {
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
    std::fs::write(pair._root.path().join("projects.json"), "{}").unwrap();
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
    pair.rows();
}

#[test]
fn project_store_actual_runtimes_match_discovery_context() {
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
    pair.snapshot("agent_snapshot", Some("bad".into()));
    pair.snapshot("agent_snapshot", Some(snapshot.to_string()));
    pair.watches();
    pair.query("project_list", json!({}));
    pair.snapshot("agent_snapshot", Some(snapshot.to_string()));
    snapshot["panes"] = json!([]);
    pair.snapshot("agent_snapshot", Some(snapshot.to_string()));
    let payload = json!({"op":"project_list","structured_reply":true,"request_id":"correlated-1"})
        .to_string();
    for id in [8, 7] {
        let message = message(
            PipeSource::Plugin(PluginId::new(id)),
            "store_query",
            Some(payload.clone()),
            None,
        );
        // The recording predates removal of the panel's authorization exception.
        pair.wasm.pipe(&message);
        pair.wasm.take_commands();
        pair.steel.pipe(&message);
        assert!(
            pair.steel.take_commands().is_empty(),
            "plugin store RPC is ignored"
        );
    }
    pair.rows();
}

#[test]
fn project_store_actual_runtimes_retry_failed_discovery_without_clearing_context() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "project_store_actual_runtimes_retry_failed_discovery_without_clearing_context",
    );
    use std::sync::atomic::{AtomicBool, Ordering};
    let fail = Arc::new(AtomicBool::new(false));
    let mut pair = Pair::with_host(None, |data, root| {
        let responder = host(data, root);
        let fail = fail.clone();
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
    let commands = pair.snapshot("agent_snapshot", Some(snapshot.to_string()));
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
    pair.rows();
}

#[test]
fn project_store_accepts_rust_snapshots_only_from_the_agent_service_in_order() {
    let root = tempfile::tempdir().unwrap();
    let data = DataHost::new("project-store");
    let resolver = Arc::new(AtomicU32::new(AGENT_SERVICE));
    let host = host(&data, root.path());
    let mut steel = SteelReference::with_clock(
        "project-store",
        BTreeMap::new(),
        root.path(),
        Arc::new({
            let resolver = resolver.clone();
            move |command| match command {
                PluginCommand::GetPluginIdsForUrl(url) if url == service_api::SERVICE_LOCATION => {
                    Some(json_reply([resolver.load(Ordering::SeqCst)]))
                },
                _ => host(command),
            }
        }),
        Some(Arc::new(AtomicU64::new(90_000))),
    );
    let store_id = PluginId::new(1);
    let service = PipeSource::Plugin(PluginId::new(AGENT_SERVICE));
    let foreign = PipeSource::Plugin(PluginId::new(8));
    let cli = PipeSource::Cli("forged".into());
    let replacement_id = PluginId::new(43);
    let replacement = PipeSource::Plugin(replacement_id);

    let check_subscription = |commands| {
        let sends = pipe_sends(commands, wire::AGENT_SUBSCRIBE);
        assert_eq!(sends, [service_api::subscribe(None)]);
        let pipe = deliver(&sends[0], PipeSource::Plugin(store_id), None);
        assert_eq!(
            service_api::decode_subscription(&pipe),
            Some(service_api::Subscription::Snapshot(
                service_api::SnapshotSubscription {
                    requester: Some(store_id),
                    open_request: None
                },
            ))
        );
    };
    check_subscription(steel.take_commands());

    let reply = |repository: &str| -> wire::PollReply {
        serde_json::from_value(json!({
            "panes":[{"pane_id":2,"title":"agent","command":"claude","cwd":repository,"status":"Running","tab":[1,"old"]}],
            "activity":{},"manual_kinds":{"2":"claude"},"yinz_session_name":"main",
            "repositories":{repository:{"root":repository,"common_dir":format!("{repository}/.git"),
                "remote":format!("https://example.com{repository}.git"),"branch":"main","worktree_status":"primary"}}
        })).unwrap()
    };
    let snapshot =
        |seq, repository| service_api::snapshot(store_id, seq, &reply(repository), None).unwrap();
    let send = |steel: &mut SteelReference, from: &PipeSource, command: &MessageToPlugin| {
        steel.pipe(&deliver(command, from.clone(), Some(store_id)));
        steel.take_commands()
    };
    let effects = |commands: Vec<Value>| -> Vec<Value> {
        commands
            .into_iter()
            .filter(|command| {
                ["DataApply", "SetTabProjects", "SetProjectContext"]
                    .iter()
                    .any(|name| command.get(name).is_some())
            })
            .collect()
    };
    let hello = |steel: &mut SteelReference, from: &PipeSource| {
        steel.pipe(&deliver(&service_api::hello(), from.clone(), None));
        let commands = steel.take_commands();
        assert!(effects(commands.clone()).is_empty());
        check_subscription(commands);
    };
    let projects = || {
        data.fetch(&FetchRequest::entity("project").in_namespace(store::SHARED))
            .len()
    };

    hello(&mut steel, &cli);
    // The trusted store client, plugin 7, is still not the agent service.
    for source in [&foreign, &PipeSource::Plugin(PluginId::new(7)), &cli] {
        let commands = send(&mut steel, source, &snapshot(1, "/forged"));
        assert!(effects(commands).is_empty(), "{source:?}");
    }
    let missing_seq = snapshot(1, "/forged").with_args(BTreeMap::new());
    assert!(effects(send(&mut steel, &service, &missing_seq)).is_empty());
    assert_eq!(projects(), 0);

    let mut sequence = service_api::ReplySequence::default();
    let first = snapshot(2, "/work");
    assert!(sequence
        .accept_snapshot(&deliver(&first, service.clone(), Some(store_id)), || {
            Some(PluginId::new(AGENT_SERVICE))
        })
        .is_some());
    assert!(!effects(send(&mut steel, &service, &first)).is_empty());
    assert_eq!(projects(), 1);
    let latest = steel.runtime.value("latest").unwrap();
    let malformed = snapshot(99, "/malformed").with_payload("{");
    assert!(effects(send(&mut steel, &service, &malformed)).is_empty());
    let mut oversized = reply("/oversized");
    // Each activity entry takes four visits before counting the surrounding fields.
    oversized.activity = (0..(yinz_types::json_bridge::MAX_INPUT_ITEMS / 4) as u32)
        .map(|id| (id, (0, 0)))
        .collect();
    let oversized = service_api::snapshot(store_id, 99, &oversized, None).unwrap();
    assert!(sequence
        .accept_snapshot(
            &deliver(&oversized, service.clone(), Some(store_id)),
            || unreachable!(),
        )
        .is_none());
    assert!(effects(send(&mut steel, &service, &oversized)).is_empty());
    assert_eq!(steel.runtime.value("service-seq").unwrap(), 2);
    assert_eq!(steel.runtime.value("latest").unwrap(), latest);
    let mut quiet = reply("/quiet");
    quiet.panes = None;
    let quiet = service_api::snapshot(store_id, 4, &quiet, None).unwrap();
    assert!(sequence
        .accept_snapshot(&deliver(&quiet, service.clone(), Some(store_id)), || {
            unreachable!()
        })
        .unwrap()
        .panes
        .is_none());
    assert!(effects(send(&mut steel, &service, &quiet)).is_empty());
    assert_eq!(steel.runtime.value("latest").unwrap(), latest);
    assert_eq!(steel.runtime.value("service-seq").unwrap(), 4);
    for seq in [4, 3, 2, 1] {
        assert!(
            effects(send(&mut steel, &service, &snapshot(seq, "/stale"))).is_empty(),
            "seq {seq}"
        );
    }

    hello(&mut steel, &foreign);
    assert!(effects(send(&mut steel, &service, &snapshot(1, "/stale"))).is_empty());
    assert_eq!(projects(), 1);
    hello(&mut steel, &service);
    assert!(!effects(send(&mut steel, &service, &snapshot(1, "/restarted"))).is_empty());
    assert_eq!(projects(), 2);

    resolver.store(replacement_id.get(), Ordering::SeqCst);
    let commands = send(&mut steel, &replacement, &snapshot(0, "/zero"));
    assert!(commands
        .iter()
        .any(|command| command["GetPluginIdsForUrl"] == service_api::SERVICE_LOCATION));
    assert!(effects(commands).is_empty());
    assert_eq!(
        steel.runtime.value("service-id").unwrap(),
        replacement_id.get()
    );
    assert_eq!(steel.runtime.value("service-seq").unwrap(), 0);
    assert!(effects(send(&mut steel, &service, &snapshot(100, "/old-service"))).is_empty());
    assert!(!effects(send(&mut steel, &replacement, &snapshot(1, "/replacement"))).is_empty());
    assert!(effects(send(&mut steel, &service, &snapshot(101, "/old-service"))).is_empty());
    assert_eq!(projects(), 3);
}

#[test]
fn project_store_ignores_retired_arrangement_pipes() {
    let root = tempfile::tempdir().unwrap();
    let data = DataHost::new("project-store");
    let mut steel = SteelReference::new(
        "project-store",
        BTreeMap::new(),
        root.path(),
        with_agent_service(host(&data, root.path())),
    );
    let cli = PipeSource::Cli("old-client".into());
    steel.pipe(&message(cli.clone(), "agent_hello", None, None));
    steel.take_commands();
    let projects = || data.fetch(&FetchRequest::entity("project").in_namespace(store::SHARED));
    let before = projects();
    let snapshot = json!({"panes":[{"pane_id":2,"title":"agent","command":"claude","cwd":"/work","status":"Running","tab":[1,"old"]}],
        "activity":{},"yinz_session_name":"main","repositories":{"/work":{"root":"/work",
            "common_dir":"/work/.git","remote":"https://example.com/work.git",
            "branch":"main","worktree_status":"primary"}}})
    .to_string();
    for (source, name, payload) in [
        (cli.clone(), "arrange_panes_by_project", None),
        (cli, "arrange_projects_snapshot", Some(snapshot.clone())),
        (
            PipeSource::Plugin(PluginId::new(AGENT_SERVICE)),
            "arrange_projects_snapshot",
            Some(snapshot),
        ),
    ] {
        steel.pipe(&message(source, name, payload, Some(1)));
        let effects = steel.take_commands();
        assert!(effects.is_empty(), "{name}: {effects:?}");
        assert_eq!(projects(), before);
    }
}

#[test]
fn project_store_publishes_saved_sources_and_source_edits() {
    let root = tempfile::tempdir().unwrap();
    let data = DataHost::new("project-store");
    let mut steel = SteelReference::new(
        "project-store",
        BTreeMap::new(),
        root.path(),
        with_agent_service(host(&data, root.path())),
    );
    steel.take_commands();
    for remote in [
        json!(" git@github.com:owner/雪.git "),
        Value::Null,
        json!(""),
        json!("  "),
    ] {
        let registry = json!({"notes": {"root": "/home/[notes]", "remote": remote}});
        steel
            .runtime
            .invoke("publish-context", vec![registry, Value::Null])
            .unwrap();
        let commands = steel.take_commands();
        let expected = if remote.as_str().is_some_and(|r| !r.trim().is_empty()) {
            remote.clone()
        } else {
            json!("/home/[notes]")
        };
        if remote == json!("") || remote == json!("  ") {
            assert!(commands.is_empty(), "unchanged source is not republished");
        } else {
            assert_eq!(
                commands,
                vec![json!({"SetProjectContext": [["notes"], [], {"notes": expected}]})]
            );
        }
    }
    steel
        .runtime
        .invoke(
            "publish-context",
            vec![json!({"notes": {"root": "/new-root"}}), Value::Null],
        )
        .unwrap();
    assert_eq!(
        steel.take_commands(),
        vec![json!({"SetProjectContext": [["notes"], [], {"notes": "/new-root"}]})]
    );
}
