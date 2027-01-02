use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use yinz_types::{
    compact_bytes::{MARKER, MAX_BYTES},
    data::{ContextMenuContext, ContextMenuItem, Event, InputMode, ModeInfo, PaneContents, PaneId},
    input::{
        actions::Action,
        layout::{
            FloatingPaneLayout, LayoutConstraint, SwapFloatingLayout, SwapTiledLayout,
            TabLayoutInfo, TiledPaneLayout,
        },
    },
    internal_ids::{ClientId, ContextMenuItemId, ContextMenuRequestId, DataRowId, DataWatchId},
    plugin_data::{DataRows, DataValue},
};

use crate::{decode_event, encode_event, event::decode_with_limit};

pub(super) const DIRECT: [&str; 6] = [
    "/RunCommandResult/1",
    "/RunCommandResult/2",
    "/WebRequestResult/2",
    "/PaneOutput/data",
    "/RunCommandOutput/data",
    "/WebRequestStreamChunk/chunk",
];

pub(super) fn direct_event(slot: usize, bytes: Vec<u8>) -> Event {
    let context = [("request".into(), "{\"$yinz-bytes\":\"%%%\"}".into())].into();
    match slot {
        0 => Event::RunCommandResult(Some(1), bytes, vec![], context),
        1 => Event::RunCommandResult(Some(1), vec![], bytes, context),
        2 => Event::WebRequestResult(
            207,
            [("x-header".into(), "literal".into())].into(),
            bytes,
            context,
        ),
        3 => Event::PaneOutput {
            pane_id: 10,
            data: bytes,
            context,
        },
        4 => Event::RunCommandOutput {
            data: bytes,
            stderr: true,
            context,
        },
        5 => Event::WebRequestStreamChunk {
            stream_id: "stream".into(),
            chunk: bytes,
            done: true,
            error: Some("stopped".into()),
        },
        _ => panic!("unknown event slot"),
    }
}

pub(super) fn changed(first: Vec<u8>, second: Vec<u8>) -> Event {
    Event::PluginDataChanged {
        watch_id: DataWatchId::new(7),
        rows: DataRows {
            columns: vec!["left".into(), "right".into()],
            rows: vec![
                vec![DataValue::Blob(first), DataValue::Int(3)],
                vec![
                    DataValue::Text("{\"$yinz-bytes\":\"AA==\"}".into()),
                    DataValue::Blob(second),
                ],
            ],
            truncated: true,
            next_cursor: Some(DataRowId::new(5)),
        },
        truncated: true,
    }
}

fn marker(byte: u8, count: usize) -> Value {
    json!({MARKER: STANDARD.encode(vec![byte; count])})
}

#[test]
fn compact_and_legacy_direct_events_keep_the_serde_metadata() {
    for (slot, path) in DIRECT.into_iter().enumerate() {
        for bytes in [vec![], vec![0, 128, 255]] {
            let event = direct_event(slot, bytes.clone());
            let legacy = serde_json::to_value(&event).unwrap();
            let mut expected = legacy.clone();
            *expected.pointer_mut(path).unwrap() = json!({MARKER: STANDARD.encode(&bytes)});
            for untouched in ["/RunCommandResult/1", "/RunCommandResult/2"] {
                if untouched != path
                    && let Some(peer) = expected.pointer_mut(untouched)
                {
                    *peer = json!({MARKER: ""});
                }
            }
            assert_eq!(encode_event(&event).unwrap(), expected);
            assert_eq!(decode_event(expected).unwrap(), event);
            assert_eq!(decode_event(legacy).unwrap(), event);
        }
        let mut malformed = serde_json::to_value(direct_event(slot, vec![])).unwrap();
        for bad in [
            json!([256]),
            json!({MARKER:"%%%"}),
            json!({MARKER:"AA==","more":0}),
            Value::Null,
        ] {
            *malformed.pointer_mut(path).unwrap() = bad;
            assert!(decode_event(malformed.clone()).is_err(), "{path}");
        }
    }
    assert!(decode_event(json!({"PaneOutput":[1,[0],{}]})).is_err());
}

