use crate::{decode_command, validate_command_native_metadata as validate};
use serde_json::{json, Value};
use std::mem;
use yinz_types::{
    agent::{
        control::PromptObservation,
        tracking::{AgentTrackingHandoff, EventTrackingHandoff, ObservedAgentTurn},
        AgentInfo, AgentSource, AgentState,
    },
    data::{
        CommandOrPlugin, ContextMenuItem, HeldTerminal, InputLayer, InputMode, LayerBinding,
        PluginCommand, RemotePaneHandoff, WarpedPane, WarpedTab,
    },
    input::{
        actions::Action,
        command::{OpenFilePayload, OriginatingPlugin, RunCommand, RunCommandAction},
        layout::{FloatingPaneLayout, LayoutConstraint, Run, TabLayoutInfo, TiledPaneLayout},
    },
    internal_ids::{AttachmentGeneration, ClientId, ContextMenuRequestId, PluginId, TabPosition},
    keys::{BareKey, KeyWithModifier},
    units::SignedUnixMillis,
};

pub(super) const CLIENT: ClientId = ClientId::new(7);
pub(super) const ATTACHED: ClientId = ClientId::for_attachment(7, AttachmentGeneration([12; 16]));
const ORIGIN_FIELD: &str = ".originating_plugin.client_id";

fn assert_rejected(command: &PluginCommand, path: &str) {
    let reason = if path.ends_with(".client_id") {
        "attachment generation is native-only"
    } else {
        "field is native-only"
    };
    assert_eq!(
        validate(command).unwrap_err().to_string(),
        format!("{path}: {reason}")
    );
}

fn assert_origin_pair(path: &str, command: impl Fn(ClientId) -> PluginCommand) {
    assert_rejected(&command(ATTACHED), &format!("{path}{ORIGIN_FIELD}"));
    validate(&command(CLIENT)).unwrap();
}

fn wire_round_trip(command: &PluginCommand) -> Value {
    validate(command).unwrap();
    let wire = serde_json::to_value(command).unwrap();
    let decoded = decode_command(wire.clone()).unwrap();
    assert_eq!(&decoded, command);
    validate(&decoded).unwrap();
    wire
}

fn origin(client_id: ClientId) -> OriginatingPlugin {
    OriginatingPlugin {
        generation: Some(29),
        plugin_id: PluginId::new(17),
        client_id,
        context: [("tag".into(), "example".into())].into(),
    }
}

fn action_command(client_id: ClientId) -> RunCommandAction {
    RunCommandAction {
        command: "/usr/bin/true".into(),
        originating_plugin: Some(origin(client_id)),
        ..Default::default()
    }
}

fn native_command(client_id: ClientId) -> RunCommand {
    action_command(client_id).into()
}

pub(super) fn run_action(action: Action) -> PluginCommand {
    PluginCommand::RunAction(action, Default::default())
}

pub(super) fn run(client_id: ClientId) -> Action {
    Action::Run {
        command: action_command(client_id),
        near_current_pane: false,
        no_focus: false,
    }
}

pub(super) fn skip_confirm(action: Action) -> Action {
    Action::SkipConfirm {
        action: Box::new(action),
    }
}

#[test]
fn input_layers_round_trip_and_default_to_passing_keys_through() {
    assert_eq!(
        wire_round_trip(&PluginCommand::SetInputLayer { layer: None }),
        json!({"SetInputLayer":{"layer":null}})
    );
    let layer = |swallow_unmatched| PluginCommand::SetInputLayer {
        layer: Some(InputLayer {
            bindings: vec![
                LayerBinding {
                    keys: vec![KeyWithModifier::new(BareKey::Char('j')).with_ctrl_modifier()],
                    actions: vec![Action::CloseFocus],
                },
                LayerBinding {
                    keys: vec![KeyWithModifier::new(BareKey::Esc)],
                    actions: vec![],
                },
            ],
            swallow_unmatched,
        }),
    };
    let bindings = json!([
        {"keys":[{"bare_key":{"Char":"j"},"key_modifiers":["Ctrl"]}],"actions":["CloseFocus"]},
        {"keys":[{"bare_key":"Esc","key_modifiers":[]}],"actions":[]}
    ]);
    assert_eq!(
        wire_round_trip(&layer(true)),
        json!({"SetInputLayer":{"layer":{"bindings":bindings,"swallow_unmatched":true}}})
    );
    let defaulted = json!({"SetInputLayer":{"layer":{"bindings":bindings}}});
    assert_eq!(decode_command(defaulted).unwrap(), layer(false));
}

