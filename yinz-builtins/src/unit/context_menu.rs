use super::*;
use serde_json::json;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        command::PaneTarget,
        data::{ContextMenuLink, PaneInfo},
        input::{actions::Action, layout::RunPluginOrAlias},
        internal_ids::{ClientId, ContextMenuItemId, PluginId, TerminalId},
        pane_id::PaneId,
    },
    Actor,
};

fn agent_context() -> ContextMenuContext {
    ContextMenuContext {
        client_id: ClientId::new(2),
        pane_id: PaneId::Terminal(TerminalId::new(7)),
        pane_ref: Some("abcdef012345".into()),
        ..Default::default()
    }
}

fn agent_pane() -> PaneInfo {
    let mut pane = PaneInfo {
        id: agent_context().pane_id,
        ..Default::default()
    };
    pane.process.agent = Some(
        serde_json::from_value(json!({
            "kind": "codex", "state": "Idle"
        }))
        .unwrap(),
    );
    pane
}

fn expect_environment(menu: &mut Harness<ContextMenu>, environment: serde_json::Value) {
    menu.expect_raw(json!({"ChangeHostFolder": "/"}), Ok(json!(null)));
    menu.expect_raw(json!("GetSessionEnvironmentVariables"), Ok(environment));
}

/// A menu for client 2 that has loaded and found `xdg-open`.
fn loaded_menu(environment: serde_json::Value) -> Harness<ContextMenu> {
    let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
    menu.expect(
        PluginCommand::Subscribe(
            [
                EventType::ContextMenuRequested,
                EventType::ContextMenuItemSelected,
                EventType::RunCommandResult,
            ]
            .into(),
        ),
        TypedReply::Unit(()),
    )
    .unwrap();
    expect_environment(&mut menu, environment);
    for executable in ["xdg-open", "open"] {
        menu.expect_raw(
            json!({"RunCommand": [
                [executable, "--help"], {}, "", {"probe": executable}, 64, null
            ]}),
            Ok(json!(null)),
        );
    }
    menu.load(client(), BTreeMap::new(), false).unwrap();
    let context = BTreeMap::from([("probe".into(), "xdg-open".into())]);
    let probed = Event::RunCommandResult(Some(0), vec![], vec![], context);
    menu.update(client(), probed).unwrap();
    menu
}

fn client() -> Actor {
    Actor {
        id: 2,
        generation: None,
    }
}

/// A right-click on `matched`, highlighted by a plugin in a pane whose folder is `/work`.
fn link_context(matched: &str) -> ContextMenuContext {
    ContextMenuContext {
        link: Some(ContextMenuLink {
            matched: matched.into(),
            context: BTreeMap::from([("cwd".into(), "/work".into())]),
            ..Default::default()
        }),
        ..agent_context()
    }
}

fn url_item(label: &str, action: &str, url: &str) -> ContextMenuItem {
    let mut item = ContextMenuItem::new(label, vec![]);
    item.context = [("action", action), ("url", url)]
        .map(|(key, value)| (key.into(), value.into()))
        .into();
    item
}

fn selected(action: &str, url: &str, context: &ContextMenuContext) -> Event {
    Event::ContextMenuItemSelected {
        label: String::new(),
        item_context: url_item("", action, url).context,
        context: Box::new(context.clone()),
    }
}

fn expect_pane(menu: &mut Harness<ContextMenu>, pane: Option<PaneInfo>) {
    menu.expect(
        PluginCommand::GetPaneInfo(agent_context().pane_id),
        TypedReply::PaneInfo(pane),
    )
    .unwrap();
}

/// Panes whose paths are not this machine's: connecting, connected, a shell without a launch
/// target, and one that is gone.
fn panes_elsewhere() -> Vec<Option<PaneInfo>> {
    let ssh = PaneTarget::ssh("server").unwrap();
    let on = |target: &PaneTarget, host: Option<&str>| {
        let mut pane = PaneInfo::default();
        pane.process.target = target.clone();
        pane.process.host = host.map(str::to_owned);
        Some(pane)
    };
    vec![
        on(&ssh, None),
        on(&ssh, Some("server")),
        on(&PaneTarget::Local, Some("server")),
        None,
    ]
}

