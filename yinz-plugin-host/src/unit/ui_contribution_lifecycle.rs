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

#[test]
fn status_segment_tab_reuse_does_not_restore_rows_or_queued_actions() {
    let mut test = TestBridge::new();
    test.bridge.add_client(FIRST).unwrap();
    let running = load_shared(&mut test, "idle");
    let ui = &test.bridge.ui;
    let session = &test.bridge.senders.session;
    let tab = Target::Tab(TabId::new(1));
    ui.set_targets(FIRST, [tab].into());
    let mut plugin = running.lock().unwrap();
    let publish = || Contribution {
        target: tab,
        ..button("id", Audience::All)
    };
    plugin.env().put_ui(publish()).unwrap();
    let action = ui.take_updates(session)[&FIRST][0].action.clone().unwrap();
    plugin.env().subscribe_status().unwrap();
    let handle = plugin.env().status_snapshot(FIRST).unwrap()[0]
        .handle
        .clone()
        .unwrap();

    // A temporary switch hides the row but leaves the original tab live.
    ui.set_targets(FIRST, [Target::Session].into());
    rejected(&action, FIRST, &mut plugin);
    assert!(ui.take_updates(session)[&FIRST].is_empty());
    ui.set_targets(FIRST, [tab].into());
    assert_eq!(ui.take_updates(session)[&FIRST].len(), 1);
    action.dispatch(FIRST, &mut plugin, |_, _| Ok(())).unwrap();

    // A renderer may still have its old handle when close and reopen coalesce.
    ui.set_viewport(FIRST, [tab].into(), "replacement");
    assert!(plugin.env().activate_status(&handle).is_err());
    rejected(&action, FIRST, &mut plugin);
    assert_eq!(plugin.env().status_snapshot(FIRST), Some(vec![]));
    plugin.env().put_ui(publish()).unwrap();
    let fresh = plugin.env().status_snapshot(FIRST).unwrap();
    assert_ne!(fresh[0].handle.as_ref(), Some(&handle));
    rejected(&action, FIRST, &mut plugin);
    drop(plugin);
    test.bridge.unload_plugin(PLUGIN).unwrap();
}

#[test]
fn status_segment_rejected_put_notifies_while_unload_cleanup_is_held() {
    let mut test = TestBridge::new();
    test.bridge.add_client(FIRST).unwrap();
    let retiring = load_shared(&mut test, "idle");
    retiring
        .lock()
        .unwrap()
        .env()
        .put_ui(button("old", Audience::All))
        .unwrap();
    let other = PluginId::new(2);
    let context = test.peer_context(2, 1, "idle");
    test.load(context).unwrap();
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(other, Some(FIRST))
        .unwrap();
    let plugin = running.lock().unwrap();
    let env = plugin.env();
    for index in 0..64 {
        env.put_ui(button(&index.to_string(), Audience::Actor))
            .unwrap();
    }
    env.subscribe_status().unwrap();
    assert_eq!(env.status_snapshot(FIRST).unwrap().len(), 65);
    let notifications = test.receiver::<PluginInstruction>();
    notifications.try_iter().for_each(drop);
    let release = test.hold_executor(PLUGIN);
    test.bridge.unload_plugin(PLUGIN).unwrap();
    let error = env.put_ui(button("overflow", Audience::Actor)).unwrap_err();
    assert!(error.to_string().contains("plugin UI contribution limit"));
    // No executor cleanup or other publication can supply the missing wakeup.
    assert!(notifications
        .try_iter()
        .any(|(message, _)| matches!(message, PluginInstruction::StatusSegmentsChanged)));
    let rows = env.status_snapshot(FIRST).unwrap();
    assert_eq!(rows.len(), 64);
    assert!(rows.iter().all(|row| row.text != "old"));
    release.send(()).unwrap();
    drop(plugin);
    test.bridge.unload_plugin(other).unwrap();
}

#[test]
fn status_segment_rechecks_visibility_and_attachment_during_peer_retirement() {
    check_peer_retirement(false);
    check_peer_retirement(true);
}