#[test]
fn legacy_event_budgets_and_positional_rows() {
    let limit = 3;
    for slot in 0..DIRECT.len() {
        let event = direct_event(slot, vec![255; limit]);
        assert_eq!(
            decode_with_limit(serde_json::to_value(&event).unwrap(), limit).unwrap(),
            event
        );
        let over = direct_event(slot, vec![255; limit + 1]);
        assert!(decode_with_limit(serde_json::to_value(over).unwrap(), limit).is_err());
    }
    for n in [2, 3] {
        let expected =
            Event::RunCommandResult(Some(4), vec![128], vec![255; n], Default::default());
        let legacy = serde_json::to_value(&expected).unwrap();
        let mut mixed = legacy.clone();
        mixed["RunCommandResult"][1] = marker(128, 1);
        for wire in [legacy, mixed] {
            let result = decode_with_limit(wire, limit);
            if n == 2 {
                assert_eq!(result.unwrap(), expected);
            } else {
                assert!(result.is_err());
            }
        }
        let event = changed(vec![128], vec![255; n]);
        let mut legacy = serde_json::to_value(&event).unwrap();
        let rows = &mut legacy["PluginDataChanged"]["rows"];
        *rows = json!([rows["columns"].take(), rows["rows"].take(), true, 5]);
        let result = decode_with_limit(legacy, limit);
        if n == 2 {
            assert_eq!(result.unwrap(), event);
        } else {
            assert!(result.is_err());
        }
    }
}

#[test]
fn large_every_direct_event_slot_includes_the_limit_and_rejects_one_over() {
    for (slot, path) in DIRECT.into_iter().enumerate() {
        let event = direct_event(slot, vec![255; MAX_BYTES]);
        let wire = encode_event(&event).unwrap();
        assert_eq!(wire.pointer(path).unwrap().as_object().unwrap().len(), 1);
        assert_eq!(decode_event(wire).unwrap(), event);
        drop(event);

        let over = direct_event(slot, vec![255; MAX_BYTES + 1]);
        assert!(encode_event(&over).is_err(), "{path}");
        drop(over);
        let mut wire = serde_json::to_value(direct_event(slot, vec![])).unwrap();
        *wire.pointer_mut(path).unwrap() = marker(255, MAX_BYTES + 1);
        assert!(decode_event(wire).is_err(), "{path}");
    }
}

#[test]
fn large_event_aggregate_budgets_span_streams_and_rows() {
    let empty = changed(vec![], vec![]);
    assert_eq!(decode_event(encode_event(&empty).unwrap()).unwrap(), empty);
    let one = changed(vec![255; MAX_BYTES], vec![]);
    assert_eq!(decode_event(encode_event(&one).unwrap()).unwrap(), one);
    drop(one);

    for extra in [0, 1] {
        let tail = MAX_BYTES - 1 + extra;
        for command_streams in [true, false] {
            let (event, wire) = if command_streams {
                (
                    Event::RunCommandResult(
                        Some(9),
                        vec![128],
                        vec![255; tail],
                        Default::default(),
                    ),
                    json!({"RunCommandResult":[9,[128],marker(255, tail),{}]}),
                )
            } else {
                let mut wire = serde_json::to_value(changed(vec![128], vec![])).unwrap();
                wire["PluginDataChanged"]["rows"]["rows"][0][0]["Blob"] = marker(128, 1);
                wire["PluginDataChanged"]["rows"]["rows"][1][1]["Blob"] = marker(255, tail);
                (changed(vec![128], vec![255; tail]), wire)
            };
            if extra == 0 {
                let canonical = encode_event(&event).unwrap();
                if !command_streams {
                    assert_eq!(
                        canonical.pointer("/PluginDataChanged/rows/rows/0/0/Blob"),
                        Some(&json!({"$yinz-bytes":"gA=="}))
                    );
                }
                assert_eq!(decode_event(canonical).unwrap(), event);
                assert_eq!(decode_event(wire).unwrap(), event);
            } else {
                assert!(encode_event(&event).is_err());
                let error = decode_event(wire).unwrap_err();
                assert!(format!("{error:#}").contains("exceeds 67108864 decoded bytes"));
            }
        }
    }
}

