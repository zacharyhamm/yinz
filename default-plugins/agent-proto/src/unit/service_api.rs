use crate::{agents::StripRow, service_api::*, wire::*};
use serde_json::{json, Value};
use yinz_types::{
    data::{MessageToPlugin, PipeMessage, PipeSource, PluginInfo, SessionInfo},
    internal_ids::PluginId,
};

const SERVICE: PluginId = PluginId::new(0);
const PEER: PluginId = PluginId::new(7);
const REPLACEMENT: PluginId = PluginId::new(9);

fn deliver(message: MessageToPlugin, source: PipeSource) -> PipeMessage {
    PipeMessage::new(
        source,
        message.message_name,
        &message.message_payload,
        &Some(message.message_args),
        message.destination_plugin_id.is_some(),
    )
}

fn sent_by(id: PluginId) -> PipeSource {
    PipeSource::Plugin(id)
}

#[test]
fn v1_wire_shapes_and_snapshot_absence() {
    let quiet: PollReply = serde_json::from_value(json!({"panes":null,"activity":{}})).unwrap();
    let live: PollReply = serde_json::from_value(json!({
        "panes":[],"activity":{},"last_focused_agent":0
    }))
    .unwrap();
    let quiet_send = snapshot(PEER, u64::MAX, &quiet, Some("")).unwrap();
    let quiet_body: Value =
        serde_json::from_str(quiet_send.message_payload.as_deref().unwrap()).unwrap();
    assert!(quiet_body["panes"].is_null());
    assert_eq!(quiet_body["suppressed_panes"], json!([]));
    assert!(quiet_body.get("last_focused_agent").is_none());
    let live_send = snapshot(PEER, 0, &live, None).unwrap();
    let live_body: Value =
        serde_json::from_str(live_send.message_payload.as_deref().unwrap()).unwrap();
    assert_eq!(live_body["panes"], json!([]));
    assert_eq!(live_body["last_focused_agent"], 0);
    assert_eq!(live_send.message_args, [("seq".into(), "0".into())].into());

    let body = CountsReply {
        weekly_remaining_by_pane: [(1, Some(72)), (2, None)].into(),
        weekly_stale_by_pane: [(1, false), (2, true)].into(),
        ..Default::default()
    };
    let count_send = counts(PEER, 1, &body).unwrap();
    let count_body: Value =
        serde_json::from_str(count_send.message_payload.as_deref().unwrap()).unwrap();
    assert_eq!(
        count_body,
        json!({"total":0,"busy":0,"waiting":0,"idle":0,"held":0,
        "exited":0,"unknown":0,"weekly_remaining_by_pane":{"1":72,"2":null},
        "weekly_stale_by_pane":{"1":false,"2":true}})
    );

    for (command, name, target, args, payload) in [
        (hello(), AGENT_HELLO, None, json!({}), None),
        (subscribe(None), AGENT_SUBSCRIBE, None, json!({}), None),
        (
            subscribe(Some("")),
            AGENT_SUBSCRIBE,
            None,
            json!({"open_request":""}),
            None,
        ),
        (
            subscribe_counts(Some(SERVICE)).unwrap(),
            AGENT_COUNTS_SUBSCRIBE,
            Some(SERVICE),
            json!({}),
            None,
        ),
        (
            quiet_send,
            AGENT_SNAPSHOT,
            Some(PEER),
            json!({"seq":u64::MAX.to_string(),"open_request":""}),
            Some(quiet_body),
        ),
        (
            count_send,
            AGENT_COUNTS,
            Some(PEER),
            json!({"seq":"1"}),
            Some(count_body),
        ),
    ] {
        let encoded = serde_json::to_value(command).unwrap();
        let raw = encoded["message_payload"].as_str();
        assert_eq!(
            raw.map(|raw| serde_json::from_str::<Value>(raw).unwrap()),
            payload
        );
        assert_eq!(
            encoded,
            json!({
                "message_name":name,"message_payload":raw,"message_args":args,
                "destination_plugin_id":target,"plugin_url":null,"plugin_config":{},
                "new_plugin_args":null,"floating_pane_coordinates":null
            })
        );
    }
}

