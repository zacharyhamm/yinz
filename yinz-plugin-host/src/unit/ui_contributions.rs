use super::*;
use crate::{PaneId, PluginId, TerminalId};
use yinz_runtime::envs::SessionState;
use yinz_types::internal_ids::{AttachmentGeneration, TabId};

impl Registry {
    pub(crate) fn set_targets(&self, client: ClientId, targets: BTreeSet<Target>) {
        self.set_viewport(client, targets, "original");
    }

    pub(crate) fn set_viewport(&self, client: ClientId, targets: BTreeSet<Target>, tab: &str) {
        let state = self.0.lock().unwrap();
        if state.viewers.contains_key(&client) {
            let mut current = state.targets.read().clone();
            current.insert(
                client,
                StatusViewport {
                    targets,
                    tab_incarnation: tab.into(),
                },
            );
            state.targets.replace(current);
        }
    }

    // Observe the host rows through a synthetic renderer with an initially empty view.
    pub(crate) fn take_updates(&self, session: &SessionState) -> BTreeMap<ClientId, Vec<Row>> {
        let mut state = self.0.lock().unwrap();
        let clients: Vec<_> = state.viewers.keys().copied().collect();
        let mut updates = BTreeMap::new();
        for client in clients {
            if !session.owns_attachment(client) {
                continue;
            }
            let initial = !state.viewers[&client].views.contains_key(&0);
            if let Some(rows) = state.snapshot(client, 0)
                && !(initial && rows.is_empty())
            {
                updates.insert(client, state.viewers[&client].views[&0].rows.clone());
            }
        }
        updates
    }
}

const FIRST: ClientId = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
const SECOND: ClientId = ClientId::for_attachment(2, AttachmentGeneration([2; 16]));
const TAB: Target = Target::Tab(TabId::new(7));
const PANE: Target = Target::Pane(PaneId::Terminal(TerminalId::new(7)));

fn shared(ui: &Registry, id: u32) -> PluginEnv {
    let mut env = crate::test_env::test_env();
    env.ui = Some(ui.clone());
    env.client_id = FIRST;
    env.owner_client_id = FIRST;
    env.plugin_id = PluginId::new(id);
    env.generation = Some(u64::from(id));
    env.plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    env
}

fn item(id: &str, text: &str) -> Contribution {
    Contribution {
        id: id.into(),
        audience: Audience::All,
        target: Target::Session,
        priority: 0,
        text: text.into(),
        style: Style::Plain,
        actionable: false,
    }
}

#[test]
fn local_ids_are_independent_and_ties_ignore_insertion_and_replacement_order() {
    let ui = Registry::default();
    let first = shared(&ui, 1);
    let second = shared(&ui, 2);
    let updates = || ui.take_updates(&first.senders.session);
    ui.attach(FIRST);
    assert!(updates().is_empty());
    second.put_ui(item("same", "second")).unwrap();
    first.put_ui(item("same", "first")).unwrap();
    first.put_ui(item("a", "earlier")).unwrap();
    second
        .put_ui(Contribution {
            priority: i16::MAX,
            style: Style::Warning,
            ..item("z", "highest")
        })
        .unwrap();
    let texts = || {
        updates()[&FIRST]
            .iter()
            .map(|row| row.text.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(), ["highest", "earlier", "first", "second"]);
    first.put_ui(item("same", "changed")).unwrap();
    assert_eq!(texts(), ["highest", "earlier", "changed", "second"]);
    first.put_ui(item("same", "changed")).unwrap();
    assert!(updates().is_empty());
    assert!(first.remove_ui("same").unwrap());
    assert!(!first.remove_ui("same").unwrap());
    assert_eq!(texts(), ["highest", "earlier", "second"]);
    assert!(second.remove_ui("same").unwrap());
    assert_eq!(texts(), ["highest", "earlier"]);
}

#[test]
fn updates_include_clients_losing_visibility_and_skip_unchanged_views() {
    let ui = Registry::default();
    let mut env = shared(&ui, 1);
    let updates = || ui.take_updates(&env.senders.session);
    ui.attach(FIRST);
    ui.attach(SECOND);
    ui.set_targets(FIRST, [Target::Session, TAB].into());
    ui.set_targets(SECOND, [Target::Session, TAB, PANE].into());
    env.client_id = SECOND;
    let put = |audience, target| {
        env.put_ui(Contribution {
            audience,
            target,
            style: Style::Emphasis,
            ..item("count", "42")
        })
        .unwrap()
    };
    put(Audience::All, PANE);
    let rows = updates();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[&SECOND][0].style, Style::Emphasis);
    assert_eq!(rows[&SECOND][0].target, PANE);
    put(Audience::All, TAB);
    // The second client still sees the same text and style. Target is private.
    assert_eq!(updates().keys().copied().collect::<Vec<_>>(), [FIRST]);
    put(Audience::Actor, TAB);
    assert_eq!(updates(), BTreeMap::from([(FIRST, vec![])]));
    ui.set_targets(SECOND, [PANE].into());
    assert_eq!(updates(), BTreeMap::from([(SECOND, vec![])]));
    ui.set_targets(SECOND, [TAB].into());
    assert_eq!(updates()[&SECOND].len(), 1);
    ui.detach(SECOND);
    ui.set_targets(SECOND, [TAB].into());
    assert!(updates().is_empty());
    assert!(env.put_ui(item("stale", "no")).is_err());
    ui.attach(SECOND);
    ui.set_targets(SECOND, [TAB].into());
    assert!(updates().is_empty());
}