#[test]
fn context_menu_opens_highlighted_paths_like_a_click_on_them() {
    let environment = json!({"HOME": "/home/me", "PROJECT": "/project"});
    let mut menu = loaded_menu(environment);
    for (matched, path, line) in [
        ("./src/main.rs:42", "/work/./src/main.rs", Some(42)),
        ("src/main.rs:42:7", "/work/src/main.rs", Some(42)),
        ("~/notes", "/home/me/notes", None),
        ("$PROJECT/a.rs", "/project/a.rs", None),
        ("/etc/hosts", "/etc/hosts", None),
        // A file whose name is a scheme, not a URL.
        ("file:12", "/work/file", Some(12)),
    ] {
        expect_pane(&mut menu, Some(PaneInfo::default()));
        menu.expect_raw(
            json!({"FsMetadata": {"path": format!("/host{path}"), "follow_symlinks": true}}),
            Ok(json!({"is_dir": false, "is_file": true, "is_symlink": false, "len": 4})),
        );
        menu.expect_raw(
            json!({"OpenFileFloating": [
                {"path": path, "line_number": line, "cwd": null}, null, {}
            ]}),
            Ok(json!(null)),
        );
        let event = selected("open_link", matched, &link_context(matched));
        menu.update(client(), event).unwrap();
        menu.verify().unwrap();
    }
}

#[test]
fn context_menu_browses_highlighted_directories() {
    let mut menu = loaded_menu(json!({}));
    expect_pane(&mut menu, Some(PaneInfo::default()));
    menu.expect_raw(
        json!({"FsMetadata": {"path": "/host/work/src", "follow_symlinks": true}}),
        Ok(json!({"is_dir": true, "is_file": false, "is_symlink": false, "len": 4})),
    );
    menu.expect(
        crate::open_path::browse("/work/src".into()),
        TypedReply::Unit(()),
    )
    .unwrap();
    let event = selected("open_link", "src", &link_context("src"));
    menu.update(client(), event).unwrap();
    menu.verify().unwrap();
}

#[test]
fn context_menu_opens_highlighted_urls_with_the_desktop() {
    let mut menu = loaded_menu(json!({}));
    for url in ["https://example.test/a", "http://localhost:8080"] {
        menu.expect_raw(
            json!({"RunCommand": [["xdg-open", url], {}, "", {}, 64, null]}),
            Ok(json!(null)),
        );
        let event = selected("open_link", url, &link_context(url));
        menu.update(client(), event).unwrap();
        menu.verify().unwrap();
    }
}

#[test]
fn context_menu_never_opens_a_remote_path_on_this_machine() {
    const FILE: &str = "file:///etc/hosts";
    const WEB: &str = "https://example.test/a";
    for pane in panes_elsewhere() {
        let mut menu = loaded_menu(json!({"HOME": "/home/me"}));
        for (link, url, items) in [
            (Some("./src/main.rs:42"), None, vec![]),
            (Some(FILE), None, vec![]),
            (
                Some(WEB),
                None,
                vec![url_item(&format!("Open {WEB}"), "open_link", WEB)],
            ),
            (
                None,
                Some(FILE),
                vec![url_item("Copy URL", "copy_url", FILE)],
            ),
            (
                None,
                Some(WEB),
                vec![
                    url_item("Copy URL", "copy_url", WEB),
                    url_item("Open URL", "open_url", WEB),
                ],
            ),
        ] {
            let context = ContextMenuContext {
                // The link's pane is looked up even if its transport has no reference.
                pane_ref: None,
                url: url.map(str::to_owned),
                ..link.map_or_else(agent_context, link_context)
            };
            expect_pane(&mut menu, pane.clone());
            menu.expect(
                PluginCommand::SetContextMenu {
                    request_id: context.request_id,
                    items,
                },
                TypedReply::Unit(()),
            )
            .unwrap();
            let requested = Event::ContextMenuRequested(Box::new(context));
            menu.update(client(), requested).unwrap();
            menu.verify().unwrap();
        }

        // The host can become known while the menu is open.
        for (action, target) in [
            ("open_link", "./src/main.rs:42"),
            ("open_link", "~/a"),
            ("open_link", FILE),
            ("open_url", FILE),
        ] {
            expect_pane(&mut menu, pane.clone());
            let event = selected(action, target, &link_context(target));
            menu.update(client(), event).unwrap();
            menu.verify().unwrap();
        }
    }
}

