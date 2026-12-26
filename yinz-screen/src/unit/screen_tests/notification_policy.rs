use super::*;
use crate::hook_fixtures::flat_hook;
use serde_json::json;
use std::time::{Duration, Instant};
use yinz_bus::plugins::PluginInstanceId;
use yinz_host_protocol::notifications::PendingNotification;
use yinz_types::input::options::HostNotificationProtocol;
use yinz_types::internal_ids::PluginId;
use yinz_types::notifications::{NotificationDecision, NotificationDelivery, NotificationSource};

const POLICY: PluginId = PluginId::new(42);
const SIZE: Size = Size {
    cols: 121,
    rows: 20,
};

fn policy_screen() -> (Screen, ServerReceiver, PluginReceiver, PluginInstanceId) {
    let (mut screen, _held, server) = create_new_screen_with_capture(
        Size {
            cols: 121,
            rows: 20,
        },
        true,
        true,
        true,
        true,
    );
    new_tab(&mut screen, 1, TabId::new(0));
    screen.set_host_notification_protocol(HostNotificationProtocol::Osc99);
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.set_notification_policy(Some(POLICY), None).unwrap();
    while server.try_recv().is_ok() {}
    (screen, server, rx, PluginInstanceId::default())
}

fn events(receiver: &PluginReceiver) -> Vec<(Option<PluginId>, Event)> {
    let mut events = vec![];
    while let Ok((instruction, _)) = receiver.try_recv() {
        if let PluginInstruction::Update(updates) = instruction {
            events.extend(
                updates
                    .into_iter()
                    .map(|(plugin, _, event)| (plugin, event)),
            );
        }
    }
    events
}

fn desktop_output(receiver: &ServerReceiver) -> String {
    let mut output = String::new();
    while let Ok((instruction, _)) = receiver.try_recv() {
        if let ServerInstruction::DesktopNotification(clients) = instruction {
            for content in clients.into_values() {
                output.push_str(&content);
            }
        }
    }
    output
}

fn decide(
    screen: &mut Screen,
    id: u64,
    instance: PluginInstanceId,
    decision: NotificationDecision,
) {
    screen
        .notices
        .bind_notification_request(NotificationId::new(id), POLICY, instance);
    screen
        .resolve_notification(NotificationId::new(id), decision, POLICY, instance)
        .unwrap();
}

fn osc(payload: &str, display: Option<(&str, &str)>) -> PendingNotification {
    osc_with_report(payload, display, true)
}

fn osc_with_report(
    payload: &str,
    display: Option<(&str, &str)>,
    wants_report: bool,
) -> PendingNotification {
    PendingNotification::Osc99 {
        payload: payload.into(),
        terminator: "\x1b\\".into(),
        wants_report,
        display: display.map(|(title, body)| (title.into(), body.into())),
    }
}

#[test]
fn pending_activation_skips_unresolved_and_suppressed_entries() {
    let (mut screen, _server, _plugins, instance) = policy_screen();
    let client_id = ClientId::new(1);
    let first = PaneId::Terminal(TerminalId::new(1));
    let second = PaneId::Terminal(TerminalId::new(2));
    new_tab(&mut screen, 2, TabId::new(1));
    screen
        .receive_toast("first".into(), Some(first), None, None, None)
        .unwrap();
    decide(&mut screen, 0, instance, NotificationDecision::Pass);
    screen
        .receive_toast("pending".into(), Some(second), None, None, None)
        .unwrap();

    screen.activate_last_notification(client_id, Instant::now());
    assert_eq!(screen.get_active_pane_id(&client_id), Some(first));
    decide(&mut screen, 1, instance, NotificationDecision::Suppress);
    assert_eq!(screen.notices.notifications.len(), 1);
    screen.activate_last_notification(client_id, Instant::now());
    assert_eq!(screen.get_active_pane_id(&client_id), Some(first));
    assert!(screen.pending_notification().is_none());
    assert_eq!(screen.notices.notification_history.len(), 2);
    assert!(!screen.notices.notification_history[1].pending);
}

#[test]
fn desktop_only_entries_require_a_live_pane_or_callback_and_suppression_never_targets_them() {
    for (pane, callback, actionable) in [
        (None, false, false),
        (Some(PaneId::Terminal(TerminalId::new(1))), false, true),
        (None, true, true),
        (Some(PaneId::Terminal(TerminalId::new(99))), false, false),
    ] {
        let (mut screen, _held1, _held2, instance) = policy_screen();
        let client = ClientId::new(1);
        screen
            .receive_toast("older".into(), None, None, None, None)
            .unwrap();
        decide(&mut screen, 0, instance, NotificationDecision::Pass);
        let click = callback.then(|| crate::screen::NotificationClick {
            plugin_id: PluginId::new(7),
            client_id: client,
            message: "clicked".into(),
            payload: "desktop".into(),
        });
        screen
            .receive_toast("desktop".into(), pane, click.clone(), None, None)
            .unwrap();
        decide(
            &mut screen,
            1,
            instance,
            NotificationDecision::Replace {
                title: None,
                body: None,
                delivery: Some(NotificationDelivery::Desktop),
            },
        );
        screen
            .receive_toast("suppressed".into(), pane, click, None, None)
            .unwrap();
        decide(&mut screen, 2, instance, NotificationDecision::Suppress);
        assert_eq!(screen.notices.notifications.len(), 1);
        assert_eq!(screen.notices.notification_history.len(), 3);
        assert_eq!(
            screen.pending_notification().unwrap().info.id,
            NotificationId::new(u64::from(actionable))
        );
        screen.activate_last_notification(client, Instant::now());
        if actionable {
            assert_eq!(
                screen.pending_notification().unwrap().info.id,
                NotificationId::new(0)
            );
            screen.activate_last_notification(client, Instant::now());
        }
        assert!(screen.pending_notification().is_none());
        assert!(!screen.notices.notification_history[2].pending);
    }
}

#[test]
fn forwarded_desktop_clicks_consume_only_the_latest_matching_pane_and_forwarded_id() {
    let (mut screen, _held1, _held2, _held3) = policy_screen();
    screen.set_notification_policy(None, None).unwrap();
    for (pane, metadata) in [
        (1, "i=build"),
        (2, "i=build"),
        (1, "i=other"),
        (1, "i=build"),
        (1, ""),
    ] {
        screen
            .receive_desktop_notifications(
                vec![osc(&format!("{metadata};done"), Some(("done", "")))],
                TerminalId::new(pane),
            )
            .unwrap();
    }
    let pane = PaneId::Terminal(TerminalId::new(1));
    let now = Instant::now();
    for _ in 0..2 {
        screen.consume_pane_desktop_notification(pane, b"i=p1r.build;", now);
    }
    screen.consume_pane_desktop_notification(pane, b"i=p1r.;", now);
    screen.consume_pane_desktop_notification(pane, b"i=p1.unknown;", now);
    assert_eq!(
        screen
            .notices
            .notification_history
            .iter()
            .map(|record| record.pending)
            .collect::<Vec<_>>(),
        [true, true, true, false, false]
    );
    assert_eq!(
        screen.pending_notification().unwrap().info.id,
        NotificationId::new(2)
    );
}