#[test]
fn discovery_and_sequence_boundaries() {
    let service = PluginInfo {
        location: SERVICE_LOCATION.into(),
        ..Default::default()
    };
    let mut session = SessionInfo {
        plugins: [(SERVICE, service.clone())].into(),
        ..Default::default()
    };
    assert!(subscribe_counts(service_from_sessions(&[])).is_none());
    assert!(subscribe_counts(service_from_sessions(&[session.clone()])).is_none());
    session.is_current_session = true;
    session.plugins.insert(PEER, PluginInfo::default());
    assert_eq!(service_from_sessions(&[session.clone()]), Some(SERVICE));
    assert!(subscribe_counts(service_from_sessions(&[session.clone(), session.clone()])).is_none());
    session.plugins.insert(REPLACEMENT, service);
    assert!(subscribe_counts(service_from_sessions(&[session])).is_none());
    assert_eq!(service_from_ids(&[]), None);
    assert_eq!(service_from_ids(&[SERVICE]), Some(SERVICE));
    assert_eq!(service_from_ids(&[SERVICE, SERVICE]), None);

    let mut reply = deliver(hello(), sent_by(SERVICE));
    assert_eq!(sequence(&reply), None);
    for (raw, expected) in [
        ("", None),
        ("+", None),
        ("++1", None),
        ("-1", None),
        ("-0", None),
        ("1.0", None),
        ("1e2", None),
        (" 1", None),
        ("１", None),
        ("18446744073709551616", None),
        ("0", Some(0)),
        ("+000", Some(0)),
        ("0001", Some(1)),
        ("+02", Some(2)),
        ("18446744073709551615", Some(u64::MAX)),
    ] {
        reply.args.insert("seq".into(), raw.into());
        assert_eq!(sequence(&reply), expected, "{raw:?}");
    }
}

#[test]
fn ordered_subscriptions_keep_request_tokens_private() {
    let mut subscribers = Subscribers::default();
    for (requester, recipients) in [
        (SERVICE, vec![(SERVICE, Some(""))]),
        (PEER, vec![(SERVICE, None), (PEER, Some(""))]),
        (SERVICE, vec![(SERVICE, Some("")), (PEER, None)]),
    ] {
        let request = subscribe(Some("")).with_payload("ignored").with_args(
            [
                ("open_request".into(), "".into()),
                ("extra".into(), "ignored".into()),
            ]
            .into(),
        );
        let pipe = deliver(request, sent_by(requester));
        let Subscription::Snapshot(request) = decode_subscription(&pipe).unwrap() else {
            panic!("snapshot subscription expected")
        };
        assert_eq!(
            subscribers.register(Subscription::Snapshot(request)),
            Some(requester)
        );
        assert_eq!(
            subscribers
                .snapshot_recipients(Some(request))
                .collect::<Vec<_>>(),
            recipients
        );

        let pipe = deliver(
            subscribe_counts(Some(SERVICE))
                .unwrap()
                .with_payload("ignored"),
            sent_by(requester),
        );
        let request = decode_subscription(&pipe).unwrap();
        assert_eq!(request, Subscription::Counts(requester));
        assert_eq!(subscribers.register(request), Some(requester));
        assert_eq!(
            subscribers
                .count_recipients(false, Some(requester))
                .collect::<Vec<_>>(),
            [requester]
        );
    }
    assert_eq!(
        subscribers
            .count_recipients(true, Some(SERVICE))
            .collect::<Vec<_>>(),
        [PEER, SERVICE]
    );
    assert_eq!(subscribers.count_recipients(false, None).next(), None);

    for source in [PipeSource::Cli("pipe".into()), PipeSource::Keybind] {
        let pipe = deliver(subscribe(Some("ignored")), source.clone());
        let Subscription::Snapshot(request) = decode_subscription(&pipe).unwrap() else {
            panic!("non-plugin snapshot publication expected")
        };
        assert_eq!(subscribers.register(Subscription::Snapshot(request)), None);
        assert_eq!(
            subscribers
                .snapshot_recipients(Some(request))
                .collect::<Vec<_>>(),
            [(SERVICE, None), (PEER, None)]
        );
        assert_eq!(
            decode_subscription(&deliver(subscribe_counts(Some(SERVICE)).unwrap(), source)),
            None
        );
    }
}