#[test]
fn render_report_keys_are_canonical_and_distinguish_pane_kinds() {
    let event = Event::PaneRenderReport(
        [
            (
                "terminal_7".parse::<PaneId>().unwrap(),
                PaneContents {
                    viewport: vec!["terminal".into()],
                    ..Default::default()
                },
            ),
            (
                "plugin_7".parse::<PaneId>().unwrap(),
                PaneContents {
                    viewport: vec!["plugin".into()],
                    ..Default::default()
                },
            ),
        ]
        .into(),
    );
    let wire = encode_event(&event).unwrap();
    assert_eq!(
        wire["PaneRenderReport"]["terminal_7"]["viewport"],
        json!(["terminal"])
    );
    assert_eq!(
        wire["PaneRenderReport"]["plugin_7"]["viewport"],
        json!(["plugin"])
    );
    assert_eq!(decode_event(wire).unwrap(), event);
    assert_eq!(
        decode_event(json!({"PaneRenderReport":{}})).unwrap(),
        Event::PaneRenderReport(Default::default())
    );
    for key in ["7", "terminal_07", "plugin_+7", "plugin_-1", "not_a_pane"] {
        assert!(
            decode_event(json!({"PaneRenderReport":{(key):PaneContents::default()}})).is_err(),
            "{key}"
        );
    }
}

#[test]
fn unit_tags_and_action_containers_retain_their_serde_forms() {
    assert_eq!(encode_event(&Event::BeforeClose).unwrap(), "BeforeClose");
    assert_eq!(
        decode_event(json!("BeforeClose")).unwrap(),
        Event::BeforeClose
    );
    let action = Action::SearchInput {
        input: vec![0, 128, 255],
    };
    let keybinds = vec![(
        InputMode::Normal,
        vec![("a".parse().unwrap(), vec![action.clone()])],
    )];
    for (event, path) in [
        (
            Event::UserAction(action.clone(), ClientId::new(2), None, None),
            "/UserAction/0/SearchInput/input",
        ),
        (
            Event::ActionComplete(action, None, Default::default()),
            "/ActionComplete/0/SearchInput/input",
        ),
        (
            Event::InitialKeybinds(keybinds.clone()),
            "/InitialKeybinds/0/1/0/1/0/SearchInput/input",
        ),
        (
            Event::ModeUpdate(ModeInfo {
                keybinds,
                ..Default::default()
            }),
            "/ModeUpdate/keybinds/0/1/0/1/0/SearchInput/input",
        ),
    ] {
        let mut wire = encode_event(&event).unwrap();
        assert_eq!(wire, serde_json::to_value(&event).unwrap());
        assert_eq!(wire.pointer(path).unwrap(), &json!([0, 128, 255]));
        assert_eq!(decode_event(wire.clone()).unwrap(), event);
        *wire.pointer_mut(path).unwrap() = marker(255, 1);
        assert!(decode_event(wire).is_err(), "{path}");
    }
}

type Swaps = (
    Option<Vec<SwapTiledLayout>>,
    Option<Vec<SwapFloatingLayout>>,
);

/// Tiled and floating swap layouts, one entry for each constraint after an unconstrained one.
fn swaps(constraints: &[LayoutConstraint]) -> Swaps {
    let constraints = [&[LayoutConstraint::NoConstraint], constraints].concat();
    let tiled = constraints.iter().map(|constraint| {
        let layouts = [(constraint.clone(), TiledPaneLayout::default())];
        (layouts.into(), Some("tiled".into()))
    });
    let floating = constraints.iter().map(|constraint| {
        let layouts = [(constraint.clone(), vec![FloatingPaneLayout::default()])];
        (layouts.into(), Some("floating".into()))
    });
    (Some(tiled.collect()), Some(floating.collect()))
}

