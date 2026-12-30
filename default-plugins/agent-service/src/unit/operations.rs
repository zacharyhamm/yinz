use super::*;
use crate::state::tests::{
    assignment, backend, old_rows, pane, report, rows, rows_of, seed_projects, session, state, tab,
    updated_from, updated_store, CheckedBackend, Script, FIRST, TERM,
};
use agent_proto::{location::Location, projects::Repository, store::SessionRows};
use yinz_types::project_config;

const CHECKOUT: &str = "/checkout";
const OPENED: TabId = TabId::new(11);

/// A session and the host that answers for it.
struct World {
    state: State,
    db: CheckedBackend,
    repositories: Probed,
    session: SessionInfo,
    /// What `GetPluginIdsForUrl` reports.
    running: Vec<PluginId>,
    /// What creating a tab, or moving a pane to one, returns.
    tab: Option<TabId>,
    caller: Option<PaneId>,
    /// The commands of the last operation, without its reads.
    commands: Vec<PluginCommand>,
}

impl World {
    fn new(panes: Vec<PaneInfo>) -> Self {
        let mut world = Self {
            state: state(),
            db: backend(),
            repositories: Probed::default(),
            session: session("A", report([(0, panes)]), vec![tab(0, FIRST, true)]),
            running: Vec::new(),
            tab: Some(OPENED),
            caller: None,
            commands: Vec::new(),
        };
        seed_projects(&world.db, [("yinz", None), ("web", None)]);
        world.bootstrap();
        world
    }

    fn bootstrap(&mut self) {
        self.state
            .bootstrap(Some(self.session.clone()), BTreeMap::new(), &self.db)
            .1
            .unwrap();
    }

    fn update(&mut self) -> crate::Effects {
        let (effects, metadata) =
            self.state
                .session_update(Some(self.session.clone()), None, &self.db);
        metadata.unwrap();
        effects
    }

    fn call(&mut self, op: &str, args: Value) -> std::result::Result<Value, String> {
        let (session, running, tab) = (&self.session, &self.running, self.tab);
        let mut host = Script::new(|command: &PluginCommand| {
            Ok(match command {
                PluginCommand::GetSessionList => TypedReply::SessionList(SessionListSnapshot {
                    live_sessions: vec![session.clone()],
                    ..Default::default()
                }),
                PluginCommand::GetPaneInfo(id) => TypedReply::PaneInfo(
                    session
                        .panes
                        .panes
                        .values()
                        .flatten()
                        .find(|pane| pane.id == *id)
                        .cloned(),
                ),
                PluginCommand::GetPluginIdsForUrl(_) => TypedReply::Plugins(running.clone()),
                PluginCommand::NewTab { .. } | PluginCommand::BreakPanesToTabWithId(..) => {
                    TypedReply::NullableTabId(tab)
                },
                PluginCommand::ProjectConfigRead { directory }
                | PluginCommand::ProjectConfigWrite { directory, .. } => {
                    TypedReply::ProjectConfig(project_config::Snapshot {
                        root: directory.clone(),
                        source: None,
                        config: Default::default(),
                        error: None,
                    })
                },
                _ => TypedReply::Unit(()),
            })
        });
        let result = operation(
            &mut self.state,
            &self.repositories,
            &mut host,
            &self.db,
            op,
            &args,
            self.caller,
        );
        self.commands = host
            .commands
            .into_iter()
            .filter(|command| {
                !matches!(
                    command,
                    PluginCommand::GetSessionList
                        | PluginCommand::GetPaneInfo(_)
                        | PluginCommand::GetPluginIdsForUrl(_)
                )
            })
            .collect();
        result.map_err(|error| error.to_string())
    }

    /// The error of an operation that must not have told the host to do anything.
    fn refused(&mut self, op: &str, args: Value) -> String {
        let shown = format!("{op} {args}");
        let error = self.call(op, args).expect_err(&shown);
        assert!(self.commands.is_empty(), "{shown}: {:?}", self.commands);
        error
    }

    /// The kind stored for each pane of the session.
    fn kinds(&self) -> BTreeMap<u32, String> {
        let fetch = |request: FetchRequest| self.db.fetch(&request);
        rows().read_kinds(fetch).unwrap().merged()
    }