#[test]
fn timezone_selectors_reject_attachment_generations_and_keep_numeric_wire() {
    let timezone = |client_id| PluginCommand::GetClientTimezone { client_id };
    assert_rejected(&timezone(Some(ATTACHED)), "GetClientTimezone.client_id");
    assert_eq!(
        wire_round_trip(&timezone(Some(CLIENT))),
        json!({"GetClientTimezone":{"client_id":7}})
    );
    assert_eq!(
        wire_round_trip(&timezone(None)),
        json!({"GetClientTimezone":{}})
    );

    let offset = |client_id, timezone| PluginCommand::GetLocalUtcOffset {
        epoch_ms: SignedUnixMillis::new(-12_345),
        client_id,
        timezone,
    };
    assert_rejected(&offset(Some(ATTACHED), None), "GetLocalUtcOffset.client_id");
    assert_eq!(
        wire_round_trip(&offset(Some(CLIENT), None)),
        json!({"GetLocalUtcOffset":{"client_id":7,"epoch_ms":-12345}})
    );
    assert_eq!(
        wire_round_trip(&offset(None, None)),
        json!({"GetLocalUtcOffset":{"epoch_ms":-12345}})
    );
    assert_eq!(
        wire_round_trip(&offset(None, Some("UTC".into()))),
        json!({"GetLocalUtcOffset":{"epoch_ms":-12345,"timezone":"UTC"}})
    );
}

#[test]
fn run_and_edit_file_origins() {
    assert_origin_pair("RunAction[0].Run.command", |client| run_action(run(client)));
    assert_origin_pair("RunAction[0].EditFile.payload", |client| {
        run_action(Action::EditFile {
            payload: OpenFilePayload::new("notes.txt".into(), Some(2), None)
                .with_originating_plugin(origin(client)),
            direction: None,
            floating: false,
            in_place: false,
            close_replaced_pane: false,
            start_suppressed: false,
            placement: Default::default(),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        })
    });
    let wire = wire_round_trip(&run_action(run(CLIENT)));
    assert_eq!(
        wire["RunAction"][0]["Run"]["command"]["originating_plugin"],
        json!({
            "generation":29,"plugin_id":17,"client_id":7,"context":{"tag":"example"}
        })
    );
}

#[test]
fn optional_pane_commands() {
    type PaneAction = fn(Option<RunCommandAction>) -> Action;
    let panes: [(&str, PaneAction); 5] = [
        ("NewBlockingPane", |command| Action::NewBlockingPane {
            command,
            placement: Default::default(),
            pane_name: None,
            unblock_condition: None,
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        }),
        ("NewFloatingPane", |command| Action::NewFloatingPane {
            command,
            pane_name: None,
            placement: Default::default(),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        }),
        ("NewTiledPane", |command| Action::NewTiledPane {
            command,
            direction: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            borderless: None,
            tab_id: None,
        }),
        ("NewInPlacePane", |command| Action::NewInPlacePane {
            command,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            pane_id_to_replace: None,
            close_replaced_pane: false,
            tab_id: None,
        }),
        ("NewStackedPane", |command| Action::NewStackedPane {
            command,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        }),
    ];
    for (variant, pane) in panes {
        assert_origin_pair(&format!("RunAction[0].{variant}.command"), |client| {
            run_action(pane(Some(action_command(client))))
        });
        validate(&run_action(pane(None))).unwrap();
    }
}

#[test]
fn later_initial_pane_command() {
    assert_origin_pair("RunAction[0].NewTab.initial_panes[1].Command", |client| {
        let mut action = new_tab(None);
        let Action::NewTab { initial_panes, .. } = &mut action else {
            unreachable!()
        };
        *initial_panes = Some(vec![
            CommandOrPlugin::Command(action_command(CLIENT)),
            CommandOrPlugin::Command(action_command(client)),
        ]);
        run_action(action)
    });
}

