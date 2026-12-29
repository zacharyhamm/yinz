use super::*;
use crate::ui_contributions::{Action, Audience, Contribution, Style, Target};
use yinz_types::internal_ids::AttachmentGeneration;

const PLUGIN: PluginId = PluginId::new(1);
const FIRST: ClientId = ClientId::new(1);
const SECOND: ClientId = ClientId::new(2);

fn button(id: &str, audience: Audience) -> Contribution {
    Contribution {
        id: id.into(),
        audience,
        target: Target::Session,
        priority: 0,
        text: id.into(),
        style: Style::Plain,
        actionable: true,
    }
}

fn instance(test: &TestBridge) -> Arc<Mutex<RunningPlugin>> {
    test.bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(PLUGIN, None)
        .unwrap()
}

fn load_shared(test: &mut TestBridge, mode: &str) -> Arc<Mutex<RunningPlugin>> {
    let mut context = test.peer_context(1, 1, mode);
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.bridge.shared_plugin_ids.insert(PLUGIN);
    test.load(context).unwrap();
    instance(test)
}

fn rejected(action: &Action, client: ClientId, plugin: &mut RunningPlugin) {
    assert!(action
        .dispatch(client, plugin, |_, _| panic!("stale UI action delivered"))
        .is_err());
}

#[test]
fn startup_parent_can_register_before_add_client_without_publishing() {
    let mut test = TestBridge::new();
    let actor = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
    let session = test.bridge.senders.session.clone();
    session.register_attachment(actor);
    test.bridge.reserve_client(actor);
    let context = test.attachment_peer(1, actor, "idle");
    test.load(context).unwrap();
    let running = instance(&test);
    let ui = test.bridge.ui.clone();
    {
        let plugin = running.lock().unwrap();
        let env = plugin.env();
        env.put_ui(button("withdrawn", Audience::Actor)).unwrap();
        assert!(env.remove_ui("withdrawn").unwrap());
        env.put_ui(button("startup", Audience::Actor)).unwrap();
        assert!(env
            .put_ui(Contribution {
                target: Target::Tab(TabId::new(1)),
                ..button("startup", Audience::Actor)
            })
            .is_err());
        assert!(ui.take_updates(&session).is_empty());
    }

    test.bridge.add_client(actor).unwrap();
    assert!(Arc::ptr_eq(&running, &instance(&test)));
    let updates = ui.take_updates(&session);
    let [row] = updates[&actor].as_slice() else {
        panic!("only the startup button should remain");
    };
    let action = row.action.as_ref().unwrap();
    assert_eq!(action.owner().client_id, Some(actor));
    action
        .dispatch(actor, &mut running.lock().unwrap(), |_, id| {
            assert_eq!(id, "startup");
            Ok(())
        })
        .unwrap();
    assert!(ui.take_updates(&session).is_empty());
    test.bridge.unload_plugin(PLUGIN).unwrap();
}

#[test]
fn shared_startup_waits_for_the_reserved_actor_even_with_an_attached_peer() {
    let mut test = TestBridge::new();
    test.bridge.reserve_client(FIRST);
    test.bridge.add_client(SECOND).unwrap();
    let running = load_shared(&mut test, "idle");
    let ui = test.bridge.ui.clone();
    let session = test.bridge.senders.session.clone();
    {
        let plugin = running.lock().unwrap();
        plugin.env().put_ui(button("all", Audience::All)).unwrap();
        plugin
            .env()
            .put_ui(button("private", Audience::Actor))
            .unwrap();
        assert!(ui.take_updates(&session).is_empty());
    }
    test.bridge.add_client(FIRST).unwrap();
    let rows = ui.take_updates(&session);
    assert_eq!(rows[&FIRST].len(), 2);
    assert_eq!(rows[&SECOND].len(), 1);
    let action = rows[&SECOND][0].action.as_ref().unwrap();
    assert_eq!(action.owner().client_id, None);
    test.bridge.remove_client(SECOND);
    test.settle(PLUGIN);
    test.bridge.reserve_client(SECOND);
    rejected(action, SECOND, &mut running.lock().unwrap());
    test.bridge.unload_plugin(PLUGIN).unwrap();
}