    /// The project name and ID stored for each tab of `rows`.
    fn assigned(&self, rows: &SessionRows) -> Vec<(i64, String, i64)> {
        let rows = self.db.fetch(&rows.tab_projects_request()).unwrap();
        rows.rows
            .iter()
            .map(|row| {
                let (
                    Some(DataValue::Int(tab)),
                    Some(DataValue::Text(name)),
                    Some(DataValue::Int(id)),
                ) = (
                    rows.get(row, "tab_id"),
                    rows.get(row, "project"),
                    rows.get(row, "project_id"),
                )
                else {
                    panic!("unexpected row {row:?}");
                };
                (*tab, name.clone(), *id)
            })
            .collect()
    }
}

fn shell(id: u32) -> PaneInfo {
    let mut pane = pane(TerminalId::new(id), "shell", None);
    pane.process.cwd = Some(CHECKOUT.into());
    pane.focus.is_selectable = true;
    pane
}

fn placed(id: u32, x: usize, y: usize, columns: usize, rows: usize) -> PaneInfo {
    let mut pane = shell(id);
    pane.geometry.outer = PaneInfoRect {
        x: Column::new(x),
        y: Row::new(y),
        columns: ColumnCount::new(columns),
        rows: RowCount::new(rows),
    };
    pane
}

#[test]
fn operations_need_the_current_session_under_its_own_name() {
    let register = || json!({"pane_id": 7, "kind": "codex"});
    let retry = "agent-service has not caught up with the current session; try again";
    let mut world = World::new(vec![shell(7)]);
    world.session.name = SessionName::new("B");
    assert_eq!(world.refused("agent_register", register()), retry);
    assert!(world.kinds().is_empty());
    world.update();
    world.call("agent_register", register()).unwrap();
    assert_eq!(world.kinds(), BTreeMap::from([(7, "codex".to_owned())]));

    world.state = state();
    assert_eq!(world.refused("context", json!({})), retry);
    world.session.is_current_session = false;
    assert_eq!(
        world.refused("context", json!({})),
        "current session is unavailable"
    );
}

#[test]
fn unknown_and_history_operations_are_refused() {
    let mut world = World::new(vec![shell(7)]);
    for op in [
        "nonsense",
        "agent_history_repair",
        "agent_history_repair_snapshot",
    ] {
        assert_eq!(
            world.refused(op, json!({})),
            format!("unknown agent operation {op}")
        );
    }
}

#[test]
fn assignments_are_stored_for_one_session_and_pruned_with_their_tab() {
    let mut world = World::new(vec![shell(7)]);
    let mine = rows();
    let others = [rows_of("h2", "one"), rows_of("h1", "two")];
    for other in &others {
        world.db.apply(vec![assignment(other, FIRST, 1)]).unwrap();
    }
    for (name, id) in [("yinz", 1), ("web", 2)] {
        assert_eq!(
            world.call("project_assign", json!({"tab_id": 10, "project": name})),
            Ok(json!({"tab_id": 10, "project": name}))
        );
        assert!(world.commands.is_empty());
        assert_eq!(world.assigned(&mine), [(10, name.to_owned(), id)]);
        assert_eq!(world.state.snapshot().tab_projects[&FIRST], name);
    }
    // The state reads back what was stored.
    world.state.refresh_metadata(&world.db).unwrap();
    assert_eq!(world.state.snapshot().tab_projects[&FIRST], "web");

    for (args, opened, name) in [
        (json!({"project": "yinz"}), 11, Some("yinz")),
        (
            json!({"project": "yinz", "tab_name": "build"}),
            12,
            Some("build"),
        ),
        (json!({"project": "yinz", "tab_name": null}), 13, None),
    ] {
        world.tab = Some(TabId::new(opened));
        assert_eq!(
            world.call("project_open", args),
            Ok(json!({"tab_id": opened, "project": "yinz"}))
        );
        assert_eq!(
            world.commands,
            [PluginCommand::NewTab {
                name: name.map(str::to_owned),
                cwd: Some(CHECKOUT.into()),
            }]
        );
    }
    assert_eq!(world.assigned(&mine).len(), 4);

    world.session.tabs = [10, 11, 12, 13]
        .into_iter()
        .enumerate()
        .map(|(position, id)| tab(position, TabId::new(id), position == 0))
        .collect();
    world.update();
    assert!(world.state.pending_cleanup.is_empty());
    world.session.tabs.truncate(1);
    world.update();
    world.state.apply_cleanup(&world.db).unwrap();
    assert_eq!(world.assigned(&mine), [(10, "web".to_owned(), 2)]);
    world.session.tabs = vec![tab(0, TabId::new(20), true)];
    world.update();
    world.state.apply_cleanup(&world.db).unwrap();
    assert!(world.assigned(&mine).is_empty());
    for other in &others {
        assert_eq!(world.assigned(other).len(), 1);
    }
}

