use super::{
    data_parity::DataHost,
    runtime_parity::{default_reply, Responder, WasmReference},
};
use super::{
    runtime_parity::json_reply,
    status_bar::{self, CLIENT},
};
use agent_proto::{agents, service_api, wire};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use yinz_types::internal_ids::DataRevision;
use yinz_types::plugin_data::REV_ABSENT;
use yinz_types::{
    data::*,
    internal_ids::{PluginId, TabId, TabPosition, TerminalId},
    pane_id::PaneId,
    units::FractionalSeconds,
};

fn host(
    clock: Arc<AtomicU64>,
    session: SessionInfo,
    configured: bool,
) -> (Arc<DataHost>, Responder) {
    let data = DataHost::with_clock("agent-service-parity", clock);
    let responder = service_host(&data, session, configured);
    (data, responder)
}
/// The rows of the session with this name. Each of these tests gives a name to one session only.
fn session_rows(name: &str) -> project_data::store::SessionRows {
    project_data::store::SessionRows {
        host_id: "parity-host-id".into(),
        incarnation: SessionIncarnation {
            id: format!("incarnation of {name}"),
            legacy_session: None,
        },
    }
}
fn service_host(data: &Arc<DataHost>, session: SessionInfo, configured: bool) -> Responder {
    data.responder(Arc::new(move |command| {
        Some(match command {
            PluginCommand::GetPluginIds => {
                let mut ids = default_reply(command).unwrap().unwrap().expect_json();
                ids["session_incarnation"] = json!(session_rows(session.name.as_str()).incarnation);
                json_reply(ids)
            },
            PluginCommand::GetAgentProviders => json_reply(serde_json::json!([])),
            PluginCommand::GetSessionEnvironmentVariables => {
                json_reply(if configured { json!({"OPENAI_API_KEY":"parity-test-key"}) } else { json!({}) })
            },
            PluginCommand::GetPluginAliasConfiguration(_) => {
                json_reply(serde_json::json!({}))
            },
            PluginCommand::GetSessionList => json_reply(SessionListSnapshot {
                    live_sessions: vec![session.clone()],
                    ..Default::default()
                }),
            PluginCommand::GetPaneRunningCommand { .. } => {
                json_reply(["claude"])
            },
            PluginCommand::GetPaneCwd { .. } => {
                json_reply("/work/topic")
            },
            PluginCommand::GetPaneScrollback { .. } => {
                json_reply(PaneContents {viewport:vec!["Working on the project".into()], ..Default::default()})
            },
            PluginCommand::GetPaneInfo(id) => json_reply(session.panes.panes.values().flatten().find(|pane| pane.id == *id)),
            PluginCommand::GetPluginIdsForUrl(url) => json_reply(if url == "yinz:agents" {
                    vec![7]
                } else {
                    vec![]
                }),
            PluginCommand::NewTab { .. } => json_reply(2),
            PluginCommand::BreakPanesToTabWithId(_, id, _) => {
                json_reply(id.get())
            },
            PluginCommand::ProjectConfigRead { directory }
            | PluginCommand::ProjectConfigWrite { directory, .. } => json_reply(json!({"root":directory,"source":null,"config":{"default_branch":"main"},"error":null})),
            PluginCommand::GetPaneGitProbe { cwd, .. } => probe_reply("builder",cwd,&format!("{cwd}\n{cwd}/.git\n{cwd}/.git\nmain\n")),
            _ => return default_reply(command),
        })
    }))
}
fn pair() -> (Pair, Arc<AtomicU64>, Arc<DataHost>, Arc<DataHost>) {
    pair_with_session(session(false))
}
fn session(populated: bool) -> SessionInfo {
    let mut session = SessionInfo::new("work".into());
    session.is_current_session = true;
    session.plugins.insert(
        PluginId::new(7),
        PluginInfo {
            location: "yinz:agents".into(),
            ..Default::default()
        },
    );
    if populated {
        session.tabs = vec![TabInfo {
            tab_id: TabId::new(1),
            position: TabPosition::new(0),
            name: "work".into(),
            active: true,
            ..Default::default()
        }];
        session.panes.panes.insert(
            TabPosition::new(0),
            vec![PaneInfo {
                id: PaneId::Terminal(TerminalId::new(10)),
                title: "claude".into(),
                process: PaneInfoProcess {
                    terminal_command: Some("claude".into()),
                    cwd: Some("/work/topic".into()),
                    ..Default::default()
                },
                ..Default::default()
            }],
        );
    }
    session
}
fn pair_with_session(session: SessionInfo) -> (Pair, Arc<AtomicU64>, Arc<DataHost>, Arc<DataHost>) {
    pair_configured(session, false)
}
fn pair_configured(
    session: SessionInfo,
    configured: bool,
) -> (Pair, Arc<AtomicU64>, Arc<DataHost>, Arc<DataHost>) {
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let (wasm, wh) = host(clock.clone(), session.clone(), configured);
    let (sdk, sh) = host(clock.clone(), session.clone(), configured);
    (
        Pair::with_hosts(
            "agent-service",
            BTreeMap::new(),
            wh,
            sh,
            Some(clock.clone()),
        ),
        clock,
        wasm,
        sdk,
    )
}
fn message(name: &str, source: PipeSource, payload: Option<String>) -> PipeMessage {
    PipeMessage {
        name: name.into(),
        source,
        payload,
        args: BTreeMap::new(),
        is_private: false,
        pane_id: None,
        call: None,
    }
}

pub(super) fn pipe_sends(commands: Vec<Value>, name: &str) -> Vec<MessageToPlugin> {
    commands
        .into_iter()
        .filter_map(|mut command| {
            let send = command.get_mut("MessageToPlugin")?;
            (send["message_name"] == name).then(|| serde_json::from_value(send.take()).unwrap())
        })
        .collect()
}

pub(super) fn deliver(
    send: &MessageToPlugin,
    source: PipeSource,
    target: Option<PluginId>,
) -> PipeMessage {
    assert_eq!(send.destination_plugin_id, target);
    assert_eq!(send.plugin_url, None);
    assert!(send.plugin_config.is_empty());
    assert_eq!(send.new_plugin_args, None);
    assert_eq!(send.floating_pane_coordinates, None);
    let pipe = PipeMessage::new(
        source,
        &send.message_name,
        &send.message_payload,
        &Some(send.message_args.clone()),
        target.is_some(),
    );
    assert_eq!(pipe.is_private, target.is_some());
    pipe
}

#[test]
fn agent_service_api_round_trips_with_sdk() {
    use service_api::{AgentCounts, ReplySequence, Subscribers, Subscription};
    use yinz_types::agent::{AgentSource, AgentState};

    let service_id = PluginId::new(42);
    let bar_id = PluginId::new(1);
    let store_id = PluginId::new(8);
    let source = PipeSource::Plugin(service_id);
    let clock = Arc::new(AtomicU64::new(90_000));
    let root = std::path::Path::new("/work");
    let mut session = session(true);
    session.plugins.insert(
        service_id,
        PluginInfo {
            location: service_api::SERVICE_LOCATION.into(),
            ..Default::default()
        },
    );
    let template = session.panes.panes[&TabPosition::new(0)][0].clone();
    let panes: Vec<_> = (0..6)
        .map(|offset| {
            let mut pane = template.clone();
            let id = if offset == 0 { 10 } else { offset };
            pane.id = PaneId::Terminal(TerminalId::new(id));
            pane.focus.is_focused = id == 1;
            pane.process.exited = matches!(offset, 2 | 3);
            pane.process.is_held = offset == 2;
            if let Some(state) = match offset {
                0 => Some(AgentState::Busy),
                1 => Some(AgentState::Waiting),
                5 => Some(AgentState::Idle),
                _ => None,
            } {
                let mut agent = agents::registered_agent("claude", pane.process.cwd.clone());
                agent.state = state;
                agent.source = AgentSource::Reported;
                agent.session_id = Some("conversation-1".into());
                pane.process.agent = Some(agent);
            }
            pane
        })
        .collect();
    session.panes.panes.insert(TabPosition::new(0), panes);
    let (_, responder) = host(clock.clone(), session.clone(), false);
    let service_responder = responder.clone();
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        root,
        Arc::new(move |command| {
            let reply = service_responder(command);
            if matches!(command, PluginCommand::GetPluginIds) {
                let mut ids = reply.unwrap().unwrap().expect_json();
                ids["plugin_id"] = json!(service_id);
                Some(json_reply(ids))
            } else {
                reply
            }
        }),
        Some(clock.clone()),
    );
    let hellos = pipe_sends(service.take_commands(), wire::AGENT_HELLO);
    assert_eq!(hellos, [service_api::hello()]);
    let sdk_hello = deliver(&hellos[0], source.clone(), None);
    let mut counts_sequence = ReplySequence::default();
    counts_sequence.select(service_api::service_from_sessions(std::slice::from_ref(
        &session,
    )));
    assert!(counts_sequence.accept_hello(&sdk_hello));

    let mut snapshots = ReplySequence::default();
    snapshots.select(Some(service_id));
    let mut subscribers = Subscribers::default();
    for (requester, token) in [
        (PipeSource::Plugin(bar_id), None),
        (PipeSource::Plugin(store_id), Some("second")),
        (PipeSource::Plugin(bar_id), Some("")),
        (PipeSource::Cli("force".into()), Some("ignore")),
        (PipeSource::Keybind, Some("ignore")),
    ] {
        let request = deliver(&service_api::subscribe(token), requester, None);
        let Subscription::Snapshot(decoded) = service_api::decode_subscription(&request).unwrap()
        else {
            panic!("expected snapshot subscription")
        };
        subscribers.register(Subscription::Snapshot(decoded));
        service.pipe(&request);
        let sends = pipe_sends(service.take_commands(), wire::AGENT_SNAPSHOT);
        let recipients: Vec<_> = subscribers.snapshot_recipients(Some(decoded)).collect();
        assert_eq!(sends.len(), recipients.len());
        let seq = sends[0].message_args["seq"].parse().unwrap();
        for (send, (id, token)) in sends.iter().zip(recipients) {
            let message = deliver(send, source.clone(), Some(id));
            assert_eq!(service_api::sequence(&message), Some(seq));
            assert_eq!(message.args.get("open_request").map(String::as_str), token);
            if id == bar_id {
                let reply = snapshots
                    .accept_snapshot(&message, || unreachable!())
                    .unwrap();
                let encoded = service_api::snapshot(id, seq, &reply, token).unwrap();
                let json_body = |send: &MessageToPlugin| {
                    serde_json::from_str::<Value>(send.message_payload.as_deref().unwrap()).unwrap()
                };
                assert_eq!(json_body(send), json_body(&encoded));
            }
        }
    }

    let request = deliver(&service_api::subscribe(None), PipeSource::Keybind, None);
    service.pipe(&request);
    let sends = pipe_sends(service.take_commands(), wire::AGENT_SNAPSHOT);
    let reply = snapshots
        .accept_snapshot(
            &deliver(&sends[0], source.clone(), Some(bar_id)),
            || unreachable!(),
        )
        .unwrap();
    let mut reply = reply;
    reply.activity.insert(10, (1, 10));
    let rows = agents::strip_rows(
        reply.panes.as_deref().unwrap(),
        &reply.manual_kinds,
        &reply.activity,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &reply.summaries,
        &reply.hooks,
    );
    assert!(rows
        .iter()
        .any(|row| matches!(row, agents::StripRow::Project(_))));
    let expected = AgentCounts {
        total: 6,
        busy: 1,
        waiting: 1,
        idle: 1,
        held: 1,
        exited: 1,
        unknown: 1,
    };
    assert_eq!(AgentCounts::from_rows(&rows), expected);

    let mut bar = status_bar::start(
        std::rc::Rc::new(std::cell::Cell::new(super::bar_parity::NOW)),
        session.clone(),
        false,
    );
    let Some(PluginCommand::MessageToPlugin(count_request)) =
        bar.commands().last().unwrap().decoded.clone()
    else {
        panic!()
    };
    assert_eq!(
        count_request,
        service_api::subscribe_counts(Some(service_id)).unwrap()
    );
    for id in [bar_id, store_id, bar_id] {
        let request = deliver(&count_request, PipeSource::Plugin(id), Some(service_id));
        let decoded = service_api::decode_subscription(&request).unwrap();
        assert_eq!(subscribers.register(decoded), Some(id));
        service.pipe(&request);
        let sends = pipe_sends(service.take_commands(), wire::AGENT_COUNTS);
        assert_eq!(
            sends.len(),
            1,
            "unchanged counts reply only to the requester"
        );
        let pipe = deliver(&sends[0], source.clone(), Some(id));
        if id == bar_id {
            bar.pipe(CLIENT, pipe.clone()).unwrap();
            let row = yinz_types::text::sanitize(&status_bar::frame(&mut bar, 1, 300));
            assert!(row.contains("1w 1b 1i"), "{row}");
        }
        let reply = counts_sequence.accept_counts(&pipe).unwrap();
        assert_eq!(reply.counts, expected);
    }
    service.pipe(&deliver(
        &count_request,
        PipeSource::Cli("ignore".into()),
        Some(service_id),
    ));
    assert!(pipe_sends(service.take_commands(), wire::AGENT_COUNTS).is_empty());
    let mut changed = session.panes.clone();
    changed.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
        .process
        .agent
        .as_mut()
        .unwrap()
        .state = AgentState::Idle;
    service.update(&Event::PaneUpdate(changed));
    let sends = pipe_sends(service.take_commands(), wire::AGENT_COUNTS);
    let recipients: Vec<_> = subscribers.count_recipients(true, None).collect();
    assert_eq!(sends.len(), recipients.len());
    for (send, id) in sends.iter().zip(recipients) {
        let pipe = deliver(send, source.clone(), Some(id));
        let mut sequence = ReplySequence::default();
        sequence.select(Some(service_id));
        let reply = sequence.accept_counts(&pipe).unwrap();
        assert_eq!(
            reply.counts,
            AgentCounts {
                busy: 0,
                idle: 2,
                ..expected.clone()
            }
        );
    }

    bar.verify().unwrap();
    status_bar_service_api(session, service_id, bar_id);
}

