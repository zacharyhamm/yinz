use super::round_trip;
use crate::{
    command_validation_tests::{
        adopt_pane, adopt_tab, floating_run, layout_origin_mut, menu, new_tab, ordinary_layout,
        ordinary_pane, ordinary_warped_tab, override_layout, run, run_action, skip_confirm,
        tiled_run, tracking, ATTACHED, CLIENT,
    },
    encode_command,
};
use serde_json::{json, Value};
use yinz_types::{
    data::{
        ContextMenuItem, InputLayer, InputMode, LayerBinding, PluginCommand, WarpedPane, WarpedTab,
    },
    input::{
        actions::Action,
        layout::{LayoutConstraint, TabLayoutInfo},
    },
    internal_ids::ClientId,
    keys::{BareKey, KeyWithModifier},
    units::SignedUnixMillis,
};

fn assert_rejected(command: PluginCommand, path: &str, reason: &str) {
    assert_eq!(
        encode_command(command).unwrap_err().to_string(),
        format!("{path}: {reason}")
    );
}

fn assert_attachment_rejected(command: PluginCommand, path: &str) {
    assert_rejected(command, path, "attachment generation is native-only");
}

fn assert_wire_origin(origin: &Value) {
    assert_eq!(
        origin,
        &json!({"client_id":7,"generation":29,"plugin_id":17,"context":{"tag":"example"}})
    );
}

#[test]
fn timezone_selectors_validate_attachment_and_preserve_wire_metadata() {
    let timezone = |client_id| PluginCommand::GetClientTimezone { client_id };
    assert_attachment_rejected(timezone(Some(ATTACHED)), "GetClientTimezone.client_id");
    assert_eq!(
        round_trip(timezone(Some(CLIENT))),
        json!({"GetClientTimezone":{"client_id":7}})
    );
    assert_eq!(round_trip(timezone(None)), json!({"GetClientTimezone":{}}));

    let offset = |client_id, timezone| PluginCommand::GetLocalUtcOffset {
        epoch_ms: SignedUnixMillis::new(-12_345),
        client_id,
        timezone,
    };
    assert_attachment_rejected(offset(Some(ATTACHED), None), "GetLocalUtcOffset.client_id");
    assert_eq!(
        round_trip(offset(Some(CLIENT), None)),
        json!({"GetLocalUtcOffset":{"client_id":7,"epoch_ms":-12345}})
    );
    assert_eq!(
        round_trip(offset(None, None)),
        json!({"GetLocalUtcOffset":{"epoch_ms":-12345}})
    );
    assert_eq!(
        round_trip(offset(None, Some("UTC".into()))),
        json!({"GetLocalUtcOffset":{"epoch_ms":-12345,"timezone":"UTC"}})
    );
}

#[test]
fn later_wrapped_action_origins_are_validated_in_all_command_containers() {
    fn wrapped(client: ClientId) -> Action {
        skip_confirm(skip_confirm(run(client)))
    }
    fn rebind(client: ClientId) -> PluginCommand {
        PluginCommand::RebindKeys {
            keys_to_rebind: vec![
                (
                    InputMode::Normal,
                    KeyWithModifier::new(BareKey::Char('a')),
                    vec![Action::CloseFocus],
                ),
                (
                    InputMode::Normal,
                    KeyWithModifier::new(BareKey::Char('b')),
                    vec![Action::CloseFocus, wrapped(client)],
                ),
            ],
            keys_to_unbind: vec![],
            write_config_to_disk: false,
        }
    }
    fn guarded(keys: PluginCommand, live: Vec<Action>) -> PluginCommand {
        let PluginCommand::RebindKeys { keys_to_rebind, .. } = keys else {
            unreachable!()
        };
        PluginCommand::RebindKeysGuarded {
            keys_to_rebind,
            keys_to_unbind: vec![],
            write_config_to_disk: false,
            expected: Box::new(yinz_types::data::ExpectedBindings {
                session_name: None,
                mode: InputMode::Normal,
                base_mode: None,
                kitty_keyboard: None,
                keybinds: vec![
                    (InputMode::Locked, vec![]),
                    (
                        InputMode::Normal,
                        vec![(KeyWithModifier::new(BareKey::Char('a')), live)],
                    ),
                ],
            }),
        }
    }
    fn layer(client: ClientId) -> PluginCommand {
        let binding = |key, actions| LayerBinding {
            keys: vec![KeyWithModifier::new(BareKey::Char(key))],
            actions,
        };
        PluginCommand::SetInputLayer {
            layer: Some(InputLayer {
                bindings: vec![
                    binding('a', vec![Action::CloseFocus]),
                    binding('b', vec![Action::CloseFocus, wrapped(client)]),
                ],
                swallow_unmatched: false,
            }),
        }
    }
    let menu_with_origin = |client| {
        menu(vec![
            ContextMenuItem::new("Earlier", vec![Action::CloseFocus]),
            ContextMenuItem {
                disabled: true,
                separator: true,
                ..ContextMenuItem::new("Later", vec![Action::CloseFocus, wrapped(client)])
            },
        ])
    };
    type CommandFixture = fn(ClientId) -> PluginCommand;
    let cases: [(CommandFixture, &str, &str); 6] = [
        (
            |client| run_action(skip_confirm(skip_confirm(run(client)))),
            "RunAction[0]",
            "/RunAction/0",
        ),
        (
            rebind,
            "RebindKeys.keys_to_rebind[1][2][1]",
            "/RebindKeys/keys_to_rebind/1/2/1",
        ),
        (
            |client| guarded(rebind(client), vec![]),
            "RebindKeysGuarded.keys_to_rebind[1][2][1]",
            "/RebindKeysGuarded/keys_to_rebind/1/2/1",
        ),
        (
            |client| guarded(rebind(CLIENT), vec![Action::CloseFocus, wrapped(client)]),
            "RebindKeysGuarded.expected.keybinds[1][1][0][1][1]",
            "/RebindKeysGuarded/expected/keybinds/1/1/0/1/1",
        ),
        (
            layer,
            "SetInputLayer.layer.bindings[1].actions[1]",
            "/SetInputLayer/layer/bindings/1/actions/1",
        ),
        (
            menu_with_origin,
            "SetContextMenu.items[1].actions[1]",
            "/SetContextMenu/items/1/actions/1",
        ),
    ];
    for (command, display, pointer) in cases {
        assert_attachment_rejected(
            command(ATTACHED),
            &format!("{display}.SkipConfirm.action.SkipConfirm.action.Run.command.originating_plugin.client_id"),
        );
        let wire = round_trip(command(CLIENT));
        assert_wire_origin(
            &wire.pointer(pointer).unwrap()["SkipConfirm"]["action"]["SkipConfirm"]["action"]
                ["Run"]["command"]["originating_plugin"],
        );
    }
}