#[test]
fn refused_assignments_leave_the_state_and_the_rows_alone() {
    let mine = rows();
    let mut world = World::new(vec![shell(7)]);
    world
        .call("project_assign", json!({"tab_id": 10, "project": "web"}))
        .unwrap();
    for (op, args, error) in [
        (
            "project_assign",
            json!({"tab_id": 10}),
            "project is required",
        ),
        (
            "project_assign",
            json!({"tab_id": 10, "project": "gone"}),
            "unknown project; use project-remember first",
        ),
        (
            "project_assign",
            json!({"project": "yinz"}),
            "tab_id is required",
        ),
        (
            "project_assign",
            json!({"project": "yinz", "tab_id": 4_294_967_296_u64}),
            "tab_id is required",
        ),
        (
            "project_assign",
            json!({"project": "yinz", "tab_id": 99}),
            "tab is unavailable",
        ),
        (
            "project_open",
            json!({"project": "yinz", "tab_name": 7}),
            "tab_name must be a string",
        ),
    ] {
        assert_eq!(world.refused(op, args), error);
    }
    world.tab = None;
    assert_eq!(
        world.call("project_open", json!({"project": "yinz"})),
        Err("could not open project tab".into())
    );
    world.tab = Some(OPENED);

    world.db.impairment = Some(("project", true));
    for op in [
        "project_assign",
        "project_open",
        "project_config_read",
        "context",
    ] {
        let args = json!({"tab_id": 10, "project": "yinz"});
        assert_eq!(world.refused(op, args), "project registry is incomplete");
    }
    world.db.impairment = None;

    // Another writer replaces the project between this operation's read and its write.
    let args = json!({"tab_id": 10, "project": "yinz"});
    let mut changed = projects::validate("yinz", "/elsewhere").unwrap();
    for op in ["project_assign", "project_open"] {
        world
            .db
            .raced
            .replace(vec![projects::to_mutation(&changed)]);
        let error = world.call(op, args.clone()).unwrap_err();
        assert_eq!(
            error.contains("opened tab 11"),
            op == "project_open",
            "{error}"
        );
        changed.root = "/elsewhere/again".into();
    }
    world.db.refuses_writes = true;
    assert!(world
        .refused("project_assign", args.clone())
        .contains("injected write failure"));
    let error = world.call("project_open", args).unwrap_err();
    assert!(
        error.contains("opened tab 11") && error.contains("injected write failure"),
        "{error}"
    );

    assert_eq!(world.assigned(&mine), [(10, "web".to_owned(), 2)]);
    assert_eq!(
        world.state.snapshot().tab_projects,
        BTreeMap::from([(FIRST, "web".to_owned())])
    );
}

#[test]
fn registering_latches_the_kind_before_the_host_records_the_agent() {
    let mut world = World::new(vec![shell(7)]);
    for (args, error) in [
        (json!({"kind": "codex"}), "pane_id is required"),
        (
            json!({"pane_id": 8, "kind": "codex"}),
            "terminal pane is unavailable",
        ),
        (json!({"pane_id": 7}), "kind is required"),
        (
            json!({"pane_id": 7, "kind": "Not Valid"}),
            "kind must be 1 to 32 characters of a-z, 0-9, _ or -",
        ),
    ] {
        assert_eq!(world.refused("agent_register", args), error);
    }
    let args = json!({"pane_id": 7, "kind": "custom"});
    world.db.refuses_writes = true;
    assert!(world
        .refused("agent_register", args.clone())
        .contains("injected write failure"));
    assert!(world.state.visible_agent(7).is_none());

    world.db.refuses_writes = false;
    assert_eq!(world.call("agent_register", args.clone()), Ok(args));
    assert_eq!(
        world.commands,
        [PluginCommand::SetPaneAgent {
            pane_id: PaneId::Terminal(TERM),
            agent: Some(agents::registered_agent("custom", Some(CHECKOUT.into()))),
        }]
    );
    assert_eq!(world.state.visible_agent(7).unwrap().1, "custom");
    world.state.refresh_metadata(&world.db).unwrap();
    assert_eq!(world.state.snapshot().manual_kinds[&7], "custom");
}