#[test]
fn forwarded_desktop_clicks_distinguish_report_flags_and_dismiss_only_the_matching_toast() {
    for (older_report, older_id, newer_id) in [
        (false, "p1.build", "p1r.build"),
        (true, "p1r.build", "p1.build"),
    ] {
        let (mut screen, server, _held, instance) = policy_screen();
        for (id, wants_report) in [(0, older_report), (1, !older_report)] {
            let action = if wants_report { "report" } else { "focus" };
            screen
                .receive_desktop_notifications(
                    vec![PendingNotification::Osc99 {
                        payload: format!("i=build:a={action};done"),
                        terminator: "\x1b\\".into(),
                        wants_report,
                        display: Some(("done".into(), String::new())),
                    }],
                    TerminalId::new(1),
                )
                .unwrap();
            decide(
                &mut screen,
                id,
                instance,
                NotificationDecision::Replace {
                    title: Some(format!("notification {id}")),
                    body: None,
                    delivery: Some(NotificationDelivery::Both),
                },
            );
        }
        let output = desktop_output(&server);
        assert!(output.contains(&format!("i={older_id}:")));
        assert!(output.contains(&format!("i={newer_id}:")));
        assert_eq!(screen.notices.notifications.len(), 2);

        let pane = PaneId::Terminal(TerminalId::new(1));
        let now = Instant::now();
        for _ in 0..2 {
            screen.consume_pane_desktop_notification(
                pane,
                format!("i={older_id};").as_bytes(),
                now,
            );
            assert!(!screen.notices.notification_history[0].pending);
            assert!(screen.notices.notification_history[1].pending);
            assert_eq!(
                screen
                    .notices
                    .notifications
                    .iter()
                    .filter(|notification| notification.is_dismissing())
                    .map(|notification| notification.id)
                    .collect::<Vec<_>>(),
                [NotificationId::new(0)]
            );
        }
        screen.consume_pane_desktop_notification(pane, format!("i={newer_id};").as_bytes(), now);
        assert!(screen.pending_notification().is_none());
        assert!(screen
            .notices
            .notifications
            .iter()
            .all(|notification| notification.is_dismissing()));
    }
}

#[test]
fn arrivals_are_observable_and_resolutions_commit_in_order_without_blocking_rendering() {
    let (mut screen, server, plugins, instance) = policy_screen();
    screen
        .receive_toast("first".into(), None, None, None, None)
        .unwrap();
    screen
        .receive_toast("second".into(), None, None, None, None)
        .unwrap();
    let arrivals = events(&plugins);
    assert!(
        matches!(&arrivals[0], (None, Event::NotificationReceived(n)) if n.id == NotificationId::new(0) && n.body == "first")
    );
    assert!(
        matches!(&arrivals[1], (Some(POLICY), Event::NotificationRequested(n)) if n.id == NotificationId::new(0))
    );
    decide(&mut screen, 1, instance, NotificationDecision::Suppress);
    assert!(screen.notices.notification_history.is_empty());
    screen
        .get_active_tab_mut(ClientId::new(1))
        .unwrap()
        .get_active_pane_mut(ClientId::new(1))
        .unwrap()
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"screen remains responsive".to_vec());
    screen.render_to_clients().unwrap();
    assert!(
        server.try_iter().any(|(instruction, _)| {
            matches!(instruction, ServerInstruction::Render(Some(clients))
                if clients.values().any(|content| content.contains("screen remains responsive")))
        }),
        "screen continues rendering while the first decision is pending"
    );
    decide(
        &mut screen,
        0,
        instance,
        NotificationDecision::Replace {
            title: Some("rewritten".into()),
            body: None,
            delivery: Some(NotificationDelivery::Both),
        },
    );
    assert_eq!(
        screen
            .notices
            .notification_history
            .iter()
            .map(|r| r.info.message.as_str())
            .collect::<Vec<_>>(),
        ["rewritten: first", "second"]
    );
    assert_eq!(screen.notices.notifications.len(), 1);
    let output = desktop_output(&server);
    assert!(
        output.contains("i=yinz-notification-0")
            && output.contains("rewritten")
            && output.contains("first")
    );
    let resolved = events(&plugins)
        .into_iter()
        .filter_map(|(_, e)| {
            if let Event::NotificationResolved(n) = e {
                Some(n)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].original.body, "first");
    assert!(!resolved[0].suppressed);
    assert!(resolved[1].suppressed);
}

#[test]
fn forged_stale_duplicate_and_expired_replies_cannot_decide_notifications() {
    let (mut screen, _held1, _held2, instance) = policy_screen();
    screen
        .receive_toast("original".into(), None, None, None, None)
        .unwrap();
    screen
        .notices
        .bind_notification_request(NotificationId::new(0), POLICY, instance);
    screen
        .resolve_notification(
            NotificationId::new(0),
            NotificationDecision::Suppress,
            PluginId::new(99),
            instance,
        )
        .unwrap();
    screen
        .resolve_notification(
            NotificationId::new(0),
            NotificationDecision::Suppress,
            POLICY,
            PluginInstanceId::default(),
        )
        .unwrap();
    assert!(screen.notices.notification_history.is_empty());
    screen
        .expire_notification_requests(Instant::now() + Duration::from_secs(2))
        .unwrap();
    decide(&mut screen, 0, instance, NotificationDecision::Suppress);
    assert_eq!(screen.notices.notification_history.len(), 1);
    let outcome = screen.notices.notification_history[0]
        .info
        .outcome
        .as_ref()
        .unwrap();
    assert_eq!(outcome.fallback_reason.as_deref(), Some("policy_timeout"));
    assert!(!outcome.suppressed);
}

fn policy_timeout_recorded(screen: &Screen) -> bool {
    screen.notices.notification_history.len() == 1
        && screen.notices.notification_history[0]
            .info
            .outcome
            .as_ref()
            .is_some_and(|outcome| outcome.fallback_reason.as_deref() == Some("policy_timeout"))
}