fn status_bar_service_api(mut session: SessionInfo, service: PluginId, bar_id: PluginId) {
    use service_api::{AgentCounts, CountsReply, Quota, ReplySequence};
    let mut bar = status_bar::start(
        std::rc::Rc::new(std::cell::Cell::new(super::bar_parity::NOW)),
        session.clone(),
        false,
    );
    let source = PipeSource::Plugin(service);
    let replacement = PluginId::new(43);
    let mut sequence = ReplySequence::default();
    sequence.select(Some(service));
    bar.update(CLIENT, Event::TabUpdate(session.tabs.clone()))
        .unwrap();
    bar.update(CLIENT, Event::PaneUpdate(session.panes.clone()))
        .unwrap();
    let reply = CountsReply {
        counts: AgentCounts {
            total: 1,
            busy: 1,
            ..AgentCounts::default()
        },
        weekly_remaining_by_pane: [(1, Some(72))].into(),
        weekly_stale_by_pane: [(1, true)].into(),
    };
    let send = service_api::counts(bar_id, 1, &reply).unwrap();
    let check_state = |bar: &mut _, busy: u64, usage: Value, stale: bool| {
        let row = yinz_types::text::sanitize(&status_bar::frame(bar, 1, 300));
        assert_eq!(row.contains(&format!("{busy}b")), busy != 0, "{row}");
        assert_eq!(row.contains("◔"), !usage.is_null(), "{row}");
        if !usage.is_null() {
            assert!(row.contains("◔ 72%"), "{row}");
        }
        assert_eq!(row.contains("stale"), stale, "{row}");
        bar.verify_script().unwrap();
    };
    let pipe = deliver(&send, source.clone(), Some(bar_id));
    assert_eq!(sequence.accept_counts(&pipe), Some(reply.clone()));
    assert!(bar.pipe(CLIENT, pipe.clone()).unwrap().render_requested);
    check_state(&mut bar, 1, json!(72), true);
    assert!(!bar.pipe(CLIENT, pipe.clone()).unwrap().render_requested);
    assert!(sequence.accept_counts(&pipe).is_none());
    let foreign_send = service_api::counts(bar_id, 99, &CountsReply::default()).unwrap();
    let foreign = deliver(&foreign_send, PipeSource::Plugin(replacement), Some(bar_id));
    assert!(!bar.pipe(CLIENT, foreign.clone()).unwrap().render_requested);
    assert!(sequence.accept_counts(&foreign).is_none());
    check_state(&mut bar, 1, json!(72), true);

    let hello = deliver(&service_api::hello(), source.clone(), None);
    assert!(sequence.accept_hello(&hello));
    status_bar::subscription(&mut bar, service);
    assert!(bar.pipe(CLIENT, hello.clone()).unwrap().render_requested);
    check_state(&mut bar, 0, Value::Null, false);

    {
        let mut oversized = deliver(
            &service_api::counts(bar_id, 99, &reply).unwrap(),
            source.clone(),
            Some(bar_id),
        );
        let payload = oversized.payload.as_mut().unwrap();
        // The raw string fits by itself, but the rest of the pipe adds bytes.
        payload.extend(std::iter::repeat_n(
            ' ',
            yinz_types::json_bridge::MAX_INPUT_BYTES - payload.len(),
        ));
        assert!(sequence.accept_counts(&oversized).is_none());
        assert!(
            !bar.pipe(CLIENT, oversized.clone())
                .unwrap()
                .render_requested
        );
        oversized.payload.as_mut().unwrap().push(' ');
        assert!(sequence.accept_counts(&oversized).is_none());
        check_state(&mut bar, 0, Value::Null, false);
    }

    let raw_reply = |seq, busy: &str, quota: &str, stale: &str| {
        let payload = format!(
            r#"{{"total":4,"busy":{busy},"waiting":0,"idle":0,"held":0,"exited":0,
            "unknown":0,"weekly_remaining_by_pane":{quota},"weekly_stale_by_pane":{stale}}}"#
        );
        let send = service_api::counts(bar_id, seq, &reply)
            .unwrap()
            .with_payload(payload);
        deliver(&send, source.clone(), Some(bar_id))
    };
    let nested = format!(r#"{{"1":{}0{}}}"#, "[".repeat(65), "]".repeat(65));
    for invalid in [
        raw_reply(99, "4", &nested, "{}"),
        raw_reply(1, "1.0", r#"{"1":72}"#, "{}"),
    ] {
        assert!(sequence.accept_counts(&invalid).is_none());
        assert!(!bar.pipe(CLIENT, invalid.clone()).unwrap().render_requested);
        check_state(&mut bar, 0, Value::Null, false);
    }
    for (seq, quota, stale, expected, usage) in [
        (
            1,
            r#"{"1":72.0}"#,
            "{}",
            Some(Quota::Remaining {
                percent: 72,
                stale: false,
            }),
            json!(72.0),
        ),
        (2, r#"{"1":72.5}"#, "{}", None, Value::Null),
        (3, r#"{"01":72}"#, "{}", None, Value::Null),
        (
            4,
            r#"{"1":72}"#,
            r#"{"01":true}"#,
            Some(Quota::Remaining {
                percent: 72,
                stale: false,
            }),
            json!(72),
        ),
    ] {
        let pipe = raw_reply(seq, &seq.to_string(), quota, stale);
        let reply = sequence.accept_counts(&pipe).unwrap();
        assert_eq!(reply.counts.busy, seq);
        assert_eq!(reply.quota(1), expected);
        assert!(bar.pipe(CLIENT, pipe.clone()).unwrap().render_requested);
        check_state(&mut bar, seq, usage, false);
    }

    let mut ambiguous = session.clone();
    ambiguous
        .plugins
        .insert(replacement, session.plugins[&service].clone());
    for sessions in [vec![ambiguous], vec![]] {
        let id = service_api::service_from_sessions(&sessions);
        assert!(service_api::subscribe_counts(id).is_none());
        sequence.select(id);
        bar.update(CLIENT, Event::SessionUpdate(sessions, vec![]))
            .unwrap();
        bar.verify_script().unwrap();
        check_state(&mut bar, 0, Value::Null, false);
        assert!(!bar.pipe(CLIENT, hello.clone()).unwrap().render_requested);
        assert!(!sequence.accept_hello(&hello));
    }
    let plugin = session.plugins.remove(&service).unwrap();
    session.plugins.insert(replacement, plugin);
    sequence.select(service_api::service_from_sessions(std::slice::from_ref(
        &session,
    )));
    status_bar::subscription(&mut bar, replacement);
    bar.update(CLIENT, Event::SessionUpdate(vec![session], vec![]))
        .unwrap();
    let old = raw_reply(100, "4", "{}", "{}");
    assert!(sequence.accept_counts(&old).is_none());
    assert!(!bar.pipe(CLIENT, old.clone()).unwrap().render_requested);
    let restarted = deliver(&send, PipeSource::Plugin(replacement), Some(bar_id));
    assert_eq!(sequence.accept_counts(&restarted), Some(reply));
    assert!(
        bar.pipe(CLIENT, restarted.clone())
            .unwrap()
            .render_requested
    );
    check_state(&mut bar, 1, json!(72), true);
}
#[test]
fn agent_service_actual_runtimes_match_empty_startup_subscriptions_and_heartbeat() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_empty_startup_subscriptions_and_heartbeat",
    );
    let (mut pair, clock, _, _) = pair();
    pair.wasm.render(0, 0);
    pair.commands();
    for id in [7, 7, 8] {
        pair.pipe(message(
            "agent_subscribe",
            PipeSource::Plugin(PluginId::new(id)),
            None,
        ));
    }
    clock.fetch_add(5_000, Ordering::SeqCst);
    pair.event(Event::Timer(FractionalSeconds::new(5.0)));
    pair.pipe(message("agent_refresh", PipeSource::Keybind, None));
    pair.pipe(message(
        "agent_summarize",
        PipeSource::Keybind,
        Some("{}".into()),
    ));
}

#[test]
fn agent_service_publishes_inferred_activity_and_counts_the_accepted_pane_state() {
    use yinz_types::agent::{AgentSource, AgentState};

    let clock = Arc::new(AtomicU64::new(90_000));
    let mut session = session(true);
    let mut pane = session.panes.panes[&TabPosition::new(0)][0].clone();
    pane.process.agent = Some(agent_proto::agents::registered_agent(
        "codex",
        pane.process.cwd.clone(),
    ));
    session
        .panes
        .panes
        .insert(TabPosition::new(0), vec![pane.clone()]);
    let (_, responder) = host(clock.clone(), session, false);
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        std::path::Path::new("/work"),
        responder,
        Some(clock),
    );
    let counts = |service: &mut Live| -> Value {
        service.pipe(&message(
            "agent_counts_subscribe",
            PipeSource::Plugin(PluginId::new(7)),
            None,
        ));
        service
            .take_commands()
            .iter()
            .find_map(|command| {
                let send = command.get("MessageToPlugin")?;
                (send["message_name"] == "agent_counts").then(|| {
                    serde_json::from_str(send["message_payload"].as_str().unwrap()).unwrap()
                })
            })
            .unwrap()
    };
    let manifest = |pane: &PaneInfo| {
        Event::PaneUpdate(PaneManifest {
            panes: [(TabPosition::new(0), vec![pane.clone()])].into(),
        })
    };
    assert_eq!(counts(&mut service)["idle"], 1);
    for (state, busy, idle) in [(AgentState::Busy, 1, 0), (AgentState::Idle, 0, 1)] {
        service.update(&Event::Timer(FractionalSeconds::new(5.0)));
        let commands = service.take_commands();
        let update = commands
            .iter()
            .find_map(|command| command.get("SetPaneAgentActivity"))
            .unwrap();
        assert_eq!(
            update["expected"],
            serde_json::to_value(pane.process.agent.as_ref().unwrap()).unwrap()
        );
        assert_eq!(update["state"], serde_json::to_value(state).unwrap());
        // Until the host accepts the guarded update, the bar keeps the same
        // state Agent info reads, even though the sample already changed.
        let before = counts(&mut service);
        assert_eq!(before["busy"], idle);
        assert_eq!(before["idle"], busy);
        pane.process.agent.as_mut().unwrap().state = state;
        service.update(&manifest(&pane));
        let after = counts(&mut service);
        assert_eq!(after["busy"], busy);
        assert_eq!(after["idle"], idle);
    }
    let agent = pane.process.agent.as_mut().unwrap();
    agent.source = AgentSource::Reported;
    agent.state = AgentState::Busy;
    agent.session_id = Some("conversation-1".into());
    service.update(&manifest(&pane));
    assert_eq!(counts(&mut service)["busy"], 1);
    service.update(&Event::Timer(FractionalSeconds::new(5.0)));
    assert!(service
        .take_commands()
        .iter()
        .all(|command| command.get("SetPaneAgentActivity").is_none()));
    // A hook may describe a different phase from the host's accepted lifecycle
    // state. Both event processing and later manifests must keep the host's answer.
    let Event::AgentEvent(mut event) = hook("Stop", json!({})) else {
        unreachable!()
    };
    event.kind = "codex".into();
    service.update(&Event::AgentEvent(event));
    assert_eq!(counts(&mut service)["busy"], 1);
    pane.process.agent.as_mut().unwrap().state = AgentState::Idle;
    service.update(&manifest(&pane));
    assert_eq!(counts(&mut service)["idle"], 1);
}

#[test]
fn agent_service_echoes_open_request_only_to_the_requesting_subscriber() {
    let (_, responder) = host(Arc::new(AtomicU64::new(90_000)), session(false), false);
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        std::path::Path::new("/work"),
        responder,
        None,
    );
    for id in [7, 8] {
        service.pipe(&message(
            "agent_subscribe",
            PipeSource::Plugin(PluginId::new(id)),
            None,
        ));
    }
    service.take_commands();
    let mut request = message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(7)),
        None,
    );
    request.args.insert("open_request".into(), "visit-2".into());
    service.pipe(&request);
    let snapshots: Vec<_> = service
        .take_commands()
        .into_iter()
        .filter_map(|command| {
            let send = command.get("MessageToPlugin")?;
            (send["message_name"] == "agent_snapshot").then(|| send.clone())
        })
        .collect();
    assert_eq!(snapshots.len(), 2);
    for send in &snapshots {
        if send["destination_plugin_id"] == 7 {
            assert_eq!(send["message_args"]["open_request"], "visit-2");
        } else {
            assert_eq!(send["destination_plugin_id"], 8);
            assert!(send["message_args"].get("open_request").is_none());
        }
    }
    assert_eq!(
        snapshots[0]["message_args"]["seq"],
        snapshots[1]["message_args"]["seq"]
    );

    // Subsequent forced publications do not retain another request's token.
    service.pipe(&message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(8)),
        None,
    ));
    for command in service.take_commands() {
        if let Some(send) = command.get("MessageToPlugin") {
            assert!(send["message_args"].get("open_request").is_none());
        }
    }
}