/// A value set after an update commits together with the rows that the update brings, or not at
/// all, so that no later import can replace it.
#[test]
fn a_command_before_the_import_commits_with_it() {
    let old = |project: &str| (10, project.to_owned(), 1);
    let imported = TabProject {
        project_id: 1,
        project: "repo".into(),
    };
    for raced in [false, true] {
        for (op, args, kind, assigned) in [
            (
                "agent_register",
                json!({"pane_id": 7, "kind": "agy"}),
                "agy",
                old("repo"),
            ),
            (
                "project_assign",
                json!({"tab_id": 10, "project": "web"}),
                "codex",
                (10, "web".to_owned(), 2),
            ),
        ] {
            let mut world = World::new(vec![shell(7)]);
            world.db = updated_store();
            let before = old_rows(&world.db);
            world.state = State::new(updated_from("source"), Vec::new());
            world.db.refuses_writes = true;
            let first =
                world
                    .state
                    .bootstrap(Some(world.session.clone()), BTreeMap::new(), &world.db);
            assert!(first.1.is_err());
            assert!(world
                .refused(op, args.clone())
                .contains("injected write failure"));
            assert!(world.kinds().is_empty() && world.assigned(&rows()).is_empty());

            world.db.refuses_writes = false;
            if raced && op == "agent_register" {
                // Another instance imports right after this one read that nobody did.
                world.db.raced.replace(rows().import_mutations(
                    &BTreeMap::from([(7, "codex".to_owned())]),
                    &BTreeMap::from([(FIRST, imported.clone())]),
                ));
            }
            world.call(op, args).unwrap();
            for _ in 0..2 {
                assert_eq!(world.kinds(), BTreeMap::from([(7, kind.to_owned())]));
                assert_eq!(world.assigned(&rows()), std::slice::from_ref(&assigned));
                assert_eq!(world.state.snapshot().manual_kinds[&7], kind);
                assert_eq!(world.state.snapshot().tab_projects[&FIRST], assigned.1);
                world.state.refresh_metadata(&world.db).unwrap();
            }
            assert_eq!(old_rows(&world.db), before);
        }
    }
}

#[test]
fn context_describes_the_chosen_or_calling_pane_and_the_services() {
    let mut other = shell(8);
    other.process.cwd = Some("/elsewhere".into());
    let mut world = World::new(vec![shell(7), other]);
    let plugin = |location: &str| PluginInfo {
        location: location.into(),
        ..Default::default()
    };
    world.session.plugins = BTreeMap::from([
        (PluginId::new(3), plugin("yinz:agent-service")),
        (PluginId::new(4), plugin("yinz:agent-service")),
        (PluginId::new(5), plugin("yinz:other")),
    ]);

    let context = world.call("context", json!({})).unwrap();
    assert_eq!(context["host_id"], "h1");
    assert_eq!(context["session"], "A");
    for absent in ["pane", "tab_id", "project", "root"] {
        assert_eq!(context[absent], Value::Null, "{absent}");
    }
    assert_eq!(
        context["services"],
        json!({"agent-service": [3, 4], "project-store": []})
    );
    assert_eq!(
        context["missing"],
        json!(["caller_pane", "project", "project-store"])
    );
    assert_eq!(context["ambiguous"], json!(["agent-service"]));
    assert_eq!(context["pane_candidates"].as_array().unwrap().len(), 2);
    let names: Vec<_> = context["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|project| project["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["web", "yinz"]);

    // An explicit pane wins over the caller.
    world.caller = Some(PaneId::Terminal(TerminalId::new(8)));
    for (args, pane) in [(json!({}), 8), (json!({"pane_id": 7}), 7)] {
        let context = world.call("context", args).unwrap();
        assert_eq!(context["pane"]["pane_id"], pane);
        assert_eq!(context["tab_id"], 10);
    }
    assert_eq!(
        world.refused("context", json!({"pane_id": 99})),
        "terminal pane is unavailable"
    );

    // The project comes from the repository the pane works in, until its tab is assigned one.
    world.repositories.insert(
        Location::local("/elsewhere"),
        Repository {
            common_dir: Some("/elsewhere/.git".into()),
            ..Repository::folder("/elsewhere")
        },
    );
    let context = world.call("context", json!({})).unwrap();
    assert_eq!(context["project"], "elsewhere");
    assert_eq!(context["root"], Value::Null);
    world
        .call("project_assign", json!({"tab_id": 10, "project": "web"}))
        .unwrap();
    let context = world.call("context", json!({})).unwrap();
    assert_eq!(context["project"], "web");
    assert_eq!(context["root"], CHECKOUT);
    assert_eq!(context["missing"], json!(["project-store"]));

    // The host's current record replaces the one in the view.
    let panes = world.session.panes.panes.values_mut().next().unwrap();
    panes[1].title = "renamed".into();
    let context = world.call("context", json!({})).unwrap();
    assert_eq!(context["pane"]["title"], "renamed");
    assert_eq!(context["pane_candidates"][1]["title"], "renamed");
    world.caller = Some(PaneId::Plugin(PluginId::new(8)));
    let context = world.call("context", json!({})).unwrap();
    assert_eq!(context["pane"], Value::Null);
}