#[test]
fn a_policy_that_has_not_received_a_request_keeps_it_past_the_decision_budget() {
    let (mut screen, _held1, _held2, instance) = policy_screen();
    screen
        .receive_toast("while loading".into(), None, None, None, None)
        .unwrap();
    // A policy still loading has not been handed the request, so one second is not its budget.
    screen
        .expire_notification_requests(Instant::now() + Duration::from_secs(2))
        .unwrap();
    assert!(screen.notices.notification_history.is_empty());
    let bound = Instant::now();
    screen
        .notices
        .bind_notification_request(NotificationId::new(0), POLICY, instance);
    screen
        .expire_notification_requests(bound + Duration::from_millis(500))
        .unwrap();
    assert!(screen.notices.notification_history.is_empty());
    screen
        .expire_notification_requests(Instant::now() + Duration::from_secs(2))
        .unwrap();
    assert!(policy_timeout_recorded(&screen));
}

#[test]
fn a_request_the_policy_never_receives_falls_back_after_the_delivery_bound() {
    let (mut screen, _held1, _held2, _instance) = policy_screen();
    screen
        .receive_toast("never delivered".into(), None, None, None, None)
        .unwrap();
    screen
        .expire_notification_requests(Instant::now() + Duration::from_secs(14))
        .unwrap();
    assert!(screen.notices.notification_history.is_empty());
    screen
        .expire_notification_requests(Instant::now() + Duration::from_secs(16))
        .unwrap();
    assert!(policy_timeout_recorded(&screen));
}

#[test]
fn all_delivery_choices_and_policy_origin_bypass_keep_metadata() {
    for delivery in [
        NotificationDelivery::Toast,
        NotificationDelivery::Desktop,
        NotificationDelivery::Both,
    ] {
        let (mut screen, server, plugins, instance) = policy_screen();
        screen
            .receive_toast(
                "original".into(),
                Some(PaneId::Terminal(TerminalId::new(1))),
                None,
                Some(PluginId::new(7)),
                None,
            )
            .unwrap();
        decide(
            &mut screen,
            0,
            instance,
            NotificationDecision::Replace {
                title: None,
                body: Some("final".into()),
                delivery: Some(delivery),
            },
        );
        assert_eq!(
            screen.notices.notifications.len(),
            usize::from(delivery != NotificationDelivery::Desktop)
        );
        assert_eq!(
            desktop_output(&server).contains("i=yinz-notification-0"),
            delivery != NotificationDelivery::Toast
        );
        let info = &screen.notices.notification_history[0].info;
        assert_eq!(
            info.outcome.as_ref().unwrap().original.plugin_id,
            Some(PluginId::new(7))
        );
        assert_eq!(
            info.outcome.as_ref().unwrap().original.source,
            NotificationSource::Toast
        );
        events(&plugins);
        screen
            .receive_toast("policy's own toast".into(), None, None, Some(POLICY), None)
            .unwrap();
        assert_eq!(screen.notices.notification_history.len(), 2);
        assert!(!events(&plugins)
            .iter()
            .any(|(_, event)| matches!(event, Event::NotificationRequested(_))));
    }
}

#[test]
fn osc99_chunks_are_retained_until_resolution_and_passed_through_unchanged() {
    let (mut screen, server, plugins, instance) = policy_screen();
    screen
        .receive_desktop_notifications(
            vec![osc("i=a:a=report:d=0:e=1;dGl0bGU=", None)],
            TerminalId::new(1),
        )
        .unwrap();
    assert!(events(&plugins).is_empty());
    assert!(!desktop_output(&server).contains("\x1b]99;"));
    screen
        .receive_desktop_notifications(
            vec![osc("i=a:p=body:d=1;body", Some(("title", "body")))],
            TerminalId::new(1),
        )
        .unwrap();
    assert!(!desktop_output(&server).contains("\x1b]99;"));
    decide(&mut screen, 0, instance, NotificationDecision::Pass);
    let output = desktop_output(&server);
    assert!(
        output.contains("\x1b]99;i=p1r.a:a=report:d=0:e=1;dGl0bGU=\x1b\\"),
        "{output:?}"
    );
    assert!(
        output.contains("\x1b]99;i=p1r.a:p=body:d=1:a=focus,report;body\x1b\\"),
        "{output:?}"
    );
    assert_eq!(
        screen.notices.notification_history[0].info.message,
        "title: body"
    );
}

#[test]
fn suppression_and_close_prevent_every_display_chunk_from_reaching_the_host() {
    for close in [false, true] {
        let (mut screen, server, _held, instance) = policy_screen();
        screen
            .receive_desktop_notifications(
                vec![
                    osc("i=a:d=0;secret", None),
                    osc("i=a:d=1:p=body;body", Some(("secret", "body"))),
                ],
                TerminalId::new(1),
            )
            .unwrap();
        if close {
            screen
                .receive_desktop_notifications(vec![osc("i=a:p=close;", None)], TerminalId::new(1))
                .unwrap();
        }
        decide(
            &mut screen,
            0,
            instance,
            if close {
                NotificationDecision::Pass
            } else {
                NotificationDecision::Suppress
            },
        );
        let output = desktop_output(&server);
        assert!(
            !output.contains("secret") && !output.contains(";body"),
            "{output:?}"
        );
        assert_eq!(screen.notices.notification_history.len(), 1);
        assert!(
            screen.notices.notification_history[0]
                .info
                .outcome
                .as_ref()
                .unwrap()
                .suppressed
        );
    }
}

#[test]
fn osc99_rewrite_preserves_application_metadata_and_sanitizes_controls() {
    let (mut screen, server, _held, instance) = policy_screen();
    screen
        .receive_desktop_notifications(
            vec![
                osc("i=a:a=report:u=2:d=0:e=1;dGl0bGU=", None),
                osc("i=a:p=body:d=1;body", Some(("title", "body"))),
            ],
            TerminalId::new(1),
        )
        .unwrap();
    decide(
        &mut screen,
        0,
        instance,
        NotificationDecision::Replace {
            title: Some("safe\x07\x1b]52".into()),
            body: Some("new body".into()),
            delivery: None,
        },
    );
    let output = desktop_output(&server);
    assert!(
        output.contains("i=p1r.a")
            && output.contains("u=2")
            && output.contains("a=report")
            && output.contains("new body")
    );
    assert!(!output.contains("e=1") && !output.contains("\x1b]52"));
}