fn new_tab((swap_tiled_layouts, swap_floating_layouts): Swaps) -> Action {
    Action::NewTab {
        layout_source: Some("compact".into()),
        unresolved_layout_dir: None,
        tiled_layout: Some(TiledPaneLayout {
            name: Some("pane".into()),
            ..Default::default()
        }),
        floating_layouts: vec![FloatingPaneLayout::default()],
        swap_tiled_layouts,
        swap_floating_layouts,
        tab_name: Some("work".into()),
        should_change_focus_to_new_tab: true,
        cwd: Some("/tmp".into()),
        initial_panes: None,
        first_pane_unblock_condition: None,
    }
}

fn override_layout(tabs: Vec<Swaps>) -> Action {
    let tab = |(swap_tiled_layouts, swap_floating_layouts)| TabLayoutInfo {
        tab_index: Default::default(),
        tab_name: Some("work".into()),
        tiled_layout: TiledPaneLayout::default(),
        floating_layouts: vec![FloatingPaneLayout::default()],
        swap_tiled_layouts,
        swap_floating_layouts,
    };
    Action::OverrideLayout {
        tabs: tabs.into_iter().map(tab).collect(),
        retain_existing_terminal_panes: true,
        retain_existing_plugin_panes: false,
        apply_only_to_active_tab: true,
        unresolved_layout: None,
        layout_source: None,
    }
}

pub(super) fn confirmed(action: Action) -> Action {
    Action::SkipConfirm {
        action: Box::new(action),
    }
}

/// Every event that carries actions. The bindings keep a neighbor on each side of `action`.
pub(super) fn action_events(action: &Action) -> [Event; 4] {
    let quit = |key: &str| (key.parse().unwrap(), vec![Action::Quit]);
    let keybinds = vec![
        (
            InputMode::Normal,
            vec![
                quit("a"),
                ("b".parse().unwrap(), vec![Action::Copy, action.clone()]),
                quit("c"),
            ],
        ),
        (InputMode::Tab, vec![quit("d")]),
    ];
    [
        Event::UserAction(action.clone(), ClientId::new(2), None, None),
        Event::ActionComplete(action.clone(), None, Default::default()),
        Event::InitialKeybinds(keybinds.clone()),
        Event::ModeUpdate(ModeInfo {
            keybinds,
            ..Default::default()
        }),
    ]
}

/// Where a loaded override came from is a host path. No codec may carry it.
#[test]
fn a_plugin_never_receives_the_source_of_a_loaded_override() {
    use yinz_types::input::actions::LayoutSource;
    let bare = override_layout(vec![(None, None)]);
    let mut loaded = bare.clone();
    let Action::OverrideLayout { layout_source, .. } = &mut loaded else {
        unreachable!()
    };
    *layout_source = Some(LayoutSource {
        reference: Default::default(),
        is_default: false,
    });
    for (loaded, bare) in [
        (loaded.clone(), bare.clone()),
        (confirmed(loaded), confirmed(bare)),
    ] {
        for (event, expected) in action_events(&loaded).iter().zip(&action_events(&bare)) {
            assert_ne!(event, expected);
            assert_eq!(
                encode_event(event).unwrap(),
                encode_event(expected).unwrap()
            );
            crate::postcard::tests::events::round_trip(event, expected).unwrap();
        }
    }
}