#[test]
fn configuration_writes_pass_the_expected_source_through() {
    let mut world = World::new(vec![shell(7)]);
    let directory = || std::path::PathBuf::from(CHECKOUT);
    for (op, args, error) in [
        ("project_config_read", json!({}), "project is required"),
        (
            "project_config_read",
            json!({"project": "gone"}),
            "unknown project; use project-list",
        ),
        (
            "project_config_write",
            json!({"project": "yinz", "source": ""}),
            "expected source is required (null for an absent file)",
        ),
        (
            "project_config_write",
            json!({"project": "yinz", "source": "", "expected": 7}),
            "expected must be a string or null",
        ),
        (
            "project_config_write",
            json!({"project": "yinz", "expected": null}),
            "source is required",
        ),
    ] {
        assert_eq!(world.refused(op, args), error);
    }

    let config = world
        .call("project_config_read", json!({"project": "yinz"}))
        .unwrap();
    assert_eq!(config["root"], CHECKOUT);
    assert_eq!(config["config"]["default_branch"], "main");
    assert_eq!(
        world.commands,
        [PluginCommand::ProjectConfigRead {
            directory: directory()
        }]
    );
    for expected in [None, Some("old")] {
        let args = json!({"project": "yinz", "source": "new", "expected": expected});
        world.call("project_config_write", args).unwrap();
        assert_eq!(
            world.commands,
            [PluginCommand::ProjectConfigWrite {
                directory: directory(),
                source: "new".into(),
                expected: expected.map(str::to_owned),
            }]
        );
    }
}

#[test]
fn reloading_a_plugin_loads_it_when_it_is_not_running() {
    let mut world = World::new(vec![shell(7)]);
    assert_eq!(world.refused("plugin_reload", json!({})), "url is required");
    let args = || json!({"url": "yinz:strider"});
    assert_eq!(
        world.call("plugin_reload", args()),
        Ok(json!({"url": "yinz:strider", "reloaded": [], "dispatched": true}))
    );
    assert_eq!(
        world.commands,
        [PluginCommand::LoadNewPlugin {
            url: "yinz:strider".into(),
            config: BTreeMap::new(),
            load_in_background: true,
            skip_plugin_cache: true,
            cwd: None,
        }]
    );
    world.running = vec![PluginId::new(3), PluginId::new(4)];
    assert_eq!(
        world.call("plugin_reload", args()).unwrap()["reloaded"],
        json!([3, 4])
    );
    assert_eq!(
        world.commands,
        [3, 4].map(|id| PluginCommand::ReloadPlugin(PluginId::new(id)))
    );
}

#[test]
fn only_a_held_command_without_a_restart_error_is_rerun() {
    let mut held = shell(8);
    held.process.is_held = true;
    let mut broken = shell(9);
    broken.process.is_held = true;
    broken.process.restart_error = Some("the folder is gone".into());
    let mut world = World::new(vec![shell(7), held, broken]);
    for (id, error) in [
        (6, "terminal pane is unavailable"),
        (7, "pane is not a held command"),
        (9, "the folder is gone"),
    ] {
        assert_eq!(world.refused("pane_rerun", json!({"pane_id": id})), error);
    }
    assert_eq!(
        world.call("pane_rerun", json!({"pane_id": 8})),
        Ok(json!({"pane_id": 8, "dispatched": true}))
    );
    assert_eq!(
        world.commands,
        [PluginCommand::RerunCommandPane(TerminalId::new(8))]
    );
}