#[test]
fn context_menu_agent_actions_recheck_source_before_dispatch() {
    use yinz_plugin_sdk::types::input::layout::{RunPlugin, RunPluginLocation};
    for (action, flag) in [
        ("duplicate_agent", "duplicate_focused"),
        ("fork_agent", "fork_focused"),
    ] {
        let actor = Actor {
            id: 2,
            generation: None,
        };
        let context = agent_context();
        let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
        let selected = Event::ContextMenuItemSelected {
            label: String::new(),
            item_context: BTreeMap::from([("action".into(), action.into())]),
            context: Box::new(context.clone()),
        };
        menu.expect(
            PluginCommand::GetPaneInfo(context.pane_id),
            TypedReply::PaneInfo(Some(agent_pane())),
        )
        .unwrap();
        menu.expect(
            PluginCommand::RunAction(
                Action::LaunchPlugin {
                    plugin: RunPluginOrAlias::RunPlugin(
                        RunPlugin {
                            location: RunPluginLocation::Yinz(
                                yinz_plugin_sdk::types::data::PluginTag::new("new-agent"),
                            ),
                            ..Default::default()
                        }
                        .with_configuration(BTreeMap::from([
                            ("caller_terminal_pane_id".into(), "7".into()),
                            ("caller_terminal_pane_ref".into(), "abcdef012345".into()),
                            (flag.into(), "true".into()),
                            ("overlay".into(), "true".into()),
                            ("modal".into(), "true".into()),
                        ])),
                    ),
                    should_float: true,
                    should_open_in_place: false,
                    close_replaced_pane: false,
                    skip_cache: false,
                    cwd: None,
                    no_focus: false,
                    tab_id: None,
                },
                BTreeMap::new(),
            ),
            TypedReply::Unit(()),
        )
        .unwrap();
        menu.update(actor.clone(), selected.clone()).unwrap();
        assert!(menu
            .commands()
            .iter()
            .all(|call| call.call.actor == Some(Some(actor.clone()))));
        // A previously valid selection must stop when its pane disappears or loses its agent.
        for missing in [None, Some(PaneInfo::default())] {
            menu.expect(
                PluginCommand::GetPaneInfo(context.pane_id),
                TypedReply::PaneInfo(missing),
            )
            .unwrap();
            menu.update(actor.clone(), selected.clone()).unwrap();
        }
        menu.expect_raw(
            json!({"GetPaneInfo": {"Terminal": 7}}),
            Err("pane lookup failed".into()),
        );
        menu.update(actor, selected).unwrap();
        menu.verify().unwrap();
    }
}

#[test]
fn context_menu_agent_entries_require_a_current_terminal_and_reference() {
    for pane in [None, Some(PaneInfo::default()), Some(agent_pane())] {
        for (id, reference) in [
            (agent_context().pane_id, Some("abcdef012345".into())),
            (
                PaneId::Plugin(PluginId::new(7)),
                Some("abcdef012345".into()),
            ),
            (agent_context().pane_id, None),
        ] {
            let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
            let context = ContextMenuContext {
                pane_id: id,
                pane_ref: reference,
                ..agent_context()
            };
            let mut items = vec![];
            if id == agent_context().pane_id && context.pane_ref.is_some() {
                menu.expect(
                    PluginCommand::GetPaneInfo(id),
                    TypedReply::PaneInfo(pane.clone()),
                )
                .unwrap();
                if pane
                    .as_ref()
                    .is_some_and(|pane| pane.process.agent.is_some())
                {
                    for (label, action) in [
                        ("Duplicate agent", "duplicate_agent"),
                        ("Fork agent", "fork_agent"),
                    ] {
                        let mut item = ContextMenuItem::new(label, vec![]);
                        item.context.insert("action".into(), action.into());
                        items.push(item);
                    }
                }
            }
            menu.expect(
                PluginCommand::SetContextMenu {
                    request_id: context.request_id,
                    items,
                },
                TypedReply::Unit(()),
            )
            .unwrap();
            let actor = Actor {
                id: 2,
                generation: None,
            };
            menu.update(
                actor.clone(),
                Event::ContextMenuRequested(Box::new(context.clone())),
            )
            .unwrap();
            if id != agent_context().pane_id || context.pane_ref.is_none() {
                for action in ["duplicate_agent", "fork_agent"] {
                    menu.update(
                        actor.clone(),
                        Event::ContextMenuItemSelected {
                            label: String::new(),
                            item_context: BTreeMap::from([("action".into(), action.into())]),
                            context: Box::new(context.clone()),
                        },
                    )
                    .unwrap();
                }
            }
            menu.verify().unwrap();
        }
    }
}