fn hook(name: &str, extra: Value) -> Event {
    let mut raw = json!({"hook_event_name":name,"session_id":"conversation-1","cwd":"/work/topic"});
    raw.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    Event::AgentEvent(yinz_types::agent::AgentEvent {
        pane_id: TerminalId::new(10),
        kind: "claude".into(),
        hook: name.into(),
        session_id: Some("conversation-1".into()),
        state: None,
        detail: None,
        prompt: None,
        last_message: None,
        tool_name: None,
        cwd: Some("/work/topic".into()),
        raw: raw.to_string(),
    })
}
/// The start folder that each run of a scenario must have. A run that is not listed has none.
type Started = &'static [(&'static str, &'static str)];
/// The conversation of [`hook`], whose first hook names its folder.
const STARTED: Started = &[("claude:conversation-1", "/work/topic")];

fn assert_start_folder(run: &str, folder: Option<&str>, started: Started) {
    let expected = started.iter().find(|(id, _)| *id == run);
    assert_eq!(
        folder,
        expected.map(|(_, folder)| *folder),
        "start of {run}"
    );
}
/// Checks the start folder of a stored run and removes it, because the recordings predate it.
fn without_start_folder<T: serde::Serialize + serde::de::DeserializeOwned>(
    stored: &mut DataValue,
    started: Started,
    start_folder: impl FnOnce(&mut T) -> (&String, &mut Option<String>),
) {
    let DataValue::Text(text) = stored else {
        panic!("expected a stored run, found {stored:?}")
    };
    let mut run: T = serde_json::from_str(text).unwrap();
    let (id, folder) = start_folder(&mut run);
    assert_start_folder(id, folder.take().as_deref(), started);
    *text = serde_json::to_string(&run).unwrap();
}
fn stored_equal(wasm: &DataHost, sdk: &DataHost, started: Started) {
    compare_rows(wasm, sdk, started, false);
}
fn compare_rows(wasm: &DataHost, sdk: &DataHost, started: Started, repeated_summary: bool) {
    // The recordings key these by session name, and the service by incarnation.
    for (recorded, current, columns) in [
        (
            "agent_latch",
            "session_agent_kind",
            &["pane_id", "kind"][..],
        ),
        (
            "agent_assignment",
            "session_tab_project",
            &["tab_id", "project_id", "project"],
        ),
    ] {
        let rows = |host: &DataHost, entity: &str| {
            let request = FetchRequest::entity(entity).sort_by(columns[0], SortDir::Asc);
            let request = request.select(columns.iter().copied());
            host.fetch(&request.in_namespace("shared:yinz"))
        };
        assert_eq!(rows(sdk, current), rows(wasm, recorded), "stored {current}");
        assert!(rows(sdk, recorded).is_empty());
    }
    for entity in ["agent_run", "agent_run_entry", "agent_summary"] {
        let request = FetchRequest {
            namespace: Some("shared:yinz".into()),
            ..FetchRequest::entity(entity).sort_by("uid", SortDir::Asc)
        };
        // Guarded updates do not consume SQLite insert IDs; the persistent identity is uid.
        let without_ids = |host: &DataHost| {
            let mut rows = host.fetch(&request);
            assert!(!rows.truncated, "compare every stored {entity} row");
            if entity == "agent_run_entry" {
                let worker = rows.column_index("worker_id").unwrap();
                let event = rows.column_index("event_id").unwrap();
                let text = rows.column_index("text").unwrap();
                for row in &mut rows.rows {
                    if let DataValue::Text(worker) = &row[worker]
                        && matches!(&row[event], DataValue::Text(id) if id.starts_with("subagent:"))
                        && let DataValue::Text(message) = &row[text]
                    {
                        row[text] = DataValue::Text(format!("Subagent {worker}:\n{message}"));
                    }
                }
            }
            // Legacy recordings predate attribution; its values are covered by
            // the conversation store tests rather than the retained service trace.
            for field in [
                "id",
                "worker_id",
                "conversation_turn_id",
                "attribution_resolved",
            ] {
                if let Some(index) = rows.column_index(field) {
                    rows.columns.remove(index);
                    for row in &mut rows.rows {
                        row.remove(index);
                    }
                }
            }
            rows
        };
        let mut actual = without_ids(sdk);
        if entity == "agent_run" {
            let [header, payload] =
                ["header", "payload"].map(|column| actual.column_index(column).unwrap());
            for row in &mut actual.rows {
                without_start_folder::<agents::AgentRunHeader>(&mut row[header], started, |run| {
                    (&run.id, &mut run.start_cwd)
                });
                without_start_folder::<agents::AgentRun>(&mut row[payload], started, |run| {
                    (&run.id, &mut run.start_cwd)
                });
            }
        }
        let mut expected = without_ids(wasm);
        // The archived web reply repeats the live summary. Runs::edit skips the unchanged header.
        if repeated_summary && entity == "agent_run" {
            assert_eq!(expected.rows.len(), 1);
            let rev = expected.column_index("rev").unwrap();
            let DataValue::Int(previous) = expected.rows[0][rev] else {
                panic!("expected revision")
            };
            expected.rows[0][rev] = DataValue::Int(previous - 1);
        }
        assert_eq!(actual, expected, "stored {entity}");
    }
}
#[test]
fn agent_service_actual_runtimes_match_hooks_prose_deduplication_and_persistence() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_hooks_prose_deduplication_and_persistence",
    );
    let (mut pair, clock, wasm, sdk) = pair_with_session(session(true));
    pair.started = STARTED;
    pair.pipe(message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(7)),
        None,
    ));
    for (name, extra) in [
        ("SessionStart", json!({"source":"startup"})),
        (
            "UserPromptSubmit",
            json!({"prompt":"Investigate the parser failure","turn_id":"turn-1"}),
        ),
        (
            "PreToolUse",
            json!({"tool_name":"Bash","tool_use_id":"call-1","tool_input":{"command":"cargo test"},"turn_id":"turn-1"}),
        ),
        (
            "PostToolUse",
            json!({"tool_name":"Bash","tool_use_id":"call-1","tool_response":"All tests passed","turn_id":"turn-1"}),
        ),
        (
            "MessageDisplay",
            json!({"turn_id":"turn-1","message_id":"message-1","index":1,"final":true,"delta":"passed."}),
        ),
        (
            "MessageDisplay",
            json!({"turn_id":"turn-1","message_id":"message-1","index":0,"final":false,"delta":"All tests "}),
        ),
        (
            "Stop",
            json!({"turn_id":"turn-1","last_assistant_message":"All tests passed."}),
        ),
        (
            "Stop",
            json!({"turn_id":"turn-1","last_assistant_message":"All tests passed."}),
        ),
        ("SessionEnd", json!({})),
    ] {
        clock.fetch_add(100, Ordering::SeqCst);
        pair.event(hook(name, extra));
        stored_equal(&wasm, &sdk, pair.started);
    }
}

#[test]
fn agent_service_actual_runtimes_match_operation_authorization_and_registration() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_operation_authorization_and_registration",
    );
    let (mut pair, _, wasm, sdk) = pair_with_session(session(true));
    for (source, payload) in [
        (
            PipeSource::Plugin(PluginId::new(8)),
            json!({"request_id":"denied","op":"context","args":{}}),
        ),
        (
            PipeSource::Plugin(PluginId::new(7)),
            json!({"request_id":"context","op":"context","args":{"pane_id":10}}),
        ),
        (
            PipeSource::Cli("caller".into()),
            json!({"op":"agent_register","args":{"pane_id":10,"kind":"Invalid kind"}}),
        ),
        (
            PipeSource::Cli("caller".into()),
            json!({"op":"agent_register","args":{"pane_id":10,"kind":"custom"}}),
        ),
        (
            PipeSource::Cli("caller".into()),
            json!({"op":"pane_rerun","args":{"pane_id":10}}),
        ),
        (
            PipeSource::Plugin(PluginId::new(7)),
            json!({"request_id":"unknown","op":"unknown","args":{}}),
        ),
    ] {
        let message = message("agent_action", source.clone(), Some(payload.to_string()));
        if matches!(source, PipeSource::Plugin(_)) {
            // Consume the old recording, whose Agents exception was deliberately removed.
            pair.wasm.pipe(&message);
            pair.wasm.take_commands();
            pair.sdk.pipe(&message);
            let commands = pair.sdk.take_commands();
            let reply = commands
                .iter()
                .find_map(|command| command.get("MessageToPlugin"))
                .unwrap();
            let result: Value =
                serde_json::from_str(reply["message_payload"].as_str().unwrap()).unwrap();
            assert_eq!(result["result"]["ok"], false);
            assert_eq!(
                result["result"]["error"],
                "agent operations require a CLI caller"
            );
        } else {
            pair.pipe(message);
        }
        stored_equal(&wasm, &sdk, pair.started);
    }
    // Each reads its own rows, which `stored_equal` compares.
    let (recorded, current) = (wasm.changed(), sdk.changed());
    assert_eq!((recorded.len(), current.len()), (1, 1));
    assert_eq!(pair.sdk.update(&current[0]), pair.wasm.update(&recorded[0]));
    pair.commands();
    pair.pipe(message(
        "agent_action",
        PipeSource::Cli("caller".into()),
        Some("{".into()),
    ));
}

#[test]
fn agent_service_actual_runtimes_match_completion_validation_and_missing_endpoint() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_completion_validation_and_missing_endpoint",
    );
    let (mut pair, _, _, _) = pair();
    for payload in [
        None,
        Some("{".into()),
        Some("{}".into()),
        Some(json!({"request_id":"empty","messages":[]}).to_string()),
        Some(
            json!({"request_id":"missing-key","messages":[{"role":"user","content":"hello"}]})
                .to_string(),
        ),
    ] {
        for source in [
            PipeSource::Cli("caller".into()),
            PipeSource::Plugin(PluginId::new(7)),
            PipeSource::Keybind,
        ] {
            pair.pipe(message("llm_complete", source, payload.clone()));
        }
    }
}