fn check_peer_retirement(detach: bool) {
    use crate::plugin_process::source_observation::{observe, Phase};
    let mut test = TestBridge::new();
    let session = test.bridge.senders.session.clone();
    session.register_attachment(FIRST);
    session.register_attachment(SECOND);
    test.bridge.add_client(FIRST).unwrap();
    test.bridge.add_client(SECOND).unwrap();
    let ui = test.bridge.ui.clone();
    let tab = Target::Tab(TabId::new(1));
    ui.set_targets(FIRST, [tab].into());

    // Invalidate the actor on the actual RetireClient write, before its reply is
    // processed. Accumulate partial writes so the trigger is independent of framing.
    let path = test._dirs[0]
        .path()
        .canonicalize()
        .unwrap()
        .join("peer-1/size/plugin.kdl");
    let writes = Arc::new(Mutex::new(Vec::new()));
    let captured = writes.clone();
    let switch = ui.clone();
    let attachments = session.clone();
    let _guard = observe(&path, move |_, phase| {
        if let Phase::Ready(runtime) = phase {
            let captured = captured.clone();
            let switch = switch.clone();
            let attachments = attachments.clone();
            runtime.trace_wire(move |write, bytes| {
                if write {
                    let mut wire = captured.lock().unwrap();
                    wire.extend_from_slice(bytes);
                    if String::from_utf8_lossy(&wire).contains("\"RetireClient\"") {
                        if detach {
                            attachments.retire_attachment(FIRST);
                        } else {
                            switch.set_targets(FIRST, [Target::Tab(TabId::new(2))].into());
                        }
                    }
                }
            });
        }
    });
    let running = load_shared(&mut test, "size");
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
    test.bridge
        .resize_plugin(PLUGIN, 80, 10, shutdown.clone())
        .unwrap();
    test.settle(PLUGIN);
    assert!(frames_by_client(&mut test, PLUGIN)
        .iter()
        .any(|(client, _)| *client == SECOND));
    {
        let mut plugin = running.lock().unwrap();
        let env = plugin.env_mut();
        env.set_permissions([PermissionType::PublishStatusSegments].into());
        env.subscriptions
            .lock()
            .unwrap()
            .insert(EventType::StatusSegmentActivated);
        env.put_ui(Contribution {
            target: tab,
            ..button("id", Audience::All)
        })
        .unwrap();
    }
    let action = ui.take_updates(&session)[&FIRST][0].action.clone().unwrap();
    let delivered =
        || String::from_utf8_lossy(&writes.lock().unwrap()).contains("StatusSegmentActivated");
    test.bridge
        .activate_ui_action(action.clone(), shutdown.clone());
    test.settle(PLUGIN);
    assert!(delivered());
    writes.lock().unwrap().clear();
    let release = test.hold_executor(PLUGIN);
    test.bridge.activate_ui_action(action, shutdown);
    session.retire_attachment(SECOND);
    test.bridge.remove_client(SECOND);
    release.send(()).unwrap();
    test.settle(PLUGIN);
    if detach {
        assert!(!session.owns_attachment(FIRST));
    } else {
        assert!(ui.take_updates(&session)[&FIRST].is_empty());
    }
    assert!(!delivered());
    test.bridge.unload_plugin(PLUGIN).unwrap();
}

#[test]
fn context_menu_snapshot_does_not_wait_for_busy_publisher_and_reload_expires_choice() {
    use yinz_types::data::{ContextMenuContext, ContextMenuEntry};
    use yinz_types::input::layout::RunPluginLocation;
    use yinz_types::pane_id::PaneId;
    // Saturate the general pool with one publisher before loading the builtin.
    let mut test = TEST_EXECUTOR_THREADS.with(|threads| {
        let previous = threads.replace(1);
        let test = TestBridge::new();
        threads.set(previous);
        test
    });
    test.bridge.worker_image = Some(
        crate::plugin_authoring::worker::pin_server_executable()
            .unwrap()
            .into_test_companion(),
    );
    test.bridge.add_client(FIRST).unwrap();
    let context = test.peer_context(1, 1, "idle");
    test.load(context).unwrap();
    let ui = test.bridge.ui.clone();
    let pane = PaneId::Plugin(PLUGIN);
    ui.set_targets(FIRST, [Target::Pane(pane)].into());
    let (hook, _) = test
        .bridge
        .load_plugin(
            &Some(RunPlugin {
                location: RunPluginLocation::Yinz(PluginTag::new("context-menu")),
                ..Default::default()
            }),
            None,
            Size { rows: 1, cols: 80 },
            None,
            false,
            Some(FIRST),
            shown(),
        )
        .unwrap();
    test.finish_reload(hook);
    let old = instance(&test);
    let publish = |plugin: &mut RunningPlugin| {
        plugin
            .env_mut()
            .set_permissions([PermissionType::PublishContextMenuEntries].into());
        plugin
            .env()
            .put_menu_entry(ContextMenuEntry {
                id: "id".into(),
                label: "Action".into(),
                priority: 0,
                audience: Audience::Actor,
                pane_type: None,
                has_selection: None,
            })
            .unwrap();
    };
    publish(&mut old.lock().unwrap());
    let release = test.hold_executor(PLUGIN);
    let request = yinz_types::internal_ids::ContextMenuRequestId::new(1);
    let mut bus = crate::Bus::new(vec![], None, None, None, None, None, None, None);
    bus.senders = test.bridge.senders.clone();
    {
        // Neither the executor nor the guest lock is available. Require the
        // actual directed answer before releasing either, without a timing race.
        let _busy = old.lock().unwrap();
        crate::request_context_menu(
            ContextMenuContext {
                request_id: request,
                pane_id: pane,
                client_id: FIRST,
                ..Default::default()
            },
            FIRST,
            &Default::default(),
            &Default::default(),
            &mut test.bridge,
            &Default::default(),
            &bus,
            &tokio::sync::mpsc::channel(1).0,
        );
        test.settle(hook);
    }
    let items = test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .find_map(|(msg, _)| match msg {
            ScreenInstruction::SetContextMenu {
                request_id,
                plugin_id: Some(id),
                client_id,
                items,
            } if (request_id, id, client_id) == (request, hook, FIRST) => Some(items),
            _ => None,
        })
        .expect("builtin answered before the publisher resumed");
    assert_eq!(items[0].label, "Action");
    let live = Arc::new(());
    let choice = ui
        .choose_menu_entry(
            FIRST,
            request,
            pane,
            items[0].published.as_ref().unwrap(),
            Arc::downgrade(&live),
        )
        .unwrap();
    choice
        .dispatch(FIRST, &mut old.lock().unwrap(), |_, _| Ok(()))
        .unwrap();
    test.bridge.reload_plugin_with_id(PLUGIN).unwrap();
    rejected(&choice, FIRST, &mut old.lock().unwrap());
    release.send(()).unwrap();
    test.finish_reload(PLUGIN);
    let new = instance(&test);
    publish(&mut new.lock().unwrap());
    rejected(&choice, FIRST, &mut new.lock().unwrap());
    test.bridge.unload_plugin(PLUGIN).unwrap();
    test.bridge.unload_plugin(hook).unwrap();
}