#[test]
fn overflow_falls_back_for_the_entire_assembly_and_records_why() {
    for wants_report in [false, true] {
        let (mut screen, server, _held1, _held2) = policy_screen();
        let (forwarded_id, mismatched_id) = if wants_report {
            ("p1r.a", "p1.a")
        } else {
            ("p1.a", "p1r.a")
        };
        let body = "x".repeat(65536);
        let huge = format!("i=a:d=0;{body}");
        screen
            .receive_desktop_notifications(
                vec![osc_with_report(&huge, None, wants_report)],
                TerminalId::new(1),
            )
            .unwrap();
        let mut output = desktop_output(&server);
        assert_eq!(output.matches(&body).count(), 1);
        screen
            .receive_desktop_notifications(
                vec![osc_with_report(
                    "i=a:p=body;tail",
                    Some(("x", "tail")),
                    wants_report,
                )],
                TerminalId::new(1),
            )
            .unwrap();
        output.push_str(&desktop_output(&server));
        assert_eq!(output.matches(&body).count(), 1);
        assert_eq!(
            output
                .matches(&format!("i={forwarded_id}:p=body:a=focus,report;tail"))
                .count(),
            1
        );
        assert_eq!(
            screen.notices.notification_history[0]
                .info
                .outcome
                .as_ref()
                .unwrap()
                .fallback_reason
                .as_deref(),
            Some("assembly_overflow")
        );
        assert_eq!(
            screen.notices.notification_history[0]
                .forwarded_id
                .as_deref(),
            Some(forwarded_id)
        );
        let pane = PaneId::Terminal(TerminalId::new(1));
        let now = Instant::now();
        screen.consume_pane_desktop_notification(
            pane,
            format!("i={mismatched_id};").as_bytes(),
            now,
        );
        assert!(screen.notices.notification_history[0].pending);
        assert!(screen.pending_notification().is_some());
        screen.consume_pane_desktop_notification(
            pane,
            format!("i={forwarded_id};").as_bytes(),
            now,
        );
        assert!(!screen.notices.notification_history[0].pending);
        assert!(screen.pending_notification().is_none());
    }
}

#[test]
fn detached_notifications_are_recorded_without_replaying_toasts_on_attach() {
    let (mut screen, server, _held, instance) = policy_screen();
    screen.core.connected_clients.borrow_mut().clear();
    screen
        .receive_toast("detached".into(), None, None, None, None)
        .unwrap();
    decide(&mut screen, 0, instance, NotificationDecision::Pass);
    assert_eq!(screen.notices.notification_history.len(), 1);
    assert!(screen.notices.notifications.is_empty());
    assert!(desktop_output(&server).is_empty());
    screen
        .core
        .connected_clients
        .borrow_mut()
        .insert(ClientId::new(1));
    screen.render_to_clients().unwrap();
    assert!(screen.notices.notifications.is_empty());
}

#[test]
fn reload_failure_and_reconfiguration_fall_back_and_reject_the_old_instance() {
    let (mut screen, _held1, _held2, old) = policy_screen();
    for (id, reason, disable) in [(0, "policy_reloaded", false), (1, "policy_crashed", true)] {
        screen
            .receive_toast("original".into(), None, None, None, None)
            .unwrap();
        screen
            .notices
            .bind_notification_request(NotificationId::new(id), POLICY, old);
        screen
            .notification_policy_unavailable(POLICY, reason.into(), disable)
            .unwrap();
        decide(&mut screen, id, old, NotificationDecision::Suppress);
        assert_eq!(
            screen.notices.notification_history[id as usize]
                .info
                .outcome
                .as_ref()
                .unwrap()
                .fallback_reason
                .as_deref(),
            Some(reason)
        );
    }
    screen
        .notification_policy_unavailable(POLICY, "policy_reloaded".into(), false)
        .unwrap();
    screen
        .receive_toast("after reload".into(), None, None, None, None)
        .unwrap();
    decide(
        &mut screen,
        2,
        PluginInstanceId::default(),
        NotificationDecision::Pass,
    );
    assert_eq!(screen.notices.notification_history.len(), 3);
    screen
        .receive_toast("reconfigure".into(), None, None, None, None)
        .unwrap();
    screen.set_notification_policy(None, None).unwrap();
    assert_eq!(
        screen.notices.notification_history[3]
            .info
            .outcome
            .as_ref()
            .unwrap()
            .fallback_reason
            .as_deref(),
        Some("policy_reconfigured")
    );
}

#[test]
fn pending_overflow_and_oversized_replacements_deliver_originals() {
    let (mut screen, _held1, _held2, instance) = policy_screen();
    for index in 0..257 {
        screen
            .receive_toast(format!("original-{index}"), None, None, None, None)
            .unwrap();
    }
    assert_eq!(screen.notices.notification_history.len(), 257);
    assert!(screen
        .notices
        .notification_history
        .iter()
        .all(|record| record
            .info
            .outcome
            .as_ref()
            .unwrap()
            .fallback_reason
            .as_deref()
            == Some("pending_overflow")));
    screen
        .receive_toast("small".into(), None, None, None, None)
        .unwrap();
    decide(
        &mut screen,
        257,
        instance,
        NotificationDecision::Replace {
            title: None,
            body: Some("x".repeat(65537)),
            delivery: None,
        },
    );
    let info = &screen.notices.notification_history[257].info;
    assert_eq!(info.message, "small");
    assert_eq!(
        info.outcome.as_ref().unwrap().fallback_reason.as_deref(),
        Some("replacement_too_large")
    );
}

#[test]
fn completion_waiters_and_synthesized_desktop_clicks_preserve_the_plugin_callback() {
    let (mut screen, _held, plugins, instance) = policy_screen();
    let client = ClientId::new(1);
    let target = PaneId::Terminal(TerminalId::new(1));
    let origin = PaneId::Terminal(TerminalId::new(2));
    new_tab(&mut screen, 2, TabId::new(1));
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let click = crate::screen::NotificationClick {
        plugin_id: PluginId::new(7),
        client_id: ClientId::new(1),
        message: "clicked".into(),
        payload: "context".into(),
    };
    screen
        .receive_toast(
            "body".into(),
            Some(target),
            Some(click),
            Some(PluginId::new(7)),
            Some(crate::route::NotificationEnd::new(tx)),
        )
        .unwrap();
    assert!(
        rx.try_recv().is_err(),
        "completion stays pending while the policy works"
    );
    decide(
        &mut screen,
        0,
        instance,
        NotificationDecision::Replace {
            title: None,
            body: None,
            delivery: Some(NotificationDelivery::Desktop),
        },
    );
    assert!(
        rx.try_recv().is_ok(),
        "resolution releases the action waiter"
    );
    events(&plugins);
    screen
        .focus_pane_with_id(origin, false, false, client)
        .unwrap();
    assert!(screen.activate_policy_desktop(b"i=yinz-notification-0;", client));
    assert_eq!(screen.active_pane_id(client), Some(target));
    screen.return_from_notification(client).unwrap();
    assert_eq!(screen.active_pane_id(client), Some(origin));
    assert!(plugins.try_iter().any(|(instruction, _)| matches!(instruction, PluginInstruction::NotificationClicked { plugin_id, message, payload, .. } if plugin_id == PluginId::new(7) && message == "clicked" && payload == "context")));
    screen.activate_last_notification(ClientId::new(1), Instant::now());
    assert!(!plugins.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::NotificationClicked { .. }
    )));
    assert!(!screen.notices.notification_history[0].pending);
}