fn pipe_commands(pair: &mut Pair, message: PipeMessage) -> Vec<Value> {
    assert_eq!(pair.sdk.pipe(&message), pair.wasm.pipe(&message));
    pair.commands()
}
fn web_context(commands: &[Value]) -> BTreeMap<String, String> {
    let request = commands
        .iter()
        .find_map(|command| command.get("WebRequest"))
        .expect("web request");
    serde_json::from_value(request[4].clone()).unwrap()
}
#[test]
fn agent_service_actual_runtimes_match_completion_limits_replies_and_timeout() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_completion_limits_replies_and_timeout",
    );
    let (mut pair, clock, _, _) = pair_configured(session(false), true);
    let request = |id: &str| {
        json!({"request_id":id,"messages":[{"role":"user","content":"hello"}]}).to_string()
    };
    let first = pipe_commands(
        &mut pair,
        message(
            "llm_complete",
            PipeSource::Cli("caller".into()),
            Some(request("first")),
        ),
    );
    let context = web_context(&first);
    pair.pipe(message(
        "llm_complete",
        PipeSource::Cli("caller".into()),
        Some(request("second")),
    ));
    pair.pipe(message(
        "llm_complete",
        PipeSource::Cli("caller".into()),
        Some(request("over-limit")),
    ));
    for id in 10..17 {
        pair.pipe(message(
            "llm_complete",
            PipeSource::Plugin(PluginId::new(id)),
            Some(request("plugin")),
        ));
    }
    let response=json!({"choices":[{"message":{"content":"hello back","tool_calls":[{"id":"tool-1","type":"function","function":{"name":"inspect","arguments":"{\"id\":7}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":4,"completion_tokens":3,"total_tokens":7}}).to_string();
    pair.event(Event::WebRequestResult(
        200,
        BTreeMap::new(),
        response.into_bytes(),
        context.clone(),
    ));
    pair.event(Event::WebRequestResult(
        500,
        BTreeMap::new(),
        b"duplicate".to_vec(),
        context,
    ));
    for _ in 0..25 {
        clock.fetch_add(5_000, Ordering::SeqCst);
        pair.event(Event::Timer(FractionalSeconds::new(5.0)));
    }
}

#[test]
fn agent_service_actual_runtimes_match_live_and_archived_summary_replies() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_live_and_archived_summary_replies",
    );
    for configured in [false, true] {
        let (mut pair, clock, wasm, sdk) = pair_configured(session(true), configured);
        pair.started = STARTED;
        pair.pipe(message(
            "agent_subscribe",
            PipeSource::Plugin(PluginId::new(7)),
            None,
        ));
        pair.event(hook(
            "UserPromptSubmit",
            json!({"prompt":"Fix the parser","turn_id":"turn-1"}),
        ));
        pair.event(hook("Stop",json!({"last_assistant_message":"Fixed the parser and all tests pass.","turn_id":"turn-1"})));
        clock.fetch_add(100, Ordering::SeqCst);
        let commands = pipe_commands(
            &mut pair,
            message(
                "agent_summarize",
                PipeSource::Keybind,
                Some(json!({"pane_id":10}).to_string()),
            ),
        );
        if configured {
            let context = web_context(&commands);
            let mut stale = context.clone();
            stale.insert("summary_id".into(), "999".into());
            pair.event(Event::WebRequestResult(
                200,
                BTreeMap::new(),
                summary_body(),
                stale,
            ));
            pair.pipe(message(
                "agent_summarize",
                PipeSource::Keybind,
                Some(json!({"pane_id":10}).to_string()),
            ));
            pair.event(Event::WebRequestResult(
                200,
                BTreeMap::new(),
                summary_body(),
                context,
            ));
        }
        stored_equal(&wasm, &sdk, pair.started);
        clock.fetch_add(100, Ordering::SeqCst);
        let commands = pair.event(hook("SessionEnd", json!({})));
        if configured {
            let context = web_context(&commands);
            pair.event(Event::WebRequestResult(
                200,
                BTreeMap::new(),
                summary_body(),
                context,
            ));
        }
        compare_rows(&wasm, &sdk, pair.started, configured);
        let commands = pipe_commands(
            &mut pair,
            message(
                "agent_summarize",
                PipeSource::Keybind,
                Some(json!({"run_id":"claude:conversation-1"}).to_string()),
            ),
        );
        if configured {
            let context = web_context(&commands);
            pair.event(Event::WebRequestResult(
                503,
                BTreeMap::new(),
                b"unavailable".to_vec(),
                context,
            ));
        }
        compare_rows(&wasm, &sdk, pair.started, configured);
    }
}
fn summary_body() -> Vec<u8> {
    json!({"choices":[{"message":{"content":json!({"summary":"Fixed parser and tests","title":"Parser fixed","awaiting":false}).to_string()}}]}).to_string().into_bytes()
}

fn probe(kind: &str, id: u64, cwd: &str, code: i32, bytes: &[u8]) -> Event {
    Event::RunCommandResult(
        Some(code),
        bytes.to_vec(),
        vec![],
        BTreeMap::from([
            ("git_probe".into(), kind.into()),
            ("git_probe_id".into(), id.to_string()),
            ("cwd".into(), cwd.into()),
        ]),
    )
}
#[test]
fn agent_service_actual_runtimes_match_git_probes_cwd_and_heartbeat_activity() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_git_probes_cwd_and_heartbeat_activity",
    );
    let (mut pair, clock, _, _) = pair_with_session(session(true));
    pair.pipe(message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(7)),
        None,
    ));
    pair.event(probe("metadata", 999, "/work/topic", 0, b"stale"));
    pair.event(probe(
        "config",
        1,
        "/work/topic",
        0,
        b"remote.origin.url\ngit@github.com:example/project.git\0",
    ));
    pair.event(probe(
        "metadata",
        1,
        "/work/topic",
        0,
        b"/work/topic\n/work/topic/.git\n/work/topic/.git\nmain\n",
    ));
    pair.event(Event::Timer(FractionalSeconds::new(5.0)));
    pair.event(Event::Timer(FractionalSeconds::new(5.0)));
    pair.pipe(message("agent_refresh", PipeSource::Keybind, None));
    pair.event(probe("metadata", 2, "/work/topic", 128, b""));
    pair.event(probe("config", 2, "/work/topic", 1, b""));
    pair.event(Event::CwdChanged(
        PaneId::Terminal(TerminalId::new(10)),
        "/work/other/../other".into(),
        vec![],
    ));
    pair.event(probe("metadata", 3, "/work/other", 127, b""));
    pair.event(probe("config", 3, "/work/other", 127, b""));
    for _ in 0..6 {
        clock.fetch_add(5_000, Ordering::SeqCst);
        pair.event(Event::Timer(FractionalSeconds::new(5.0)));
    }
    clock.fetch_add(15_000, Ordering::SeqCst);
    pair.event(Event::Timer(FractionalSeconds::new(15.0)));
}

fn seed(data: &Arc<DataHost>) {
    let host = data.responder(Arc::new(default_reply));
    for def in agent_proto::store::shared_defs() {
        host(&PluginCommand::DataDefineEntity {
            namespace: Some("shared:yinz".into()),
            def,
            allow_destructive: false,
        })
        .unwrap()
        .unwrap();
    }
}

#[test]
fn agent_service_actual_runtimes_match_reload_claim_and_released_run_ownership() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_reload_claim_and_released_run_ownership",
    );
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let wasm = DataHost::with_clock("agent-service-parity", clock.clone());
    let sdk = DataHost::with_clock("agent-service-parity", clock.clone());
    let mut run:agent_proto::agents::AgentRun=serde_json::from_value(json!({"id":"claude:conversation-1","pane_id":10,"yinz_session_name":"work","kind":"claude","session_id":"conversation-1","cwd":"/work/topic","started_at_ms":1000,"revision":1,"entries":[{"revision":1,"kind":"prompt","text":"Earlier work","created_at_ms":1000}]})).unwrap();
    for data in [&wasm, &sdk] {
        seed(data);
        data.apply(
            "shared:yinz",
            &agent_proto::agents::rows::run_mutations(&run, REV_ABSENT),
        );
    }
    let mut pair = Pair::with_hosts(
        "agent-service",
        BTreeMap::new(),
        service_host(&wasm, session(true), false),
        service_host(&sdk, session(true), false),
        Some(clock.clone()),
    );
    pair.pipe(message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(7)),
        None,
    ));
    pair.event(hook(
        "UserPromptSubmit",
        json!({"prompt":"Continue after reload"}),
    ));
    stored_equal(&wasm, &sdk, pair.started);
    let rows = wasm.fetch(&FetchRequest {
        namespace: Some("shared:yinz".into()),
        ..agent_proto::agents::rows::run_by_id_request(&run.id)
    });
    let DataValue::Int(revision) = rows.get(&rows.rows[0], "rev").unwrap() else {
        panic!("run has a revision")
    };
    run = agent_proto::agents::rows::runs_from_rows(&rows).remove(0);
    assert_eq!(run.host_id.as_str(), "parity-host-id");
    run.host_id = "other-host".into();
    run.yinz_session_name = "other-session".into();
    run.pane_id = 88;
    for data in [&wasm, &sdk] {
        data.apply(
            "shared:yinz",
            &[agent_proto::agents::rows::run_mutation(
                &run,
                DataRevision::new(*revision),
            )],
        );
    }
    let event = Event::PaneUpdate(PaneManifest::default());
    assert_eq!(pair.sdk.update(&event), pair.wasm.update(&event));
    pair.commands();
    stored_equal(&wasm, &sdk, pair.started);
    let rows = wasm.fetch(&FetchRequest {
        namespace: Some("shared:yinz".into()),
        ..agent_proto::agents::rows::run_by_id_request(&run.id)
    });
    let kept = agent_proto::agents::rows::runs_from_rows(&rows).remove(0);
    assert_eq!(kept.host_id.as_str(), "other-host");
    assert_eq!(kept.pane_id, 88);
}

#[test]
fn agent_service_remembers_last_focused_agent_until_its_pane_closes() {
    let clock = Arc::new(AtomicU64::new(90_000));
    let mut session = session(true);
    session.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
        .focus
        .is_focused = true;
    let agent = session.panes.panes[&TabPosition::new(0)][0].clone();
    let (_, responder) = host(clock.clone(), session, false);
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        std::path::Path::new("/work"),
        responder,
        Some(clock),
    );
    let snapshot = |service: &mut Live| -> Value {
        service.pipe(&message(
            "agent_subscribe",
            PipeSource::Plugin(PluginId::new(7)),
            None,
        ));
        service
            .take_commands()
            .iter()
            .find_map(|command| {
                let send = command.get("MessageToPlugin")?;
                (send["message_name"] == "agent_snapshot").then(|| {
                    serde_json::from_str(send["message_payload"].as_str().unwrap()).unwrap()
                })
            })
            .unwrap()
    };
    assert_eq!(snapshot(&mut service)["last_focused_agent"], 10);
    let mut panes = vec![agent];
    panes[0].focus.is_focused = false;
    panes.push(PaneInfo {
        id: PaneId::Terminal(TerminalId::new(11)),
        focus: PaneInfoFocus {
            is_focused: true,
            ..Default::default()
        },
        process: PaneInfoProcess {
            terminal_command: Some("/bin/sh".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    service.update(&Event::PaneUpdate(PaneManifest {
        panes: [(TabPosition::new(0), panes.clone())].into(),
    }));
    let shell = snapshot(&mut service);
    assert_eq!(shell["focused"], 11);
    assert_eq!(shell["last_focused_agent"], 10);

    panes[1].id = PaneId::Plugin(PluginId::new(11));
    service.update(&Event::PaneUpdate(PaneManifest {
        panes: [(TabPosition::new(0), panes.clone())].into(),
    }));
    let panel = snapshot(&mut service);
    assert!(panel["focused"].is_null());
    assert_eq!(panel["last_focused_agent"], 10);

    panes.remove(0);
    service.update(&Event::PaneUpdate(PaneManifest {
        panes: [(TabPosition::new(0), panes)].into(),
    }));
    assert!(snapshot(&mut service)["last_focused_agent"].is_null());
}

#[test]
fn agent_service_rebuild_preserves_hidden_runs_and_detects_reruns_and_closures() {
    use agent_proto::agents::{rows, RunOutcome};

    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let session = session(true);
    let mut pane = session.panes.panes[&TabPosition::new(0)][0].clone();
    let (data, responder) = host(clock.clone(), session, false);
    let root = tempfile::tempdir().unwrap();
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        root.path(),
        responder,
        Some(clock),
    );
    let stored = || {
        rows::runs_from_rows(&data.fetch(&FetchRequest {
            namespace: Some("shared:yinz".into()),
            ..FetchRequest::entity("agent_run")
        }))
    };
    let manifest = |pane| {
        Event::PaneUpdate(PaneManifest {
            panes: [(TabPosition::new(0), vec![pane])].into(),
        })
    };
    service.update(&hook("SessionStart", json!({})));
    assert_eq!(stored().len(), 1);
    for stack_member in [false, true] {
        pane.focus.is_suppressed = true;
        pane.focus.is_stack_list_member = stack_member;
        service.update(&manifest(pane.clone()));
        assert!(stored()[0].ended_at_ms.is_none());
    }
    pane.focus.is_suppressed = false;
    pane.focus.is_stack_list_member = false;
    pane.process.is_held = true;
    service.update(&manifest(pane.clone()));
    pane.process.is_held = false;
    service.update(&manifest(pane.clone()));
    assert_eq!(stored()[0].outcome, RunOutcome::Replaced);

    service.update(&hook(
        "SessionStart",
        json!({"session_id":"conversation-2"}),
    ));
    assert_eq!(stored().len(), 2);
    // A plugin with the same numeric ID must not keep a terminal's run alive.
    pane.id = PaneId::Plugin(PluginId::new(10));
    service.update(&manifest(pane));
    let closed = stored()
        .into_iter()
        .find(|run| run.session_id == "conversation-2")
        .unwrap();
    assert!(closed.ended_at_ms.is_some());
    assert_eq!(closed.outcome, RunOutcome::Closed);
}

#[test]
fn agent_service_actual_runtimes_match_tool_capture_partial_messages_and_context_clear() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_tool_capture_partial_messages_and_context_clear",
    );
    let (mut pair, clock, wasm, sdk) = pair_with_session(session(true));
    // The first hook of the other conversation names no folder.
    pair.started = &[("claude:conversation-2", "/work/topic")];
    let mut tool:yinz_types::agent::AgentHook=serde_json::from_value(json!({"hook_event_name":"PreToolUse","session_id":"conversation-1","tool_name":"Bash","tool_use_id":"secret-call","tool_input":{"command":"echo token","password":"must-be-redacted"}})).unwrap();
    tool.tool_mut().tool_capture = (yinz_types::agent::tool_capture::prepare("claude", &tool))
        .map(Into::into)
        .into();
    pair.event(hook("PreToolUse", serde_json::to_value(&tool).unwrap()));
    for (name, extra) in [
        (
            "MessageDisplay",
            json!({"turn_id":"one","message_id":"partial","index":2,"final":true,"delta":"last"}),
        ),
        (
            "UserPromptSubmit",
            json!({"turn_id":"two","prompt":"Next question"}),
        ),
        (
            "SubagentStop",
            json!({"agent_id":"worker","agent_type":"","last_assistant_message":"Hidden helper"}),
        ),
        (
            "SubagentStop",
            json!({"agent_id":"worker","agent_type":"general-purpose","last_assistant_message":"Useful findings"}),
        ),
        (
            "Stop",
            json!({"assistant_messages":[{"source_id":"transcript","turn_id":"two","text":"Completed work","incomplete":false}],"messages_omitted":true}),
        ),
        ("SessionEnd", json!({})),
        (
            "SessionStart",
            json!({"session_id":"conversation-2","source":"clear"}),
        ),
        (
            "SessionEnd",
            json!({"session_id":"conversation-1","assistant_messages":[{"source_id":"late","turn_id":"two","text":"Late transcript","incomplete":false}]}),
        ),
    ] {
        clock.fetch_add(100, Ordering::SeqCst);
        pair.event(hook(name, extra));
        stored_equal(&wasm, &sdk, pair.started);
    }
}