#[test]
fn a_pane_moves_only_to_an_open_tab() {
    let mut world = World::new(vec![shell(7)]);
    let args = |pane: &str, tab: u64| json!({"pane_id": pane, "tab_id": tab});
    assert!(world
        .refused("pane_move_to_tab", args("terminal_x", 10))
        .starts_with("invalid pane: "));
    assert_eq!(
        world.refused("pane_move_to_tab", args("terminal_9", 10)),
        "pane is unavailable"
    );
    assert_eq!(
        world.refused("pane_move_to_tab", args("terminal_7", 99)),
        "tab is unavailable"
    );
    let id = PaneId::Terminal(TERM);
    world.tab = Some(FIRST);
    assert_eq!(
        world.call("pane_move_to_tab", args("terminal_7", 10)),
        Ok(json!({"pane_id": id, "tab_id": 10}))
    );
    assert_eq!(
        world.commands,
        [PluginCommand::BreakPanesToTabWithId(vec![id], FIRST, false)]
    );
    world.tab = None;
    assert_eq!(
        world.call("pane_move_to_tab", args("terminal_7", 10)),
        Err("could not move pane to tab".into())
    );
}

#[test]
fn a_swap_moves_the_first_pane_toward_its_only_neighbor() {
    // Pane 1 fills the left half; panes 2 and 3 share the right one.
    let mut world = World::new(vec![
        placed(1, 0, 0, 50, 40),
        placed(2, 50, 0, 50, 20),
        placed(3, 50, 20, 50, 20),
    ]);
    let args = |first: &str, second: &str| json!({"first": first, "second": second});
    for (first, second, error) in [
        ("terminal_x", "terminal_2", "invalid first pane: "),
        ("terminal_1", "terminal_x", "invalid second pane: "),
        (
            "terminal_2",
            "terminal_2",
            "swap_panes needs two different panes",
        ),
        (
            "terminal_1",
            "terminal_2",
            "the requested edge has multiple",
        ),
        (
            "terminal_2",
            "terminal_1",
            "the requested edge has multiple",
        ),
        (
            "terminal_1",
            "terminal_9",
            "pane is not in the current session",
        ),
    ] {
        let refusal = world.refused("pane_swap", args(first, second));
        assert!(refusal.starts_with(error), "{refusal}");
    }
    let (first, second) = (
        PaneId::Terminal(TerminalId::new(2)),
        PaneId::Terminal(TerminalId::new(3)),
    );
    assert_eq!(
        world.call("pane_swap", args("terminal_2", "terminal_3")),
        Ok(json!({"first": first, "second": second, "dispatched": true}))
    );
    assert_eq!(
        world.commands,
        [PluginCommand::MovePaneWithPaneIdInDirection(
            first,
            Direction::Down
        )]
    );
    world.session.tabs.push(tab(1, OPENED, false));
    world
        .session
        .panes
        .panes
        .insert(TabPosition::new(1), vec![placed(4, 0, 0, 50, 20)]);
    assert_eq!(
        world.refused("pane_swap", args("terminal_2", "terminal_4")),
        "swap_panes needs both panes in the same tab"
    );
    world.session.tabs[0].are_floating_panes_visible = true;
    assert_eq!(
        world.refused("pane_swap", args("terminal_2", "terminal_3")),
        "swap_panes only supports visible selectable tiled panes"
    );
}

#[test]
fn only_a_floating_pane_is_pinned() {
    let mut floating = shell(8);
    floating.focus.is_floating = true;
    let mut world = World::new(vec![shell(7), floating]);
    for (pane, error) in [
        ("terminal_x", "invalid pane ID: "),
        ("terminal_9", "pane is unavailable"),
        ("terminal_7", "only floating panes can be pinned"),
    ] {
        let refusal = world.refused("pane_pin", json!({"pane_id": pane}));
        assert!(refusal.starts_with(error), "{refusal}");
    }
    let id = PaneId::Terminal(TerminalId::new(8));
    for (op, pinned) in [("pane_pin", true), ("pane_unpin", false)] {
        assert_eq!(
            world.call(op, json!({"pane_id": "terminal_8"})),
            Ok(json!({"pane_id": id, "dispatched": true}))
        );
        assert_eq!(
            world.commands,
            [PluginCommand::SetFloatingPanePinned(id, pinned)]
        );
    }
}