#[test]
fn invalid_targets_controls_and_oversize_replacements_preserve_the_original() {
    let ui = Registry::default();
    ui.attach(FIRST);
    ui.attach(SECOND);
    ui.set_targets(SECOND, [PANE].into());
    let env = shared(&ui, 1);
    let id = "i".repeat(MAX_ID_BYTES);
    let text = "é".repeat(MAX_TEXT_BYTES / 2);
    env.put_ui(item(&id, &text)).unwrap();
    assert_eq!(
        &*ui.take_updates(&env.senders.session)[&FIRST][0].text,
        text
    );
    for bad in [
        "",
        "  ",
        "x\r",
        "a\nb",
        "t\t",
        "\x1b[0m",
        "a\u{7f}",
        "a\u{9b}",
        "a\u{202e}",
        "a\u{2028}",
    ] {
        assert!(env.put_ui(item(bad, "ok")).is_err());
        assert!(env.remove_ui(bad).is_err());
        assert!(env.put_ui(item(&id, bad)).is_err());
    }
    assert!(env.put_ui(item(&format!("{id}x"), "ok")).is_err());
    assert!(env.put_ui(item(&id, &format!("{text}x"))).is_err());
    for target in [TAB, PANE] {
        assert!(env
            .put_ui(Contribution {
                target,
                ..item(&id, "bad")
            })
            .is_err());
    }
    assert!(ui.take_updates(&env.senders.session).is_empty());
    assert!(env.remove_ui(&id).unwrap());
}

#[test]
fn quotas_allow_replacement_and_reclaim_retired_entries() {
    let ui = Registry::default();
    ui.attach(FIRST);
    let first = shared(&ui, 1);
    for slot in 0..MAX_TOTAL {
        let env = shared(&ui, (slot / MAX_PER_OWNER + 1) as u32);
        env.put_ui(item(&slot.to_string(), "ok")).unwrap();
        if slot == MAX_PER_OWNER - 1 {
            assert!(first.put_ui(item("extra", "over owner")).is_err());
        }
    }
    let other = shared(&ui, 1000);
    assert!(other.put_ui(item("extra", "over session")).is_err());
    other.subscribe_status().unwrap();
    assert_eq!(other.status_snapshot(FIRST).unwrap().len(), MAX_TOTAL);
    first.put_ui(item("0", "replace")).unwrap();
    assert!(first.remove_ui("0").unwrap());
    other.put_ui(item("extra", "fits")).unwrap();
    first.retire_services();
    other.put_ui(item("next", "fits")).unwrap();
    assert!(first.put_ui(item("0", "retired")).is_err());
}

#[test]
fn per_client_instances_cannot_publish_or_remove_for_other_attachments() {
    let ui = Registry::default();
    let mut env = crate::test_env::test_env();
    env.owner_client_id = FIRST;
    env.client_id = FIRST;
    let private = || Contribution {
        audience: Audience::Actor,
        ..item("id", "private")
    };
    ui.attach(FIRST);
    ui.attach(SECOND);
    assert!(env.put_ui(private()).is_err());
    env.ui = Some(ui.clone());
    assert!(env.put_ui(private()).is_err());
    env.generation = Some(1);
    assert!(env.put_ui(item("id", "all")).is_err());
    env.put_ui(private()).unwrap();
    let updates = ui.take_updates(&env.senders.session);
    assert_eq!(updates.keys().copied().collect::<Vec<_>>(), [FIRST]);
    env.client_id = SECOND;
    assert!(env.put_ui(private()).is_err());
    assert!(env.remove_ui("id").is_err());
    env.client_id = FIRST;
    env.senders
        .session
        .register_attachment(ClientId::for_attachment(1, AttachmentGeneration([3; 16])));
    assert!(env.put_ui(private()).is_err());
    ui.detach(FIRST);
    assert!(ui.0.lock().unwrap().entries.is_empty());
}