/// Actions that plain JSON cannot carry, each with the action that plugins receive.
pub(super) fn projected_actions() -> Vec<(Action, Action)> {
    use LayoutConstraint::{ExactPanes, MaxPanes, MinPanes};
    let mut cases = vec![];
    for constraint in [MaxPanes(5), MinPanes(0), ExactPanes(usize::MAX)] {
        let counted = || swaps(std::slice::from_ref(&constraint));
        let actions = [
            (new_tab(counted()), new_tab((None, None))),
            // Each set of swap layouts is kept or left out as a whole.
            (
                new_tab((counted().0, swaps(&[]).1)),
                new_tab((None, swaps(&[]).1)),
            ),
            (
                new_tab((swaps(&[]).0, counted().1)),
                new_tab((swaps(&[]).0, None)),
            ),
            (
                override_layout(vec![counted(), swaps(&[]), (None, None)]),
                override_layout(vec![(None, None), swaps(&[]), (None, None)]),
            ),
        ];
        for (action, expected) in actions {
            cases.push((
                confirmed(confirmed(action.clone())),
                confirmed(confirmed(expected.clone())),
            ));
            cases.push((action, expected));
        }
    }
    cases
}

#[test]
fn actions_with_pane_count_swap_layouts_reach_plugins_without_them() {
    for (action, expected) in projected_actions() {
        for (event, expected) in action_events(&action).iter().zip(action_events(&expected)) {
            let wire = encode_event(event).unwrap_or_else(|error| panic!("{error:#}: {event:?}"));
            assert_eq!(wire, serde_json::to_value(&expected).unwrap());
            assert_eq!(decode_event(wire).unwrap(), expected);
        }
    }
    // Swap layouts that JSON can carry are not left out.
    for action in [
        new_tab(swaps(&[])),
        confirmed(override_layout(vec![swaps(&[]), swaps(&[])])),
    ] {
        for event in action_events(&action) {
            let wire = encode_event(&event).unwrap();
            assert_eq!(wire, serde_json::to_value(&event).unwrap());
            assert_eq!(decode_event(wire).unwrap(), event);
        }
    }
}

#[cfg(unix)]
#[test]
fn an_action_that_json_refuses_reaches_plugins_as_no_op_beside_the_others() {
    use std::os::unix::ffi::OsStringExt;
    let mut action = new_tab(swaps(&[LayoutConstraint::MaxPanes(5)]));
    let Action::NewTab { cwd, .. } = &mut action else {
        unreachable!()
    };
    *cwd = Some(std::ffi::OsString::from_vec(b"/tmp/\xff".to_vec()).into());
    for action in [action.clone(), confirmed(action)] {
        for (event, expected) in action_events(&action)
            .iter()
            .zip(action_events(&Action::NoOp))
        {
            assert_eq!(
                decode_event(encode_event(event).unwrap()).unwrap(),
                expected
            );
        }
    }
}