#[test]
fn repeated_skip_confirm_and_later_command_container_actions() {
    let nested = |client| skip_confirm(skip_confirm(run(client)));
    let key = |character| KeyWithModifier {
        bare_key: BareKey::Char(character),
        key_modifiers: Default::default(),
    };
    assert_origin_pair(
        "RunAction[0].SkipConfirm.action.SkipConfirm.action.Run.command",
        |client| run_action(nested(client)),
    );
    assert_origin_pair(
        "RebindKeys.keys_to_rebind[1][2][1].SkipConfirm.action.SkipConfirm.action.Run.command",
        |client| PluginCommand::RebindKeys {
            keys_to_rebind: vec![
                (InputMode::Normal, key('a'), vec![nested(CLIENT)]),
                (
                    InputMode::Normal,
                    key('b'),
                    vec![nested(CLIENT), nested(client)],
                ),
            ],
            keys_to_unbind: vec![],
            write_config_to_disk: false,
        },
    );
    assert_origin_pair(
        "SetContextMenu.items[1].actions[1].SkipConfirm.action.SkipConfirm.action.Run.command",
        |client| {
            menu(vec![
                ContextMenuItem::new("Earlier", vec![nested(CLIENT)]),
                ContextMenuItem::new("Later", vec![nested(CLIENT), nested(client)]),
            ])
        },
    );
}

pub(super) fn menu(items: Vec<ContextMenuItem>) -> PluginCommand {
    PluginCommand::SetContextMenu {
        request_id: ContextMenuRequestId::new(13),
        items,
    }
}

#[test]
fn disabled_menu_item_actions_are_validated() {
    assert_origin_pair("SetContextMenu.items[0].actions[0].Run.command", |client| {
        menu(vec![ContextMenuItem {
            disabled: true,
            actions: vec![run(client)],
            ..Default::default()
        }])
    });
}

#[test]
fn separator_menu_item_actions_are_validated() {
    assert_origin_pair("SetContextMenu.items[0].actions[0].Run.command", |client| {
        menu(vec![ContextMenuItem {
            separator: true,
            actions: vec![run(client)],
            ..Default::default()
        }])
    });
}

#[test]
fn command_form_menu_accepts_ordinary_action() {
    let command = decode_command(json!({"SetContextMenu":{"request_id":13,"items":[{
        "id":1,"label":"Run","actions":[serde_json::to_value(run(CLIENT)).unwrap()]
    }]}}))
    .unwrap();
    validate(&command).unwrap();
    let PluginCommand::SetContextMenu { items, .. } = command else {
        panic!("expected menu")
    };
    assert_eq!(items[0].actions, [run(CLIENT)]);
}

pub(super) fn tiled_run(client_id: ClientId) -> TiledPaneLayout {
    TiledPaneLayout {
        run: Some(Run::Command(native_command(client_id))),
        ..Default::default()
    }
}

pub(super) fn floating_run(client_id: ClientId) -> FloatingPaneLayout {
    FloatingPaneLayout {
        run: Some(Run::Command(native_command(client_id))),
        ..Default::default()
    }
}

pub(super) fn ordinary_layout(tab_index: usize) -> TabLayoutInfo {
    TabLayoutInfo {
        tab_index: TabPosition::new(tab_index),
        tab_name: Some(format!("Tab {tab_index}")),
        tiled_layout: tiled_run(CLIENT),
        floating_layouts: vec![floating_run(CLIENT)],
        swap_tiled_layouts: Some(vec![(
            [(LayoutConstraint::NoConstraint, tiled_run(CLIENT))].into(),
            None,
        )]),
        swap_floating_layouts: Some(vec![(
            [(LayoutConstraint::NoConstraint, vec![floating_run(CLIENT)])].into(),
            None,
        )]),
    }
}

