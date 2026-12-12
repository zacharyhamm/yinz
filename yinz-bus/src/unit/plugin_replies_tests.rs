use super::PluginReplies;
use crate::plugins::{PluginId, PluginInstruction};
use crate::thread_bus::ThreadSenders;
use crate::ClientId;
use yinz_runtime::channels::{unbounded, Shutdown};
use yinz_types::data::Event;

fn plugin_senders() -> (
    ThreadSenders,
    yinz_runtime::channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
) {
    let (sender, receiver) = unbounded();
    let senders = ThreadSenders {
        to_plugin: Some(Shutdown::default().sender(sender)),
        ..Default::default()
    };
    (senders, receiver)
}

#[test]
fn replies_survive_queued_notifications_and_cleanup_without_replay() {
    let (sender, receiver) = unbounded();
    let senders = ThreadSenders {
        to_plugin: Some(Shutdown::default().sender(sender)),
        ..Default::default()
    };
    let reply = |generation, client, value: &str| {
        senders.send_plugin_event(
            PluginId::new(1),
            ClientId::new(client),
            Some(generation),
            Event::CustomMessage(value.into(), String::new()),
        )
    };
    let old = PluginReplies::new(123);
    let replacement = PluginReplies::new(124);
    let notification = || {
        let PluginInstruction::PluginReply(_, _, _, _, reply) = receiver.try_recv().unwrap().0
        else {
            panic!("expected retained reply")
        };
        reply
    };
    reply(123, 2, "1").unwrap();
    let consumed = notification();
    assert!(
        matches!(consumed.claim(), Some((client, Event::CustomMessage(value, _))) if client == ClientId::new(2) && value == "1")
    );
    assert!(consumed.claim().is_none());
    reply(123, 3, "2").unwrap();
    let queued = notification();
    reply(124, 4, "3").unwrap();
    let current = notification();
    let cleanup = old.begin_cleanup();
    reply(123, 5, "4").unwrap();
    assert!(receiver.try_recv().is_err());
    assert!(queued.claim().is_none());
    assert!(
        matches!(cleanup.try_recv().unwrap(), (client, Event::CustomMessage(value, _)) if client == ClientId::new(3) && value == "2")
    );
    assert!(
        matches!(cleanup.try_recv().unwrap(), (client, Event::CustomMessage(value, _)) if client == ClientId::new(5) && value == "4")
    );
    assert!(cleanup.try_recv().is_err());
    assert!(
        matches!(current.claim(), Some((client, Event::CustomMessage(value, _))) if client == ClientId::new(4) && value == "3")
    );
    drop(old);
    assert!(queued.claim().is_none());
    assert!(replacement.begin_cleanup().try_recv().is_err());
}

#[test]
fn disposal_discards_pending_replies() {
    let (sender, receiver) = unbounded();
    let senders = ThreadSenders {
        to_plugin: Some(Shutdown::default().sender(sender)),
        ..Default::default()
    };
    let mailbox = PluginReplies::new(125);
    senders
        .send_plugin_event(
            PluginId::new(1),
            ClientId::new(2),
            Some(125),
            Event::Visible(true),
        )
        .unwrap();
    let PluginInstruction::PluginReply(_, _, _, _, reply) = receiver.try_recv().unwrap().0 else {
        panic!("expected retained reply")
    };
    drop(mailbox);
    assert!(reply.claim().is_none());
}

#[test]
fn asynchronous_plugin_events_preserve_generation_and_legacy_routing() {
    let (senders, receiver) = plugin_senders();
    let plugin = PluginId::new(7);
    let client = ClientId::new(2);
    // A generation with no mailbox gets a plain event that keeps its generation.
    senders
        .send_plugin_event(plugin, client, Some(41), Event::InputReceived)
        .unwrap();
    assert!(matches!(
        receiver.try_recv().unwrap().0,
        PluginInstruction::PluginEvent(id, origin, 41, Event::InputReceived)
            if id == plugin && origin == client
    ));
    senders
        .send_plugin_event(plugin, client, None, Event::InputReceived)
        .unwrap();
    match receiver.try_recv().unwrap().0 {
        PluginInstruction::Update(events) => {
            assert_eq!(
                events,
                vec![(Some(plugin), Some(client), Event::InputReceived)]
            );
        },
        other => panic!("legacy completion changed routing: {other:?}"),
    }
}

#[test]
fn raw_plugin_events_are_refused_so_none_skips_the_mailbox() {
    let (senders, receiver) = plugin_senders();
    let _mailbox = PluginReplies::new(126);
    let error = senders
        .send_to_plugin(PluginInstruction::PluginEvent(
            PluginId::new(1),
            ClientId::new(2),
            126,
            Event::Visible(true),
        ))
        .unwrap_err();
    assert!(error.to_string().contains("send_plugin_event"), "{error:#}");
    assert!(receiver.try_recv().is_err());
}
