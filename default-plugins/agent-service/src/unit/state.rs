use super::*;
use agent_proto::{
    service_api::SnapshotSubscription,
    wire::{AGENT_COUNTS, AGENT_SNAPSHOT},
};
use project_data::store::Local;
use serde_json::Value;
use std::cell::RefCell;

pub(crate) const TERM: TerminalId = TerminalId::new(7);
const FIRST: TabId = TabId::new(10);
const SECOND: TabId = TabId::new(20);
const SUBSCRIBER: PluginId = PluginId::new(1);

pub(crate) fn state() -> State {
    State::new(HostId::new("h1"), Vec::new())
}

pub(crate) fn pane(id: TerminalId, title: &str, command: Option<&str>) -> PaneInfo {
    PaneInfo {
        id: PaneId::Terminal(id),
        title: title.into(),
        process: PaneInfoProcess {
            terminal_command: command.map(str::to_owned),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub(crate) fn tab(position: usize, id: TabId, active: bool) -> TabInfo {
    TabInfo {
        position: TabPosition::new(position),
        tab_id: id,
        name: format!("tab {id}"),
        active,
        ..Default::default()
    }
}

pub(crate) fn report(buckets: impl IntoIterator<Item = (usize, Vec<PaneInfo>)>) -> PaneManifest {
    PaneManifest {
        panes: buckets
            .into_iter()
            .map(|(position, panes)| (TabPosition::new(position), panes))
            .collect(),
    }
}

fn session(name: &str, panes: PaneManifest, tabs: Vec<TabInfo>) -> SessionInfo {
    SessionInfo {
        name: SessionName::new(name),
        host_id: Some(HostId::new("checkpoint-host")),
        is_current_session: true,
        panes,
        tabs,
        ..Default::default()
    }
}

pub(crate) fn settle(state: &mut State, panes: Vec<PaneInfo>) -> Effects {
    state.stage_panes(report([(0, panes)]));
    state.settle_tabs(&[tab(0, FIRST, true)])
}

pub(crate) fn publish(state: &mut State) -> Vec<MessageToPlugin> {
    state.publish(Enrichment::default(), false, None).unwrap()
}

pub(crate) fn subscribe(state: &mut State) {
    state
        .publish(
            Enrichment::default(),
            false,
            Some(Subscription::Snapshot(SnapshotSubscription {
                requester: Some(SUBSCRIBER),
                open_request: None,
            })),
        )
        .unwrap();
    state
        .publish(
            Enrichment::default(),
            false,
            Some(Subscription::Counts(SUBSCRIBER)),
        )
        .unwrap();
}

pub(crate) fn payload(messages: &[MessageToPlugin], name: &str) -> Value {
    let message = messages
        .iter()
        .find(|message| message.message_name == name)
        .unwrap();
    serde_json::from_str(message.message_payload.as_deref().unwrap()).unwrap()
}

fn backend() -> CheckedBackend {
    let local = Local::shared("agent-service");
    local.define_all(&store::shared_defs()).unwrap();
    CheckedBackend {
        local,
        impairment: None,
        reads: RefCell::default(),
    }
}

struct CheckedBackend {
    local: Local,
    impairment: Option<(&'static str, bool)>,
    reads: RefCell<Vec<String>>,
}

impl Backend for CheckedBackend {
    fn fetch(&self, request: &FetchRequest) -> std::result::Result<DataRows, String> {
        assert_eq!(request.limit, store::LIST_FETCH_LIMIT);
        self.reads.borrow_mut().push(request.entity.clone());
        let impairment = self
            .impairment
            .filter(|(entity, _)| *entity == request.entity);
        if impairment == Some((request.entity.as_str(), false)) {
            return Err("injected metadata read failure".into());
        }
        let mut rows = self.local.fetch(request)?;
        rows.truncated |= impairment.is_some();
        Ok(rows)
    }

    fn define(&self, def: &EntityDef) -> std::result::Result<DataSchemaInfo, String> {
        self.local.define(def)
    }

    fn count(&self, request: &FetchRequest) -> std::result::Result<u64, String> {
        self.local.count(request)
    }

    fn apply(&self, mutations: Vec<Mutation>) -> std::result::Result<ApplyReport, WriteError> {
        self.local.apply(mutations)
    }

    fn watch(
        &self,
        request: &FetchRequest,
        mode: WatchMode,
    ) -> std::result::Result<DataWatchHandle, String> {
        self.local.watch(request, mode)
    }
}

#[test]
fn delayed_bootstrap_keeps_live_owner_layout_command_clear_and_cwd() {
    let db = backend();
    let mut state = state();
    let (effects, metadata) = state.bootstrap(None, BTreeMap::new(), &db);
    metadata.unwrap();
    assert!(effects.cleanup.is_empty());
    assert!(!state.bootstrapped());
    assert!(state.snapshot().panes.is_none());
    assert!(db.reads.borrow().is_empty());
    let (_, metadata) = state.session_update(None, None, &db);
    metadata.unwrap();
    assert!(db.reads.borrow().is_empty());
    subscribe(&mut state);

    let mut live = pane(TERM, "live", Some("sh"));
    live.process.host = Some("remote-host".into());
    let current = session(
        "live-session",
        report([(0, vec![live.clone()])]),
        vec![tab(0, SECOND, true)],
    );
    state.session_update(Some(current), None, &db).1.unwrap();
    state.observe_event(Observation::Command {
        pane: TERM,
        argv: vec![],
        is_foreground: false,
    });
    state.observe_event(Observation::Cwd {
        pane: TERM,
        cwd: "/new//checkout/".into(),
    });
    // A manifest still carrying a command must not undo a known clear.
    live.process.terminal_command = Some("codex".into());
    state.stage_panes(report([(0, vec![live])]));
    state.settle_tabs(&[tab(0, SECOND, true)]);
    let stale = session(
        "live-session",
        report([(0, vec![pane(TERM, "stale", Some("codex"))])]),
        vec![tab(0, FIRST, true)],
    );
    state
        .bootstrap(
            Some(stale),
            BTreeMap::from([(
                TERM,
                BootstrapLookup {
                    command: Some(vec!["codex".into()]),
                    cwd: Some("/old/checkout".into()),
                },
            )]),
            &db,
        )
        .1
        .unwrap();
    assert!(state.bootstrapped());
    assert_eq!(
        state.owner(),
        &Owner::new("h1".into(), "live-session".into())
    );
    let messages = publish(&mut state);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    let terminal = &snapshot["panes"][0];
    assert_eq!(terminal["title"], "live");
    assert_eq!(terminal["tab"][0], SECOND.get());
    assert_eq!(terminal["cwd"], "/new/checkout");
    assert_eq!(terminal["host"], "remote-host");
    assert!(terminal["command"].is_null());
    assert!(terminal["detected"].is_null());
    assert!(messages
        .iter()
        .all(|message| message.message_name != AGENT_COUNTS));
}

#[test]
fn bootstrap_from_an_older_session_cannot_seed_the_live_owner() {
    let db = backend();
    let mut state = state();
    let tabs = vec![tab(0, FIRST, true)];
    let live = report([(0, vec![pane(TERM, "live", None)])]);
    let stale = report([(0, vec![pane(TERM, "stale", Some("codex"))])]);
    state
        .session_update(Some(session("live", live, tabs.clone())), None, &db)
        .1
        .unwrap();
    state
        .bootstrap(Some(session("old", stale, tabs)), BTreeMap::new(), &db)
        .1
        .unwrap();
    assert_eq!(state.owner().yinz_session_name.as_str(), "live");
    let terminal = &state.snapshot().panes.as_ref().unwrap()[0];
    assert_eq!(terminal.title, "live");
    assert!(terminal.command.is_none());
    assert!(terminal.detected.is_none());
}

#[test]
fn bootstrap_seeds_missing_lookup_data_and_distinguishes_an_empty_view() {
    let db = backend();
    let mut state = state();
    let (effects, metadata) = state.bootstrap(
        Some(session("empty", PaneManifest::default(), vec![])),
        BTreeMap::new(),
        &db,
    );
    metadata.unwrap();
    assert!(effects.cleanup.is_empty());
    assert!(state.bootstrapped());
    assert!(state.snapshot().panes.as_ref().unwrap().is_empty());

    let mut state = State::new(HostId::new("h1"), Vec::new());
    state
        .bootstrap(
            Some(session(
                "started",
                report([(0, vec![pane(TERM, "ready", Some("codex"))])]),
                vec![tab(0, FIRST, true)],
            )),
            BTreeMap::from([(
                TERM,
                BootstrapLookup {
                    command: Some(Vec::new()),
                    cwd: Some("/checkout/".into()),
                },
            )]),
            &db,
        )
        .1
        .unwrap();
    let terminal = &state.snapshot().panes.as_ref().unwrap()[0];
    assert_eq!(terminal.command.as_deref(), Some("codex"));
    assert_eq!(terminal.cwd.as_deref(), Some("/checkout"));
}

#[test]
fn held_to_running_replacement_rejects_late_same_id_bootstrap_facts() {
    let db = backend();
    let mut state = state();
    subscribe(&mut state);
    let mut held = pane(TERM, "shell", Some("codex"));
    held.process.is_held = true;
    held.process.cwd = Some("/old".into());
    state
        .session_update(
            Some(session(
                "A",
                report([(0, vec![held.clone()])]),
                vec![tab(0, FIRST, true)],
            )),
            None,
            &db,
        )
        .1
        .unwrap();
    publish(&mut state);
    let effects = settle(&mut state, vec![pane(TERM, "shell", None)]);
    assert!(effects.panes.contains(&(TERM, PaneChange::Replaced)));

    state
        .bootstrap(
            Some(session(
                "A",
                report([(0, vec![held])]),
                vec![tab(0, FIRST, true)],
            )),
            BTreeMap::from([(
                TERM,
                BootstrapLookup {
                    command: Some(vec!["codex".into()]),
                    cwd: Some("/old".into()),
                },
            )]),
            &db,
        )
        .1
        .unwrap();
    let messages = publish(&mut state);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    let terminal = &snapshot["panes"][0];
    for field in ["command", "cwd", "detected"] {
        assert!(terminal[field].is_null(), "{field}: {terminal}");
    }
    assert_eq!(payload(&messages, AGENT_COUNTS)["total"], 0);
}

#[test]
fn split_reports_hold_the_previous_view_until_reorder_or_move_settles() {
    let db = backend();
    let mut state = state();
    let mut first = pane(TERM, "agent", Some("codex"));
    first.focus.is_focused = true;
    let mut floating = pane(TerminalId::new(8), "floating", Some("claude"));
    floating.focus.is_focused = true;
    floating.focus.is_floating = true;
    let two = pane(TerminalId::new(9), "other-tab", None);
    let initial = report([
        (0, vec![first.clone(), floating.clone()]),
        (1, vec![two.clone()]),
    ]);
    state
        .bootstrap(
            Some(session(
                "A",
                initial,
                vec![tab(0, FIRST, true), tab(1, SECOND, false)],
            )),
            BTreeMap::new(),
            &db,
        )
        .1
        .unwrap();
    seed_projects(&db, [("first", None), ("second", None)]);
    db.apply(vec![
        assignment(state.owner(), FIRST, 1),
        assignment(state.owner(), SECOND, 2),
    ])
    .unwrap();
    state.refresh_metadata(&db).unwrap();
    subscribe(&mut state);
    assert_eq!(state.snapshot().focused, Some(TERM.get()));
    let (ss, cs) = (state.snapshot_seq, state.counts_seq);

    let swapped = report([
        (0, vec![two.clone()]),
        (1, vec![first.clone(), floating.clone()]),
    ]);
    state.stage_panes(swapped.clone());
    assert!(publish(&mut state).is_empty());
    assert_eq!((state.snapshot_seq, state.counts_seq), (ss, cs));
    let forced = state.publish(Enrichment::default(), true, None).unwrap();
    let before = payload(&forced, AGENT_SNAPSHOT);
    assert_eq!(before["focused"], TERM.get());
    assert_eq!(before["last_focused_agent"], TERM.get());
    assert_eq!(before["panes"][0]["tab"][0], FIRST.get());
    assert_eq!(before["tab_projects"]["10"], "first");
    assert!(state.settle_tabs(&[tab(0, FIRST, true)]).panes.is_empty());
    assert!(state.is_settling());
    assert!(publish(&mut state).is_empty());

    let mut active = tab(1, FIRST, true);
    active.are_floating_panes_visible = true;
    let tabs = vec![tab(0, SECOND, false), active];
    let effects = state.settle_tabs(&tabs);
    assert!(effects.cleanup.is_empty());
    assert!(effects.panes.is_empty());
    let after = payload(&publish(&mut state), AGENT_SNAPSHOT);
    assert_eq!(after["panes"][0]["tab"][0], FIRST.get());
    assert_eq!(after["panes"][2]["tab"][0], SECOND.get());
    assert_eq!(after["tab_projects"]["20"], "second");
    assert_eq!(after["focused"], 8);
    assert_eq!(after["last_focused_agent"], 8);

    first.focus.is_suppressed = true;
    floating.focus.is_suppressed = true;
    floating.focus.is_stack_list_member = true;
    let moved = report([(0, vec![first, two]), (1, vec![floating])]);
    state.stage_panes(moved.clone());
    assert_eq!(state.live_terminals(), BTreeSet::from([7, 8, 9]));
    assert!(publish(&mut state).is_empty());
    let (effects, metadata) = state.session_update(
        Some(session(
            "A",
            moved,
            vec![tab(0, SECOND, false), tab(1, FIRST, false)],
        )),
        Some(&tabs),
        &db,
    );
    metadata.unwrap();
    assert!(effects.cleanup.is_empty());
    assert!(matches!(
        effects.panes.as_slice(),
        [(
            TERM,
            PaneChange::Location {
                tab: Some(SECOND),
                ..
            }
        )]
    ));
    let view = state.snapshot();
    assert_eq!(view.suppressed_panes[0].pane_id, TERM.get());
    assert_eq!(view.suppressed_panes[0].tab.as_ref().unwrap().0, SECOND);
    assert_eq!(view.panes.as_ref().unwrap()[0].pane_id, 8);
    assert_eq!(view.focused, Some(8));
}

fn seed_projects<'a>(db: &CheckedBackend, names: impl IntoIterator<Item = (&'a str, Option<i64>)>) {
    db.apply(
        names
            .into_iter()
            .map(|(name, replaced)| {
                let mut project = projects::validate(name, "/checkout").unwrap();
                project.replaced_ids.extend(replaced.map(DataRowId::new));
                projects::to_mutation(&project)
            })
            .collect(),
    )
    .unwrap();
}

fn assignment(owner: &Owner, tab: TabId, project: i64) -> Mutation {
    Mutation::put(ASSIGNMENT)
        .uid(format!(
            "{}/{}/{}",
            owner.host_id, owner.yinz_session_name, tab
        ))
        .set("host_id", owner.host_id.clone())
        .set("yinz_session_name", owner.yinz_session_name.clone())
        .set("tab_id", i64::try_from(tab.get()).unwrap())
        .set("project_id", project)
        .set("project", "stale project name")
        .build()
}

#[test]
fn metadata_limits_owner_transition_and_confirmed_cleanup_in_a_shared_store() {
    let mut db = backend();
    let project_names: Vec<_> = (1..=101).map(|id| format!("project-{id}")).collect();
    seed_projects(
        &db,
        project_names
            .iter()
            .map(|name| (name.as_str(), (name == "project-101").then_some(200))),
    );
    let a = Owner::new("h1".into(), "A".into());
    let other_host = Owner::new("h2".into(), "A".into());
    let b = Owner::new("h1".into(), "B".into());
    for (owner, kind, project) in [
        (&a, "codex", 200),
        (&other_host, "agy", 5),
        (&b, "claude", 2),
    ] {
        db.apply(vec![
            agents::rows::latch_mutation(owner, TERM.get(), kind),
            assignment(owner, FIRST, project),
        ])
        .unwrap();
    }

    let terminal = pane(TERM, "shell", Some("sh"));
    let open = report([(0, vec![terminal])]);
    let tabs = vec![tab(0, FIRST, true)];
    let mut state = state();
    state
        .bootstrap(
            Some(session("A", open.clone(), tabs.clone())),
            BTreeMap::new(),
            &db,
        )
        .1
        .unwrap();
    assert_eq!(*db.reads.borrow(), ["agent_latch", ASSIGNMENT, "project"]);
    assert_eq!(state.snapshot().manual_kinds[&TERM.get()], "codex");
    assert_eq!(state.snapshot().tab_projects[&FIRST], "project-101");
    subscribe(&mut state);
    assert_eq!(state.published_counts.as_ref().unwrap().counts.total, 1);

    let mut plugin = pane(TERM, "plugin", None);
    plugin.id = PaneId::Plugin(PluginId::new(TERM.get()));
    let remaining_tabs = [tab(0, SECOND, true)];
    state.stage_panes(report([(0, vec![plugin])]));
    assert!(state.live_terminals().is_empty());
    assert!(publish(&mut state).is_empty());
    let effects = state.settle_tabs(&remaining_tabs);
    assert!(effects.panes.contains(&(TERM, PaneChange::Closed)));
    assert_eq!(db.apply(effects.cleanup).unwrap().per_mutation, [1, 1]);
    for (owner, count) in [(&a, 0), (&other_host, 1), (&b, 1)] {
        for entity in ["agent_latch", ASSIGNMENT] {
            assert_eq!(
                db.count(&store::owned_rows_request(entity, owner)).unwrap(),
                count
            );
        }
    }

    db.apply(vec![
        agents::rows::latch_mutation(&a, TERM.get(), "codex"),
        assignment(&a, FIRST, 101),
    ])
    .unwrap();
    state
        .session_update(Some(session("A", open.clone(), tabs.clone())), None, &db)
        .1
        .unwrap();
    state.refresh_metadata(&db).unwrap();
    publish(&mut state);
    db.impairment = Some(("project", true));
    assert!(state.refresh_metadata(&db).is_err());
    assert_eq!(state.snapshot().tab_projects[&FIRST], "project-101");

    db.impairment = Some((ASSIGNMENT, false));
    let (effects, metadata) = state.session_update(Some(session("B", open, tabs)), None, &db);
    assert!(metadata.is_err());
    assert!(effects.cleanup.is_empty());
    let messages = publish(&mut state);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    assert_eq!(snapshot["yinz_session_name"], "B");
    assert_eq!(snapshot["manual_kinds"], serde_json::json!({}));
    assert_eq!(snapshot["tab_projects"], serde_json::json!({}));
    assert_eq!(payload(&messages, AGENT_COUNTS)["total"], 0);

    db.impairment = None;
    state.refresh_metadata(&db).unwrap();
    let messages = publish(&mut state);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    assert_eq!(snapshot["manual_kinds"]["7"], "claude");
    assert_eq!(snapshot["tab_projects"]["10"], "project-2");
    assert_eq!(payload(&messages, AGENT_COUNTS)["total"], 1);
}

#[test]
fn ambiguous_or_invalid_project_ids_do_not_attach_to_tabs() {
    let db = backend();
    seed_projects(&db, [("current", None), ("competing", Some(1))]);
    let mut state = state();
    let owner = Owner::new("h1".into(), "A".into());
    db.apply(vec![
        assignment(&owner, FIRST, 1),
        assignment(&owner, SECOND, -1),
    ])
    .unwrap();
    state
        .bootstrap(
            Some(session("A", PaneManifest::default(), vec![])),
            BTreeMap::new(),
            &db,
        )
        .1
        .unwrap();
    assert!(state.snapshot().tab_projects.is_empty());
}

#[test]
fn provider_replacement_alone_changes_classification_on_one_state() {
    let provider = AgentProvider {
        kind: "custom-agent".into(),
        executable: "custom-exec".into(),
        ..Default::default()
    };
    let registry = provider::providers();
    let mut with = State::new("h1".into(), vec![provider.clone()]);
    let mut without = state();
    let mut pane = pane(TERM, "custom-agent", Some("wrapper"));
    pane.focus.is_focused = true;
    for state in [&mut with, &mut without] {
        subscribe(state);
        settle(state, vec![pane.clone()]);
        publish(state);
    }
    assert_eq!(with.published_counts.as_ref().unwrap().counts.total, 1);
    assert_eq!(without.published_counts.as_ref().unwrap().counts.total, 0);
    with.replace_providers(Vec::new());
    let messages = publish(&mut with);
    assert_eq!(payload(&messages, AGENT_COUNTS)["total"], 0);
    assert!(messages
        .iter()
        .any(|message| message.message_name == AGENT_SNAPSHOT));
    with.replace_providers(vec![provider]);
    assert_eq!(payload(&publish(&mut with), AGENT_COUNTS)["total"], 1);
    assert_eq!(provider::providers(), registry);
}

#[test]
fn publication_compares_both_streams_and_routes_explicit_replies() {
    let mut state = state();
    subscribe(&mut state);
    let second = PluginId::new(2);
    let messages = state
        .publish(
            Enrichment::default(),
            false,
            Some(Subscription::Snapshot(SnapshotSubscription {
                requester: Some(second),
                open_request: Some("opening"),
            })),
        )
        .unwrap();
    assert_eq!(messages.len(), 2);
    for message in messages {
        assert_eq!(
            message.message_args.get("open_request").map(String::as_str),
            (message.destination_plugin_id == Some(second)).then_some("opening"),
        );
    }
    let messages = state
        .publish(
            Enrichment::default(),
            false,
            Some(Subscription::Counts(second)),
        )
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].destination_plugin_id, Some(second));
    assert_eq!(messages[0].message_name, AGENT_COUNTS);
    let previous = (state.snapshot_seq, state.counts_seq);
    assert!(publish(&mut state).is_empty());
    assert_eq!((state.snapshot_seq, state.counts_seq), previous);

    let p = pane(TERM, "shell", Some("codex"));
    settle(&mut state, vec![p.clone()]);
    assert_eq!(publish(&mut state).len(), 4);
    assert_eq!(
        (state.snapshot_seq, state.counts_seq),
        (previous.0 + 1, previous.1 + 1)
    );
    settle(&mut state, vec![p]);
    assert!(publish(&mut state).is_empty());

    let enrichment = |stale| Enrichment {
        weekly_remaining_by_pane: BTreeMap::from([(TERM.get(), Some(70))]),
        weekly_stale_by_pane: BTreeMap::from([(TERM.get(), stale)]),
        ..Default::default()
    };
    for stale in [false, true] {
        let messages = state.publish(enrichment(stale), false, None).unwrap();
        assert_eq!(messages.len(), 2);
        let counts = payload(&messages, AGENT_COUNTS);
        assert_eq!(counts["weekly_remaining_by_pane"]["7"], 70);
        assert_eq!(counts["weekly_stale_by_pane"]["7"], stale);
    }
    assert_eq!(
        (state.snapshot_seq, state.counts_seq),
        (previous.0 + 1, previous.1 + 3)
    );

    let mut enriched = enrichment(true);
    enriched.repositories.insert(
        Location::new(None::<String>, "/checkout"),
        projects::Repository {
            root: "/checkout".into(),
            ..Default::default()
        },
    );
    enriched.summaries.insert(
        TERM.get(),
        serde_json::from_value(serde_json::json!({"text":"summary"})).unwrap(),
    );
    enriched.runs.push(
        serde_json::from_value(
            serde_json::json!({"id":"run","pane_id":7,"kind":"codex","started_at_ms":100}),
        )
        .unwrap(),
    );
    let messages = state.publish(enriched, false, None).unwrap();
    assert_eq!(messages.len(), 2);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    assert_eq!(snapshot["repositories"]["/checkout"]["root"], "/checkout");
    assert_eq!(snapshot["summaries"]["7"]["text"], "summary");
    assert_eq!(snapshot["runs"][0]["id"], "run");
    assert_eq!(
        (state.snapshot_seq, state.counts_seq),
        (previous.0 + 2, previous.1 + 3)
    );
}