pub(super) fn new_tab(layout: Option<TabLayoutInfo>) -> Action {
    let (tiled_layout, floating_layouts, swap_tiled_layouts, swap_floating_layouts) = match layout {
        Some(layout) => (
            Some(layout.tiled_layout),
            layout.floating_layouts,
            layout.swap_tiled_layouts,
            layout.swap_floating_layouts,
        ),
        None => (None, vec![], None, None),
    };
    Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout,
        floating_layouts,
        swap_tiled_layouts,
        swap_floating_layouts,
        tab_name: None,
        should_change_focus_to_new_tab: true,
        cwd: None,
        initial_panes: None,
        first_pane_unblock_condition: None,
    }
}

pub(super) fn override_layout(later: TabLayoutInfo) -> Action {
    Action::OverrideLayout {
        tabs: vec![ordinary_layout(0), later],
        retain_existing_terminal_panes: true,
        retain_existing_plugin_panes: true,
        apply_only_to_active_tab: false,
        unresolved_layout: None,
        layout_source: None,
    }
}

struct LayoutCase {
    path: &'static str,
    set_origin: fn(&mut TabLayoutInfo, ClientId),
    wire_compatible: bool,
}

fn base_layout_cases() -> [LayoutCase; 4] {
    [
        LayoutCase {
            path: "tiled_layout.run.Command",
            set_origin: |layout, client| layout.tiled_layout = tiled_run(client),
            wire_compatible: true,
        },
        LayoutCase {
            path: "floating_layouts[0].run.Command",
            set_origin: |layout, client| layout.floating_layouts[0] = floating_run(client),
            wire_compatible: true,
        },
        LayoutCase {
            path: "swap_tiled_layouts[0][0][0].run.Command",
            set_origin: |layout, client| {
                layout.swap_tiled_layouts.as_mut().unwrap()[0]
                    .0
                    .insert(LayoutConstraint::NoConstraint, tiled_run(client));
            },
            wire_compatible: true,
        },
        LayoutCase {
            path: "swap_floating_layouts[0][0][0][0].run.Command",
            set_origin: |layout, client| {
                layout.swap_floating_layouts.as_mut().unwrap()[0]
                    .0
                    .insert(LayoutConstraint::NoConstraint, vec![floating_run(client)]);
            },
            wire_compatible: true,
        },
    ]
}

fn later_layout_cases() -> [LayoutCase; 9] {
    [
        LayoutCase {
            path: "swap_tiled_layouts[1][0][0].run.Command",
            set_origin: |layout, client| {
                layout.swap_tiled_layouts.as_mut().unwrap().push((
                    [(LayoutConstraint::NoConstraint, tiled_run(client))].into(),
                    None,
                ))
            },
            wire_compatible: true,
        },
        LayoutCase {
            path: "swap_floating_layouts[1][0][0][0].run.Command",
            set_origin: |layout, client| {
                layout.swap_floating_layouts.as_mut().unwrap().push((
                    [(LayoutConstraint::NoConstraint, vec![floating_run(client)])].into(),
                    None,
                ))
            },
            wire_compatible: true,
        },
        LayoutCase {
            path: "swap_tiled_layouts[0][0][1].run.Command",
            set_origin: |layout, client| {
                layout.swap_tiled_layouts.as_mut().unwrap()[0].0 = [
                    (LayoutConstraint::MaxPanes(1), tiled_run(CLIENT)),
                    (LayoutConstraint::ExactPanes(2), tiled_run(client)),
                ]
                .into();
            },
            wire_compatible: false,
        },
        LayoutCase {
            path: "swap_floating_layouts[0][0][1][0].run.Command",
            set_origin: |layout, client| {
                layout.swap_floating_layouts.as_mut().unwrap()[0].0 = [
                    (LayoutConstraint::MaxPanes(1), vec![floating_run(CLIENT)]),
                    (LayoutConstraint::ExactPanes(2), vec![floating_run(client)]),
                ]
                .into();
            },
            wire_compatible: false,
        },
        LayoutCase {
            path: "floating_layouts[1].run.Command",
            set_origin: |layout, client| layout.floating_layouts.push(floating_run(client)),
            wire_compatible: true,
        },
        LayoutCase {
            path: "swap_floating_layouts[0][0][0][1].run.Command",
            set_origin: |layout, client| {
                layout.swap_floating_layouts.as_mut().unwrap()[0]
                    .0
                    .get_mut(&LayoutConstraint::NoConstraint)
                    .unwrap()
                    .push(floating_run(client))
            },
            wire_compatible: true,
        },
        LayoutCase {
            path: "tiled_layout.run_instructions_to_ignore[1].Command",
            set_origin: |layout, client| {
                layout.tiled_layout.children = vec![tiled_run(CLIENT)];
                layout.tiled_layout.run_instructions_to_ignore =
                    vec![tiled_run(CLIENT).run, tiled_run(client).run];
            },
            wire_compatible: true,
        },
        LayoutCase {
            path: "tiled_layout.children[1].run.Command",
            set_origin: |layout, client| {
                layout.tiled_layout.children = vec![tiled_run(CLIENT), tiled_run(client)]
            },
            wire_compatible: true,
        },
        LayoutCase {
            path: "tiled_layout.children[0].children[0].run.Command",
            set_origin: |layout, client| {
                let mut child = tiled_run(CLIENT);
                child.children.push(tiled_run(client));
                layout.tiled_layout.children.push(child);
            },
            wire_compatible: true,
        },
    ]
}

