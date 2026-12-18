use super::*;

#[test]
fn context_menu_shortening_preserves_scheme_whitespace_and_codepoints() {
    assert_eq!(shorten("\u{feff} hello\u{a0}\tworld \n"), "hello world");
    assert_eq!(shorten("\u{85}a"), "\u{85}a");
    assert_eq!(shorten(&"界".repeat(24)), "界".repeat(24));
    assert_eq!(shorten(&"界".repeat(25)), format!("{}…", "界".repeat(24)));
}

#[test]
fn context_menu_copy_preserves_metadata_and_cleans_separators() {
    let mut copy = ContextMenuItem::new("Copy", vec![]);
    copy.context.insert("custom".into(), "retained".into());
    let close = ContextMenuItem::new("Close", vec![]);
    let items = vec![
        ContextMenuItem::separator(),
        copy.clone(),
        ContextMenuItem::separator(),
        ContextMenuItem::separator(),
        close.clone(),
        ContextMenuItem::separator(),
    ];
    assert_eq!(configured_items(items.clone(), None), vec![close]);
    let result = configured_items(items, Some(" selected "));
    copy.label = "Copy \"selected\"".into();
    assert_eq!(result[0], copy);
    assert_eq!(result.len(), 3);
}

#[test]
fn context_menu_opener_preserves_pending_and_probe_order() {
    for order in [["open", "xdg-open"], ["xdg-open", "open"]] {
        let mut opener = LinkOpener::default();
        assert!(opener.open("old".into()).is_none());
        assert!(opener.open("latest".into()).is_none());
        assert!(opener.probe_result(order[0], Some(1)).is_none());
        assert!(opener.probe_result(order[1], None).is_none());
        let Some(PluginCommand::RunCommand(argv, ..)) = opener.probe_result(order[0], Some(0))
        else {
            panic!("successful probe must flush pending URL");
        };
        assert_eq!(argv, vec![order[0], "latest"]);
        assert!(opener.probe_result(order[1], Some(0)).is_none());
        let Some(PluginCommand::RunCommand(argv, ..)) = opener.open("next".into()) else {
            panic!("known opener must dispatch immediately");
        };
        assert_eq!(argv, vec!["xdg-open", "next"]);
    }
}

#[test]
fn context_menu_sdk_flushes_pending_link_after_probe() {
    use yinz_plugin_sdk::{
        testing::{parent, Harness},
        Actor, TypedReply,
    };
    let mut plugin = ContextMenu::default();
    plugin.opener.open("https://example.com".into());
    let mut menu = Harness::start(plugin, parent()).unwrap();
    menu.expect(
        PluginCommand::RunCommand(
            vec!["open".into(), "https://example.com".into()],
            BTreeMap::new(),
            Default::default(),
            BTreeMap::new(),
            Some(64),
            None,
        ),
        TypedReply::Unit(()),
    )
    .unwrap();
    menu.update(
        Actor {
            id: 1,
            generation: None,
        },
        Event::RunCommandResult(
            Some(0),
            vec![],
            vec![],
            BTreeMap::from([("probe".into(), "open".into())]),
        ),
    )
    .unwrap();
}

#[test]
fn context_menu_request_preserves_configured_copy() {
    use yinz_plugin_sdk::{
        testing::{parent, Harness},
        Actor, TypedReply,
    };
    let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
    let copy = ContextMenuItem::new("Copy", vec![]);
    let context = ContextMenuContext {
        client_id: yinz_plugin_sdk::types::internal_ids::ClientId::new(1),
        selected_text: Some("hello".into()),
        items: vec![copy],
        ..Default::default()
    };
    menu.expect(
        PluginCommand::SetContextMenu {
            request_id: context.request_id,
            items: vec![ContextMenuItem::new("Copy \"hello\"", vec![])],
        },
        TypedReply::Unit(()),
    )
    .unwrap();
    menu.update(
        Actor {
            id: 1,
            generation: None,
        },
        Event::ContextMenuRequested(Box::new(context)),
    )
    .unwrap();
    menu.verify().unwrap();
}

#[test]
fn context_menu_selection_rejects_foreign_actor() {
    use yinz_plugin_sdk::{
        testing::{parent, Harness},
        Actor,
    };
    let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
    for id in [0, 2] {
        menu.update(
            Actor {
                id,
                generation: None,
            },
            Event::ContextMenuItemSelected {
                label: "Duplicate agent".into(),
                item_context: BTreeMap::from([("action".into(), "duplicate_agent".into())]),
                context: Box::new(ContextMenuContext {
                    client_id: yinz_plugin_sdk::types::internal_ids::ClientId::new(1),
                    pane_ref: Some("abcdef012345".into()),
                    ..Default::default()
                }),
            },
        )
        .unwrap();
    }
    menu.verify().unwrap();
}