#[test]
fn context_menu_combines_agent_link_and_configured_items_and_opens_the_link() {
    use yinz_plugin_sdk::types::{
        data::ContextMenuLink,
        internal_ids::{ContextMenuItemId, ContextMenuRequestId},
    };
    const URL: &str = "https://example.test";
    let actor = Actor {
        id: 2,
        generation: None,
    };
    let run = |argv: [&str; 2], context| {
        PluginCommand::RunCommand(
            argv.map(String::from).into(),
            BTreeMap::new(),
            Default::default(),
            context,
            Some(64),
            None,
        )
    };
    let dispatching = |label: &str, action: &str| {
        let mut item = ContextMenuItem::new(label, vec![]);
        item.context.insert("action".into(), action.into());
        item
    };
    let mut open = dispatching(&format!("Open {URL}"), "open_link");
    open.context.insert("url".into(), URL.into());
    let copy = |label: &str| ContextMenuItem::new(label, vec![]).with_id(ContextMenuItemId::new(1));
    let close = ContextMenuItem::new("Close pane", vec![]).with_id(ContextMenuItemId::new(2));

    let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
    let events = [
        EventType::ContextMenuRequested,
        EventType::ContextMenuItemSelected,
        EventType::RunCommandResult,
    ];
    menu.expect(
        PluginCommand::Subscribe(events.into()),
        TypedReply::Unit(()),
    )
    .unwrap();
    expect_environment(&mut menu, json!({}));
    for executable in ["xdg-open", "open"] {
        let context = BTreeMap::from([("probe".into(), executable.into())]);
        menu.expect(run([executable, "--help"], context), TypedReply::Unit(()))
            .unwrap();
    }
    menu.load(actor.clone(), BTreeMap::new(), false).unwrap();

    for pane in [None, Some(PaneInfo::default()), Some(agent_pane())] {
        for (selected_text, label) in [
            (None, None),
            (Some("hello".into()), Some("Copy \"hello\"".into())),
            (
                Some(format!("  {}\n", "🙂".repeat(25))),
                Some(format!("Copy \"{}…\"", "🙂".repeat(24))),
            ),
        ] {
            let context = ContextMenuContext {
                request_id: ContextMenuRequestId::new(73),
                items: vec![
                    ContextMenuItem::separator(),
                    copy("Copy"),
                    ContextMenuItem::separator(),
                    close.clone(),
                    ContextMenuItem::separator(),
                ],
                selected_text,
                link: Some(ContextMenuLink {
                    matched: URL.into(),
                    ..Default::default()
                }),
                ..agent_context()
            };
            let mut items = vec![];
            if pane
                .as_ref()
                .is_some_and(|pane| pane.process.agent.is_some())
            {
                items.extend([
                    dispatching("Duplicate agent", "duplicate_agent"),
                    dispatching("Fork agent", "fork_agent"),
                    ContextMenuItem::separator(),
                ]);
            }
            items.extend([open.clone(), ContextMenuItem::separator()]);
            if let Some(label) = label {
                items.extend([copy(&label), ContextMenuItem::separator()]);
            }
            items.push(close.clone());
            menu.expect(
                PluginCommand::GetPaneInfo(context.pane_id),
                TypedReply::PaneInfo(pane.clone()),
            )
            .unwrap();
            menu.expect(
                PluginCommand::SetContextMenu {
                    request_id: context.request_id,
                    items,
                },
                TypedReply::Unit(()),
            )
            .unwrap();
            let event = Event::ContextMenuRequested(Box::new(context));
            menu.update(actor.clone(), event).unwrap();
        }
    }

    let context = BTreeMap::from([("probe".into(), "xdg-open".into())]);
    let probed = Event::RunCommandResult(Some(0), vec![], vec![], context);
    menu.update(actor.clone(), probed).unwrap();
    menu.expect(
        run(["xdg-open", URL], BTreeMap::new()),
        TypedReply::Unit(()),
    )
    .unwrap();
    let selected = Event::ContextMenuItemSelected {
        label: String::new(),
        item_context: open.context,
        context: Box::new(agent_context()),
    };
    menu.update(actor, selected).unwrap();
    menu.verify().unwrap();
}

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
    let context = agent_context();
    let selected = Event::ContextMenuItemSelected {
        label: "Duplicate agent".into(),
        item_context: BTreeMap::from([("action".into(), "duplicate_agent".into())]),
        context: Box::new(context.clone()),
    };
    let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
    let actor = |id| Actor {
        id,
        generation: None,
    };
    for id in [0, 1] {
        menu.update(actor(id), selected.clone()).unwrap();
    }
    menu.verify().unwrap();

    // The same selection must reach the source lookup for its owner.
    // Otherwise an invalid fixture would also make the rejections pass.
    menu.expect(
        PluginCommand::GetPaneInfo(context.pane_id),
        TypedReply::PaneInfo(None),
    )
    .unwrap();
    menu.update(actor(context.client_id.get()), selected)
        .unwrap();
    menu.verify().unwrap();
}