fn new_tab_with_key(constraint: LayoutConstraint) -> Action {
    let mut layout = ordinary_layout(1);
    let swaps = layout.swap_tiled_layouts.as_mut().unwrap();
    swaps[0].0 = [(constraint, tiled_run(CLIENT))].into();
    new_tab(Some(layout))
}

#[test]
fn menu_action_serde_error_rejects_the_command() {
    let command = |constraint| {
        menu(vec![
            ContextMenuItem::new("Earlier", vec![Action::CloseFocus]),
            ContextMenuItem {
                shortcut: Some("N".into()),
                context: [("keep".into(), "metadata".into())].into(),
                ..ContextMenuItem::new(
                    "Later",
                    vec![Action::CloseFocus, new_tab_with_key(constraint)],
                )
            },
            ContextMenuItem::new("Actionless", vec![]),
        ])
    };
    let error = encode_command(command(LayoutConstraint::MaxPanes(2))).unwrap_err();
    assert_eq!(error.to_string(), "SetContextMenu.items[1].actions[1]");
    assert!(format!("{error:#}").contains("key must be a string"));
    let wire = round_trip(command(LayoutConstraint::NoConstraint));
    let payload = &wire["SetContextMenu"];
    assert_eq!(payload["request_id"], 13);
    let items = &payload["items"];
    assert_eq!(items[0]["label"], "Earlier");
    assert_eq!(items[0]["actions"], json!(["CloseFocus"]));
    assert_eq!(items[1]["label"], "Later");
    assert_eq!(items[1]["shortcut"], "N");
    assert_eq!(items[1]["context"], json!({"keep":"metadata"}));
    assert_eq!(items[1]["actions"].as_array().unwrap().len(), 2);
    assert_eq!(items[1]["actions"][0], "CloseFocus");
    assert!(items[1]["actions"][1]["NewTab"]["swap_tiled_layouts"][0][0]
        .get("NoConstraint")
        .is_some());
    assert!(items[2].get("actions").is_none());
}

#[test]
fn override_layout_validates_origins_across_later_tab_tracks() {
    type InstallOrigin = fn(&mut TabLayoutInfo, ClientId);
    let cases: [(&str, &str, InstallOrigin); 4] = [
        ("tiled_layout", "tiled_layout", |tab, client| {
            tab.tiled_layout = tiled_run(client);
        }),
        (
            "floating_layouts[1]",
            "floating_layouts/1",
            |tab, client| {
                tab.floating_layouts.push(floating_run(client));
            },
        ),
        (
            "swap_tiled_layouts[1][0][0]",
            "swap_tiled_layouts/1/0/NoConstraint",
            |tab, client| {
                tab.swap_tiled_layouts.as_mut().unwrap().push((
                    [(LayoutConstraint::NoConstraint, tiled_run(client))].into(),
                    Some("Later swap".into()),
                ));
            },
        ),
        (
            "swap_floating_layouts[1][0][0][1]",
            "swap_floating_layouts/1/0/NoConstraint/1",
            |tab, client| {
                tab.swap_floating_layouts.as_mut().unwrap().push((
                    [(
                        LayoutConstraint::NoConstraint,
                        vec![floating_run(CLIENT), floating_run(client)],
                    )]
                    .into(),
                    Some("Later swap".into()),
                ));
            },
        ),
    ];
    for (display, pointer, install) in cases {
        let command = |client| {
            let mut tab = ordinary_layout(1);
            install(&mut tab, client);
            run_action(override_layout(tab))
        };
        assert_attachment_rejected(
            command(ATTACHED),
            &format!("RunAction[0].OverrideLayout.tabs[1].{display}.run.Command.originating_plugin.client_id"),
        );
        let wire = round_trip(command(CLIENT));
        let tabs = &wire["RunAction"][0]["OverrideLayout"]["tabs"];
        assert_eq!(tabs[0]["tab_name"], "Tab 0");
        assert_eq!(tabs[1]["tab_name"], "Tab 1");
        assert_wire_origin(
            tabs[1]
                .pointer(&format!("/{pointer}/run/command/originating_plugin"))
                .unwrap(),
        );
    }
}