fn assert_layout_cases(prefix: &str, action: impl Fn(TabLayoutInfo) -> Action) {
    for case in base_layout_cases().into_iter().chain(later_layout_cases()) {
        let command = |client| {
            let mut layout = ordinary_layout(1);
            (case.set_origin)(&mut layout, client);
            run_action(action(layout))
        };
        assert_origin_pair(&format!("{prefix}.{}", case.path), command);
        if case.wire_compatible {
            wire_round_trip(&command(CLIENT));
        }
    }
}

#[test]
fn new_tab_layout_origins() {
    assert_layout_cases("RunAction[0].NewTab", |layout| new_tab(Some(layout)));
}

#[test]
fn override_layout_later_tab_origins() {
    assert_layout_cases("RunAction[0].OverrideLayout.tabs[1]", override_layout);
}

pub(super) fn ordinary_pane() -> WarpedPane {
    WarpedPane {
        terminal_state: Some("semantic state".into()),
        contents: Some("screen\nscrollback".into()),
        bracketed_paste: true,
        title: Some("transferred pane".into()),
        ..Default::default()
    }
}

pub(super) fn ordinary_warped_tab() -> WarpedTab {
    WarpedTab {
        tiled_layout: tiled_run(CLIENT),
        floating_layout: vec![floating_run(CLIENT)],
        tiled_panes: vec![ordinary_pane()],
        floating_panes: vec![ordinary_pane()],
        ..Default::default()
    }
}

pub(super) fn tracking() -> AgentTrackingHandoff {
    let turn = |number| ObservedAgentTurn {
        identity: (Some("conversation".into()), Some(format!("turn-{number}"))),
        observation: PromptObservation::with_input("codex", "conversation", "prompt", None),
        submission: Some(format!("submission-{number}")),
        last: None,
        payload_loss_sequence: None,
        ended: true,
    };
    AgentTrackingHandoff {
        agent: AgentInfo {
            kind: "codex".into(),
            state: AgentState::Idle,
            source: AgentSource::Spawned,
            detail: None,
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: None,
            session_id: Some("conversation".into()),
            run_id: None,
        },
        agent_start_cwd: None,
        launch_settings: Default::default(),
        agent_settings: Default::default(),
        session_usage: None,
        input_revision: 42,
        input_consumed: Some(true),
        lifecycle: None,
        dialog_input: None,
        worker_waits: None,
        permission_wait: None,
        launch: None,
        submissions: Default::default(),
        events: EventTrackingHandoff {
            turns: [turn(0), turn(1)].into(),
            turn_id: Some("turn-1".into()),
            ..Default::default()
        },
    }
}

pub(super) fn adopt_pane(payload: WarpedPane) -> PluginCommand {
    run_action(Action::AdoptPane {
        payload: Box::new(payload),
        placement: Default::default(),
    })
}

pub(super) fn adopt_tab(payload: WarpedTab) -> PluginCommand {
    run_action(Action::AdoptTab {
        payload: Box::new(payload),
    })
}

