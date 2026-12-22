use super::*;

fn complete(
    plugin: PluginId,
    instance: PluginInstanceId,
    request: PipeRequestId,
    change: PipeStateChange,
    result: Result<(), String>,
) -> PipeCompletion {
    PipeCompletion {
        plugin_id: plugin,
        instance_id: instance,
        changes: HashMap::from([(request, change)]),
        callback: Some((request, result)),
    }
}

#[test]
fn stale_results_cannot_complete_another_input_on_the_same_stream() {
    let mut pending = PendingPipes::default();
    let plugin = PluginId::new(1);
    let instance = PluginInstanceId::default();
    let first = pending.begin("stream");
    pending.processing(first, plugin, instance);
    let old = complete(plugin, instance, first, PipeStateChange::NoChange, Ok(()));
    pending.complete(old.clone());
    assert_eq!(pending.take_ready(), [("stream".into(), Ok(()))]);
    let second = pending.begin("stream");
    pending.processing(second, plugin, instance);
    pending.complete(old);
    pending.retire(plugin, PluginInstanceId::default(), "stale retirement");
    assert!(pending.take_ready().is_empty());
    pending.complete(complete(
        plugin,
        instance,
        second,
        PipeStateChange::Block,
        Ok(()),
    ));
    assert!(pending.take_ready().is_empty());
    pending.complete(complete(
        plugin,
        instance,
        first,
        PipeStateChange::Unblock,
        Ok(()),
    ));
    assert!(pending.take_ready().is_empty());
    pending.complete(complete(
        plugin,
        instance,
        second,
        PipeStateChange::Unblock,
        Ok(()),
    ));
    assert_eq!(pending.take_ready(), [("stream".into(), Ok(()))]);
}

#[test]
fn failed_fanout_waits_for_callbacks_and_has_no_later_success() {
    let mut pending = PendingPipes::default();
    let plugin = PluginId::new(1);
    let first = PluginInstanceId::default();
    let peer = PluginInstanceId::default();
    let request = pending.begin("fanout");
    for instance in [first, peer] {
        pending.processing(request, plugin, instance);
    }
    pending.complete(complete(
        plugin,
        first,
        request,
        PipeStateChange::Unblock,
        Err("callback failed".into()),
    ));
    assert!(pending.take_ready().is_empty());
    pending.retire(plugin, first, "retired");
    assert!(pending.take_ready().is_empty());
    pending.complete(complete(
        plugin,
        peer,
        request,
        PipeStateChange::NoChange,
        Ok(()),
    ));
    assert_eq!(
        pending.take_ready(),
        [("fanout".into(), Err("callback failed".into()))]
    );
    pending.retire(plugin, peer, "retired");
    assert!(pending.take_ready().is_empty());
}

#[test]
fn replay_and_retirement_must_supply_an_outcome() {
    let mut pending = PendingPipes::default();
    let plugin = PluginId::new(1);
    let instance = PluginInstanceId::default();
    let request = pending.begin("replay");
    pending.cache(request, plugin, 2);
    pending.reject_cached(plugin, Some(1), "old load failed");
    assert!(pending.take_ready().is_empty());
    pending.processing(request, plugin, instance);
    pending.finish_cached(request, plugin, 2, Ok(()));
    pending.complete(complete(
        plugin,
        instance,
        request,
        PipeStateChange::Block,
        Ok(()),
    ));
    assert!(pending.take_ready().is_empty());
    pending.retire(plugin, instance, "hold interrupted");
    assert_eq!(
        pending.take_ready(),
        [("replay".into(), Err("hold interrupted".into()))]
    );
}

/// A call that its provider received on the stream "call".
fn call() -> (
    PendingPipes,
    PluginId,
    PluginInstanceId,
    PipeRequestId,
    String,
) {
    let mut pending = PendingPipes::default();
    let plugin = PluginId::new(1);
    let instance = PluginInstanceId::default();
    let request = pending.begin("call");
    let id = pending.processing_call(request, plugin, instance);
    (pending, plugin, instance, request, id)
}

fn returned(
    plugin: PluginId,
    instance: PluginInstanceId,
    request: PipeRequestId,
) -> PipeCompletion {
    complete(plugin, instance, request, PipeStateChange::NoChange, Ok(()))
}

fn output(text: &str) -> CallReply {
    CallReply::Output {
        stream: "call".into(),
        text: text.into(),
    }
}