#[test]
fn status_segment_views_are_independent_bounded_and_revision_scoped() {
    use crate::yinz_exports::run_plugin_command;
    use yinz_types::data::{EventType, PermissionType::*, PluginCommand as C};

    let ui = Registry::default();
    ui.attach(FIRST);
    ui.attach(SECOND);
    let mut publisher = shared(&ui, 1);
    let mut renderer = shared(&ui, 2);
    let mut late = shared(&ui, 3);
    let subscribe = || C::Subscribe([EventType::StatusSegments].into());
    let put = |actionable| {
        C::PutStatusSegment(Contribution {
            actionable,
            ..item("secret-id", "ready")
        })
    };
    let activate = |token: &str| C::ActivateStatusSegment(token.into());
    publisher.set_permissions([PublishStatusSegments].into());
    renderer.set_permissions([ActivateStatusSegments].into());
    assert!(run_plugin_command(&mut renderer, subscribe()).is_err());
    assert!(run_plugin_command(&mut renderer, put(true)).is_err());
    assert!(run_plugin_command(&mut publisher, subscribe()).is_err());
    renderer.set_permissions([ViewStatusSegments, ActivateStatusSegments].into());
    run_plugin_command(&mut renderer, subscribe()).unwrap();
    assert_eq!(renderer.status_snapshot(FIRST), Some(vec![]));
    assert!(renderer.status_snapshot(FIRST).is_none());
    run_plugin_command(&mut publisher, put(false)).unwrap();
    assert_eq!(renderer.status_snapshot(FIRST).unwrap()[0].handle, None);
    run_plugin_command(&mut publisher, put(false)).unwrap();
    assert!(renderer.status_snapshot(FIRST).is_none());
    run_plugin_command(&mut publisher, put(true)).unwrap();
    let token = |env: &PluginEnv, client| {
        env.status_snapshot(client).unwrap()[0]
            .handle
            .clone()
            .unwrap()
    };
    let first = token(&renderer, FIRST);
    let second = token(&renderer, SECOND);
    assert_ne!(first, second);
    assert!(!first.contains("secret-id"));
    assert!(run_plugin_command(&mut renderer, activate(&second)).is_err());
    late.set_permissions([ViewStatusSegments].into());
    run_plugin_command(&mut late, subscribe()).unwrap();
    let other = token(&late, FIRST);
    assert_ne!(first, other);
    assert!(run_plugin_command(&mut renderer, activate(&other)).is_err());
    assert!(run_plugin_command(&mut late, activate(&other)).is_err());
    for _ in 0..2 {
        run_plugin_command(&mut renderer, activate(&first)).unwrap();
    }
    run_plugin_command(&mut publisher, put(true)).unwrap();
    assert!(run_plugin_command(&mut renderer, activate(&first)).is_err());
    let next = token(&renderer, FIRST);
    assert_ne!(first, next);
    run_plugin_command(
        &mut renderer,
        C::Unsubscribe([EventType::StatusSegments].into()),
    )
    .unwrap();
    assert!(run_plugin_command(&mut renderer, activate(&next)).is_err());
    run_plugin_command(&mut renderer, subscribe()).unwrap();
    let live = token(&renderer, FIRST);
    assert_ne!(next, live);
    ui.detach(FIRST);
    let replacement = ClientId::for_attachment(FIRST.get(), AttachmentGeneration([4; 16]));
    ui.attach(replacement);
    renderer.client_id = replacement;
    assert_ne!(live, token(&renderer, replacement));
    assert!(run_plugin_command(&mut renderer, activate(&live)).is_err());
    run_plugin_command(&mut publisher, C::RemoveStatusSegment("secret-id".into())).unwrap_err();
    publisher.client_id = SECOND;
    run_plugin_command(&mut publisher, C::RemoveStatusSegment("secret-id".into())).unwrap();
    assert_eq!(renderer.status_snapshot(replacement), Some(vec![]));
}