fn run_action_mut(command: &mut PluginCommand) -> &mut Action {
    let PluginCommand::RunAction(action, _) = command else {
        panic!("expected RunAction")
    };
    action
}

fn adopted_pane_mut(command: &mut PluginCommand) -> &mut WarpedPane {
    let Action::AdoptPane { payload, .. } = run_action_mut(command) else {
        panic!("expected AdoptPane")
    };
    payload
}

fn adopted_tab_mut(command: &mut PluginCommand) -> &mut WarpedTab {
    let Action::AdoptTab { payload } = run_action_mut(command) else {
        panic!("expected AdoptTab")
    };
    payload
}

pub(super) fn layout_origin_mut(run: &mut Option<Run>) -> &mut OriginatingPlugin {
    let Some(Run::Command(command)) = run else {
        panic!("expected layout command")
    };
    command.originating_plugin.as_mut().unwrap()
}

#[test]
fn warp_root_adopt_tab_tiled_layout_origin() {
    let mut command = adopt_tab(WarpedTab {
        tiled_layout: tiled_run(ATTACHED),
        ..ordinary_warped_tab()
    });
    assert_rejected(
        &command,
        "RunAction[0].AdoptTab.payload.tiled_layout.run.Command.originating_plugin.client_id",
    );
    layout_origin_mut(&mut adopted_tab_mut(&mut command).tiled_layout.run).client_id = CLIENT;
    validate(&command).unwrap();
}

#[test]
fn warp_root_adopt_tab_floating_layout_origin() {
    let mut command = adopt_tab(WarpedTab {
        floating_layout: vec![floating_run(ATTACHED)],
        ..ordinary_warped_tab()
    });
    assert_rejected(
        &command,
        "RunAction[0].AdoptTab.payload.floating_layout[0].run.Command.originating_plugin.client_id",
    );
    layout_origin_mut(&mut adopted_tab_mut(&mut command).floating_layout[0].run).client_id = CLIENT;
    validate(&command).unwrap();
}

#[test]
fn warp_tiled_pane_group_tiled_layout_origin() {
    let mut tab = ordinary_warped_tab();
    tab.tiled_panes[0].group = Some(Box::new(WarpedTab {
        tiled_layout: tiled_run(ATTACHED),
        ..ordinary_warped_tab()
    }));
    let mut command = adopt_tab(tab);
    assert_rejected(&command, "RunAction[0].AdoptTab.payload.tiled_panes[0].group.tiled_layout.run.Command.originating_plugin.client_id");
    let group = adopted_tab_mut(&mut command).tiled_panes[0]
        .group
        .as_mut()
        .unwrap();
    layout_origin_mut(&mut group.tiled_layout.run).client_id = CLIENT;
    validate(&command).unwrap();
}

#[test]
fn warp_floating_pane_group_floating_layout_origin() {
    let mut tab = ordinary_warped_tab();
    tab.floating_panes[0].group = Some(Box::new(WarpedTab {
        floating_layout: vec![floating_run(ATTACHED)],
        ..ordinary_warped_tab()
    }));
    let mut command = adopt_tab(tab);
    assert_rejected(&command, "RunAction[0].AdoptTab.payload.floating_panes[0].group.floating_layout[0].run.Command.originating_plugin.client_id");
    let group = adopted_tab_mut(&mut command).floating_panes[0]
        .group
        .as_mut()
        .unwrap();
    layout_origin_mut(&mut group.floating_layout[0].run).client_id = CLIENT;
    validate(&command).unwrap();
}

#[test]
fn warp_floating_pane_group_recovery_output() {
    let mut tab = ordinary_warped_tab();
    tab.floating_layout.push(floating_run(CLIENT));
    let mut group = ordinary_warped_tab();
    group.tiled_panes[0].recovery_output.push(91);
    tab.floating_panes.push(WarpedPane {
        group: Some(Box::new(group)),
        ..ordinary_pane()
    });
    let mut command = adopt_tab(tab);
    assert_rejected(
        &command,
        "RunAction[0].AdoptTab.payload.floating_panes[1].group.tiled_panes[0].recovery_output",
    );
    let group = adopted_tab_mut(&mut command).floating_panes[1]
        .group
        .as_mut()
        .unwrap();
    group.tiled_panes[0].recovery_output.clear();
    validate(&command).unwrap();
}

