use super::*;
use serde_json::json;
use std::collections::BTreeMap;
use yinz_types::data::{Event, PaneContents, PaneId};
use yinz_types::internal_ids::{PluginId, TerminalId};

#[test]
fn postcard_near_limit_completions_follow_update_and_event_revisions() -> Result<()> {
    let mut ready = v1::Ready::fixture();
    ready.capabilities.push(postcard::CAPABILITY.into());
    let handshake = postcard::Handshake::after_ready(&ready).unwrap();
    let control = v1::FrameCodec::new(postcard::MAX_CONTROL);
    // The revision 2 failures fit by 10 and 19 bytes respectively.
    // Either revision 1 wrapper adds 21 bytes.
    let context = |remaining| {
        json!({
            "k": "x".repeat(postcard::MAX_JSON - remaining),
            "yinz.sdk.request": "yinz.sdk:22:1"
        })
    };
    let commands = [
        json!({"RunCommand": [["/usr/bin/true"], {}, "/", context(135), null, null]}),
        json!({"WebRequest": ["http://a/", "Get", {}, {"$yinz-bytes":""}, context(130), null, null]}),
    ];
    for (legacy_id, legacy_worker) in [(6, false), (20, true)] {
        // Leave the other delivery at revision 2 in the same selection.
        let mut offer: Value = control.read_json(&mut handshake.offer()?.as_slice())?;
        offer["PostcardOffer"]["revisions"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["id"] != legacy_id || r["revision"] == 1);
        let (_, selection) = handshake.respond(&control.encode_json(&offer)?)?;
        let selection = selection.unwrap();
        for command in &commands {
            check_postcard_completion(command, &selection, !legacy_worker)?;
            let error = check_postcard_completion(command, &selection, legacy_worker).unwrap_err();
            assert!(error.to_string().contains("completion budget"));
        }
    }
    Ok(())
}

#[test]
fn render_report_uses_cli_pane_keys_and_preserves_contents_and_event_tag() {
    let terminal = PaneContents {
        viewport: vec!["terminal output".into()],
        ..Default::default()
    };
    let plugin = PaneContents {
        viewport: vec!["plugin output".into()],
        ..Default::default()
    };
    let event = Event::PaneRenderReport(
        [
            (PaneId::Terminal(TerminalId::new(7)), terminal.clone()),
            (PaneId::Plugin(PluginId::new(7)), plugin.clone()),
        ]
        .into_iter()
        .collect(),
    );
    assert_eq!(
        event_to_json(&event).unwrap(),
        json!({ "PaneRenderReport": {
            "terminal_7": terminal,
            "plugin_7": plugin,
        } })
    );
    assert_eq!(
        event_to_json(&Event::PaneRenderReport(Default::default())).unwrap(),
        json!({ "PaneRenderReport": {} })
    );
    for event in [
        Event::BeforeClose,
        Event::CommandPaneExited(TerminalId::new(7), None, Default::default()),
    ] {
        assert_eq!(
            event_to_json(&event).unwrap(),
            serde_json::to_value(event).unwrap()
        );
    }
}

#[test]
fn binary_events_use_compact_fields_without_changing_metadata() {
    let bytes = vec![0, 128, 255, b'x'];
    let context = BTreeMap::from([("request".into(), "original".into())]);
    let cases = [
        (
            Event::RunCommandResult(Some(7), bytes.clone(), bytes.clone(), context.clone()),
            vec!["/RunCommandResult/1", "/RunCommandResult/2"],
        ),
        (
            Event::WebRequestResult(
                200,
                BTreeMap::from([("header".into(), "value".into())]),
                bytes.clone(),
                context.clone(),
            ),
            vec!["/WebRequestResult/2"],
        ),
        (
            Event::PaneOutput {
                pane_id: 12,
                data: bytes.clone(),
                context: context.clone(),
            },
            vec!["/PaneOutput/data"],
        ),
        (
            Event::RunCommandOutput {
                data: bytes.clone(),
                stderr: true,
                context,
            },
            vec!["/RunCommandOutput/data"],
        ),
        (
            Event::WebRequestStreamChunk {
                stream_id: "stream".into(),
                chunk: bytes.clone(),
                done: true,
                error: Some("cancelled".into()),
            },
            vec!["/WebRequestStreamChunk/chunk"],
        ),
    ];
    for (event, positions) in cases {
        let mut encoded = event_to_json(&event).unwrap();
        for position in positions {
            let field = encoded.pointer_mut(position).unwrap();
            assert!(
                field.is_object(),
                "{position} was expanded into a JSON array"
            );
            assert_eq!(yinz_types::compact_bytes::decode(field).unwrap(), bytes);
            *field = json!(bytes);
        }
        assert_eq!(encoded, serde_json::to_value(event).unwrap());
    }
}

#[test]
fn context_menu_actions_are_command_only() {
    use yinz_types::data::{ContextMenuContext, PluginCommand};

    let command = yinz_plugin_protocol::decode_command(json!({"SetContextMenu":{
        "request_id":13,"items":[{
            "id":23,"label":"named","shortcut":"N","context":{"item":"named"},
            "disabled":true,"separator":false,"actions":[{"SkipConfirm":{
                "action":{"SearchInput":{"input":[0,128,255]}}
            }}]
        }]
    }}))
    .unwrap();
    let PluginCommand::SetContextMenu { request_id, items } = command else {
        panic!("expected SetContextMenu");
    };
    assert_eq!(items[0].actions.len(), 1);
    let menu = ContextMenuContext {
        request_id,
        pane_id: PaneId::Terminal(TerminalId::new(7)),
        pane_ref: Some("abcdef012345".into()),
        click: (20, 11),
        click_in_pane: (3, 4),
        on_frame: true,
        pane_title: "test pane".into(),
        selected_text: Some("selected".into()),
        items,
        ..Default::default()
    };
    let requested = event_to_json(&Event::ContextMenuRequested(Box::new(menu.clone()))).unwrap();
    let context = &requested["ContextMenuRequested"];
    assert_eq!(context["request_id"], 13);
    assert_eq!(context["pane_id"], json!({"Terminal":7}));
    assert_eq!(context["pane_ref"], "abcdef012345");
    assert_eq!(context["click"], json!([20, 11]));
    assert_eq!(context["click_in_pane"], json!([3, 4]));
    assert_eq!(context["on_frame"], true);
    assert_eq!(context["pane_title"], "test pane");
    assert_eq!(context["selected_text"], "selected");
    assert_eq!(
        context["items"],
        json!([{"id":23,"label":"named","shortcut":"N",
        "context":{"item":"named"},"disabled":true,"separator":false}])
    );
    let selected = event_to_json(&Event::ContextMenuItemSelected {
        label: "selection".into(),
        item_context: [("echo".into(), "plugin data".into())].into(),
        context: Box::new(menu),
    })
    .unwrap();
    assert_eq!(
        selected,
        json!({"ContextMenuItemSelected":{
            "label":"selection","item_context":{"echo":"plugin data"},"context":context
        }})
    );
}