#[test]
fn context_menu_load_subscribes_then_probes_link_openers() {
    let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
    menu.expect(
        PluginCommand::Subscribe(
            [
                EventType::ContextMenuRequested,
                EventType::ContextMenuItemSelected,
                EventType::RunCommandResult,
            ]
            .into(),
        ),
        TypedReply::Unit(()),
    )
    .unwrap();
    expect_environment(&mut menu, json!({}));
    for executable in ["xdg-open", "open"] {
        menu.expect_raw(
            json!({"RunCommand": [
                [executable, "--help"], {}, "", {"probe": executable}, 64, null
            ]}),
            Ok(json!(null)),
        );
    }
    menu.load(
        Actor {
            id: 1,
            generation: None,
        },
        BTreeMap::new(),
        false,
    )
    .unwrap();
    menu.verify().unwrap();
}

#[test]
fn context_menu_link_entry_follows_agent_entries_and_opens_its_url() {
    let url = "https://example.test";
    let actor = Actor {
        id: 2,
        generation: None,
    };
    let entry = |label: &str, context: &[(&str, &str)]| {
        let mut item = ContextMenuItem::new(label, vec![]);
        item.context = context
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect();
        item
    };
    let copy = |label| ContextMenuItem::new(label, vec![]).with_id(ContextMenuItemId::new(1));
    let close = ContextMenuItem::new("Close pane", vec![]).with_id(ContextMenuItemId::new(2));
    let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
    let context = ContextMenuContext {
        items: vec![
            ContextMenuItem::separator(),
            copy("Copy"),
            ContextMenuItem::separator(),
            close.clone(),
            ContextMenuItem::separator(),
        ],
        selected_text: Some("hello".into()),
        link: Some(ContextMenuLink {
            matched: url.into(),
            ..Default::default()
        }),
        ..agent_context()
    };
    let open = entry(
        "Open https://example.test",
        &[("action", "open_link"), ("url", url)],
    );
    menu.expect(
        PluginCommand::GetPaneInfo(context.pane_id),
        TypedReply::PaneInfo(Some(agent_pane())),
    )
    .unwrap();
    menu.expect(
        PluginCommand::SetContextMenu {
            request_id: context.request_id,
            items: vec![
                entry("Duplicate agent", &[("action", "duplicate_agent")]),
                entry("Fork agent", &[("action", "fork_agent")]),
                ContextMenuItem::separator(),
                open.clone(),
                ContextMenuItem::separator(),
                copy("Copy \"hello\""),
                ContextMenuItem::separator(),
                close,
            ],
        },
        TypedReply::Unit(()),
    )
    .unwrap();
    menu.update(
        actor.clone(),
        Event::ContextMenuRequested(Box::new(context.clone())),
    )
    .unwrap();

    menu.update(
        actor.clone(),
        Event::RunCommandResult(
            Some(0),
            vec![],
            vec![],
            BTreeMap::from([("probe".into(), "xdg-open".into())]),
        ),
    )
    .unwrap();
    menu.expect_raw(
        json!({"RunCommand": [["xdg-open", url], {}, "", {}, 64, null]}),
        Ok(json!(null)),
    );
    menu.update(
        actor,
        Event::ContextMenuItemSelected {
            label: open.label,
            item_context: open.context,
            context: Box::new(context),
        },
    )
    .unwrap();
    menu.verify().unwrap();
}