fn action(pair: &mut Pair, op: &str, args: Value) {
    let commands = pipe_commands(
        pair,
        message(
            "agent_action",
            PipeSource::Cli("caller".into()),
            Some(json!({"op":op,"args":args}).to_string()),
        ),
    );
    let reply = commands
        .iter()
        .find_map(|c| c.get("CliPipeOutput"))
        .expect("operation reply");
    let value: Value = serde_json::from_str(reply[1].as_str().unwrap()).unwrap();
    assert_eq!(value["ok"], true, "{op}: {value}");
}

#[test]
fn agent_service_actual_runtimes_match_project_and_pane_operations() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_project_and_pane_operations",
    );
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let wasm = DataHost::with_clock("agent-service-parity", clock.clone());
    let sdk = DataHost::with_clock("agent-service-parity", clock.clone());
    let project: agent_proto::projects::Project =
        serde_json::from_value(json!({"name":"project","root":"/work/topic"})).unwrap();
    for data in [&wasm, &sdk] {
        seed(data);
        data.apply(
            "shared:yinz",
            &[agent_proto::projects::to_mutation(&project)],
        );
    }
    let mut session = session(true);
    let first = session
        .panes
        .panes
        .get_mut(&TabPosition::new(0))
        .unwrap()
        .first_mut()
        .unwrap();
    first.focus.is_selectable = true;
    first.geometry.outer.columns = yinz_types::position::ColumnCount::new(20);
    first.geometry.outer.rows = yinz_types::position::RowCount::new(10);
    first.process.is_held = true;
    let mut second = first.clone();
    second.id = PaneId::Terminal(TerminalId::new(11));
    second.geometry.outer.x = yinz_types::position::Column::new(20);
    let mut floating = first.clone();
    floating.id = PaneId::Terminal(TerminalId::new(12));
    floating.focus.is_floating = true;
    session
        .panes
        .panes
        .get_mut(&TabPosition::new(0))
        .unwrap()
        .extend([second, floating]);
    let mut pair = Pair::with_hosts(
        "agent-service",
        BTreeMap::new(),
        service_host(&wasm, session.clone(), false),
        service_host(&sdk, session, false),
        Some(clock),
    );
    for (op, args) in [
        ("project_assign", json!({"project":"project","tab_id":1})),
        ("context", json!({"pane_id":10})),
        ("project_config_read", json!({"project":"project"})),
        (
            "project_config_write",
            json!({"project":"project","expected":null,"source":"agent_exit { default_branch \"main\"; }"}),
        ),
        (
            "project_open",
            json!({"project":"project","tab_name":"More work"}),
        ),
        ("plugin_reload", json!({"url":"yinz:agents"})),
        ("plugin_reload", json!({"url":"file:/missing.scm"})),
        ("pane_rerun", json!({"pane_id":10})),
        (
            "pane_move_to_tab",
            json!({"pane_id":"terminal_10","tab_id":1}),
        ),
        (
            "pane_swap",
            json!({"first":"terminal_10","second":"terminal_11"}),
        ),
        ("pane_pin", json!({"pane_id":"terminal_12"})),
        ("pane_unpin", json!({"pane_id":"terminal_12"})),
    ] {
        action(&mut pair, op, args);
        stored_equal(&wasm, &sdk, pair.started);
    }
    // The SDK only prunes on a paired pane and tab report.
    pair.sdk
        .plugin
        .update(actor(), Event::PaneUpdate(PaneManifest::default()))
        .unwrap();
    pair.event(Event::TabUpdate(vec![]));
    stored_equal(&wasm, &sdk, pair.started);
}
#[test]
fn agent_service_actual_runtimes_match_remote_repository_refresh() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_remote_repository_refresh",
    );
    let mut session = session(true);
    session.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
        .process
        .host = Some("builder".into());
    let (mut pair, _, _, _) = pair_with_session(session);
    pair.pipe(message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(7)),
        None,
    ));
    pair.event(Event::Timer(FractionalSeconds::new(5.0)));
}

#[test]
fn agent_service_actual_runtimes_match_delayed_bootstrap_after_newer_pane_event() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "agent_service_actual_runtimes_match_delayed_bootstrap_after_newer_pane_event",
    );
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let make = || {
        let (data, base) = host(clock.clone(), session(true), false);
        let scans = std::sync::atomic::AtomicUsize::new(0);
        let responder: Responder = Arc::new(move |command| {
            if matches!(command, PluginCommand::GetSessionList)
                && scans.fetch_add(1, Ordering::SeqCst) == 0
            {
                return Some(Err("starting".into()));
            }
            base(command)
        });
        (data, responder)
    };
    let (wasm, wh) = make();
    let (sdk, sh) = make();
    let mut pair = Pair::with_hosts(
        "agent-service",
        BTreeMap::new(),
        wh,
        sh,
        Some(clock.clone()),
    );
    pair.started = STARTED;
    let mut fresh = session(true);
    fresh.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0].title = "Newer live title".into();
    // The SDK waits for the owner before probing. Compare the entire bootstrap batch.
    let panes = Event::PaneUpdate(fresh.panes);
    assert_eq!(pair.sdk.update(&panes), pair.wasm.update(&panes));
    let subscribe = message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(7)),
        None,
    );
    assert_eq!(pair.sdk.pipe(&subscribe), pair.wasm.pipe(&subscribe));
    clock.fetch_add(5_000, Ordering::SeqCst);
    let timer = Event::Timer(FractionalSeconds::new(5.0));
    assert_eq!(pair.sdk.update(&timer), pair.wasm.update(&timer));
    pair.commands();
    pair.event(hook(
        "UserPromptSubmit",
        json!({"prompt":"startup finished"}),
    ));
    stored_equal(&wasm, &sdk, pair.started);
}

#[test]
fn agent_service_claude_activity_uses_the_host_manifest_after_parent_and_worker_hooks() {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    let clock = Arc::new(AtomicU64::new(90_000));
    let mut session = session(true);
    session.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
        .process
        .agent = Some(AgentInfo {
        kind: "claude".into(),
        state: AgentState::Busy,
        source: AgentSource::Reported,
        session_id: Some("conversation-1".into()),
        detail: None,
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: None,
        run_id: None,
    });
    let mut panes = session.panes.clone();
    let (_, responder) = host(clock.clone(), session, false);
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        std::path::Path::new("/work"),
        responder,
        Some(clock),
    );
    let snapshot = |service: &mut Live| -> Value {
        service.pipe(&message(
            "agent_subscribe",
            PipeSource::Plugin(PluginId::new(7)),
            None,
        ));
        service
            .take_commands()
            .iter()
            .find_map(|command| {
                let send = command.get("MessageToPlugin")?;
                (send["message_name"] == "agent_snapshot").then(|| {
                    serde_json::from_str(send["message_payload"].as_str().unwrap()).unwrap()
                })
            })
            .unwrap()
    };
    service.update(&hook(
        "Stop",
        json!({"prompt_id":"parent","claude_turn_complete":true}),
    ));
    assert_eq!(snapshot(&mut service)["hooks"]["10"]["phase"], "Busy");
    panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
        .process
        .agent
        .as_mut()
        .unwrap()
        .state = AgentState::Waiting;
    service.update(&Event::PaneUpdate(panes.clone()));
    service.update(&hook(
        "PreToolUse",
        json!({"agent_id":"worker","tool_name":"AskUserQuestion"}),
    ));
    assert_eq!(snapshot(&mut service)["hooks"]["10"]["phase"], "Waiting");
    panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
        .process
        .agent
        .as_mut()
        .unwrap()
        .state = AgentState::Idle;
    service.update(&Event::PaneUpdate(panes));
    service.update(&hook("SubagentStop", json!({"agent_id":"worker"})));
    assert_eq!(snapshot(&mut service)["hooks"]["10"]["phase"], "Idle");
}

#[test]
fn agent_service_ignores_retired_arrangement_refresh_pipe() {
    let root = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let (_data, responder) = host(clock.clone(), session(true), false);
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        root.path(),
        responder,
        Some(clock),
    );
    service.pipe(&message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(7)),
        None,
    ));
    service.take_commands();
    service.pipe(&message(
        "arrange_projects_refresh",
        PipeSource::Plugin(PluginId::new(7)),
        None,
    ));
    let effects = service.take_commands();
    assert!(effects.is_empty(), "{effects:?}");

    service.update(&Event::Timer(FractionalSeconds::new(5.0)));
    let effects = service.take_commands();
    assert!(effects.iter().any(|command| command["SetTimeout"] == 5.0));
    assert!(!effects
        .iter()
        .any(|command| command["MessageToPlugin"]["message_name"] == "arrange_projects_snapshot"));
}

#[test]
fn ordinary_remote_probe_batches_retry_and_publish_locations() {
    use std::sync::Mutex;

    let root = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let (_data, host) = host(clock.clone(), session(false), false);
    let attempts = Mutex::new(BTreeMap::<u32, usize>::new());
    let pane_cwd = |id| format!("/checkout/{id}/src");
    let responder = Arc::new(move |command: &PluginCommand| match command {
        PluginCommand::GetPaneCwd {
            pane_id: PaneId::Terminal(id),
        } => Some(json_reply(pane_cwd(id.get()))),
        PluginCommand::GetPaneGitProbe {
            pane_id: PaneId::Terminal(id),
            cwd,
            refresh_token,
        } => {
            assert!(refresh_token.is_none());
            let id = id.get();
            assert_eq!(cwd, &pane_cwd(id));
            let mut attempts = attempts.lock().unwrap();
            let attempt = attempts.entry(id).or_default();
            *attempt += 1;
            Some(match (id, *attempt) {
                (10, 1) => json_reply(()),
                (11, 1) => Err("fixture remote probe failure".into()),
                _ => {
                    let repository = format!("/checkout/{id}");
                    probe_reply(
                        &format!("builder-{id}"),
                        cwd,
                        &format!("{repository}\n{repository}/.git\n{repository}/.git\nmain\n"),
                    )
                },
            })
        },
        _ => host(command),
    });
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        root.path(),
        responder,
        Some(clock.clone()),
    );
    service.take_commands();
    let tick = |service: &mut Live| {
        clock.fetch_add(5_000, Ordering::SeqCst);
        service.update(&Event::Timer(FractionalSeconds::new(5.0)));
        service.take_commands()
    };
    let empty = tick(&mut service);
    assert!(!empty
        .iter()
        .any(|command| command.get("GetPaneGitProbe").is_some()));

    let panes = (10..17)
        .map(|id| PaneInfo {
            id: PaneId::Terminal(TerminalId::new(id)),
            process: PaneInfoProcess {
                host: Some(format!("builder-{id}")),
                cwd: Some(pane_cwd(id)),
                terminal_command: Some("claude".into()),
                ..Default::default()
            },
            ..Default::default()
        })
        .collect();
    service.update(&Event::PaneUpdate(PaneManifest {
        panes: [(TabPosition::new(0), panes)].into_iter().collect(),
    }));
    service.take_commands();
    for (expected_batch, expected_locations) in [
        ([10, 11, 12, 13], &[12, 13][..]),
        ([14, 15, 16, 10], &[10, 12, 13, 14, 15, 16]),
        ([11, 12, 13, 14], &[10, 11, 12, 13, 14, 15, 16]),
        ([15, 16, 10, 11], &[]),
    ] {
        let effects = tick(&mut service);
        let probes = effects
            .iter()
            .filter_map(|effect| effect.get("GetPaneGitProbe"))
            .map(|probe| probe["pane_id"]["Terminal"].as_u64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(probes, expected_batch);
        let publications = effects
            .iter()
            .filter_map(|effect| effect.get("PublishProjectLocations"))
            .collect::<Vec<_>>();
        if expected_locations.is_empty() {
            assert!(publications.is_empty(), "{publications:?}");
            continue;
        }
        assert_eq!(publications.len(), 1, "{publications:?}");
        let locations = publications[0]["locations"].as_object().unwrap();
        assert_eq!(locations.len(), expected_locations.len(), "{locations:?}");
        for id in expected_locations {
            let host = format!("builder-{id}");
            let location = &locations[&format!("@{host}:{}", pane_cwd(*id as u32))];
            assert_eq!(location["host"], host);
            assert_eq!(location["root"], format!("/checkout/{id}"));
        }
    }
}

fn probe_reply(host: &str, cwd: &str, metadata: &str) -> super::runtime_parity::Reply {
    json_reply(json!({"host":host,"cwd":cwd,"exit_code":0,
        "metadata":yinz_types::compact_bytes::encode(metadata.as_bytes()).unwrap(),
        "config":yinz_types::compact_bytes::encode(&[]).unwrap()}))
}