#[test]
fn warp_direct_adopt_pane_skipped_field_and_ordinary_wire_state() {
    let mut command = adopt_pane(WarpedPane {
        terminal_state_warning: Some("source warning".into()),
        agent_tracking: Some(tracking()),
        ..ordinary_pane()
    });
    assert_rejected(
        &command,
        "RunAction[0].AdoptPane.payload.terminal_state_warning",
    );
    adopted_pane_mut(&mut command).terminal_state_warning = None;
    let wire = wire_round_trip(&command);
    let payload = &wire["RunAction"][0]["AdoptPane"]["payload"];
    assert_eq!(payload["terminal_state"], "semantic state");
    assert_eq!(payload["contents"], "screen\nscrollback");
    assert_eq!(payload["bracketed_paste"], true);
    let tracking = &payload["agent_tracking"];
    assert_eq!(tracking["agent"]["kind"], "codex");
    assert_eq!(tracking["input_revision"], 42);
    assert_eq!(tracking["input_consumed"], true);
    assert_eq!(
        tracking["events"]["turns"][1]["identity"],
        json!(["conversation", "turn-1"])
    );
    assert_eq!(tracking["events"]["turns"][1]["ended"], true);
}

#[test]
fn warp_later_tiled_pane_empty_warning() {
    let mut tab = ordinary_warped_tab();
    tab.tiled_layout = TiledPaneLayout {
        children: vec![tiled_run(CLIENT), tiled_run(CLIENT)],
        ..Default::default()
    };
    tab.tiled_panes.push(WarpedPane {
        terminal_state_warning: Some(String::new()),
        ..ordinary_pane()
    });
    let mut command = adopt_tab(tab);
    assert_rejected(
        &command,
        "RunAction[0].AdoptTab.payload.tiled_panes[1].terminal_state_warning",
    );
    adopted_tab_mut(&mut command).tiled_panes[1].terminal_state_warning = None;
    validate(&command).unwrap();
}

#[test]
fn warp_later_floating_pane_recovery_output() {
    let mut group = ordinary_warped_tab();
    group.floating_layout.push(floating_run(CLIENT));
    group.floating_panes.push(WarpedPane {
        recovery_output: vec![250],
        ..ordinary_pane()
    });
    let mut command = adopt_pane(WarpedPane {
        group: Some(Box::new(group)),
        ..ordinary_pane()
    });
    assert_rejected(
        &command,
        "RunAction[0].AdoptPane.payload.group.floating_panes[1].recovery_output",
    );
    adopted_pane_mut(&mut command)
        .group
        .as_mut()
        .unwrap()
        .floating_panes[1]
        .recovery_output
        .clear();
    validate(&command).unwrap();
}

#[test]
fn warp_later_tracking_turn_zero_watermark() {
    let mut tracking = tracking();
    tracking.events.turns[1].payload_loss_sequence = Some(0);
    let mut tab = ordinary_warped_tab();
    tab.tiled_panes[0].agent_tracking = Some(tracking);
    let mut command = adopt_tab(tab);
    assert_rejected(&command, "RunAction[0].AdoptTab.payload.tiled_panes[0].agent_tracking.events.turns[1].payload_loss_sequence");
    let tracking = adopted_tab_mut(&mut command).tiled_panes[0]
        .agent_tracking
        .as_mut()
        .unwrap();
    tracking.events.turns[1].payload_loss_sequence = None;
    validate(&command).unwrap();
}

#[test]
fn warp_held_and_remote_native_origins() {
    assert_origin_pair("RunAction[0].AdoptPane.payload.held.command", |client| {
        adopt_pane(WarpedPane {
            held: Some(HeldTerminal {
                launch_settings: Default::default(),
                command: native_command(client),
                first_run: true,
                exit_status: None,
                app: None,
            }),
            ..ordinary_pane()
        })
    });
    assert_origin_pair("RunAction[0].AdoptPane.payload.remote.cmd", |client| {
        adopt_pane(WarpedPane {
            remote: Some(RemotePaneHandoff {
                cmd: native_command(client),
                host: "build-box".into(),
                pane_token: "remote-pane".into(),
                received: 10,
            }),
            ..ordinary_pane()
        })
    });
}