#[test]
fn store_checks_sender_after_parsing_and_commits_only_decoded_sequences() {
    let live: PollReply = serde_json::from_value(json!({"panes":[],"activity":{}})).unwrap();
    let quiet: PollReply = serde_json::from_value(json!({"panes":null,"activity":{}})).unwrap();
    let valid = |seq, id| deliver(snapshot(PEER, seq, &live, None).unwrap(), sent_by(id));
    let mut store = ReplySequence::default();
    let cached = || panic!("cached sender must skip resolution");
    assert!(store
        .accept_snapshot(&valid(4, SERVICE), || service_from_ids(&[SERVICE]))
        .is_some());
    let malformed = deliver(
        snapshot(PEER, 99, &live, None).unwrap().with_payload("{"),
        sent_by(SERVICE),
    );
    assert!(store.accept_snapshot(&malformed, cached).is_none());
    let null = deliver(snapshot(PEER, 5, &quiet, None).unwrap(), sent_by(SERVICE));
    assert!(store
        .accept_snapshot(&null, cached)
        .unwrap()
        .panes
        .is_none());
    assert!(store.accept_snapshot(&valid(5, SERVICE), cached).is_none());

    let mut missing = valid(100, REPLACEMENT);
    missing.args.clear();
    assert!(store.accept_snapshot(&missing, cached).is_none());
    let foreign_hello = deliver(hello().with_payload("ignored"), sent_by(PEER));
    assert!(is_hello(&foreign_hello));
    assert!(!store.accept_store_hello(&foreign_hello, || Some(SERVICE)));
    assert!(store.accept_snapshot(&valid(1, SERVICE), cached).is_none());
    assert!(store.accept_store_hello(&deliver(hello(), sent_by(SERVICE)), cached));
    assert!(store.accept_snapshot(&valid(4, SERVICE), cached).is_some());

    assert!(store
        .accept_snapshot(&valid(0, REPLACEMENT), || Some(REPLACEMENT))
        .is_none());
    assert_eq!(store.service(), Some(REPLACEMENT));
    assert!(store
        .accept_snapshot(&valid(100, SERVICE), || Some(REPLACEMENT))
        .is_none());
    assert!(store
        .accept_snapshot(&valid(1, REPLACEMENT), cached)
        .is_some());
    assert!(!store.accept_store_hello(&deliver(hello(), PipeSource::Keybind), cached));
}

#[test]
fn counts_classify_the_final_scalar_and_ignore_non_agent_rows() {
    let row = |text: &str, waiting| StripRow::Agent {
        pane_id: 1,
        text: text.into(),
        kind: "codex".into(),
        waiting,
        host: None,
    };
    let rows = [
        StripRow::Project("project".into()),
        StripRow::Branch("main".into()),
        StripRow::MoreRuns,
        row("codex ●", false),
        row("codex ●", true),
        row("codex !", false),
        row("codex ○", false),
        row("codex ■", true),
        row("codex ×", true),
        row("codex ○ ", false),
        row("", false),
    ];
    assert_eq!(
        AgentCounts::from_rows(&rows),
        AgentCounts {
            total: 8,
            busy: 1,
            waiting: 2,
            idle: 1,
            held: 1,
            exited: 1,
            unknown: 2
        }
    );
}