use yinz_types::data::{
    ContextMenuContext, ContextMenuEntry, EventType, MenuPaneType, PermissionType, PluginTag,
};
use yinz_types::input::layout::RunPluginLocation;

fn publisher(ui: &Registry, id: u32) -> PluginEnv {
    let mut env = shared(ui, id);
    env.set_permissions([PermissionType::PublishContextMenuEntries].into());
    env.subscriptions
        .lock()
        .unwrap()
        .insert(EventType::ContextMenuEntryActivated);
    env
}

fn menu_entry(label: &str) -> ContextMenuEntry {
    ContextMenuEntry {
        id: "0".into(),
        label: label.into(),
        priority: 0,
        audience: Audience::All,
        pane_type: Some(MenuPaneType::Terminal),
        has_selection: Some(true),
    }
}

fn builtin(ui: &Registry) -> PluginEnv {
    let mut env = shared(ui, 100);
    env.plugin_config.location = RunPluginLocation::Yinz(PluginTag::new("context-menu"));
    env
}

fn click(id: u64) -> ContextMenuContext {
    ContextMenuContext {
        request_id: ContextMenuRequestId::new(id),
        client_id: FIRST,
        pane_id: PaneId::Terminal(TerminalId::new(7)),
        selected_text: Some("private".into()),
        ..Default::default()
    }
}

#[test]
fn context_menu_bounds_permissions_and_custom_hook_isolation() {
    use crate::yinz_exports::run_plugin_command;
    use yinz_types::data::PluginCommand as C;
    let ui = Registry::default();
    ui.attach(FIRST);
    let mut env = shared(&ui, 1);
    let put = || C::PutContextMenuEntry(menu_entry("Share"));
    assert!(run_plugin_command(&mut env, put()).is_err());
    assert!(run_plugin_command(&mut env, C::RemoveContextMenuEntry("0".into())).is_err());
    let subscribe = || C::Subscribe([EventType::ContextMenuEntryActivated].into());
    assert!(run_plugin_command(&mut env, subscribe()).is_err());
    env.set_permissions([PermissionType::PublishContextMenuEntries].into());
    run_plugin_command(&mut env, subscribe()).unwrap();
    run_plugin_command(&mut env, put()).unwrap();
    for invalid in [" ", "line\nbreak", "\u{202e}spoof", &"x".repeat(129)] {
        assert!(env.put_menu_entry(menu_entry(invalid)).is_err());
    }
    let mut custom = shared(&ui, 2);
    custom.set_permissions([PermissionType::RunActionsAsUser].into());
    let mut context = click(1);
    custom.prepare_menu(&mut context).unwrap();
    assert!(context.items.is_empty());
    let answer = || C::SetContextMenu {
        request_id: context.request_id,
        items: vec![],
    };
    run_plugin_command(&mut custom, answer()).unwrap();
    let mut other = shared(&ui, 3);
    other.set_permissions([PermissionType::RunActionsAsUser].into());
    assert!(run_plugin_command(&mut other, answer()).is_err());

    for owner in 1..=8 {
        let env = publisher(&ui, owner);
        let put = |n: usize| {
            env.put_menu_entry(ContextMenuEntry {
                id: n.to_string(),
                ..menu_entry("Menu")
            })
        };
        for n in 0..16 {
            put(n).unwrap();
        }
        assert!(put(16).is_err());
        put(0).unwrap();
    }
    assert!(publisher(&ui, 9)
        .put_menu_entry(menu_entry("Overflow"))
        .is_err());
    run_plugin_command(&mut env, C::RemoveContextMenuEntry("0".into())).unwrap();
    publisher(&ui, 9)
        .put_menu_entry(menu_entry("Room"))
        .unwrap();
}

#[test]
fn context_menu_duplicate_labels_keep_public_publisher_ids_when_clipped() {
    use yinz_panes::ui::context_menu::context_menu_layout;
    use yinz_types::pane_size::Size;
    use yinz_types::position::Position;

    let ui = Registry::default();
    ui.attach(FIRST);
    let label = "Share".repeat(20);
    let first = publisher(&ui, 12);
    let second = publisher(&ui, 13);
    first.put_menu_entry(menu_entry(&label)).unwrap();
    second.put_menu_entry(menu_entry(&label)).unwrap();
    let hook = builtin(&ui);
    let mut context = click(1);
    hook.prepare_menu(&mut context).unwrap();
    let layout = context_menu_layout(
        &context.items,
        Position::new(0, 0),
        Size { cols: 13, rows: 6 }.into(),
        None,
    );
    assert_eq!(layout.rows[0].label, "#12 Share");
    assert_eq!(layout.rows[1].label, "#13 Share");
    second.remove_menu_entry("0").unwrap();
    let mut updated = click(2);
    hook.prepare_menu(&mut updated).unwrap();
    assert_eq!(updated.items[0].label, label);
}