#[test]
fn context_menu_copies_and_opens_the_url_under_the_pointer() {
    let actor = Actor {
        id: 2,
        generation: None,
    };
    let entry = |label: &str, action: &str, url: &str| {
        let mut item = ContextMenuItem::new(label, vec![]);
        item.context = [("action", action), ("url", url)]
            .map(|(key, value)| (key.into(), value.into()))
            .into();
        item
    };
    let close = ContextMenuItem::new("Close pane", vec![]).with_id(ContextMenuItemId::new(2));
    let web = "https://example.test/a?b=1";
    let editor = "vscode://file/a";
    for (url, openable) in [(web, true), (editor, false)] {
        let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
        let context = ContextMenuContext {
            url: Some(url.into()),
            link: Some(ContextMenuLink {
                matched: "/a".into(),
                ..Default::default()
            }),
            items: vec![close.clone()],
            ..agent_context()
        };
        let copy = entry("Copy URL", "copy_url", url);
        let open = entry("Open URL", "open_url", url);
        let mut items = vec![copy.clone()];
        items.extend(openable.then(|| open.clone()));
        items.extend([
            ContextMenuItem::separator(),
            entry("Open /a", "open_link", "/a"),
            ContextMenuItem::separator(),
            close.clone(),
        ]);
        menu.expect(
            PluginCommand::GetPaneInfo(context.pane_id),
            TypedReply::PaneInfo(Some(PaneInfo::default())),
        )
        .unwrap();
        menu.expect(
            PluginCommand::SetContextMenu {
                request_id: context.request_id,
                items,
            },
            TypedReply::Unit(()),
        )
        .unwrap();
        let requested = Event::ContextMenuRequested(Box::new(context.clone()));
        menu.update(actor.clone(), requested).unwrap();
        for (item, command) in [
            (copy, PluginCommand::CopyToClipboard(url.into())),
            (open, PluginCommand::OpenUrl(url.into())),
        ] {
            menu.expect(command, TypedReply::Unit(())).unwrap();
            let selected = Event::ContextMenuItemSelected {
                label: item.label,
                item_context: item.context,
                context: Box::new(context.clone()),
            };
            menu.update(actor.clone(), selected).unwrap();
        }
        menu.verify().unwrap();
    }
}

#[test]
fn context_menu_merges_published_rows_after_builtin_and_configured_groups() {
    let published = ContextMenuItem {
        published: Some("opaque".into()),
        ..ContextMenuItem::new("Copy", vec![])
    };
    let configured = ContextMenuItem::new("Keep", vec![]).with_id(ContextMenuItemId::new(1));
    for with_builtin in [false, true] {
        let mut menu = Harness::start(ContextMenu::default(), parent()).unwrap();
        let mut context = agent_context();
        context.items = vec![
            ContextMenuItem::separator(),
            ContextMenuItem::new("Copy", vec![]),
            ContextMenuItem::separator(),
        ];
        if with_builtin {
            context.url = Some("https://example.org".into());
            context
                .items
                .extend([configured.clone(), ContextMenuItem::separator()]);
        }
        context.items.push(published.clone());
        menu.expect(
            PluginCommand::GetPaneInfo(context.pane_id),
            TypedReply::PaneInfo(with_builtin.then(agent_pane)),
        )
        .unwrap();
        let mut expected = vec![];
        if with_builtin {
            for (label, action) in [
                ("Duplicate agent", "duplicate_agent"),
                ("Fork agent", "fork_agent"),
                ("Copy URL", "copy_url"),
                ("Open URL", "open_url"),
            ] {
                let mut item = ContextMenuItem::new(label, vec![]);
                item.context.insert("action".into(), action.into());
                if label.ends_with("URL") {
                    item.context
                        .insert("url".into(), context.url.clone().unwrap());
                }
                expected.push(item);
                if matches!(action, "fork_agent" | "open_url") {
                    expected.push(ContextMenuItem::separator());
                }
            }
            expected.extend([configured.clone(), ContextMenuItem::separator()]);
        }
        expected.push(published.clone());
        menu.expect(
            PluginCommand::SetContextMenu {
                request_id: context.request_id,
                items: expected,
            },
            TypedReply::Unit(()),
        )
        .unwrap();
        menu.update(
            Actor {
                id: 2,
                generation: None,
            },
            Event::ContextMenuRequested(Box::new(context)),
        )
        .unwrap();
        menu.verify().unwrap();
    }
}