#[test]
fn counts_validate_the_whole_payload_before_advancing() {
    let mut bar = ReplySequence::default();
    let count = |seq, id, payload: &str| {
        deliver(
            counts(PEER, seq, &CountsReply::default())
                .unwrap()
                .with_payload(payload),
            sent_by(id),
        )
    };
    let valid = r#"{"total":1,"busy":1,"waiting":0,"idle":0,"held":0,"exited":0,"unknown":0}"#;
    assert!(bar.accept_counts(&count(1, SERVICE, valid)).is_none());
    assert!(bar.select(Some(SERVICE)));
    assert!(!bar.select(Some(SERVICE)));
    assert!(bar.accept_counts(&count(0, SERVICE, valid)).is_none());
    assert!(bar.accept_counts(&count(1, PEER, valid)).is_none());
    for bad in [
        "{".into(),
        "[]".into(),
        "[1,1,0,0,0,0,0]".into(),
        "null".into(),
        valid.replace(r#""busy":1"#, r#""busy":1.0"#),
        valid.replace(r#""busy":1"#, r#""busy":-1"#),
        valid.replace(r#""busy":1"#, r#""busy":18446744073709551616"#),
        format!(
            r#"{},
            "weekly_remaining_by_pane":{{"1":{}0{}}}}}"#,
            valid.trim_end_matches('}'),
            "[".repeat(65),
            "]".repeat(65)
        ),
    ] {
        assert!(
            bar.accept_counts(&count(99, SERVICE, &bad)).is_none(),
            "{bad}"
        );
    }
    let valid = valid.replace(r#""total":1"#, &format!(r#""total":{}"#, u64::MAX));
    let good = count(1, SERVICE, &valid);
    assert_eq!(bar.accept_counts(&good).unwrap().counts.total, u64::MAX);
    assert!(bar.accept_counts(&good).is_none());
    assert!(!bar.accept_hello(&deliver(hello(), sent_by(PEER))));
    assert!(bar.accept_counts(&good).is_none());
    assert!(bar.accept_hello(&deliver(hello().with_payload("ignored"), sent_by(SERVICE))));
    assert!(bar.accept_counts(&good).is_some());
    assert!(bar.select(Some(REPLACEMENT)));
    assert!(bar.accept_counts(&count(99, SERVICE, &valid)).is_none());
    assert!(bar.accept_counts(&count(1, REPLACEMENT, &valid)).is_some());
}

#[test]
fn quota_fallback_is_pane_scoped_and_uses_exact_keys() {
    let mut bar = ReplySequence::default();
    bar.select(Some(SERVICE));
    let decode = |bar: &mut ReplySequence, seq, remaining: &str, stale: &str| {
        let payload = format!(
            r#"{{"total":1,"busy":1,"waiting":0,"idle":0,"held":0,"exited":0,
        "unknown":0,"weekly_remaining_by_pane":{remaining},"weekly_stale_by_pane":{stale}}}"#
        );
        let send = counts(PEER, seq, &CountsReply::default())
            .unwrap()
            .with_payload(payload);
        bar.accept_counts(&deliver(send, sent_by(SERVICE))).unwrap()
    };
    let reply = decode(
        &mut bar,
        1,
        r#"{"1":72.0,"2":72.5,"3":null,"4":0,"5":100,"6":101,"7":"72","08":23,"+9":44,"10":-1,"11":{},"12":72,"13":72}"#,
        r#"{"1":true,"3":true,"4":false,"05":true,"+5":true,"12":1,"13":"true"}"#,
    );
    assert_eq!(reply.counts.busy, 1);
    for (pane, expected) in [
        (
            1,
            Some(Quota::Remaining {
                percent: 72,
                stale: true,
            }),
        ),
        (2, None),
        (3, Some(Quota::Unknown)),
        (
            4,
            Some(Quota::Remaining {
                percent: 0,
                stale: false,
            }),
        ),
        (
            5,
            Some(Quota::Remaining {
                percent: 100,
                stale: false,
            }),
        ),
        (6, None),
        (7, None),
        (8, None),
        (9, None),
        (10, None),
        (11, None),
        (
            12,
            Some(Quota::Remaining {
                percent: 72,
                stale: false,
            }),
        ),
        (
            13,
            Some(Quota::Remaining {
                percent: 72,
                stale: false,
            }),
        ),
    ] {
        assert_eq!(reply.quota(pane), expected, "pane {pane}");
    }
    assert_eq!(decode(&mut bar, 2, "[]", "null").quota(1), None);
}