#[test]
fn departure_before_attach_discards_even_shared_startup_contributions() {
    for detached in [true, false] {
        let mut test = TestBridge::new();
        test.bridge.reserve_client(FIRST);
        let running = load_shared(&mut test, "idle");
        let put = || {
            running
                .lock()
                .unwrap()
                .env()
                .put_ui(button("all", Audience::All))
        };
        put().unwrap();
        if detached {
            test.bridge.start_detached(FIRST);
        } else {
            test.bridge.remove_client(FIRST);
        }
        assert!(put().is_err());
        test.bridge.add_client(SECOND).unwrap();
        test.settle(PLUGIN);
        // The surviving shared instance must not even retain a hidden registration.
        assert!(!running.lock().unwrap().env().remove_ui("all").unwrap());
        test.bridge.unload_plugin(PLUGIN).unwrap();
    }
}

#[test]
fn failed_startup_cannot_publish_on_attachment() {
    let mut test = TestBridge::new();
    test.bridge.reserve_client(FIRST);
    let running = load_shared(&mut test, "idle");
    {
        let mut plugin = running.lock().unwrap();
        plugin.env().put_ui(button("all", Audience::All)).unwrap();
        plugin.mark_failed();
    }
    test.bridge.add_client(FIRST).unwrap();
    assert!(test
        .bridge
        .ui
        .take_updates(&test.bridge.senders.session)
        .is_empty());
    test.bridge.unload_plugin(PLUGIN).unwrap();
}

#[test]
fn shared_actions_follow_the_actor_and_survive_map_rekey_only_for_remaining_viewers() {
    let mut test = TestBridge::new();
    test.bridge.add_client(FIRST).unwrap();
    test.bridge.add_client(SECOND).unwrap();
    let running = load_shared(&mut test, "both");
    let ui = test.bridge.ui.clone();
    let session = test.bridge.senders.session.clone();
    let updates = || ui.take_updates(&session);

    let mut plugin = running.lock().unwrap();
    plugin.env().put_ui(button("all", Audience::All)).unwrap();
    let rows = updates();
    let first = rows[&FIRST][0].action.as_ref().unwrap();
    let second = rows[&SECOND][0].action.as_ref().unwrap();
    assert_eq!(second.owner().client_id, None);
    rejected(first, SECOND, &mut plugin);
    second
        .dispatch(SECOND, &mut plugin, |plugin, id| {
            assert_eq!(id, "all");
            assert_eq!(plugin.env().client_id, SECOND);
            assert_eq!(plugin.env().owner_client_id, FIRST);
            plugin.env().put_ui(button("private", Audience::Actor))
        })
        .unwrap();
    assert_eq!(plugin.env().client_id, FIRST);
    let private = updates();
    assert_eq!(private.len(), 1);
    let private = private[&SECOND][1].action.as_ref().unwrap();
    rejected(private, FIRST, &mut plugin);
    ui.set_targets(SECOND, Default::default());
    rejected(second, SECOND, &mut plugin);
    assert_eq!(updates(), BTreeMap::from([(SECOND, vec![])]));
    ui.set_targets(SECOND, [Target::Session].into());
    assert_eq!(updates()[&SECOND].len(), 2);
    drop(plugin);

    test.bridge.remove_client(FIRST);
    test.settle(PLUGIN);
    assert!(updates().is_empty());
    let mut plugin = running.lock().unwrap();
    assert_eq!(plugin.env().owner_client_id, SECOND);
    rejected(first, FIRST, &mut plugin);
    second.dispatch(SECOND, &mut plugin, |_, _| Ok(())).unwrap();
    drop(plugin);
    test.bridge.remove_client(SECOND);
    test.settle(PLUGIN);
    rejected(private, SECOND, &mut running.lock().unwrap());
    let next = ClientId::for_attachment(SECOND.get(), AttachmentGeneration([3; 16]));
    test.bridge.add_client(next).unwrap();
    test.settle(PLUGIN);
    let rows = updates();
    assert_eq!(rows[&next].len(), 1);
    let mut plugin = running.lock().unwrap();
    rejected(second, next, &mut plugin);
    rejected(second, SECOND, &mut plugin);
    rows[&next][0]
        .action
        .as_ref()
        .unwrap()
        .dispatch(next, &mut plugin, |plugin, _| {
            assert_eq!(plugin.env().client_id, next);
            Ok(())
        })
        .unwrap();
    drop(plugin);
    test.bridge.unload_plugin(PLUGIN).unwrap();
}