#[test]
fn context_menu_conditions_handles_and_once_only_owner_delivery() {
    let ui = Registry::default();
    ui.attach(FIRST);
    ui.attach(SECOND);
    ui.set_targets(FIRST, [PANE].into());
    let hook = builtin(&ui);
    let first = publisher(&ui, 1);
    let second = publisher(&ui, 2);
    first.put_menu_entry(menu_entry("First")).unwrap();
    second
        .put_menu_entry(ContextMenuEntry {
            priority: 5,
            audience: Audience::Actor,
            ..menu_entry("Second")
        })
        .unwrap();
    let mut empty = click(1);
    empty.selected_text = None;
    hook.prepare_menu(&mut empty).unwrap();
    assert!(empty.items.is_empty());
    let mut plugin = click(2);
    plugin.pane_id = PaneId::Plugin(PluginId::new(7));
    hook.prepare_menu(&mut plugin).unwrap();
    assert!(plugin.items.is_empty());
    let mut context = click(3);
    hook.prepare_menu(&mut context).unwrap();
    let mut peer = builtin(&ui);
    peer.client_id = SECOND;
    let mut peer_context = click(4);
    peer_context.client_id = SECOND;
    peer.prepare_menu(&mut peer_context).unwrap();
    assert_eq!(peer_context.items.len(), 1);
    assert_eq!(peer_context.items[0].label, "First");
    assert_ne!(peer_context.items[0].published, context.items[1].published);
    let rows = &context.items;
    assert_eq!(
        rows.iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        ["Second", "First"]
    );
    assert!(rows
        .iter()
        .all(|row| row.id.is_none() && row.context.is_empty() && row.actions.is_empty()));
    assert_ne!(rows[0].published, rows[1].published);
    let live = Arc::new(());
    let request = context.request_id;
    let pane = context.pane_id;
    let choose = |client, id, target, index: usize| {
        ui.choose_menu_entry(
            client,
            id,
            target,
            rows[index].published.as_ref().unwrap(),
            Arc::downgrade(&live),
        )
    };
    assert!(choose(SECOND, request, pane, 0).is_none());
    assert!(choose(FIRST, empty.request_id, pane, 0).is_none());
    assert!(choose(FIRST, request, plugin.pane_id, 0).is_none());
    let choice = choose(FIRST, request, pane, 0).unwrap();
    assert_eq!(choice.owner().plugin_id, second.plugin_id);
    assert!(choose(FIRST, request, pane, 1).is_none());
    assert!(!first.admit_menu_choice("0", request));
    assert!(second.admit_menu_choice("0", request));
    assert!(!second.admit_menu_choice("0", request));
}

#[test]
fn context_menu_queued_choices_recheck_current_state() {
    for change in [
        "remove",
        "replace",
        "retire",
        "detach",
        "permission",
        "target",
        "supersede",
        "close",
    ] {
        let ui = Registry::default();
        ui.attach(FIRST);
        ui.set_targets(FIRST, [PANE].into());
        let hook = builtin(&ui);
        let mut env = publisher(&ui, 1);
        env.put_menu_entry(menu_entry("First")).unwrap();
        let mut context = click(1);
        hook.prepare_menu(&mut context).unwrap();
        let live = Arc::new(());
        let request = context.request_id;
        ui.choose_menu_entry(
            FIRST,
            request,
            context.pane_id,
            context.items[0].published.as_ref().unwrap(),
            Arc::downgrade(&live),
        )
        .unwrap();
        match change {
            "remove" => env.remove_menu_entry("0").unwrap(),
            "replace" => env.put_menu_entry(menu_entry("First")).unwrap(),
            "retire" => {
                ui.retire(1);
            },
            "detach" => {
                ui.detach(FIRST);
                ui.attach(FIRST);
            },
            "permission" => env.set_permissions([].into()),
            "target" => ui.set_targets(FIRST, [Target::Session].into()),
            "supersede" => hook.prepare_menu(&mut click(2)).unwrap(),
            "close" => drop(live),
            _ => unreachable!(),
        }
        assert!(!env.admit_menu_choice("0", request), "{change}");
    }
}