use yinz_plugin_sdk::{
    testing::{parent, Harness},
    Actor,
};
struct Live {
    plugin: Harness<agent_service::AgentService>,
    cursor: usize,
}
fn actor() -> Actor {
    Actor {
        id: 1,
        generation: None,
    }
}
impl Live {
    fn with_clock(
        name: &str,
        config: BTreeMap<String, String>,
        _: &std::path::Path,
        host: Responder,
        clock: Option<Arc<AtomicU64>>,
    ) -> Self {
        assert_eq!(name, "agent-service");
        Self::load(config, host, clock, parent())
    }
    fn load(
        config: BTreeMap<String, String>,
        host: Responder,
        clock: Option<Arc<AtomicU64>>,
        init: yinz_plugin_sdk::v1::Initialize,
    ) -> Self {
        let mut live = Self::load_with_queued_events(config, host.clone(), clock, init);
        live.end_queued_events(&host);
        live
    }
    /// The host delivers events and messages that it queued during the load before the service's
    /// own hello.
    fn load_with_queued_events(
        config: BTreeMap<String, String>,
        host: Responder,
        clock: Option<Arc<AtomicU64>>,
        init: yinz_plugin_sdk::v1::Initialize,
    ) -> Self {
        let mut plugin = Harness::start(
            clock
                .map(agent_service::AgentService::with_clock)
                .unwrap_or_default(),
            init,
        )
        .unwrap();
        plugin.respond_with(move |command| {
            host(command).map_or(Ok(Value::Null), |r| r.map(|v| v.expect_json()))
        });
        plugin.load(actor(), config, false).unwrap();
        plugin.verify().unwrap();
        Self { plugin, cursor: 0 }
    }
    fn end_queued_events(&mut self, host: &Responder) {
        let ids = host(&PluginCommand::GetPluginIds)
            .unwrap()
            .unwrap()
            .expect_json();
        let id = serde_json::from_value(ids["plugin_id"].clone()).unwrap();
        self.pipe(&deliver(
            &service_api::hello(),
            PipeSource::Plugin(id),
            None,
        ));
    }
    fn take_commands(&mut self) -> Vec<Value> {
        let commands = self.plugin.commands();
        let result = commands[self.cursor..]
            .iter()
            .map(|r| serde_json::to_value(r.decoded.as_ref().unwrap()).unwrap())
            .collect();
        self.cursor = commands.len();
        result
    }
    fn update(&mut self, e: &Event) -> bool {
        let result = self.plugin.update(actor(), e.clone()).unwrap();
        if matches!(e, Event::PaneUpdate(_)) {
            self.plugin
                .update(actor(), Event::TabUpdate(session(true).tabs))
                .unwrap();
        }
        self.plugin.verify().unwrap();
        result.render_requested
    }
    fn pipe(&mut self, m: &PipeMessage) -> Option<bool> {
        let result = self.plugin.pipe(actor(), m.clone()).unwrap();
        self.plugin.verify().unwrap();
        Some(result.render_requested)
    }
}
/// The replies as the recordings have them. They predate session incarnations.
fn recorded(host: Responder) -> Responder {
    Arc::new(move |command| {
        let reply = host(command);
        if !matches!(command, PluginCommand::GetPluginIds) {
            return reply;
        }
        let mut ids = reply.unwrap().unwrap().expect_json();
        ids.as_object_mut().unwrap().remove("session_incarnation");
        Some(json_reply(ids))
    })
}
struct Pair {
    extra_revision_sent: bool,
    started: Started,
    wasm: WasmReference,
    sdk: Live,
}
impl Pair {
    fn with_hosts(
        name: &str,
        config: BTreeMap<String, String>,
        a: Responder,
        b: Responder,
        clock: Option<Arc<AtomicU64>>,
    ) -> Self {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let mut pair = Self {
            extra_revision_sent: false,
            started: &[],
            wasm: WasmReference::with_clock(name, config.clone(), root, recorded(a), clock.clone()),
            sdk: Live::with_clock(name, config, root, b, clock),
        };
        let commands = pair.commands();
        assert_eq!(
            pipe_sends(commands, wire::AGENT_HELLO),
            [service_api::hello()]
        );
        pair
    }
    fn commands(&mut self) -> Vec<Value> {
        let expected = self.wasm.take_commands();
        let actual = self.sdk.take_commands();
        let _ = super::runtime_parity::normalize_run_persistence(actual.clone(), true);
        // Bootstrap and persistence queries differ. Compare client-visible effects and stored rows.
        for name in [
            "MessageToPlugin",
            "WebRequest",
            "RunCommand",
            "CliPipeOutput",
            "UnblockCliPipeInput",
            "Notify",
            "SetTimeout",
            "SetPaneAgentActivity",
        ] {
            let select = |commands: &[Value]| {
                commands
                    .iter()
                    .filter_map(|c| c.get(name).cloned())
                    .map(|mut v| {
                        if name == "WebRequest" {
                            let bytes: Vec<u8> = serde_json::from_value(v[3].take()).unwrap();
                            v[3] = serde_json::from_slice(&bytes).unwrap();
                        }
                        if name == "MessageToPlugin" {
                            if let Some(payload) = v["message_payload"].as_str() {
                                v["message_payload"] = serde_json::from_str(payload).unwrap();
                            }
                            super::runtime_parity::legacy_provider_agents(&mut v);
                            if v["message_name"] == wire::AGENT_SNAPSHOT {
                                // SDK sends active headers only and can publish their revision earlier.
                                v["message_args"].as_object_mut().unwrap().remove("seq");
                                let view = &mut v["message_payload"];
                                view["runs"]
                                    .as_array_mut()
                                    .unwrap()
                                    .retain(|run| run["ended_at_ms"].is_null());
                                if view["panes"].is_null() {
                                    view["panes"] = json!([]);
                                    view["yinz_session_name"] = json!("work");
                                }
                                // Live::update pairs the split report with the current tab.
                                for pane in view["panes"].as_array_mut().unwrap() {
                                    if pane["title"] == "Newer live title" && pane["tab"].is_null()
                                    {
                                        pane["tab"] = json!([1, "work"]);
                                    }
                                }
                            }
                        }
                        if name == "CliPipeOutput" {
                            let text = v[1].as_str().unwrap().strip_suffix('\n').unwrap();
                            v[1] = serde_json::from_str(text).unwrap();
                            super::runtime_parity::legacy_provider_agents(&mut v);
                            if let Some(config) = v
                                .pointer_mut("/1/data/config")
                                .and_then(Value::as_object_mut)
                                && config.get("sections") == Some(&json!({}))
                            {
                                config.remove("sections");
                            }
                        }
                        v
                    })
                    .collect::<Vec<_>>()
            };
            let mut actual = select(&actual);
            for run in actual
                .iter_mut()
                .filter(|message| message["message_name"] == wire::AGENT_SNAPSHOT)
                .flat_map(|message| message["message_payload"]["runs"].as_array_mut().unwrap())
            {
                let run = run.as_object_mut().unwrap();
                let folder = run.remove("start_cwd");
                let folder = folder.as_ref().map(|folder| folder.as_str().unwrap());
                assert_start_folder(run["id"].as_str().unwrap(), folder, self.started);
            }
            let expected = select(&expected);
            if name == "MessageToPlugin"
                && expected.is_empty()
                && actual.len() == 1
                && actual[0]["message_name"] == wire::AGENT_SNAPSHOT
            {
                // The SDK immediately publishes the newly persisted assistant revision.
                assert!(!self.extra_revision_sent);
                self.extra_revision_sent = true;
                assert_eq!(actual[0]["destination_plugin_id"], 7);
                let runs = &actual[0]["message_payload"]["runs"];
                assert_eq!(runs[0]["id"], "claude:conversation-1");
                assert_eq!(runs[0]["revision"], 2);
            } else {
                assert_eq!(actual, expected, "{name}");
            }
        }
        actual
    }
    fn event(&mut self, e: Event) -> Vec<Value> {
        assert_eq!(self.sdk.update(&e), self.wasm.update(&e));
        self.commands()
    }
    fn pipe(&mut self, m: PipeMessage) {
        assert_eq!(self.sdk.pipe(&m), self.wasm.pipe(&m));
        self.commands();
    }
}

/// The host's answers show the agent, but the events that it queued during a slow load start
/// before the agent's pane was open.
#[test]
fn a_slow_load_never_publishes_an_older_state_than_its_subscribers_have() {
    for hello_is_lost in [false, true] {
        let (data, responder) = host(Arc::new(AtomicU64::new(90_000)), session(true), false);
        let mut service =
            Live::load_with_queued_events(BTreeMap::new(), responder.clone(), None, parent());
        service.take_commands();
        let rows = session_rows("work");
        data.apply("shared:yinz", &[rows.kind_mutation(10, "custom")]);

        let open = session(true);
        let pane = |command: &str, cwd: Option<&str>| {
            let mut report = open.clone();
            let pane = &mut report.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0];
            pane.process.terminal_command = Some(command.into());
            pane.process.cwd = cwd.map(Into::into);
            report
        };
        let mut before = open.clone();
        before.panes = PaneManifest::default();
        let report = |service: &mut Live, session: SessionInfo| {
            service.update(&Event::PaneUpdate(session.panes.clone()));
            service.update(&Event::SessionUpdate(vec![session], vec![]));
        };
        let from_observer = |name: &str| message(name, PipeSource::Plugin(PluginId::new(9)), None);

        service.pipe(&from_observer(wire::AGENT_COUNTS_SUBSCRIBE));
        service.pipe(&from_observer(wire::AGENT_SUBSCRIBE));
        report(&mut service, before);
        report(&mut service, pane("sh", None));
        report(&mut service, pane("sh", Some("/work/topic")));
        service.update(&Event::CommandChanged(
            PaneId::Terminal(TerminalId::new(10)),
            vec!["claude".into()],
            true,
            vec![],
        ));
        let queued = service.take_commands();
        for name in [wire::AGENT_COUNTS, wire::AGENT_SNAPSHOT] {
            assert!(pipe_sends(queued.clone(), name).is_empty(), "{queued:?}");
        }
        assert_eq!(
            rows.read_kinds(|request| Ok::<_, String>(
                data.fetch(&request.in_namespace("shared:yinz"))
            ))
            .unwrap()
            .current
            .get(&10)
            .map(String::as_str),
            Some("custom"),
            "an older report without the pane is not evidence that it closed"
        );

        if hello_is_lost {
            service.update(&Event::Timer(FractionalSeconds::new(5.)));
        } else {
            service.end_queued_events(&responder);
        }
        report(&mut service, pane("sh", Some("/work/topic")));
        let published = service.take_commands();
        let counts = pipe_sends(published.clone(), wire::AGENT_COUNTS);
        assert!(!counts.is_empty());
        for reply in counts {
            let reply: Value = serde_json::from_str(&reply.message_payload.unwrap()).unwrap();
            assert_eq!(reply["total"], 1, "{reply}");
        }
        let snapshots = pipe_sends(published, wire::AGENT_SNAPSHOT);
        assert!(!snapshots.is_empty());
        for reply in snapshots {
            let reply: Value = serde_json::from_str(&reply.message_payload.unwrap()).unwrap();
            let pane = &reply["panes"][0];
            assert_eq!(pane["pane_id"], 10, "{reply}");
            assert_eq!(pane["command"], "claude", "{reply}");
            assert_eq!(pane["detected"], "claude", "{reply}");
            assert_eq!(pane["cwd"], "/work/topic", "{reply}");
        }
    }
}

/// A report has only the launch command of a pane. The agent started in it before the service.
#[test]
fn a_report_queued_during_a_load_does_not_hide_a_running_agent() {
    let mut session = session(true);
    session.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
        .process
        .terminal_command = Some("sh".into());
    let (_, responder) = host(Arc::new(AtomicU64::new(90_000)), session.clone(), false);
    let mut service =
        Live::load_with_queued_events(BTreeMap::new(), responder.clone(), None, parent());
    service.update(&Event::PaneUpdate(session.panes));
    service.end_queued_events(&responder);
    service.pipe(&message(
        wire::AGENT_COUNTS_SUBSCRIBE,
        PipeSource::Plugin(PluginId::new(9)),
        None,
    ));
    let counts = pipe_sends(service.take_commands(), wire::AGENT_COUNTS);
    let reply: Value = serde_json::from_str(counts[0].message_payload.as_deref().unwrap()).unwrap();
    assert_eq!(reply["total"], 1, "{reply}");
}

#[test]
fn a_hook_queued_during_a_load_reaches_only_the_process_that_sent_it() {
    for is_replaced in [false, true] {
        let mut current = session(true);
        let process = |session: &mut SessionInfo, serial, command: &str| {
            let pane = &mut session.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0];
            pane.process.process_serial = Some(serial);
            pane.process.terminal_command = Some(command.into());
        };
        process(&mut current, 1, "claude");
        let (_, base) = host(Arc::new(AtomicU64::new(90_000)), current.clone(), false);
        let responder: Responder = Arc::new(move |command| {
            if matches!(command, PluginCommand::GetPaneRunningCommand { .. }) && is_replaced {
                return Some(json_reply(["sh"]));
            }
            base(command)
        });
        let mut service =
            Live::load_with_queued_events(BTreeMap::new(), responder.clone(), None, parent());
        if is_replaced {
            service.update(&Event::PaneUpdate(current.panes.clone()));
        }
        service.update(&hook("UserPromptSubmit", json!({"prompt":"queued"})));
        if is_replaced {
            process(&mut current, 2, "sh");
            service.update(&Event::PaneUpdate(current.panes));
        }
        service.end_queued_events(&responder);
        service.pipe(&message(
            wire::AGENT_SUBSCRIBE,
            PipeSource::Plugin(PluginId::new(9)),
            None,
        ));
        let snapshots = pipe_sends(service.take_commands(), wire::AGENT_SNAPSHOT);
        let reply: Value =
            serde_json::from_str(snapshots[0].message_payload.as_deref().unwrap()).unwrap();
        assert_eq!(reply["hooks"].get("10").is_none(), is_replaced, "{reply}");
        assert_eq!(
            reply["panes"][0]["detected"].is_null(),
            is_replaced,
            "{reply}"
        );
        assert_eq!(
            reply["runs"].as_array().unwrap().is_empty(),
            is_replaced,
            "{reply}"
        );
    }
}