#[test]
fn replacement_removal_and_id_reuse_never_revive_an_action() {
    let mut test = TestBridge::new();
    test.bridge.add_client(FIRST).unwrap();
    let context = test.peer_context(1, 1, "idle");
    test.load(context).unwrap();
    let running = instance(&test);
    let mut plugin = running.lock().unwrap();
    let put = |plugin: &RunningPlugin| {
        plugin.env().put_ui(button("id", Audience::Actor)).unwrap();
        test.bridge.ui.take_updates(&test.bridge.senders.session)[&FIRST][0]
            .action
            .clone()
            .unwrap()
    };
    let original = put(&plugin);
    assert_eq!(original.owner().client_id, Some(FIRST));
    let replacement = put(&plugin);
    rejected(&original, FIRST, &mut plugin);
    replacement
        .dispatch(FIRST, &mut plugin, |plugin, id| {
            assert!(plugin.env().remove_ui(id)?);
            Ok(())
        })
        .unwrap();
    rejected(&replacement, FIRST, &mut plugin);
    let latest = put(&plugin);
    rejected(&original, FIRST, &mut plugin);
    rejected(&replacement, FIRST, &mut plugin);
    latest.dispatch(FIRST, &mut plugin, |_, _| Ok(())).unwrap();
    // The loader uses mark_failed when Load fails after registration.
    plugin.mark_failed();
    rejected(&latest, FIRST, &mut plugin);
    assert!(plugin.env().put_ui(button("id", Audience::Actor)).is_err());
    assert!(test.bridge.ui.take_updates(&test.bridge.senders.session)[&FIRST].is_empty());
    drop(plugin);
    test.bridge.unload_plugin(PLUGIN).unwrap();
}

#[test]
fn reload_and_unload_invalidate_before_executor_cleanup() {
    let mut test = TestBridge::new();
    test.bridge.add_client(FIRST).unwrap();
    let context = test.peer_context(1, 1, "idle");
    test.load(context).unwrap();
    let ui = test.bridge.ui.clone();
    let session = test.bridge.senders.session.clone();
    let put = |plugin: &RunningPlugin| {
        plugin.env().put_ui(button("id", Audience::Actor)).unwrap();
        ui.take_updates(&session)[&FIRST][0].action.clone().unwrap()
    };
    let old = instance(&test);
    let original = put(&old.lock().unwrap());
    let release = test.hold_executor(PLUGIN);
    test.bridge.reload_plugin_with_id(PLUGIN).unwrap();
    rejected(&original, FIRST, &mut old.lock().unwrap());
    assert!(ui.take_updates(&session)[&FIRST].is_empty());
    release.send(()).unwrap();
    test.finish_reload(PLUGIN);

    let running = instance(&test);
    let replacement = put(&running.lock().unwrap());
    assert_ne!(original.owner().generation, replacement.owner().generation);
    rejected(&original, FIRST, &mut running.lock().unwrap());
    replacement
        .dispatch(FIRST, &mut running.lock().unwrap(), |_, _| Ok(()))
        .unwrap();
    let release = test.hold_executor(PLUGIN);
    test.bridge.unload_plugin(PLUGIN).unwrap();
    rejected(&replacement, FIRST, &mut running.lock().unwrap());
    assert!(ui.take_updates(&session)[&FIRST].is_empty());
    release.send(()).unwrap();
}