#[test]
fn interleaved_osc99_ids_updates_and_control_queries_remain_independent() {
    let (mut screen, server, plugins, instance) = policy_screen();
    screen
        .receive_desktop_notifications(
            vec![
                osc("i=a:d=0;title-a", None),
                osc("i=b:d=0;title-b", None),
                osc("i=q:p=?;", None),
                osc("i=alive:p=alive;", None),
            ],
            TerminalId::new(1),
        )
        .unwrap();
    let controls = desktop_output(&server);
    assert!(controls.contains("p=?") && controls.contains("p=alive"));
    assert!(!controls.contains("title-a") && !controls.contains("title-b"));
    assert!(events(&plugins).is_empty());
    screen
        .receive_desktop_notifications(
            vec![
                osc("i=b:p=body;body-b", Some(("title-b", "body-b"))),
                osc("i=a:p=body;body-a", Some(("title-a", "body-a"))),
            ],
            TerminalId::new(1),
        )
        .unwrap();
    decide(&mut screen, 1, instance, NotificationDecision::Pass);
    decide(&mut screen, 0, instance, NotificationDecision::Suppress);
    let output = desktop_output(&server);
    assert!(output.contains("title-a") && output.contains("body-a"));
    assert!(!output.contains("title-b") && !output.contains("body-b"));
    screen
        .receive_desktop_notifications(
            vec![osc("i=a;updated", Some(("updated", "")))],
            TerminalId::new(1),
        )
        .unwrap();
    decide(&mut screen, 2, instance, NotificationDecision::Pass);
    assert_eq!(screen.notices.notification_history.len(), 3);
    assert_eq!(
        screen.notices.notification_history[0].info.message,
        "title-b: body-b"
    );
    assert_eq!(
        screen.notices.notification_history[1].info.message,
        "title-a: body-a"
    );
    assert_eq!(
        screen.notices.notification_history[2].info.message,
        "updated"
    );
}

