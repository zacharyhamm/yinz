use super::*;
use crate::Host;
use agent_proto::{
    service_api::SnapshotSubscription,
    wire::{AgentEvent, AgentHook, AGENT_COUNTS, AGENT_SNAPSHOT},
};
use project_data::store::Local;
use serde_json::Value;
use std::cell::RefCell;
use yinz_plugin_protocol::TypedReply;

pub(crate) const TERM: TerminalId = TerminalId::new(7);
pub(crate) const FIRST: TabId = TabId::new(10);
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

pub(crate) fn session(name: &str, panes: PaneManifest, tabs: Vec<TabInfo>) -> SessionInfo {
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

pub(crate) fn backend() -> CheckedBackend {
    let local = Local::shared("agent-service");
    local.define_all(&store::shared_defs()).unwrap();
    CheckedBackend {
        local,
        impairment: None,
        reads: RefCell::default(),
        raced: RefCell::default(),
        refuses_writes: false,
    }
}

pub(crate) struct CheckedBackend {
    local: Local,
    pub(crate) impairment: Option<(&'static str, bool)>,
    reads: RefCell<Vec<String>>,
    /// Another writer's batch, committed right after the next read.
    pub(crate) raced: RefCell<Vec<Mutation>>,
    pub(crate) refuses_writes: bool,
}

/// A host that records every command and answers it from a closure.
pub(crate) struct Script<F> {
    pub(crate) commands: Vec<PluginCommand>,
    reply: F,
}

impl<F: FnMut(&PluginCommand) -> Result<TypedReply>> Script<F> {
    pub(crate) fn new(reply: F) -> Self {
        Self {
            commands: Vec::new(),
            reply,
        }
    }
}

impl<F: FnMut(&PluginCommand) -> Result<TypedReply>> Host for Script<F> {
    fn command(&mut self, command: PluginCommand) -> Result<TypedReply> {
        let reply = (self.reply)(&command);
        self.commands.push(command);
        reply
    }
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
        let raced = self.raced.take();
        if !raced.is_empty() {
            self.local.apply(raced).unwrap();
        }
        Ok(rows)
    }

    fn define(&self, def: &EntityDef) -> std::result::Result<DataSchemaInfo, String> {
        self.local.define(def)
    }

    fn count(&self, request: &FetchRequest) -> std::result::Result<u64, String> {
        self.local.count(request)
    }

    fn apply(&self, mutations: Vec<Mutation>) -> std::result::Result<ApplyReport, WriteError> {
        if self.refuses_writes {
            return Err(WriteError::Failed("injected write failure".into()));
        }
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
    // A duplicate manifest still carrying the launch command must preserve the live clear.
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
fn live_commands_before_the_first_view_take_precedence_over_bootstrap() {
    let db = backend();
    let mut state = state();
    let missing = TerminalId::new(8);
    let (effects, metadata) = state.bootstrap(None, BTreeMap::new(), &db);
    metadata.unwrap();
    assert!(effects.panes.is_empty());
    for id in [TERM, missing] {
        state.observe_event(Observation::Command {
            pane: id,
            argv: vec![],
            is_foreground: false,
        });
    }
    let terminal = pane(TERM, "agent", Some("codex"));
    state
        .bootstrap(
            Some(session(
                "A",
                report([(0, vec![terminal.clone()])]),
                vec![tab(0, FIRST, true)],
            )),
            BTreeMap::from([(
                TERM,
                BootstrapLookup {
                    command: Some(vec!["codex".into(), "resume".into()]),
                    ..Default::default()
                },
            )]),
            &db,
        )
        .1
        .unwrap();
    subscribe(&mut state);
    assert_eq!(state.published_counts.as_ref().unwrap().counts.total, 0);
    assert!(state
        .all_panes()
        .all(|p| p.command.is_none() && p.detected.is_none()));
    assert!(settle(&mut state, vec![terminal.clone()]).panes.is_empty());
    assert!(publish(&mut state).is_empty());

    settle(
        &mut state,
        vec![terminal, pane(missing, "new", Some("codex"))],
    );
    assert_eq!(payload(&publish(&mut state), AGENT_COUNTS)["total"], 1);
}

#[test]
fn live_cwd_before_the_first_view_takes_precedence_over_bootstrap() {
    let db = backend();
    for (panes_staged, hook_index, checkout) in [
        (false, None, "/new/checkout"),
        (true, None, "/new/checkout"),
        (true, Some(0), "/new/checkout"),
        (true, Some(1), "/hook"),
    ] {
        let mut state = state();
        subscribe(&mut state);
        let missing = TerminalId::new(8);
        let mut terminal = pane(TERM, "agent", Some("claude"));
        terminal.process.cwd = Some("/old".into());
        let manifest = report([(0, vec![terminal.clone()])]);
        let tabs = vec![tab(0, FIRST, true)];
        if panes_staged {
            state.stage_panes(manifest.clone());
        }
        let mut observations = Vec::from([TERM, missing].map(|pane| Observation::Cwd {
            pane,
            cwd: "/new//checkout/".into(),
        }));
        if let Some(index) = hook_index {
            let raw = serde_json::json!({
                "hook_event_name": "PreToolUse",
                "session_id": "startup",
                "cwd": "/hook/",
                "tool_name": "AskUserQuestion",
                "tool_input": {"questions": [{"question": "Which checkout?"}]},
            })
            .to_string();
            let hook: AgentHook = serde_json::from_str(&raw).unwrap();
            observations.insert(
                index,
                Observation::Hook(AgentEvent::from_hook("claude", TERM, &hook, raw)),
            );
        }
        for input in observations {
            let effects = state.observe_event(input);
            assert!(effects.panes.is_empty());
            assert!(effects.waiting.is_empty());
        }
        assert!(state.snapshot().panes.is_none());

        let layout_effects = panes_staged.then(|| state.settle_tabs(&tabs));
        let (bootstrap_effects, metadata) = state.bootstrap(
            Some(session("A", manifest, tabs)),
            BTreeMap::from([(
                TERM,
                BootstrapLookup {
                    cwd: Some("/old/lookup".into()),
                    ..Default::default()
                },
            )]),
            &db,
        );
        metadata.unwrap();
        let expected = [(
            TERM,
            PaneChange::Location {
                tab: Some(FIRST),
                checkout: Some(Location::local(checkout)),
                bubblewrap: None,
            },
        )];
        if let Some(layout_effects) = layout_effects {
            assert_eq!(layout_effects.panes, expected);
            if hook_index.is_some() {
                assert_eq!(layout_effects.waiting.len(), 1);
                assert_eq!(layout_effects.waiting[0].pane, TERM);
                assert_eq!(
                    layout_effects.waiting[0].text.lines().nth(1),
                    Some("Which checkout?")
                );
            }
            assert!(bootstrap_effects.panes.is_empty());
        } else {
            assert_eq!(bootstrap_effects.panes, expected);
        }
        let snapshot = payload(&publish(&mut state), AGENT_SNAPSHOT);
        assert_eq!(snapshot["panes"][0]["cwd"], checkout);

        let next_pane = if hook_index.is_some() {
            pane(TERM, "replacement", Some("/bin/sh"))
        } else {
            terminal
        };
        let effects = settle(&mut state, vec![next_pane, pane(missing, "new pane", None)]);
        let snapshot = payload(&publish(&mut state), AGENT_SNAPSHOT);
        if hook_index.is_some() {
            assert!(effects.panes.contains(&(TERM, PaneChange::Replaced)));
            assert!(snapshot["panes"][0]["cwd"].is_null());
            assert_eq!(snapshot["hooks"], serde_json::json!({}));
        } else {
            assert_eq!(snapshot["panes"][0]["cwd"], "/new/checkout");
        }
        assert!(snapshot["panes"][1]["cwd"].is_null());
    }
}

#[test]
fn live_clear_during_the_first_split_report_prevents_a_stale_latch() {
    let db = backend();
    let mut state = state();
    subscribe(&mut state);
    let terminal = pane(TERM, "shell", Some("codex"));
    let manifest = report([(0, vec![terminal.clone()])]);
    let tabs = vec![tab(0, FIRST, true)];
    state.stage_panes(manifest.clone());
    state.observe_event(Observation::Cwd {
        pane: TERM,
        cwd: "/checkout".into(),
    });
    state.observe_event(Observation::Command {
        pane: TERM,
        argv: vec![],
        is_foreground: false,
    });
    assert!(state.snapshot().panes.is_none());
    assert!(publish(&mut state).is_empty());
    state.settle_tabs(&tabs);

    let messages = publish(&mut state);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    assert_eq!(snapshot["panes"][0]["cwd"], "/checkout");
    assert!(snapshot["panes"][0]["command"].is_null());
    assert!(snapshot["panes"][0]["detected"].is_null());
    assert!(!state.pending_release.contains(&TERM.get()));
    assert_eq!(state.published_counts.as_ref().unwrap().counts.total, 0);

    state
        .bootstrap(
            Some(session("A", manifest, tabs)),
            BTreeMap::from([(
                TERM,
                BootstrapLookup {
                    command: Some(vec!["codex".into()]),
                    ..Default::default()
                },
            )]),
            &db,
        )
        .1
        .unwrap();
    let terminal_after_retry = state.all_panes().next().unwrap();
    assert!(terminal_after_retry.command.is_none());
    assert!(terminal_after_retry.detected.is_none());
    assert!(settle(&mut state, vec![terminal]).panes.is_empty());
    let messages = publish(&mut state);
    assert!(messages.iter().all(|m| m.message_name != AGENT_COUNTS));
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
fn bootstrap_lookup_facts_survive_duplicate_layouts() {
    let db = backend();
    let mut terminal = pane(TERM, "shell", Some("/bin/bash"));
    terminal.process.cwd = Some("/shell".into());
    for delayed in [false, true] {
        let mut state = state();
        subscribe(&mut state);
        let tabs = vec![tab(0, FIRST, true)];
        if delayed {
            let mut live = terminal.clone();
            live.process.terminal_command = None;
            state
                .session_update(
                    Some(session("A", report([(0, vec![live])]), tabs.clone())),
                    None,
                    &db,
                )
                .1
                .unwrap();
        }
        state
            .bootstrap(
                Some(session("A", report([(0, vec![terminal.clone()])]), tabs)),
                BTreeMap::from([(
                    TERM,
                    BootstrapLookup {
                        command: Some(vec!["codex".into(), "resume".into()]),
                        cwd: Some("/live-checkout".into()),
                    },
                )]),
                &db,
            )
            .1
            .unwrap();
        let initial = payload(&publish(&mut state), AGENT_SNAPSHOT);
        assert_eq!(initial["panes"][0]["command"], "codex resume");
        assert_eq!(initial["panes"][0]["detected"], "codex");
        assert_eq!(
            initial["panes"][0]["cwd"],
            if delayed { "/shell" } else { "/live-checkout" }
        );
        let effects = settle(&mut state, vec![terminal.clone()]);
        let messages = publish(&mut state);
        assert!(effects.panes.is_empty(), "{effects:?}");
        assert!(messages.is_empty(), "{messages:?}");

        let mut updated = terminal.clone();
        updated.process.cwd = Some("/confirmed".into());
        settle(&mut state, vec![updated.clone()]);
        assert_eq!(
            payload(&publish(&mut state), AGENT_SNAPSHOT)["panes"][0]["cwd"],
            "/confirmed"
        );
        updated.process.terminal_command = Some("/bin/sh".into());
        assert!(settle(&mut state, vec![updated])
            .panes
            .contains(&(TERM, PaneChange::Replaced)));
        let snapshot = payload(&publish(&mut state), AGENT_SNAPSHOT);
        assert_eq!(snapshot["panes"][0]["command"], "/bin/sh");
        assert!(snapshot["panes"][0]["detected"].is_null());
    }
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
fn queued_replacement_resets_live_state_and_rejects_old_bootstrap() {
    for (pty_first, old_screen_cwd) in [(false, Some("/old")), (true, Some("/old")), (true, None)] {
        check_queued_replacement(pty_first, old_screen_cwd);
    }
}

fn check_queued_replacement(pty_first: bool, old_screen_cwd: Option<&str>) {
    let db = backend();
    let mut state = state();
    let mut agent = pane(TERM, "command", Some("codex"));
    agent.process.cwd = old_screen_cwd.map(str::to_owned);
    let tabs = vec![tab(0, FIRST, true)];
    state
        .session_update(
            Some(session(
                "A",
                report([(0, vec![agent.clone()])]),
                tabs.clone(),
            )),
            None,
            &db,
        )
        .1
        .unwrap();
    subscribe(&mut state);
    state.observe_event(Observation::Command {
        pane: TERM,
        argv: vec!["codex".into(), "resume".into()],
        is_foreground: false,
    });
    state.observe_event(Observation::Cwd {
        pane: TERM,
        cwd: "/old".into(),
    });
    let readings = BTreeMap::from([(
        TERM,
        PaneContents {
            viewport: vec!["output".into()],
            ..Default::default()
        },
    )]);
    for _ in 0..2 {
        state.sample_activity(&readings, ElapsedMillis::new(5000));
    }
    assert_eq!(payload(&publish(&mut state), AGENT_COUNTS)["idle"], 1);
    assert!(settle(&mut state, vec![agent.clone()]).panes.is_empty());
    assert!(state.snapshot().activity.contains_key(&TERM.get()));

    let mut shell = pane(TERM, "command", Some("/bin/sh"));
    shell.process.cwd = agent.process.cwd.clone();
    let new_location = (
        TERM,
        PaneChange::Location {
            tab: Some(FIRST),
            checkout: Some(Location::local("/new/checkout")),
            bubblewrap: None,
        },
    );
    let fresh_cwd = || Observation::Cwd {
        pane: TERM,
        cwd: "/new//checkout/".into(),
    };
    if pty_first {
        assert_eq!(
            state.observe_event(fresh_cwd()).panes,
            std::slice::from_ref(&new_location),
        );
        assert_eq!(
            payload(&publish(&mut state), AGENT_SNAPSHOT)["panes"][0]["cwd"],
            "/new/checkout"
        );
    }
    let effects = settle(&mut state, vec![shell.clone()]);
    assert_eq!(
        effects.panes,
        [
            (TERM, PaneChange::Replaced),
            (
                TERM,
                PaneChange::Location {
                    tab: Some(FIRST),
                    checkout: None,
                    bubblewrap: None,
                },
            ),
        ]
    );
    assert!(state.snapshot().activity.is_empty());
    let messages = publish(&mut state);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    let terminal = &snapshot["panes"][0];
    assert_eq!(terminal["command"], "/bin/sh");
    assert!(terminal["cwd"].is_null());
    assert!(terminal["detected"].is_null());
    assert_eq!(payload(&messages, AGENT_COUNTS)["total"], 0);

    assert!(settle(&mut state, vec![shell.clone()]).panes.is_empty());
    let (effects, metadata) = state.bootstrap(
        Some(session("A", report([(0, vec![agent])]), tabs)),
        BTreeMap::from([(
            TERM,
            BootstrapLookup {
                command: Some(vec!["codex".into()]),
                cwd: Some("/old".into()),
            },
        )]),
        &db,
    );
    metadata.unwrap();
    assert!(effects.panes.is_empty());
    assert!(publish(&mut state).is_empty());

    if pty_first {
        shell.process.cwd = Some("/new/checkout".into());
        assert_eq!(
            settle(&mut state, vec![shell.clone()]).panes,
            [new_location]
        );
    } else {
        assert_eq!(state.observe_event(fresh_cwd()).panes, [new_location]);
        assert!(settle(&mut state, vec![shell.clone()]).panes.is_empty());
        shell.process.cwd = Some("/new/checkout".into());
    }
    assert_eq!(
        payload(&publish(&mut state), AGENT_SNAPSHOT)["panes"][0]["cwd"],
        "/new/checkout"
    );
    assert!(settle(&mut state, vec![shell]).panes.is_empty());
    assert!(publish(&mut state).is_empty());
}

#[test]
fn confirmed_replacement_cwd_restores_an_unchanged_checkout() {
    let mut state = state();
    let mut shell = pane(TERM, "shell", Some("/bin/bash"));
    shell.process.cwd = Some("/repo".into());
    settle(&mut state, vec![shell]);
    subscribe(&mut state);

    let mut agent = pane(TERM, "agent", Some("codex"));
    agent.process.cwd = Some("/repo".into());
    let effects = settle(&mut state, vec![agent.clone()]);
    assert!(effects.panes.contains(&(TERM, PaneChange::Replaced)));
    let messages = publish(&mut state);
    assert_eq!(payload(&messages, AGENT_COUNTS)["total"], 1);
    assert!(payload(&messages, AGENT_SNAPSHOT)["panes"][0]["cwd"].is_null());
    assert!(settle(&mut state, vec![agent.clone()]).panes.is_empty());
    assert!(publish(&mut state).is_empty());

    let confirmation = || Observation::ReplacementCwd {
        pane: TERM,
        cwd: "/repo/".into(),
    };
    assert_eq!(
        state.observe_event(confirmation()).panes,
        [(
            TERM,
            PaneChange::Location {
                tab: Some(FIRST),
                checkout: Some(Location::local("/repo")),
                bubblewrap: None,
            },
        )]
    );
    assert_eq!(
        payload(&publish(&mut state), AGENT_SNAPSHOT)["panes"][0]["cwd"],
        "/repo"
    );
    assert!(state.observe_event(confirmation()).panes.is_empty());
    assert!(settle(&mut state, vec![agent]).panes.is_empty());
    assert!(publish(&mut state).is_empty());
}

#[test]
fn live_checkout_survives_stale_reports_and_is_discarded_on_host_change() {
    let db = backend();
    let mut state = state();
    let mut local = pane(TERM, "agent", Some("codex"));
    local.process.cwd = Some("/old".into());
    let old_session = session(
        "A",
        report([(0, vec![local.clone()])]),
        vec![tab(0, FIRST, true)],
    );
    state
        .session_update(Some(old_session.clone()), None, &db)
        .1
        .unwrap();
    subscribe(&mut state);
    let effects = state.observe_event(Observation::Cwd {
        pane: TERM,
        cwd: "/new//checkout/".into(),
    });
    assert_eq!(
        effects.panes,
        [(
            TERM,
            PaneChange::Location {
                tab: Some(FIRST),
                checkout: Some(Location::new(None::<String>, "/new/checkout")),
                bubblewrap: None,
            }
        )]
    );
    assert_eq!(
        payload(&publish(&mut state), AGENT_SNAPSHOT)["panes"][0]["cwd"],
        "/new/checkout"
    );
    assert!(settle(&mut state, vec![local.clone()]).panes.is_empty());
    assert!(publish(&mut state).is_empty());
    local.process.cwd = Some("/new/checkout".into());
    assert!(settle(&mut state, vec![local.clone()]).panes.is_empty());
    assert!(publish(&mut state).is_empty());

    local.process.cwd = None;
    assert!(settle(&mut state, vec![local.clone()]).panes.is_empty());
    local.process.host = Some("remote".into());
    let effects = settle(&mut state, vec![local.clone()]);
    assert_eq!(
        effects.panes,
        [(
            TERM,
            PaneChange::Location {
                tab: Some(FIRST),
                checkout: None,
                bubblewrap: None,
            }
        )]
    );
    let (effects, metadata) = state.bootstrap(Some(old_session), BTreeMap::new(), &db);
    metadata.unwrap();
    assert!(effects.panes.is_empty());
    let snapshot = payload(&publish(&mut state), AGENT_SNAPSHOT);
    assert_eq!(snapshot["panes"][0]["host"], "remote");
    assert!(snapshot["panes"][0]["cwd"].is_null());

    local.process.cwd = Some("/remote/checkout".into());
    let effects = settle(&mut state, vec![local]);
    assert_eq!(
        effects.panes,
        [(
            TERM,
            PaneChange::Location {
                tab: Some(FIRST),
                checkout: Some(Location::new(Some("remote"), "/remote/checkout")),
                bubblewrap: None,
            }
        )]
    );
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

pub(crate) fn seed_projects<'a>(
    db: &CheckedBackend,
    names: impl IntoIterator<Item = (&'a str, Option<i64>)>,
) {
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

pub(crate) fn assignment(owner: &Owner, tab: TabId, project: i64) -> Mutation {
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
    assert_eq!(
        db.apply(effects.cleanup.mutations()).unwrap().per_mutation,
        [1, 1]
    );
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
fn confirmed_close_deletes_owner_latch_after_failed_refresh() {
    let mut db = backend();
    let a = Owner::new("h1".into(), "A".into());
    let b = Owner::new("h1".into(), "B".into());
    let other_host = Owner::new("h2".into(), "B".into());
    db.apply(
        [&a, &b, &other_host]
            .into_iter()
            .map(|owner| agents::rows::latch_mutation(owner, TERM.get(), "codex"))
            .collect(),
    )
    .unwrap();
    let mut state = state();
    let open = report([(0, vec![pane(TERM, "shell", Some("sh"))])]);
    let tabs = vec![tab(0, FIRST, true)];
    state
        .session_update(Some(session("A", open.clone(), tabs.clone())), None, &db)
        .1
        .unwrap();
    assert!(state.snapshot().manual_kinds.contains_key(&TERM.get()));
    db.impairment = Some((ASSIGNMENT, false));
    let (effects, metadata) = state.session_update(Some(session("B", open, tabs)), None, &db);
    assert!(metadata.is_err());
    assert!(effects.cleanup.is_empty());
    assert!(state.snapshot().manual_kinds.is_empty());

    let effects = settle(&mut state, vec![]);
    assert_eq!(effects.panes, [(TERM, PaneChange::Closed)]);
    assert_eq!(
        db.apply(effects.cleanup.mutations()).unwrap().per_mutation,
        [1]
    );
    db.impairment = None;
    state.refresh_metadata(&db).unwrap();
    assert!(state.snapshot().manual_kinds.is_empty());
    for (owner, expected) in [(&a, 1), (&b, 0), (&other_host, 1)] {
        assert_eq!(
            db.count(&store::owned_rows_request(
                agents::rows::LATCH_ENTITY,
                owner
            ))
            .unwrap(),
            expected
        );
    }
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

#[test]
fn cli_and_keybind_subscriptions_force_token_free_snapshots() {
    let mut state = state();
    subscribe(&mut state);
    assert!(publish(&mut state).is_empty());
    for source in [PipeSource::Cli("pipe".into()), PipeSource::Keybind] {
        let request = PipeMessage {
            source,
            name: agent_proto::wire::AGENT_SUBSCRIBE.into(),
            args: BTreeMap::from([("open_request".into(), "private".into())]),
            payload: None,
            is_private: false,
            pane_id: None,
            call: None,
        };
        let (ss, cs) = (state.snapshot_seq, state.counts_seq);
        let messages = state
            .publish(
                Enrichment::default(),
                false,
                service_api::decode_subscription(&request),
            )
            .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].message_name, AGENT_SNAPSHOT);
        assert_eq!(messages[0].destination_plugin_id, Some(SUBSCRIBER));
        assert!(!messages[0].message_args.contains_key("open_request"));
        assert_eq!((state.snapshot_seq, state.counts_seq), (ss + 1, cs));
        assert!(publish(&mut state).is_empty());
    }
}

#[test]
fn status_bar_subscribes_and_renders_rust_publication() {
    use agent_proto::service_api;
    use yinz_plugin_sdk::{
        testing::{parent, Harness},
        v1, Actor, Event,
    };
    use yinz_types::{
        data::{PipeMessage, PipeSource, PluginInfo},
        units::{FractionalSeconds, SignedUnixMillis},
    };
    const CLIENT: Actor = Actor {
        id: 1,
        generation: None,
    };
    let mut bar = Harness::start(
        yinz_builtins::status_bar::StatusBar::with_clock(|| (0, 0)),
        parent(),
    )
    .unwrap();
    let mut state = state();
    let mut p = pane(TERM, "shell", Some("codex"));
    p.focus.is_focused = true;
    settle(&mut state, vec![p.clone()]);
    let mut live = session("work", report([(0, vec![p])]), vec![tab(0, FIRST, true)]);
    let service = PluginId::new(42);
    live.plugins.insert(
        service,
        PluginInfo {
            location: service_api::SERVICE_LOCATION.into(),
            ..Default::default()
        },
    );
    bar.expect(
        PluginCommand::MessageToPlugin(service_api::subscribe_counts(Some(service)).unwrap()),
        TypedReply::Unit(()),
    )
    .unwrap();
    bar.update(CLIENT, Event::SessionUpdate(vec![live.clone()], vec![]))
        .unwrap();
    let Some(PluginCommand::MessageToPlugin(request)) =
        bar.commands().last().unwrap().decoded.as_ref()
    else {
        panic!()
    };
    let deliver = |send: &MessageToPlugin, id| {
        PipeMessage::new(
            PipeSource::Plugin(id),
            &send.message_name,
            &send.message_payload,
            &Some(send.message_args.clone()),
            true,
        )
    };
    let request = deliver(request, SUBSCRIBER);
    let messages = state
        .publish(
            Enrichment {
                weekly_remaining_by_pane: [(TERM.get(), Some(70))].into(),
                ..Default::default()
            },
            false,
            Some(service_api::decode_subscription(&request).unwrap()),
        )
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].destination_plugin_id, Some(SUBSCRIBER));
    bar.expect(
        PluginCommand::GetLocalUtcOffset {
            epoch_ms: SignedUnixMillis::new(0),
            client_id: None,
            timezone: None,
        },
        TypedReply::NullableSigned(Some(0)),
    )
    .unwrap();
    bar.expect(
        PluginCommand::SetTimeout(FractionalSeconds::new(60.)),
        TypedReply::Unit(()),
    )
    .unwrap();
    bar.update(CLIENT, Event::TabUpdate(live.tabs)).unwrap();
    bar.update(CLIENT, Event::PaneUpdate(live.panes)).unwrap();
    assert!(
        bar.pipe(CLIENT, deliver(&messages[0], service))
            .unwrap()
            .render_requested
    );
    let v1::Value::Frame(row) = bar.render(CLIENT, 1, 300).unwrap().value.unwrap() else {
        panic!()
    };
    let row = yinz_types::text::sanitize(&row);
    assert!(row.contains("◔ 70%"), "{row}");
    bar.verify().unwrap();
}

#[test]
fn process_serial_distinguishes_reruns_from_a_host_correction() {
    for remote in [false, true] {
        let mut s = state();
        let mut p = pane(TERM, "shell", Some("sh"));
        p.process.cwd = Some("/same".into());
        subscribe(&mut s);
        p.process.host = Some("old".into());
        settle(&mut s, vec![p.clone()]);
        s.observe_event(Observation::Command {
            pane: TERM,
            argv: vec!["claude".into()],
            is_foreground: true,
        });
        assert!(s.visible_agent(TERM.get()).is_some());
        assert_eq!(payload(&publish(&mut s), AGENT_COUNTS)["total"], 1);
        if remote {
            p.process.host = Some("new".into());
            let e = settle(&mut s, vec![p.clone()]);
            assert!(!e
                .panes
                .iter()
                .any(|(_, c)| matches!(c, PaneChange::Replaced)));
            assert!(s.visible_agent(TERM.get()).is_none());
        }
        p.process.process_serial = Some(1);
        let e = settle(&mut s, vec![p.clone()]);
        assert_eq!(
            e.panes
                .iter()
                .filter(|(_, c)| matches!(c, PaneChange::Replaced))
                .count(),
            1
        );
        assert!(s.visible_agent(TERM.get()).is_none());
        assert_eq!(s.all_panes().next().unwrap().cwd.as_deref(), Some("/same"));
        assert_eq!(payload(&publish(&mut s), AGENT_COUNTS)["total"], 0);
        assert!(settle(&mut s, vec![p]).panes.is_empty());
    }
}

/// The pty reports a command directly, and a pane's host through the screen, which can be slower.
#[test]
fn the_first_host_of_a_pane_keeps_a_command_that_was_reported_before_it() {
    let mut s = state();
    subscribe(&mut s);
    let mut p = pane(TERM, "shell", Some("sh"));
    settle(&mut s, vec![p.clone()]);
    s.observe_event(Observation::Command {
        pane: TERM,
        argv: vec!["claude".into()],
        is_foreground: true,
    });
    assert_eq!(payload(&publish(&mut s), AGENT_COUNTS)["total"], 1);

    p.process.host = Some("remote".into());
    settle(&mut s, vec![p.clone()]);
    let messages = publish(&mut s);
    assert!(messages
        .iter()
        .all(|message| message.message_name != AGENT_COUNTS));
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    let row = &snapshot["panes"][0];
    assert_eq!(row["host"], "remote");
    assert_eq!(row["command"], "claude");
    assert_eq!(row["detected"], "claude");

    p.process.host = Some("other".into());
    settle(&mut s, vec![p]);
    assert_eq!(payload(&publish(&mut s), AGENT_COUNTS)["total"], 0);
}

#[test]
fn failed_cleanup_retries_on_identical_report_and_spares_reused_ids() {
    for reuse in [false, true] {
        let mut db = backend();
        seed_projects(&db, [("repo", None)]);
        let owner = Owner::new("h1".into(), "A".into());
        db.apply(vec![
            agents::rows::latch_mutation(&owner, TERM.get(), "claude"),
            assignment(&owner, FIRST, 1),
        ])
        .unwrap();
        let mut state = state();
        let open = session(
            "A",
            report([(0, vec![pane(TERM, "shell", Some("sh"))])]),
            vec![tab(0, FIRST, true)],
        );
        let closed = session(
            "A",
            report([(0, vec![])]),
            vec![tab(0, TabId::new(99), true)],
        );
        state
            .session_update(Some(open.clone()), None, &db)
            .1
            .unwrap();
        let effects = state.session_update(Some(closed.clone()), None, &db).0;
        db.refuses_writes = true;
        assert!(state.apply_cleanup(effects.cleanup, &db).is_err());
        state.refresh_metadata(&db).unwrap();
        assert!(state.snapshot().manual_kinds.is_empty());
        assert!(state.snapshot().tab_projects.is_empty());
        db.refuses_writes = false;
        let effects = state
            .session_update(Some(if reuse { open } else { closed }), None, &db)
            .0;
        state.apply_cleanup(effects.cleanup, &db).unwrap();
        for entity in [agents::rows::LATCH_ENTITY, ASSIGNMENT] {
            assert_eq!(
                db.count(&store::owned_rows_request(entity, &owner))
                    .unwrap(),
                u64::from(reuse)
            );
        }
    }
}