#[test]
fn startup_replay_keeps_the_ended_runs_last_settings() {
    use yinz_types::agent::AgentSettings;

    for switched in [true, false] {
        let mut current = session(true);
        let pane = &mut current.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0];
        if switched {
            let mut agent = agents::registered_agent("claude", pane.process.cwd.clone());
            agent.session_id = Some("next".into());
            pane.process.agent = Some(agent);
            pane.process.agent_settings = AgentSettings::new(Some("other"), None);
        }
        let (data, responder) = host(Arc::new(AtomicU64::new(90_000)), current, false);
        let mut service =
            Live::load_with_queued_events(BTreeMap::new(), responder.clone(), None, parent());
        service.update(&hook(
            "UserPromptSubmit",
            json!({"prompt":"queued","model":"opus","effort":"high"}),
        ));
        service.update(&hook("Stop", json!({"agent_id":"worker","model":"worker"})));
        service.update(&hook(
            "Stop",
            json!({"archive_only":true,"model":"archive"}),
        ));
        service.update(&hook("SessionEnd", json!({"effort":"low"})));
        if switched {
            let Event::AgentEvent(mut next) = hook(
                "SessionStart",
                json!({"session_id":"next","source":"clear"}),
            ) else {
                unreachable!()
            };
            next.session_id = Some("next".into());
            service.update(&Event::AgentEvent(next));
        }
        service.end_queued_events(&responder);
        let rows =
            data.fetch(&FetchRequest::entity(agents::rows::RUN_ENTITY).in_namespace("shared:yinz"));
        let runs = agents::rows::runs_from_rows(&rows);
        let run = |session: &str| runs.iter().find(|run| run.session_id == session).unwrap();
        assert_eq!(
            run("conversation-1").settings.summary(),
            "opus · low",
            "switched={switched}"
        );
        if switched {
            assert_eq!(run("next").settings.summary(), "other");
        }
    }
}