#[test]
fn osc99_base64_and_read_boundaries_arrive_as_one_complete_notification() {
    let (mut screen, server, plugins, instance) = policy_screen();
    let bytes = b"\x1b]99;i=a:e=1:d=0;dGl0bGU=\x07\x1b]99;i=b:d=0;other\x07\x1b]99;i=a:p=body:e=1;Ym9keQ==\x07";
    for read in bytes.chunks(3) {
        let notifications = {
            let pane = screen
                .get_active_tab_mut(ClientId::new(1))
                .unwrap()
                .get_active_pane_mut(ClientId::new(1))
                .unwrap();
            pane.terminal_mut().unwrap().handle_pty_bytes(read.to_vec());
            pane.terminal_mut().unwrap().drain_desktop_notifications()
        };
        screen
            .receive_desktop_notifications(notifications, TerminalId::new(1))
            .unwrap();
    }
    let events = events(&plugins);
    let arrivals = events
        .iter()
        .filter_map(|(_, event)| {
            if let Event::NotificationReceived(arrival) = event {
                Some(arrival)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(arrivals.len(), 1);
    assert_eq!(
        (arrivals[0].title.as_str(), arrivals[0].body.as_str()),
        ("title", "body")
    );
    assert!(!desktop_output(&server).contains("\x1b]99;"));
    decide(&mut screen, 0, instance, NotificationDecision::Suppress);
    assert!(!desktop_output(&server).contains("\x1b]99;"));
}

#[test]
fn missing_policy_loads_and_unbound_hooks_use_immediate_original_delivery() {
    for reason in [None, Some("policy_load_failed".to_owned())] {
        let (mut screen, _held1, _held2, _held3) = policy_screen();
        screen
            .set_notification_policy(None, reason.clone())
            .unwrap();
        screen
            .receive_toast("original".into(), None, None, None, None)
            .unwrap();
        assert_eq!(screen.notices.notification_history.len(), 1);
        let result = screen.notices.notification_history[0]
            .info
            .outcome
            .as_ref()
            .unwrap();
        assert_eq!(result.fallback_reason, reason);
        assert!(!result.suppressed);
    }
}

#[test]
fn unavailable_osc99_assemblies_stay_bypassed_after_policy_enablement_and_reload() {
    for (reason, wants_report) in [
        (None, false),
        (None, true),
        (Some("policy_load_failed"), false),
        (Some("policy_load_failed"), true),
        (Some("policy_crashed"), false),
        (Some("policy_crashed"), true),
    ] {
        let (mut screen, server, plugins, instance) = policy_screen();
        let (forwarded_id, mismatched_id) = if wants_report {
            ("p1r.a", "p1.a")
        } else {
            ("p1.a", "p1r.a")
        };
        if reason == Some("policy_crashed") {
            screen
                .notification_policy_unavailable(POLICY, reason.unwrap().into(), true)
                .unwrap();
        } else {
            screen
                .set_notification_policy(None, reason.map(str::to_owned))
                .unwrap();
        }
        screen
            .receive_desktop_notifications(
                vec![osc_with_report("i=a:d=0;title", None, wants_report)],
                TerminalId::new(1),
            )
            .unwrap();
        let mut output = desktop_output(&server);
        assert_eq!(
            output
                .matches(&format!("i={forwarded_id}:d=0:a=focus,report;title"))
                .count(),
            1
        );
        assert!(events(&plugins).is_empty());
        if reason == Some("policy_crashed") {
            screen
                .notification_policy_unavailable(POLICY, "policy_reloaded".into(), false)
                .unwrap();
        } else {
            screen.set_notification_policy(Some(POLICY), None).unwrap();
        }
        screen
            .receive_desktop_notifications(
                vec![osc_with_report(
                    "i=a:p=body:d=1;tail",
                    Some(("title", "tail")),
                    wants_report,
                )],
                TerminalId::new(1),
            )
            .unwrap();
        output.push_str(&desktop_output(&server));
        assert_eq!(
            output
                .matches(&format!("i={forwarded_id}:d=0:a=focus,report;title"))
                .count(),
            1
        );
        assert_eq!(
            output
                .matches(&format!("i={forwarded_id}:p=body:d=1:a=focus,report;tail"))
                .count(),
            1
        );
        let observed = events(&plugins);
        assert_eq!(
            observed
                .iter()
                .filter(|(_, event)| matches!(event, Event::NotificationReceived(_)))
                .count(),
            1
        );
        assert!(!observed
            .iter()
            .any(|(_, event)| matches!(event, Event::NotificationRequested(_))));
        assert_eq!(screen.notices.notification_history.len(), 1);
        let outcome = screen.notices.notification_history[0]
            .info
            .outcome
            .as_ref()
            .unwrap();
        assert_eq!(
            outcome.fallback_reason.as_deref(),
            Some(reason.unwrap_or("policy_unavailable"))
        );
        assert!(!outcome.suppressed);
        assert_eq!(
            screen.notices.notification_history[0]
                .forwarded_id
                .as_deref(),
            Some(forwarded_id)
        );
        let pane = PaneId::Terminal(TerminalId::new(1));
        let now = Instant::now();
        screen.consume_pane_desktop_notification(
            pane,
            format!("i={mismatched_id};").as_bytes(),
            now,
        );
        assert!(screen.notices.notification_history[0].pending);
        assert!(screen.pending_notification().is_some());
        screen.consume_pane_desktop_notification(
            pane,
            format!("i={forwarded_id};").as_bytes(),
            now,
        );
        assert!(!screen.notices.notification_history[0].pending);
        assert!(screen.pending_notification().is_none());

        // Completion removes the bypass marker, so the application can reuse its ID.
        screen
            .receive_desktop_notifications(
                vec![osc("i=a;fresh", Some(("fresh", "")))],
                TerminalId::new(1),
            )
            .unwrap();
        assert!(!desktop_output(&server).contains(";fresh"));
        assert!(events(&plugins).iter().any(|(plugin, event)| {
            *plugin == Some(POLICY) && matches!(event, Event::NotificationRequested(_))
        }));
        decide(&mut screen, 1, instance, NotificationDecision::Pass);
        assert!(desktop_output(&server).contains(";fresh"));
        assert_eq!(screen.notices.notification_history.len(), 2);
        assert!(screen.notices.notification_history[1]
            .info
            .outcome
            .as_ref()
            .unwrap()
            .fallback_reason
            .is_none());
    }
}

#[test]
fn completing_the_oldest_bypassed_osc99_id_at_the_tracking_limit_keeps_its_marker() {
    for available in [true, false] {
        let (mut screen, server, plugins, _held) = policy_screen();
        if !available {
            screen.set_notification_policy(None, None).unwrap();
        }
        for id in 0..512 {
            screen
                .receive_desktop_notifications(
                    vec![osc(&format!("i={id}:d=0;chunk"), None)],
                    TerminalId::new(1),
                )
                .unwrap();
        }
        let mut output = desktop_output(&server);
        assert_eq!(
            output.matches("i=p1r.0:d=0:a=focus,report;chunk").count(),
            1
        );
        if !available {
            screen.set_notification_policy(Some(POLICY), None).unwrap();
        }
        screen
            .receive_desktop_notifications(
                vec![osc("i=0:p=body;tail", Some(("chunk", "tail")))],
                TerminalId::new(1),
            )
            .unwrap();
        output.push_str(&desktop_output(&server));
        assert_eq!(
            output.matches("i=p1r.0:d=0:a=focus,report;chunk").count(),
            1
        );
        assert_eq!(
            output.matches("i=p1r.0:p=body:a=focus,report;tail").count(),
            1
        );
        assert!(!events(&plugins)
            .iter()
            .any(|(_, event)| matches!(event, Event::NotificationRequested(_))));
        assert_eq!(screen.notices.notification_history.len(), 1);
        assert_eq!(
            screen.notices.notification_history[0]
                .info
                .outcome
                .as_ref()
                .unwrap()
                .fallback_reason
                .as_deref(),
            Some(if available {
                "assembly_overflow"
            } else {
                "policy_unavailable"
            })
        );
    }
}

#[test]
fn unavailable_osc99_tracking_evicts_the_oldest_marker_only_for_new_ids() {
    let (mut screen, _held1, plugins, _held2) = policy_screen();
    screen.set_notification_policy(None, None).unwrap();
    for id in 0..512 {
        screen
            .receive_desktop_notifications(
                vec![osc(&format!("i={id}:d=0;chunk"), None)],
                TerminalId::new(1),
            )
            .unwrap();
    }
    // Touching the oldest ID must preserve its insertion sequence.
    screen
        .receive_desktop_notifications(
            vec![osc("i=0:d=0;more", None), osc("i=512:d=0;new", None)],
            TerminalId::new(1),
        )
        .unwrap();
    screen.set_notification_policy(Some(POLICY), None).unwrap();
    screen
        .receive_desktop_notifications(
            vec![osc("i=1;retained", Some(("retained", "")))],
            TerminalId::new(1),
        )
        .unwrap();
    assert!(!events(&plugins)
        .iter()
        .any(|(_, event)| matches!(event, Event::NotificationRequested(_))));
    screen
        .receive_desktop_notifications(
            vec![osc("i=0;evicted", Some(("evicted", "")))],
            TerminalId::new(1),
        )
        .unwrap();
    assert!(events(&plugins)
        .iter()
        .any(|(_, event)| matches!(event, Event::NotificationRequested(_))));
}

#[test]
fn tracking_overflow_bypasses_remaining_chunks_and_pane_cleanup_releases_assemblies() {
    let (mut screen, server, plugins, _held) = policy_screen();
    for id in 0..257 {
        screen
            .receive_desktop_notifications(
                vec![osc(&format!("i={id}:d=0;chunk"), None)],
                TerminalId::new(1),
            )
            .unwrap();
    }
    assert!(desktop_output(&server).contains("i=p1r.0"));
    screen
        .receive_desktop_notifications(
            vec![osc("i=0:p=body;tail", Some(("chunk", "tail")))],
            TerminalId::new(1),
        )
        .unwrap();
    assert!(!events(&plugins)
        .iter()
        .any(|(_, event)| matches!(event, Event::NotificationRequested(_))));
    assert_eq!(
        screen.notices.notification_history[0]
            .info
            .outcome
            .as_ref()
            .unwrap()
            .fallback_reason
            .as_deref(),
        Some("assembly_overflow")
    );
    screen.cleanup_closed_pane(PaneId::Terminal(TerminalId::new(1)));
    // Reusing this fake pane id must start a new assembly with no retained raw chunks.
    screen
        .receive_desktop_notifications(
            vec![osc("i=1;fresh", Some(("fresh", "")))],
            TerminalId::new(1),
        )
        .unwrap();
    assert!(events(&plugins)
        .iter()
        .any(|(_, event)| matches!(event, Event::NotificationRequested(_))));
}

#[test]
fn osc99_rewriting_keeps_non_text_chunks() {
    let (mut screen, server, _held, instance) = policy_screen();
    screen
        .receive_desktop_notifications(
            vec![
                osc("i=a:d=0;title", None),
                osc("i=a:p=icon:e=1:d=1;opaque-icon", Some(("title", ""))),
            ],
            TerminalId::new(1),
        )
        .unwrap();
    decide(
        &mut screen,
        0,
        instance,
        NotificationDecision::Replace {
            title: Some("new".into()),
            body: None,
            delivery: None,
        },
    );
    let output = desktop_output(&server);
    assert!(output.contains("p=icon:e=1:d=0") && output.contains("opaque-icon"));
    assert!(!output.contains("p=icon:e=1:d=1"));
    assert!(output.contains("p=title:d=0:e=0") && output.contains(";new\x1b\\"));
}

#[test]
fn suppressed_or_informational_desktop_entries_preserve_the_older_toasts_hint() {
    for decision in [
        NotificationDecision::Suppress,
        NotificationDecision::Replace {
            title: None,
            body: None,
            delivery: Some(NotificationDelivery::Desktop),
        },
    ] {
        let (mut screen, _held1, _held2, instance) = policy_screen();
        let client = ClientId::new(1);
        let mode = screen
            .core
            .mode_info
            .entry(client)
            .or_insert_with(|| screen.core.default_mode_info.clone());
        mode.keybinds = Config::from_default_assets()
            .unwrap()
            .keybinds
            .to_keybinds_vec();
        screen
            .receive_toast("older".into(), None, None, None, None)
            .unwrap();
        decide(&mut screen, 0, instance, NotificationDecision::Pass);
        let viewport = screen.notification_browser_viewport(client).unwrap();
        let now = Instant::now() + Duration::from_secs(1);
        assert!(screen.notification_layout(viewport, now, client)[0]
            .footer
            .is_some());
        screen
            .receive_toast("new target".into(), None, None, None, None)
            .unwrap();
        decide(&mut screen, 1, instance, decision);
        assert_eq!(
            screen.notices.notification_history.last().unwrap().info.id,
            NotificationId::new(1)
        );
        let layouts = screen.notification_layout(viewport, now, client);
        assert_eq!(layouts.len(), 1);
        assert_eq!(layouts[0].footer.as_deref(), Some("Alt+a to dismiss"));
    }
}

/// The session's first layout can raise a toast while its first client is still being
/// registered (an undeclared plugin's slot, say). That client is shown it, once: a later
/// reattach replays neither it nor what arrived while the session was detached.
#[test]
fn a_toast_raised_before_the_first_client_is_shown_to_that_client_only() {
    let (mut screen, _held, _server) = create_new_screen_with_capture(
        Size {
            cols: 121,
            rows: 20,
        },
        true,
        true,
        true,
        true,
    );
    let (tx, _plugin_receiver) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    assert!(screen.core.connected_clients.borrow().is_empty());
    screen
        .receive_toast("before anyone".into(), None, None, None, None)
        .unwrap();
    assert_eq!(screen.notices.notification_history.len(), 1);
    assert!(
        screen.notices.notifications.is_empty(),
        "nobody to show it to yet"
    );

    // `apply_layout` registers the session's first client.
    new_tab(&mut screen, 1, TabId::new(0));
    let shown = |screen: &Screen| -> Vec<String> {
        screen
            .notices
            .notifications
            .iter()
            .map(|toast| toast.text.clone())
            .collect()
    };
    assert_eq!(shown(&screen), vec!["before anyone".to_owned()]);

    screen.remove_client(ClientId::new(1)).unwrap();
    screen
        .receive_toast("while detached".into(), None, None, None, None)
        .unwrap();
    screen.add_client(ClientId::new(1)).unwrap();
    assert_eq!(screen.notices.notification_history.len(), 2);
    assert!(
        shown(&screen).len() <= 1 && !shown(&screen).contains(&"while detached".to_owned()),
        "a reattach must not replay toasts: {:?}",
        shown(&screen)
    );
}

fn become_native_window(screen: &mut Screen, client: ClientId) {
    use yinz_types::render_negotiation::{Offer, Request};
    screen
        .negotiate_render(client, Request::Offer(Offer::reader(None)))
        .unwrap();
    assert!(screen.core.native_render_clients.contains_key(&client));
}

/// What is sent to the clients' desktops, and what is recorded, does not depend on the toast.
#[test]
fn desktop_delivery_is_also_a_toast_while_a_native_window_is_attached() {
    let window = ClientId::new(2);
    let deliver = |clients: &str, decision: NotificationDecision| {
        let (mut screen, server, _plugins, instance) = policy_screen();
        if clients != "terminal" {
            screen.set_client_size(window, SIZE).unwrap();
            screen.add_client(window).unwrap();
            become_native_window(&mut screen, window);
        }
        match clients {
            "window left" => screen.remove_client(window).unwrap(),
            "window shows another session" => screen.set_client_parked(window, true).unwrap(),
            "window, nothing forwarded" => {
                screen.set_host_notification_protocol(HostNotificationProtocol::Off);
            },
            _ => {},
        }
        screen.forward_desktop_notifications(
            vec![PendingNotification::Osc9 {
                body: "build finished".into(),
            }],
            TerminalId::new(1),
        );
        while server.try_recv().is_ok() {}
        decide(&mut screen, 0, instance, decision);
        let sent = server.try_iter().find_map(|(instruction, _)| {
            let ServerInstruction::DesktopNotification(clients) = instruction else {
                return None;
            };
            clients.get(&ClientId::new(1)).cloned()
        });
        let record = &screen.notices.notification_history[0].info;
        (
            screen
                .notices
                .notifications
                .iter()
                .map(|toast| toast.text.clone())
                .collect::<Vec<_>>(),
            sent,
            record.outcome.as_ref().unwrap().delivery,
        )
    };
    let both = NotificationDecision::Replace {
        title: None,
        body: None,
        delivery: Some(NotificationDelivery::Both),
    };
    let toast = vec!["build finished".to_owned()];

    let (toasts, sent, delivery) = deliver("terminal", NotificationDecision::Pass);
    assert!(toasts.is_empty(), "{toasts:?}");
    assert!(sent.as_deref().unwrap().contains("build finished"));
    assert_eq!(delivery, NotificationDelivery::Desktop);
    assert_eq!(
        deliver("terminal and window", NotificationDecision::Pass),
        (toast.clone(), sent.clone(), delivery)
    );
    assert_eq!(
        deliver("window left", NotificationDecision::Pass),
        (vec![], sent.clone(), delivery)
    );
    // The terminal has its host notification, and the window does not show this session.
    assert_eq!(
        deliver("window shows another session", NotificationDecision::Pass),
        (vec![], sent.clone(), delivery)
    );
    assert_eq!(
        deliver("window, nothing forwarded", NotificationDecision::Pass),
        (vec![], None, delivery)
    );
    let suppressed = deliver("terminal and window", NotificationDecision::Suppress);
    assert_eq!((suppressed.0, suppressed.1), (vec![], None));
    assert_eq!(deliver("terminal and window", both).0, toast);
}

/// As `a_toast_raised_before_the_first_client_is_shown_to_that_client_only`, for a notification
/// that only a window needs to be shown. A window that starts the session can say what it is
/// before its layout lands; one that attaches says so afterwards. It does not wait for hours in
/// a session that nobody has attached to.
#[test]
fn a_desktop_notification_from_before_the_first_client_waits_for_a_window() {
    let client = ClientId::new(1);
    let shown = |(negotiates_after, protocol, waited): (
        Option<bool>,
        HostNotificationProtocol,
        Duration,
    )| {
        let (mut screen, _held, _server) =
            create_new_screen_with_capture(SIZE, true, true, true, true);
        screen.set_host_notification_protocol(protocol);
        let (tx, _plugin_receiver) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        screen.forward_desktop_notifications(
            vec![PendingNotification::Osc9 {
                body: "before anyone".into(),
            }],
            TerminalId::new(1),
        );
        assert!(screen.notices.notifications.is_empty());
        screen.core.pinned_now = Some(Instant::now() + waited);
        screen.set_client_size(client, SIZE).unwrap();
        if negotiates_after == Some(false) {
            become_native_window(&mut screen, client);
        }
        // `apply_layout` registers the session's first client.
        new_tab(&mut screen, 1, TabId::new(0));
        if negotiates_after == Some(true) {
            assert!(screen.notices.notifications.is_empty());
            become_native_window(&mut screen, client);
        }
        let shown = screen.notices.notifications.len();
        screen.remove_client(client).unwrap();
        screen.notices.notifications.clear();
        screen.set_client_size(client, SIZE).unwrap();
        screen.add_client(client).unwrap();
        become_native_window(&mut screen, client);
        assert!(
            screen.notices.notifications.is_empty(),
            "a later window must not be shown what the first client was told"
        );
        shown
    };
    use HostNotificationProtocol::{Auto, Off};
    // A toast is gone after ten seconds in the configuration these screens have.
    let [soon, late] = [2, 10].map(Duration::from_secs);
    let clients = [
        (None, Auto, soon),
        (Some(false), Auto, soon),
        (Some(true), Auto, soon),
        (Some(false), Off, soon),
        (Some(true), Off, soon),
        (Some(false), Auto, late),
        (Some(true), Auto, late),
    ];
    assert_eq!(clients.map(shown), [0, 1, 1, 0, 0, 0, 0]);
}

/// Track pane 1 as an idle Claude agent.
fn claude_on_pane_1(screen: &mut Screen) {
    use yinz_types::agent::{hook_outcome, HookOutcome};
    let HookOutcome::Reported(agent) = hook_outcome(
        "claude",
        &flat_hook(json!({
            "hook_event_name": "Stop",
            "session_id": "conversation",
        })),
    ) else {
        panic!("a Stop reports an agent")
    };
    crate::screen::apply_pane_agent_report(
        screen,
        PaneId::Terminal(TerminalId::new(1)),
        Some(agent),
    )
    .unwrap();
}

#[test]
fn claude_idle_reminders_are_suppressed_without_asking_the_policy_and_stay_suppressed() {
    let (mut screen, server, plugins, _held) = policy_screen();
    claude_on_pane_1(&mut screen);
    // An undecided notification ahead in the queue holds the reminders back, so the
    // overflow below reaches them before they commit.
    screen
        .receive_toast("ahead".into(), None, None, None, None)
        .unwrap();
    screen
        .receive_desktop_notifications(
            vec![
                osc("i=idle:d=0;Claude Code", None),
                osc(
                    "i=idle:p=body;Claude is waiting for your input",
                    Some(("Claude Code", "Claude is waiting for your input")),
                ),
                // Claude's trailing empty chunk, which has nothing to show.
                osc("i=idle:d=1:a=focus;", None),
                PendingNotification::Osc9 {
                    body: "Claude is waiting for your input".into(),
                },
            ],
            TerminalId::new(1),
        )
        .unwrap();
    assert_eq!(
        desktop_output(&server),
        "\x1b]99;i=p1r.idle:d=1:a=focus,report;\x1b\\",
        "only the trailing empty chunk reaches the host"
    );
    let requested: Vec<_> = events(&plugins)
        .into_iter()
        .filter_map(|(_, event)| match event {
            Event::NotificationRequested(data) => Some(data.body),
            _ => None,
        })
        .collect();
    assert_eq!(requested, ["ahead"], "only the toast asks the policy");
    for index in 0..256 {
        screen
            .receive_toast(format!("flood-{index}"), None, None, None, None)
            .unwrap();
    }
    let reminders: Vec<_> = screen
        .notices
        .notification_history
        .iter()
        .filter_map(|record| record.info.outcome.as_ref())
        .filter(|outcome| outcome.original.body == "Claude is waiting for your input")
        .collect();
    assert_eq!(reminders.len(), 2);
    for outcome in reminders {
        assert!(outcome.suppressed);
        assert_eq!(
            outcome.fallback_reason.as_deref(),
            Some("claude_idle_reminder")
        );
    }
    assert!(!desktop_output(&server).contains("Claude"));
}

#[test]
fn claude_idle_reminders_stay_off_the_host_after_their_assembly_bypassed_the_policy() {
    const REMINDER: &str = "Claude is waiting for your input";
    // `released`: a policy reload releases the held title chunk before the body arrives.
    // Otherwise the completing body chunk itself overflows the 64 KiB assembly bound.
    for released in [true, false] {
        let (mut screen, server, _held1, _held2) = policy_screen();
        claude_on_pane_1(&mut screen);
        let title = if released {
            "Claude Code".to_owned()
        } else {
            "x".repeat(64 * 1024 - 64)
        };
        screen
            .receive_desktop_notifications(
                vec![osc(&format!("i=idle:d=0;{title}"), None)],
                TerminalId::new(1),
            )
            .unwrap();
        if released {
            screen
                .notification_policy_unavailable(POLICY, "policy_reloaded".into(), false)
                .unwrap();
        }
        let body = format!("i=idle:p=body;{REMINDER}{}", " ".repeat(128));
        screen
            .receive_desktop_notifications(
                vec![osc(&body, Some((&title, REMINDER)))],
                TerminalId::new(1),
            )
            .unwrap();
        let output = desktop_output(&server);
        assert!(output.contains(&title), "released={released}: {output:?}");
        assert!(
            !output.contains(REMINDER),
            "released={released}: {output:?}"
        );
        // The app asked for reports, so the host knows this ID with the `r` flag.
        assert!(
            output.ends_with("\x1b]99;i=p1r.idle:p=close;\x1b\\"),
            "released={released}: {output:?}"
        );
        let outcome = screen
            .notices
            .notification_history
            .last()
            .and_then(|record| record.info.outcome.as_ref())
            .unwrap();
        assert!(outcome.suppressed, "released={released}");
        assert_eq!(
            outcome.fallback_reason.as_deref(),
            Some("claude_idle_reminder"),
            "released={released}"
        );
    }
}