#[test]
fn a_call_ends_with_the_first_reply_of_its_own_instance() {
    // Inside the callback, and from a later event.
    for held in [false, true] {
        let (mut pending, plugin, instance, request, id) = call();
        assert!(!pending.holds_call(plugin, instance));
        if held {
            pending.complete(returned(plugin, instance, request));
        }
        assert_eq!(pending.holds_call(plugin, instance), held);
        assert!(pending.take_ready().is_empty());
        for (other, other_instance, call) in [
            (plugin, PluginInstanceId::default(), id.as_str()),
            (PluginId::new(2), instance, id.as_str()),
            (plugin, instance, "999"),
            (plugin, instance, "not a number"),
        ] {
            assert_eq!(
                pending.reply(other, other_instance, call, Ok("foreign".into())),
                CallReply::Ignored
            );
        }
        assert_eq!(
            pending.reply(plugin, instance, &id, Ok("done".into())),
            output("done")
        );
        assert!(!pending.holds_call(plugin, instance));
        for late in [Ok("again".into()), Err("again".into())] {
            assert_eq!(
                pending.reply(plugin, instance, &id, late),
                CallReply::Ignored
            );
        }
        // Neither an error of the callback that replied nor a retirement changes the outcome.
        pending.complete(complete(
            plugin,
            instance,
            request,
            PipeStateChange::Block,
            Err("crashed after the reply".into()),
        ));
        pending.retire(plugin, instance, "retired");
        assert_eq!(pending.take_ready(), [("call".into(), Ok(()))]);
        assert!(pending.take_ready().is_empty());
    }
}

#[test]
fn a_failed_reply_is_the_outcome_of_the_call() {
    let (mut pending, plugin, instance, request, id) = call();
    assert_eq!(
        pending.reply(plugin, instance, &id, Err("no such request".into())),
        CallReply::Failed
    );
    pending.complete(returned(plugin, instance, request));
    assert_eq!(
        pending.take_ready(),
        [("call".into(), Err("failed: no such request".into()))]
    );
}

#[test]
fn a_call_whose_provider_goes_away_stopped_with_an_unknown_outcome() {
    type End = fn(&mut PendingPipes, PluginId, PluginInstanceId, PipeRequestId);
    let ends: [(bool, End); 4] = [
        (true, |p, plugin, instance, _| {
            p.retire(plugin, instance, "gone")
        }),
        (true, |p, plugin, _, _| p.retire_plugin(plugin, "gone")),
        (false, |p, plugin, instance, _| {
            p.retire(plugin, instance, "gone")
        }),
        (false, |p, plugin, instance, request| {
            p.complete(complete(
                plugin,
                instance,
                request,
                PipeStateChange::NoChange,
                Err("gone".into()),
            ))
        }),
    ];
    for (held, end) in ends {
        let (mut pending, plugin, instance, request, id) = call();
        if held {
            pending.complete(returned(plugin, instance, request));
        }
        pending.retire(plugin, PluginInstanceId::default(), "another instance");
        assert!(pending.take_ready().is_empty());
        end(&mut pending, plugin, instance, request);
        assert_eq!(
            pending.reply(plugin, instance, &id, Ok("late".into())),
            CallReply::Ignored
        );
        assert_eq!(
            pending.take_ready(),
            [(
                "call".into(),
                Err("stopped: gone; the outcome is unknown".into())
            )]
        );
    }
}

#[test]
fn unblocking_ends_a_call_without_a_reply() {
    for later in [false, true] {
        let (mut pending, plugin, instance, request, id) = call();
        if later {
            pending.complete(complete(
                plugin,
                instance,
                request,
                PipeStateChange::Block,
                Ok(()),
            ));
            assert!(pending.holds_call(plugin, instance));
        }
        pending.complete(complete(
            plugin,
            instance,
            request,
            PipeStateChange::Unblock,
            Ok(()),
        ));
        assert!(!pending.holds_call(plugin, instance));
        assert_eq!(pending.take_ready(), [("call".into(), Ok(()))]);
        assert_eq!(
            pending.reply(plugin, instance, &id, Ok("late".into())),
            CallReply::Ignored
        );
    }
}

#[test]
fn a_call_leaves_other_recipients_and_ordinary_holds_alone() {
    let (mut pending, plugin, instance, request, id) = call();
    let peer = (PluginId::new(2), PluginInstanceId::default());
    pending.processing(request, peer.0, peer.1);
    assert_eq!(
        pending.reply(plugin, instance, &id, Ok("done".into())),
        output("done")
    );
    assert!(pending.take_ready().is_empty());
    pending.complete(complete(
        peer.0,
        peer.1,
        request,
        PipeStateChange::Block,
        Ok(()),
    ));
    // The other recipient blocks its input, which is not a call.
    assert!(!pending.holds_call(peer.0, peer.1));
    assert!(pending.take_ready().is_empty());
    pending.retire(peer.0, peer.1, "gone");
    assert_eq!(pending.take_ready(), [("call".into(), Err("gone".into()))]);
}