/// What happens to the pane of an agent, in the order in which the host reports it.
enum Step {
    /// A whole report. The pane's process has this serial and this launch command.
    Report(Option<u64>, &'static str),
    /// The first half of such a report.
    Panes(Option<u64>, &'static str),
    /// The second half.
    Tabs,
    Hook(&'static str, &'static str, Value),
    Command(&'static str),
}

/// The conversation, outcome and texts of each stored run.
type History = Vec<(String, agents::RunOutcome, Vec<String>)>;

/// Take a new service through the steps, which the host queues if the service `is_loading`. Returns
/// its view and the stored history. `running` is what runs in the pane after the steps.
fn replay(
    data: &Arc<DataHost>,
    steps: &[Step],
    running: &'static str,
    is_loading: bool,
) -> (Value, History) {
    let report = |serial: Option<u64>, launch: &str| {
        let mut report = session(true);
        let pane = &mut report.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0];
        pane.process.process_serial = serial;
        pane.process.terminal_command = Some(launch.into());
        report
    };
    let mut reports = steps.iter().filter_map(|step| match step {
        Step::Report(serial, launch) | Step::Panes(serial, launch) => Some(report(*serial, launch)),
        _ => None,
    });
    // The answers to a service that is loading are newer than the queued events.
    let (current, running) = if is_loading {
        (reports.next_back(), running)
    } else {
        (reports.next(), "claude")
    };
    let base = service_host(data, current.unwrap(), false);
    let responder: Responder = Arc::new(move |command| {
        if matches!(command, PluginCommand::GetPaneRunningCommand { .. }) {
            return Some(json_reply([running]));
        }
        base(command)
    });
    let mut service =
        Live::load_with_queued_events(BTreeMap::new(), responder.clone(), None, parent());
    if !is_loading {
        service.end_queued_events(&responder);
    }
    for step in steps {
        let event = match step {
            Step::Report(serial, launch) => {
                service.update(&Event::PaneUpdate(report(*serial, launch).panes));
                continue;
            },
            // Unlike `Live::update`, send no tabs after the panes.
            Step::Panes(serial, launch) => Event::PaneUpdate(report(*serial, launch).panes),
            Step::Tabs => Event::TabUpdate(session(true).tabs),
            Step::Hook(name, conversation, extra) => {
                let mut extra = extra.clone();
                extra["session_id"] = json!(conversation);
                let Event::AgentEvent(mut event) = hook(name, extra) else {
                    unreachable!()
                };
                event.session_id = Some((*conversation).into());
                Event::AgentEvent(event)
            },
            Step::Command(argv) => Event::CommandChanged(
                PaneId::Terminal(TerminalId::new(10)),
                vec![(*argv).into()],
                true,
                vec![],
            ),
        };
        service.plugin.update(actor(), event).unwrap();
    }
    if is_loading {
        service.end_queued_events(&responder);
    }
    service.take_commands();
    service.pipe(&message(
        wire::AGENT_SUBSCRIBE,
        PipeSource::Plugin(PluginId::new(9)),
        None,
    ));
    let snapshots = pipe_sends(service.take_commands(), wire::AGENT_SNAPSHOT);
    let view = serde_json::from_str(snapshots[0].message_payload.as_deref().unwrap()).unwrap();

    let stored = |entity| data.fetch(&FetchRequest::entity(entity).in_namespace("shared:yinz"));
    let entries = agents::rows::entries_from_rows(&stored(agents::rows::ENTRY_ENTITY));
    let mut history: History = agents::rows::runs_from_rows(&stored(agents::rows::RUN_ENTITY))
        .into_iter()
        .map(|run| {
            assert_eq!(
                run.ended_at_ms.is_none(),
                run.outcome == agents::RunOutcome::Active
            );
            let entries = entries.get(&run.id).into_iter().flatten();
            let texts = entries.map(|entry| entry.text.clone()).collect();
            (run.session_id, run.outcome, texts)
        })
        .collect();
    history.sort_by(|a, b| a.0.cmp(&b.0));
    (view, history)
}

/// The history and the view after a rerun must not depend on whether the service was loading.
#[test]
fn a_rerun_during_a_load_ends_like_one_after_it() {
    use agents::RunOutcome::{Active, Completed, Replaced};
    use Step::*;
    const OLD: &str = "conversation-1";
    const NEW: &str = "conversation-2";
    let prompt = |session, text: &str| Hook("UserPromptSubmit", session, json!({"prompt":text}));
    let stop = |session, text: &str| Hook("Stop", session, json!({"last_assistant_message":text}));
    let end = |session| Hook("SessionEnd", session, json!({}));
    let old_run = |outcome| (OLD, outcome, vec!["question", "answer"]);

    // The steps, the command that runs at the end, the detected agent and the stored runs.
    let cases = [
        (
            "rerun as a shell",
            vec![
                Report(None, "claude"),
                prompt(OLD, "question"),
                stop(OLD, "answer"),
                Report(Some(1), "sh"),
            ],
            ("sh", None),
            vec![old_run(Replaced)],
        ),
        (
            "second rerun as the same agent",
            vec![
                Report(Some(1), "claude"),
                prompt(OLD, "question"),
                stop(OLD, "answer"),
                Report(Some(2), "claude"),
            ],
            ("claude", Some("claude")),
            vec![old_run(Replaced)],
        ),
        (
            "the conversation ended before the rerun",
            vec![
                Report(None, "claude"),
                prompt(OLD, "question"),
                stop(OLD, "answer"),
                end(OLD),
                Report(Some(1), "sh"),
            ],
            ("sh", None),
            vec![old_run(Completed)],
        ),
        (
            "a new conversation after the rerun",
            vec![
                Report(None, "claude"),
                prompt(OLD, "question"),
                stop(OLD, "answer"),
                Report(Some(1), "claude"),
                prompt(NEW, "next"),
            ],
            ("claude", Some("claude")),
            vec![old_run(Replaced), (NEW, Active, vec!["next"])],
        ),
        (
            "the same conversation after the rerun",
            vec![
                Report(None, "claude"),
                prompt(OLD, "question"),
                stop(OLD, "answer"),
                Report(Some(1), "claude"),
                prompt(OLD, "next"),
            ],
            ("claude", Some("claude")),
            vec![(OLD, Active, vec!["question", "answer", "next"])],
        ),
        (
            "two reruns",
            vec![
                Report(None, "claude"),
                prompt(OLD, "question"),
                stop(OLD, "answer"),
                Report(Some(1), "claude"),
                prompt(NEW, "next"),
                Report(Some(2), "sh"),
            ],
            ("sh", None),
            vec![old_run(Replaced), (NEW, Replaced, vec!["next"])],
        ),
        (
            "a command between the two reports of the rerun",
            vec![
                Report(None, "claude"),
                prompt(OLD, "question"),
                stop(OLD, "answer"),
                Panes(Some(1), "sh"),
                Command("claude"),
                Tabs,
            ],
            ("claude", Some("claude")),
            vec![old_run(Replaced)],
        ),
        (
            "a command and a prompt between the two reports of the rerun",
            vec![
                Report(None, "claude"),
                prompt(OLD, "question"),
                stop(OLD, "answer"),
                Panes(Some(1), "sh"),
                Command("claude"),
                prompt(NEW, "next"),
                Tabs,
            ],
            ("claude", Some("claude")),
            vec![old_run(Replaced), (NEW, Active, vec!["next"])],
        ),
    ];
    for (case, steps, (command, detected), expected) in &cases {
        for is_loading in [false, true] {
            let case = format!("{case}, loading: {is_loading}");
            let data = DataHost::new("agent-service-parity");
            let (view, history) = replay(&data, steps, command, is_loading);
            let pane = &view["panes"][0];
            assert_eq!(pane["command"], *command, "{case} {view}");
            assert_eq!(pane["detected"], json!(detected), "{case} {view}");
            let active = expected.iter().find(|(_, outcome, _)| *outcome == Active);
            assert_eq!(
                view["hooks"]["10"]["session_id"].as_str(),
                active.map(|(conversation, ..)| *conversation),
                "{case} {view}"
            );
            let expected: History = expected
                .iter()
                .map(|(conversation, outcome, texts)| {
                    let texts = texts.iter().map(|text| (*text).to_owned()).collect();
                    ((*conversation).to_owned(), *outcome, texts)
                })
                .collect();
            assert_eq!(history, expected, "{case}");
        }
    }
}

#[test]
fn a_rerun_during_a_load_keeps_the_hooks_of_a_stored_run() {
    let prompt = |text| Step::Hook("UserPromptSubmit", "conversation-1", json!({"prompt":text}));
    let data = DataHost::new("agent-service-parity");
    let earlier = [Step::Report(None, "claude"), prompt("earlier")];
    let (_, history) = replay(&data, &earlier, "claude", false);
    assert_eq!(history[0].1, agents::RunOutcome::Active);
    let rerun = [
        Step::Report(None, "claude"),
        prompt("queued"),
        Step::Report(Some(1), "sh"),
    ];
    let (_, history) = replay(&data, &rerun, "sh", true);
    let expected = (
        "conversation-1".to_owned(),
        agents::RunOutcome::Replaced,
        vec!["earlier".to_owned(), "queued".to_owned()],
    );
    assert_eq!(history, [expected]);
}

/// The host sent the panes of the old process, but no tabs with them.
#[test]
fn a_rerun_before_the_first_view_does_not_give_the_new_process_the_old_hooks() {
    let steps = [
        Step::Panes(None, "claude"),
        Step::Hook(
            "UserPromptSubmit",
            "conversation-1",
            json!({"prompt":"queued"}),
        ),
        Step::Report(Some(1), "sh"),
    ];
    let data = DataHost::new("agent-service-parity");
    let (view, history) = replay(&data, &steps, "sh", true);
    assert!(view["panes"][0]["detected"].is_null(), "{view}");
    assert!(view["hooks"].get("10").is_none(), "{view}");
    let expected = (
        "conversation-1".to_owned(),
        agents::RunOutcome::Replaced,
        vec!["queued".to_owned()],
    );
    assert_eq!(history, [expected]);
}

/// The agent started and left its shell while the service loaded.
#[test]
fn an_agent_that_left_during_a_load_is_never_shown() {
    for (reported, session_ends, hello_is_lost) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let mut current = session(true);
        current.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
            .process
            .terminal_command = Some("zsh".into());
        let (data, base) = host(Arc::new(AtomicU64::new(90_000)), current.clone(), false);
        let responder: Responder = Arc::new(move |command| {
            if matches!(command, PluginCommand::GetPaneRunningCommand { .. }) {
                return Some(json_reply(["zsh"]));
            }
            base(command)
        });
        let mut service =
            Live::load_with_queued_events(BTreeMap::new(), responder.clone(), None, parent());
        let from_observer = |name: &str| message(name, PipeSource::Plugin(PluginId::new(9)), None);
        service.pipe(&from_observer(wire::AGENT_COUNTS_SUBSCRIBE));
        service.pipe(&from_observer(wire::AGENT_SUBSCRIBE));

        let command = |argv: &str, is_foreground| {
            Event::CommandChanged(
                PaneId::Terminal(TerminalId::new(10)),
                vec![argv.into()],
                is_foreground,
                vec![],
            )
        };
        if reported {
            service.update(&Event::PaneUpdate(current.panes));
        }
        service.update(&command("claude", true));
        service.update(&hook("UserPromptSubmit", json!({"prompt":"queued"})));
        if session_ends {
            service.update(&hook("SessionEnd", json!({})));
        }
        service.update(&command("zsh", false));
        if hello_is_lost {
            service.update(&Event::Timer(FractionalSeconds::new(5.)));
        } else {
            service.end_queued_events(&responder);
        }

        let case = (reported, session_ends, hello_is_lost);
        let published = service.take_commands();
        let counts = pipe_sends(published.clone(), wire::AGENT_COUNTS);
        assert!(!counts.is_empty(), "{case:?}");
        for reply in counts {
            let reply: Value = serde_json::from_str(&reply.message_payload.unwrap()).unwrap();
            assert_eq!(reply["total"], 0, "{case:?} {reply}");
        }
        let snapshots = pipe_sends(published, wire::AGENT_SNAPSHOT);
        assert!(!snapshots.is_empty(), "{case:?}");
        for reply in snapshots {
            let reply: Value = serde_json::from_str(&reply.message_payload.unwrap()).unwrap();
            let pane = &reply["panes"][0];
            assert_eq!(pane["command"], "zsh", "{case:?} {reply}");
            assert!(pane["detected"].is_null(), "{case:?} {reply}");
            assert!(reply["hooks"].get("10").is_none(), "{case:?} {reply}");
            assert!(
                reply["runs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|run| !run["ended_at_ms"].is_null()),
                "{case:?} {reply}"
            );
        }
        let runs =
            data.fetch(&FetchRequest::entity(agents::rows::RUN_ENTITY).in_namespace("shared:yinz"));
        assert_eq!(runs.rows.len(), 1, "{case:?} the history keeps the run");
    }
}

/// The host ends a CLI pipe whose callback returns without blocking it.
#[test]
fn a_cli_request_during_a_load_keeps_its_pipe_until_the_answer() {
    let sent = |commands: &[Value], name: &str| {
        commands
            .iter()
            .filter(|command| command.get(name).is_some())
            .count()
    };
    let (_, responder) = host(Arc::new(AtomicU64::new(90_000)), session(true), true);
    let mut service =
        Live::load_with_queued_events(BTreeMap::new(), responder.clone(), None, parent());
    service.take_commands();
    let completion =
        json!({"request_id":"queued","messages":[{"role":"user","content":"hello"}]}).to_string();
    for (name, payload, is_answered) in [
        ("llm_complete", Some(completion.as_str()), true),
        ("llm_complete", Some("{"), true),
        ("agent_action", Some("{"), true),
        ("agent_action", None, true),
        ("llm_complete", None, false),
        ("agent_refresh", None, false),
        ("of_another_plugin", Some("{}"), false),
    ] {
        service.pipe(&message(
            name,
            PipeSource::Cli(format!("{name} {payload:?}")),
            payload.map(Into::into),
        ));
        let commands = service.take_commands();
        assert_eq!(
            sent(&commands, "BlockCliPipeInput"),
            usize::from(is_answered),
            "{name} {payload:?} {commands:?}"
        );
        assert_eq!(sent(&commands, "UnblockCliPipeInput"), 0, "{commands:?}");
    }

    service.end_queued_events(&responder);
    let commands = service.take_commands();
    let context = web_context(&commands);
    assert_eq!(sent(&commands, "CliPipeOutput"), 3, "{commands:?}");
    assert_eq!(sent(&commands, "UnblockCliPipeInput"), 3, "{commands:?}");
    let pending = format!("llm_complete {:?}", Some(completion.as_str()));
    assert!(
        !commands
            .iter()
            .any(|command| command["UnblockCliPipeInput"] == pending.as_str()),
        "{commands:?}"
    );

    service.update(&Event::WebRequestResult(
        500,
        BTreeMap::new(),
        b"unavailable".to_vec(),
        context,
    ));
    let commands = service.take_commands();
    assert_eq!(sent(&commands, "CliPipeOutput"), 1, "{commands:?}");
    assert!(
        commands
            .iter()
            .any(|command| command["UnblockCliPipeInput"] == pending.as_str()),
        "{commands:?}"
    );
}

#[test]
fn a_shared_store_refreshes_only_the_owning_session_and_reload_restores_its_kind() {
    let data = DataHost::new("service-watch");
    let start = |name: &str| {
        let mut current = session(true);
        current.name = name.into();
        let mut live = Live::with_clock(
            "agent-service",
            BTreeMap::new(),
            std::path::Path::new("/work"),
            service_host(&data, current, false),
            None,
        );
        let startup = live.take_commands();
        assert_eq!(
            startup
                .iter()
                .filter(|c| c.get("DataWatch").is_some())
                .count(),
            3
        );
        assert_eq!(
            startup
                .iter()
                .filter(|c| c.get("SetTimeout").is_some())
                .count(),
            1
        );
        assert_eq!(
            pipe_sends(startup, wire::AGENT_HELLO),
            [service_api::hello()]
        );
        live
    };
    let mut a = start("first");
    let mut b = start("second");
    let request = message(
        "agent_subscribe",
        PipeSource::Plugin(PluginId::new(9)),
        None,
    );
    for service in [&mut a, &mut b] {
        service.pipe(&request);
        service.take_commands();
    }
    data.apply(
        "shared:yinz",
        &[session_rows("first").kind_mutation(10, "custom")],
    );
    // Only the owning session has a watch whose result this changes.
    let events = data.changed();
    assert_eq!(events.len(), 1);
    for event in events {
        a.update(&event);
        b.update(&event);
    }
    assert!(b.take_commands().is_empty());
    b.pipe(&request);
    let kind = |service: &mut Live| {
        let snapshots = pipe_sends(service.take_commands(), wire::AGENT_SNAPSHOT);
        assert_eq!(snapshots.len(), 1);
        let view: wire::PollReply =
            serde_json::from_str(snapshots[0].message_payload.as_ref().unwrap()).unwrap();
        view.manual_kinds.get(&10).cloned()
    };
    assert_eq!(kind(&mut a).as_deref(), Some("custom"));
    assert_eq!(kind(&mut b), None);
    drop(a);
    let mut restarted = start("first");
    restarted.pipe(&request);
    assert_eq!(kind(&mut restarted).as_deref(), Some("custom"));
}

#[test]
fn failed_startup_reads_recover_without_reinstalling_watches() {
    let (_, base) = host(Arc::new(AtomicU64::new(90_000)), session(true), true);
    let reads = AtomicU64::new(0);
    let responder: Responder = Arc::new(move |command| {
        if matches!(
            command,
            PluginCommand::GetProjectProviders
                | PluginCommand::GetAgentProviders
                | PluginCommand::GetSessionEnvironmentVariables
        ) && reads.fetch_add(1, Ordering::SeqCst) < 3
        {
            return Some(Err("temporarily unavailable".into()));
        }
        if matches!(command, PluginCommand::GetProjectProviders) {
            return Some(json_reply(
                json!([{"id":"repo","priority":1,"plugin_id":42,"generation":1}]),
            ));
        }
        base(command)
    });
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        std::path::Path::new("/work"),
        responder,
        None,
    );
    service.take_commands();
    for retry in [true, false] {
        service.update(&Event::Timer(FractionalSeconds::new(5.)));
        let commands = service.take_commands();
        assert_eq!(
            commands
                .iter()
                .filter(|c| c.get("SetTimeout").is_some())
                .count(),
            1
        );
        assert!(!commands.iter().any(|c| c.get("DataWatch").is_some()));
        for read in [
            "GetAgentProviders",
            "GetProjectProviders",
            "GetSessionEnvironmentVariables",
        ] {
            assert_eq!(
                commands.iter().filter(|c| **c == read).count(),
                usize::from(retry),
                "{commands:?}"
            );
        }
        if retry {
            assert!(
                commands
                    .iter()
                    .any(|c| c["PublishProjectLocations"]["providers"][0]["id"] == "repo"),
                "{commands:?}"
            );
        }
    }
    service.pipe(&message(
        "llm_complete",
        PipeSource::Cli("caller".into()),
        Some(
            json!({"request_id":"env","messages":[{"role":"user","content":"hello"}]}).to_string(),
        ),
    ));
    web_context(&service.take_commands());
}

#[test]
fn rejected_locations_still_answer_open_and_reconnected_counts() {
    let mut current = session(true);
    let mut agent = agents::registered_agent("claude", Some("/work/topic".into()));
    agent.source = yinz_types::agent::AgentSource::Reported;
    agent.state = yinz_types::agent::AgentState::Waiting;
    current.panes.panes.get_mut(&TabPosition::new(0)).unwrap()[0]
        .process
        .agent = Some(agent);
    let (_, base) = host(Arc::new(AtomicU64::new(90_000)), current, false);
    let rejected = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stale = rejected.clone();
    let responder: Responder = Arc::new(move |command| {
        if matches!(command, PluginCommand::PublishProjectLocations(_))
            && stale.load(Ordering::SeqCst)
        {
            return Some(Err("stale providers".into()));
        }
        base(command)
    });
    let mut service = Live::with_clock(
        "agent-service",
        BTreeMap::new(),
        std::path::Path::new("/work"),
        responder,
        None,
    );
    let counts = message(
        wire::AGENT_COUNTS_SUBSCRIBE,
        PipeSource::Plugin(PluginId::new(8)),
        None,
    );
    service.pipe(&counts);
    let initial = pipe_sends(service.take_commands(), wire::AGENT_COUNTS);
    assert_eq!(initial.len(), 1);
    let payload: Value =
        serde_json::from_str(initial[0].message_payload.as_deref().unwrap()).unwrap();
    assert_eq!(payload["waiting"], 1);
    rejected.store(true, Ordering::SeqCst);
    service.update(&Event::ProjectProvidersChanged(vec![]));
    service.take_commands();
    let mut open = message(
        wire::AGENT_SUBSCRIBE,
        PipeSource::Plugin(PluginId::new(7)),
        None,
    );
    open.args.insert("open_request".into(), "visit".into());
    service.pipe(&open);
    let snapshots = pipe_sends(service.take_commands(), wire::AGENT_SNAPSHOT);
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].message_args["open_request"], "visit");
    assert_eq!(snapshots[0].destination_plugin_id, Some(PluginId::new(7)));
    service.pipe(&counts);
    let commands = service.take_commands();
    assert!(commands
        .iter()
        .any(|c| c.get("PublishProjectLocations").is_some()));
    let replies = pipe_sends(commands, wire::AGENT_COUNTS);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].message_payload, initial[0].message_payload);
    assert_eq!(replies[0].destination_plugin_id, Some(PluginId::new(8)));
    rejected.store(false, Ordering::SeqCst);
    service.update(&Event::ProjectProvidersChanged(vec![]));
    assert!(pipe_sends(service.take_commands(), wire::AGENT_COUNTS).is_empty());
}

#[test]
fn identify_reply_after_reload_only_accepts_the_current_call() {
    let start = |generation| {
        let (_, base) = host(Arc::new(AtomicU64::new(90_000)), session(true), true);
        let responder: Responder = Arc::new(move |command| match command {
            PluginCommand::GetProjectProviders => Some(json_reply(
                json!([{"id":"repo","priority":1,"plugin_id":42,"generation":1}]),
            )),
            PluginCommand::ValidateProjectMatch(input) => {
                assert_eq!(input["result"]["identity"], "topic");
                Some(json_reply(
                    json!({"root":"/work/topic","provider_identity":"repo:topic",
                    "display_name":"Topic"}),
                ))
            },
            _ => base(command),
        });
        let mut init = parent();
        init.plugin.generation = generation;
        let mut service = Live::load(BTreeMap::new(), responder, None, init);
        let calls = pipe_sends(service.take_commands(), "yinz_rpc_call");
        assert_eq!(calls.len(), 1);
        let call: Value = serde_json::from_str(calls[0].message_payload.as_ref().unwrap()).unwrap();
        (service, call["call_id"].clone())
    };
    let (_, retired) = start(1);
    let (mut service, current) = start(2);
    let reply = |id: Value, result: Value| {
        message(
            "yinz_rpc_reply",
            PipeSource::Plugin(PluginId::new(42)),
            Some(json!({"version":1,"call_id":id,"result":result}).to_string()),
        )
    };
    service.pipe(&reply(retired, Value::Null));
    assert!(!service
        .take_commands()
        .iter()
        .any(|c| c.get("RunCommand").is_some()));
    service.pipe(&reply(current, json!({"identity":"topic"})));
    let commands = service.take_commands();
    assert!(
        commands
            .iter()
            .any(
                |c| c["PublishProjectLocations"]["locations"]["/work/topic"]["display_name"]
                    == "Topic"
            ),
        "{commands:?}"
    );
}