#[test]
fn attachment_validation_precedes_a_real_command_projection_error() {
    let command = |client| {
        let mut later = ordinary_layout(1);
        later.swap_tiled_layouts.as_mut().unwrap()[0].0 =
            [(LayoutConstraint::MaxPanes(2), tiled_run(client))].into();
        run_action(override_layout(later))
    };
    assert_attachment_rejected(
        command(ATTACHED),
        "RunAction[0].OverrideLayout.tabs[1].swap_tiled_layouts[0][0][0].run.Command.originating_plugin.client_id",
    );
    let error = encode_command(command(CLIENT)).unwrap_err();
    assert_eq!(error.to_string(), "encode RunAction");
    assert!(format!("{error:#}").contains("key must be a string"));
}

#[test]
fn warp_native_fields_reject_without_losing_ordinary_state() {
    let adopt_with_warning = |warning| {
        adopt_pane(WarpedPane {
            terminal_state_warning: warning,
            agent_tracking: Some(tracking()),
            ..ordinary_pane()
        })
    };
    for warning in ["source warning", ""] {
        assert_rejected(
            adopt_with_warning(Some(warning.into())),
            "RunAction[0].AdoptPane.payload.terminal_state_warning",
            "field is native-only",
        );
    }
    let wire = round_trip(adopt_with_warning(None));
    let pane = &wire["RunAction"][0]["AdoptPane"]["payload"];
    assert_eq!(pane["terminal_state"], "semantic state");
    assert_eq!(pane["contents"], "screen\nscrollback");
    assert_eq!(pane["agent_tracking"]["input_revision"], 42);

    let command = |recovery_output, watermark| {
        let mut tracking = tracking();
        tracking.events.turns[1].payload_loss_sequence = watermark;
        let mut group = ordinary_warped_tab();
        group.tiled_panes[0] = WarpedPane {
            recovery_output,
            agent_tracking: Some(tracking),
            ..ordinary_pane()
        };
        let mut tab = ordinary_warped_tab();
        tab.floating_layout.push(floating_run(CLIENT));
        tab.floating_panes.push(WarpedPane {
            group: Some(Box::new(group)),
            ..ordinary_pane()
        });
        adopt_tab(tab)
    };
    let root = "RunAction[0].AdoptTab.payload.floating_panes[1].group.tiled_panes[0]";
    assert_rejected(
        command(vec![250], None),
        &format!("{root}.recovery_output"),
        "field is native-only",
    );
    assert_rejected(
        command(vec![], Some(0)),
        &format!("{root}.agent_tracking.events.turns[1].payload_loss_sequence"),
        "field is native-only",
    );
    let wire = round_trip(command(vec![], None));
    let pane = wire
        .pointer("/RunAction/0/AdoptTab/payload/floating_panes/1/group/tiled_panes/0")
        .unwrap();
    assert_eq!(pane["terminal_state"], "semantic state");
    assert_eq!(pane["contents"], "screen\nscrollback");
    assert_eq!(
        pane["agent_tracking"]["events"]["turns"][1]["identity"],
        json!(["conversation", "turn-1"])
    );
}

#[test]
fn nested_warp_group_validates_both_layout_tracks() {
    type Track = fn(&mut WarpedTab, ClientId);
    let cases: [(&str, &str, Track); 2] = [
        ("tiled_layout", "tiled_layout", |tab, client| {
            layout_origin_mut(&mut tab.tiled_layout.run).client_id = client;
        }),
        ("floating_layout[0]", "floating_layout/0", |tab, client| {
            layout_origin_mut(&mut tab.floating_layout[0].run).client_id = client;
        }),
    ];
    for (display, pointer, install) in cases {
        let command = |client| {
            let mut group = ordinary_warped_tab();
            install(&mut group, client);
            adopt_pane(WarpedPane {
                group: Some(Box::new(group)),
                ..ordinary_pane()
            })
        };
        assert_attachment_rejected(
            command(ATTACHED),
            &format!("RunAction[0].AdoptPane.payload.group.{display}.run.Command.originating_plugin.client_id"),
        );
        let wire = round_trip(command(CLIENT));
        let pane = &wire["RunAction"][0]["AdoptPane"]["payload"];
        assert_eq!(pane["contents"], "screen\nscrollback");
        assert_wire_origin(
            pane["group"]
                .pointer(&format!("/{pointer}/run/command/originating_plugin"))
                .unwrap(),
        );
    }
}