#[test]
fn context_menu_events_omit_actions_and_decode_with_empty_actions() {
    let context = ContextMenuContext {
        request_id: ContextMenuRequestId::new(11),
        click: (9, 10),
        click_in_pane: (2, 3),
        items: vec![ContextMenuItem {
            id: Some(ContextMenuItemId::new(6)),
            label: "Search".into(),
            context: [("target".into(), "selection".into())].into(),
            actions: vec![Action::SearchInput {
                input: vec![128, 255],
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    for event in [
        Event::ContextMenuRequested(Box::new(context.clone())),
        Event::ContextMenuItemSelected {
            label: "Search".into(),
            item_context: [("picked".into(), "yes".into())].into(),
            context: Box::new(context),
        },
    ] {
        let wire = encode_event(&event).unwrap();
        let projected = if let Some(context) = wire.get("ContextMenuRequested") {
            context
        } else {
            assert_eq!(
                wire["ContextMenuItemSelected"]["item_context"],
                json!({"picked":"yes"})
            );
            &wire["ContextMenuItemSelected"]["context"]
        };
        assert_eq!(projected["click"], json!([9, 10]));
        assert_eq!(projected["click_in_pane"], json!([2, 3]));
        assert_eq!(
            projected["items"][0]["context"],
            json!({"target":"selection"})
        );
        assert!(projected["items"][0].get("actions").is_none());
        let mut expected = event;
        match &mut expected {
            Event::ContextMenuRequested(context)
            | Event::ContextMenuItemSelected { context, .. } => context.items[0].actions.clear(),
            _ => unreachable!(),
        }
        assert_eq!(decode_event(wire).unwrap(), expected);
    }
}

/// The host fails a plugin whose event it cannot encode. A folder or file whose name is not
/// UTF-8 is ordinary on Unix, so it must reach the plugin as readable text instead.
#[cfg(unix)]
#[test]
fn events_with_a_path_that_is_not_utf8_carry_its_readable_form() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};
    use yinz_types::{
        command::PaneTarget,
        data::{HookPayload, PaneInfo, PaneInfoProcess, PaneManifest, SessionInfo},
        input::hooks::HookPoint,
        internal_ids::{TabPosition, TerminalId},
        pane_tabs::{PaneTabDescriptor, PaneTabInfo, PaneTabsId, PaneTabsInfo},
    };

    let raw = PathBuf::from(OsStr::from_bytes(b"/work/caf\xe9"));
    let readable = PathBuf::from("/work/caf\u{fffd}");
    let pane_id = PaneId::Terminal(TerminalId::new(3));
    let files = |path: &PathBuf| vec![("/work/plain".into(), None), (path.clone(), None)];
    let pane_tabs = |path: &PathBuf| PaneTabsInfo {
        overlay_group: false,
        id: PaneTabsId(1),
        pane_id,
        tabs: vec![PaneTabInfo {
            descriptor: PaneTabDescriptor {
                metadata: Default::default(),
                label: "Files".into(),
                location: "yinz:strider".into(),
                configuration: Default::default(),
                initial_cwd: Some(path.clone()),
            },
            plugin_id: None,
            terminal_id: None,
            state: Default::default(),
        }],
        active: 0,
        bar_focused: vec![],
    };
    let manifest = |path: &PathBuf| PaneManifest {
        panes: [(
            TabPosition::new(0),
            vec![PaneInfo {
                id: pane_id,
                pane_tabs: Some(pane_tabs(path)),
                process: PaneInfoProcess {
                    target: PaneTarget::Bubblewrap { root: path.clone() },
                    ..Default::default()
                },
                ..Default::default()
            }],
        )]
        .into(),
    };
    let events = |path: &PathBuf| {
        let mut session = SessionInfo::new("work".into());
        session.panes = manifest(path);
        [
            Event::Hook {
                point: HookPoint::PaneExit,
                payload: HookPayload::PaneExit {
                    pane_id: TerminalId::new(3),
                    exit_code: Some(1),
                    cwd: Some(path.clone()),
                    command: Some("make".into()),
                    held: true,
                },
            },
            Event::CwdChanged(pane_id, path.clone(), vec![ClientId::new(1)]),
            Event::HostFolderChanged(path.clone()),
            Event::FileSystemCreate(files(path)),
            Event::FileSystemRead(files(path)),
            Event::FileSystemUpdate(files(path)),
            Event::FileSystemDelete(files(path)),
            Event::PaneUpdate(manifest(path)),
            Event::PaneTabsUpdate(vec![pane_tabs(path)]),
            Event::SessionUpdate(vec![session], vec![]),
            Event::ModeUpdate(ModeInfo {
                editor: Some(path.clone()),
                shell: Some(path.clone()),
                ..Default::default()
            }),
        ]
    };
    let mut refused = vec![];
    for (event, expected) in events(&raw).into_iter().zip(events(&readable)) {
        if !matches!(event, Event::ModeUpdate(_)) {
            crate::postcard::tests::events::round_trip(&event, &expected).unwrap();
        }
        match encode_event(&event) {
            Ok(wire) => assert_eq!(decode_event(wire).unwrap(), expected),
            Err(error) => {
                refused.push(format!(
                    "{:?}: {error:#}",
                    yinz_types::data::EventType::from(&event)
                ));
            },
        }
    }
    assert!(refused.is_empty(), "not encoded: {refused:#?}");
}

/// Only the parts that JSON refuses change, also when an event needs both projections.
#[cfg(unix)]
#[test]
fn a_mode_update_projects_its_paths_and_its_actions_and_keeps_the_rest() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};
    let raw = || PathBuf::from(OsString::from_vec(b"/bin/caf\xe9".to_vec()));
    let mut refused = new_tab(swaps(&[]));
    let Action::NewTab { cwd, .. } = &mut refused else {
        unreachable!()
    };
    *cwd = Some(raw());
    let mode = |action: Action, editor: PathBuf| {
        Event::ModeUpdate(ModeInfo {
            keybinds: vec![(
                InputMode::Normal,
                vec![("a".parse().unwrap(), vec![Action::Copy, action])],
            )],
            editor: Some(editor),
            shell: Some("/bin/z\u{fffd}sh λ".into()),
            session_name: Some("work".into()),
            ..Default::default()
        })
    };
    assert_eq!(
        encode_event(&mode(refused, raw())).unwrap(),
        serde_json::to_value(mode(Action::NoOp, "/bin/caf\u{fffd}".into())).unwrap()
    );
    let valid = mode(Action::Copy, "/bin/vi".into());
    assert_eq!(
        encode_event(&valid).unwrap(),
        serde_json::to_value(&valid).unwrap()
    );
}

/// What a host with one more action sends. Only that action is lost.
#[test]
fn a_lenient_decode_replaces_unknown_actions_and_nothing_else() {
    use crate::decode_event_lenient;
    let unknown = json!({"FutureAction": {"deep": [1]}});
    let wrapped = json!({"SkipConfirm": {"action": unknown}});
    let keybinds = |action: &Value| json!([["Normal", [["a", ["Copy", action]], ["b", ["Quit"]]]]]);
    let key = |key: &str| key.parse().unwrap();
    let bound = vec![(
        InputMode::Normal,
        vec![
            (key("a"), vec![Action::Copy, Action::NoOp]),
            (key("b"), vec![Action::Quit]),
        ],
    )];
    let mut mode = encode_event(&Event::ModeUpdate(ModeInfo::default())).unwrap();
    let encoded_keys = encode_event(&Event::InitialKeybinds(bound.clone())).unwrap();
    for action in [&unknown, &wrapped] {
        let mut keys = encoded_keys.clone();
        keys["InitialKeybinds"][0][1][0][1][1] = (*action).clone();
        mode["ModeUpdate"]["keybinds"] = keys["InitialKeybinds"].clone();
        assert!(decode_event(keys.clone()).is_err());
        assert_eq!(
            decode_event_lenient(keys).unwrap(),
            Event::InitialKeybinds(bound.clone())
        );
        let Event::ModeUpdate(decoded) = decode_event_lenient(mode.clone()).unwrap() else {
            panic!("expected a mode");
        };
        assert_eq!(decoded.keybinds, bound);
        for (event, decoded) in [
            (
                json!({"UserAction": [action, 1, null, null]}),
                Event::UserAction(Action::NoOp, ClientId::new(1), None, None),
            ),
            (
                json!({"ActionComplete": [action, null, {"a": "b"}]}),
                Event::ActionComplete(Action::NoOp, None, [("a".into(), "b".into())].into()),
            ),
        ] {
            assert!(decode_event(event.clone()).is_err());
            assert_eq!(decode_event_lenient(event).unwrap(), decoded);
        }
    }
    // Everything else that does not decode is still an error.
    for event in [
        Value::Null,
        json!({"FutureEvent": 1}),
        json!({"UserAction": ["Copy", "client", null, null]}),
        json!({"InitialKeybinds": keybinds(&unknown)[0]}),
    ] {
        assert!(decode_event_lenient(event.clone()).is_err(), "{event}");
    }
}