const DEPTH: usize = 2048;

// Each deep fixture owns a single chain. Detach the next link before dropping the
// current node so cleanup also stays iterative when an assertion unwinds.
struct DeepCommand(PluginCommand);

impl Drop for DeepCommand {
    fn drop(&mut self) {
        let PluginCommand::RunAction(action, _) = &mut self.0 else {
            return;
        };
        match action {
            Action::SkipConfirm { .. } => {
                let mut current = mem::take(action);
                while let Action::SkipConfirm { action: inner } = current {
                    current = *inner;
                }
            },
            Action::NewTab {
                tiled_layout: Some(root),
                ..
            } => {
                let mut child = root.children.pop();
                while let Some(mut layout) = child {
                    child = layout.children.pop();
                }
            },
            Action::AdoptPane { payload, .. } => {
                let mut group = payload.group.take();
                while let Some(mut tab) = group {
                    group = tab.tiled_panes.pop().and_then(|mut pane| pane.group.take());
                }
            },
            _ => {},
        }
    }
}

#[test]
fn deep_skip_confirm_reaches_terminal_origin() {
    let mut command = DeepCommand(run_action(run(ATTACHED)));
    let action = run_action_mut(&mut command.0);
    for _ in 0..DEPTH {
        *action = skip_confirm(mem::take(action));
    }
    let hops = ".SkipConfirm.action".repeat(DEPTH);
    assert_rejected(
        &command.0,
        &format!("RunAction[0]{hops}.Run.command{ORIGIN_FIELD}"),
    );
    let mut leaf = run_action_mut(&mut command.0);
    while let Action::SkipConfirm { action } = leaf {
        leaf = action;
    }
    let Action::Run { command: run, .. } = leaf else {
        panic!("expected Run leaf")
    };
    run.originating_plugin.as_mut().unwrap().client_id = CLIENT;
    validate(&command.0).unwrap();
}

#[test]
fn deep_tiled_layout_reaches_terminal_origin() {
    let mut command = DeepCommand(run_action(new_tab(Some(TabLayoutInfo {
        tiled_layout: tiled_run(ATTACHED),
        ..ordinary_layout(0)
    }))));
    let root = new_tab_tiled_mut(&mut command.0);
    for _ in 0..DEPTH {
        let child = mem::take(root);
        root.children.push(child);
    }
    let hops = ".children[0]".repeat(DEPTH);
    assert_rejected(
        &command.0,
        &format!("RunAction[0].NewTab.tiled_layout{hops}.run.Command{ORIGIN_FIELD}"),
    );
    let mut leaf = new_tab_tiled_mut(&mut command.0);
    while let Some(child) = leaf.children.first_mut() {
        leaf = child;
    }
    layout_origin_mut(&mut leaf.run).client_id = CLIENT;
    validate(&command.0).unwrap();
}

fn new_tab_tiled_mut(command: &mut PluginCommand) -> &mut TiledPaneLayout {
    let Action::NewTab {
        tiled_layout: Some(root),
        ..
    } = run_action_mut(command)
    else {
        panic!("expected NewTab with tiled layout")
    };
    root
}

#[test]
fn deep_warp_group_reaches_terminal_pane() {
    let mut command = DeepCommand(adopt_pane(WarpedPane {
        recovery_output: vec![250],
        ..ordinary_pane()
    }));
    let root = adopted_pane_mut(&mut command.0);
    for _ in 0..DEPTH {
        let child = mem::take(root);
        root.group = Some(Box::new(WarpedTab {
            tiled_panes: vec![child],
            ..Default::default()
        }));
    }
    let hops = ".group.tiled_panes[0]".repeat(DEPTH);
    assert_rejected(
        &command.0,
        &format!("RunAction[0].AdoptPane.payload{hops}.recovery_output"),
    );
    let mut leaf = adopted_pane_mut(&mut command.0);
    while let Some(group) = &mut leaf.group {
        leaf = &mut group.tiled_panes[0];
    }
    leaf.recovery_output.clear();
    validate(&command.0).unwrap();
}
