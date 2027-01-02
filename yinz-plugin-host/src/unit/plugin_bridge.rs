use super::*;
use {yinz_types::data::BareKey, yinz_types::data::KeyWithModifier};

#[test]
fn cached_plugin_events_keep_generation_and_origin_across_attachment_and_reload() {
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    let cached = [
        EventOrPipeMessage::PluginEvent(first, 41, Event::Visible(true), None),
        EventOrPipeMessage::PluginEvent(second, 42, Event::Visible(false), None),
    ];
    let replay = |owner, generation, shared| {
        cached
            .iter()
            .filter_map(|message| {
                let client = message.client_for_replay(owner, generation, shared)?;
                let EventOrPipeMessage::PluginEvent(_, _, event, _) = message else {
                    unreachable!()
                };
                Some((client, event.clone()))
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        replay(first, Some(41), false),
        vec![(first, Event::Visible(true))]
    );
    assert_eq!(
        replay(second, Some(42), false),
        vec![(second, Event::Visible(false))]
    );
    assert!(replay(second, Some(41), false).is_empty());
    assert!(replay(first, Some(43), false).is_empty());
    assert!(replay(first, None, false).is_empty());
    // Shared ownership may move, but commands resumed by this completion must
    // still act for the client which started the operation.
    assert_eq!(
        replay(second, Some(41), true),
        vec![(first, Event::Visible(true))]
    );
    assert_eq!(
        EventOrPipeMessage::Event(None, Event::InputReceived, EventAdmission::Standard)
            .client_for_replay(second, None, false),
        Some(second)
    );
    let targeted = EventOrPipeMessage::Event(
        Some(first),
        Event::CellPixelSizeChanged(None),
        EventAdmission::Standard,
    );
    assert_eq!(targeted.client_for_replay(second, None, true), Some(first));
    assert_eq!(targeted.client_for_replay(first, None, false), Some(first));
    assert_eq!(targeted.client_for_replay(second, None, false), None);
}

fn plugin_config(configuration: &[(&str, &str)]) -> PluginConfig {
    let configuration = configuration
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    PluginConfig {
        repository_root: None,
        installed_commit: None,
        manifest: None,
        path: PathBuf::from("test-plugin"),
        _allow_exec_host_cmd: false,
        location: yinz_runtime::plugin_location::parse_plugin_location("yinz:tab-bar", None)
            .unwrap(),
        initial_userspace_configuration: PluginUserConfiguration::new(configuration),
        initial_cwd: None,
        relative_path: None,
    }
}

#[test]
fn shared_plugins_are_opted_into_through_their_configuration() {
    assert!(!plugin_config(&[]).is_shared());
    assert!(plugin_config(&[("shared", "true")]).is_shared());
    assert!(!plugin_config(&[("shared", "false")]).is_shared());
    assert!(!plugin_config(&[("shared", "yes please")]).is_shared());
}

#[test]
fn intercepted_keypress_batches_are_input_jobs() {
    let events = [(
        ClientId::new(1),
        Event::InterceptedKeyPress(KeyWithModifier::new(BareKey::Char('x'))),
    )];

    assert_eq!(
        summarize_batch_for_stats(events.iter().map(|(_, event)| event)),
        ("InterceptedKeyPress".to_owned(), true)
    );
}

/// The two halves of agent address each other by url, and the launch behind that url has to
/// find the half that is already on screen rather than open a second one.
///
/// The running instance carries the caller context the keybinding stamped on it; the greeting
/// from the other half carries its own, and less of it. Neither is identity.
#[test]
fn caller_context_does_not_hide_a_running_plugin_from_the_launch_lookup() {
    let configuration = |pairs: &[(&str, &str)]| {
        PluginUserConfiguration::new(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    };
    // as launched by the `c` keybinding, which goes through `Pty::spawn_plugin`
    let running = configuration(&[
        ("overlay", "true"),
        ("awaits_placement", "true"),
        ("shared", "true"),
        ("caller_cwd", "/repo"),
        ("caller_terminal_pane_id", "0"),
    ]);
    let at_this_location = HashMap::from([(running, vec![(PluginId::new(7), ClientId::new(1))])]);

    // as asked for by `agents`, whose message is stamped with `caller_cwd` alone
    let greeting = configuration(&[
        ("overlay", "true"),
        ("awaits_placement", "true"),
        ("shared", "true"),
        ("caller_cwd", "/somewhere/else"),
    ]);
    assert_eq!(
        instances_of(&at_this_location, &greeting),
        &[(PluginId::new(7), ClientId::new(1))],
        "the conversation that is already open"
    );

    // and a configuration that differs by something the user actually wrote is still a
    // different plugin
    let other = configuration(&[("overlay", "true"), ("shared", "true")]);
    assert!(
        instances_of(&at_this_location, &other).is_empty(),
        "an overlay that does not await placement is not the same plugin"
    );
}

#[test]
fn shared_plugins_receive_messages_directed_at_any_client() {
    let (plugin_id, owner_client_id, other_client_id) = (1, 1, 2);
    // a message for another client reaches a shared plugin, but not a per-client one
    assert!(PluginBridge::message_is_directed_at_plugin(
        Some(PluginId::new(plugin_id)),
        Some(ClientId::new(other_client_id)),
        &PluginId::new(plugin_id),
        &ClientId::new(owner_client_id),
        true,
    ));
    assert!(!PluginBridge::message_is_directed_at_plugin(
        Some(PluginId::new(plugin_id)),
        Some(ClientId::new(other_client_id)),
        &PluginId::new(plugin_id),
        &ClientId::new(owner_client_id),
        false,
    ));
    // a message for another plugin never reaches it
    assert!(!PluginBridge::message_is_directed_at_plugin(
        Some(PluginId::new(plugin_id + 1)),
        Some(ClientId::new(other_client_id)),
        &PluginId::new(plugin_id),
        &ClientId::new(owner_client_id),
        true,
    ));
    // broadcasts still reach it exactly as before
    assert!(PluginBridge::message_is_directed_at_plugin(
        None,
        None,
        &PluginId::new(plugin_id),
        &ClientId::new(owner_client_id),
        true,
    ));
}

/// The other side of the rule above: a toast outlives the turn that raised it, so the client
/// who clicks one is not always the client whose instance put it up. The single id an update
/// carries has to be the raiser to *reach* a per-client plugin, and the clicker to *act* as
/// the right person on a shared one - and one choice cannot be both.
#[test]
fn a_notification_click_names_the_raiser_only_when_that_is_what_reaches_it() {
    let (raiser, clicker) = (ClientId::new(2), ClientId::new(1));

    // shared: every client reaches the one instance, so the id is spent on the acting client
    assert_eq!(
        crate::client_for_notification_click(true, raiser, clicker),
        clicker,
        "the reveal belongs to whoever clicked"
    );
    // per-client: only the raiser's instance knows about the toast, and naming anybody else
    // drops the click silently
    assert_eq!(
        crate::client_for_notification_click(false, raiser, clicker),
        raiser,
    );
    assert!(PluginBridge::message_is_directed_at_plugin(
        Some(PluginId::new(1)),
        Some(crate::client_for_notification_click(false, raiser, clicker)),
        &PluginId::new(1),
        &raiser,
        false,
    ));

    // and the usual case - one client - is the same id either way
    assert_eq!(
        crate::client_for_notification_click(true, clicker, clicker),
        crate::client_for_notification_click(false, clicker, clicker),
    );
}

/// A builtin plugin that has loaded, for `client`.
fn start_builtin(
    root: &std::path::Path,
    tag: &'static str,
    client: ClientId,
    shared: bool,
) -> RunningPlugin {
    start_builtin_on(root, tag, client, shared, Surface::Pane)
}

fn start_builtin_on(
    root: &std::path::Path,
    tag: &'static str,
    client: ClientId,
    shared: bool,
    surface: Surface,
) -> RunningPlugin {
    use crate::plugin_process::{PluginProcess, Recipe, RunnerSpec};

    let mut env = crate::test_env::test_env();
    env.surface = surface;
    env.client_id = client;
    env.owner_client_id = client;
    env.senders.session.register_attachment(client);
    env.plugin_own_data_dir = root.canonicalize().unwrap();
    env.worker_image = Some(
        crate::plugin_authoring::worker::pin_server_executable()
            .unwrap()
            .into_test_companion(),
    );
    env.plugin_config = plugin_config(if shared { &[("shared", "true")] } else { &[] });
    env.plugin_config.location = RunPluginLocation::Yinz(yinz_types::data::PluginTag::new(tag));
    let spec = RunnerSpec {
        path: tag.into(),
        label: tag.into(),
        required: &[],
        recipe: Recipe::BuiltinSdk {
            tag,
            server_environment: std::env::vars_os,
        },
    };
    let mut running = RunningPlugin::new(
        PluginProcess::start(spec, env, Arc::default()).unwrap(),
        1,
        100,
    );
    running.load(&PluginUserConfiguration::default()).unwrap();
    running
}

/// The builtin at each viewer's own size, shared by both, with `owner` drawn first. The viewer
/// drawn last is the other one.
fn shared_builtin(
    root: &std::path::Path,
    tag: &'static str,
    (owner, own): (ClientId, ClientSize),
    (other, size): (ClientId, ClientSize),
) -> RunningPlugin {
    let running = start_builtin(root, tag, owner, true);
    running.env().senders.session.register_attachment(other);
    running
        .resize
        .start_with_clients(HashMap::from([(owner, own), (other, size)]));
    running
}

fn deliver(plugin: &mut RunningPlugin, client: ClientId, event: Event) -> Vec<PluginRenderAsset> {
    let mut assets = vec![];
    let senders = plugin.env().senders.clone();
    apply_events_to_plugin(
        plugin.env().plugin_id,
        &[],
        plugin,
        [(client, event, EventAdmission::Standard)],
        &mut assets,
        senders,
    )
    .unwrap();
    assets
}

/// Every tab that `client`'s clicks along the first columns switch to. `between` is another
/// viewer whose click comes before each of them.
fn clicked_tabs(
    plugin: &mut RunningPlugin,
    client: ClientId,
    between: Option<ClientId>,
) -> Vec<String> {
    let (sender, screen) = yinz_runtime::channels::unbounded();
    plugin.env_mut().senders.to_screen =
        Some(yinz_runtime::channels::SenderWithContext::new(sender));
    (8..20)
        .map(|column| {
            let click = Event::Mouse(yinz_types::data::Mouse::LeftClick(0, column));
            if let Some(other) = between {
                deliver(plugin, other, click.clone());
                let _ = screen.try_iter().count();
            }
            deliver(plugin, client, click);
            screen
                .try_iter()
                .filter(|(sent, _)| matches!(sent, ScreenInstruction::GoToTab { .. }))
                .map(|(sent, _)| format!("{sent:?}"))
                .collect()
        })
        .collect()
}

#[test]
fn client_size_tab_bar_clicks_use_the_clicking_viewers_layout() {
    use yinz_types::data::{ModeInfo, TabInfo};

    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let wide = (ClientId::new(1), (100, 1));
    let narrow = (ClientId::new(2), (30, 1));
    // The last tab is active, so the narrow bar starts at a later tab than the wide one.
    let tabs = (0..8)
        .map(|index| TabInfo {
            position: yinz_types::internal_ids::TabPosition::new(index),
            name: format!("tab{index}"),
            active: index == 7,
            ..Default::default()
        })
        .collect();
    let events = [
        Event::ModeUpdate(ModeInfo::default()),
        Event::TabUpdate(tabs),
    ];
    let mut reached = vec![];
    for (client, other) in [(wide, narrow), (narrow, wide)] {
        let mut shared = shared_builtin(root.path(), "tab-bar", client, other);
        let mut alone = start_builtin(root.path(), "tab-bar", client.0, false);
        alone.resize.start_with_clients(HashMap::from([client]));
        for (plugin, clients) in [
            (&mut shared, &[client.0, other.0][..]),
            (&mut alone, &[client.0][..]),
        ] {
            for event in &events {
                plugin.update(event).unwrap();
            }
            render_plugin_for_clients(plugin.env().plugin_id, plugin, clients).unwrap();
        }
        let expected = clicked_tabs(&mut alone, client.0, None);
        assert!(expected.iter().any(|sent| !sent.is_empty()));
        assert_eq!(clicked_tabs(&mut shared, client.0, None), expected);
        assert_eq!(clicked_tabs(&mut shared, client.0, Some(other.0)), expected);
        reached.push(expected);
    }
    assert_ne!(reached[0], reached[1]);
}

#[test]
fn client_size_strider_clicks_use_the_clicking_viewers_layout() {
    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let tall = (ClientId::new(1), (80, 24));
    let short = (ClientId::new(2), (40, 9));
    let files = (0..12)
        .map(|index| (PathBuf::from(format!("/host/file{index:02}")), None))
        .collect();
    let listing = Event::FileSystemUpdate(files);
    let draw = |plugin: &mut RunningPlugin, client: ClientId| {
        let id = plugin.env().plugin_id;
        let frames = render_plugin_for_clients(id, plugin, &[client]).unwrap();
        let frame = frames.into_iter().find(|frame| frame.client_id == client);
        String::from_utf8(frame.unwrap().bytes).unwrap()
    };
    let mut selected = vec![];
    for (client, other) in [(tall, short), (short, tall)] {
        let mut shared = shared_builtin(root.path(), "strider", client, other);
        let mut alone = start_builtin(root.path(), "strider", client.0, false);
        alone.resize.start_with_clients(HashMap::from([client]));
        for plugin in [&mut shared, &mut alone] {
            plugin.update(&listing).unwrap();
            // Far enough down that the short list has scrolled.
            for _ in 0..10 {
                plugin
                    .update(&Event::Mouse(yinz_types::data::Mouse::ScrollDown(1)))
                    .unwrap();
            }
        }
        // The owner is drawn first, so the cached layout is the other viewer's.
        draw(&mut shared, other.0);
        draw(&mut alone, client.0);
        assert_eq!(shared.last_render.map(|(client, _)| client), Some(other.0));
        let click = Event::Mouse(yinz_types::data::Mouse::LeftClick(5, 0));
        let relaid = deliver(&mut shared, client.0, click.clone());
        assert_eq!(relaid[0].client_id, client.0);
        assert_eq!(relaid[0].client_size, Some(client.1));
        assert!(deliver(&mut alone, client.0, click)
            .iter()
            .all(|frame| frame.client_id == client.0));
        let expected = draw(&mut alone, client.0);
        assert_eq!(draw(&mut shared, client.0), expected);
        selected.push(expected);
    }
    // The same line is another entry in each layout.
    assert_ne!(selected[0], selected[1]);
}

#[test]
fn tab_bar_ribbon_assets_follow_the_rendering_generation() {
    use yinz_types::data::{ModeInfo, TabInfo};

    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let a = ClientId::new(1);
    let b = ClientId::new(2);
    let watched = ClientId::new(3);
    let start = |tag, client, shared| start_builtin(root.path(), tag, client, shared);
    let mode = |arrows| {
        let mut mode = ModeInfo::default();
        mode.update_arrow_fonts(arrows);
        Event::ModeUpdate(mode)
    };
    let tabs = Event::TabUpdate(vec![TabInfo {
        active: true,
        name: "A".into(),
        active_swap_layout_name: Some("base".into()),
        ..Default::default()
    }]);
    let draw = |plugin: &mut RunningPlugin, clients: &[ClientId]| {
        render_plugin_for_clients(plugin.env().plugin_id, plugin, clients).unwrap()
    };
    let default = Some(!ModeInfo::default().capabilities.arrow_fonts);
    let mut first = start("tab-bar", a, false);
    assert_eq!(draw(&mut first, &[])[0].ribbon_arrows, default);
    // With no tabs yet, a delivered update changes the layout without requesting a redraw.
    assert!(!first.update(&mode(false)).unwrap());
    first.update(&tabs).unwrap();
    let sent = draw(&mut first, &[]);
    assert_eq!(sent[0].ribbon_arrows, Some(false));
    assert!(String::from_utf8_lossy(&sent[0].bytes).contains("Pyribbon;"));
    let mut second = start("tab-bar", b, false);
    second.update(&tabs).unwrap();
    second.update(&mode(false)).unwrap();
    second.update(&mode(true)).unwrap();
    assert_eq!(draw(&mut second, &[])[0].ribbon_arrows, Some(true));
    first.resize.request(1, 80);
    assert_eq!(draw(&mut first, &[])[0].ribbon_arrows, Some(false));
    drop(first);
    let mut shared = start("tab-bar", a, true);
    assert_eq!(draw(&mut shared, &[])[0].ribbon_arrows, default);
    let session = shared.env().senders.session.clone();
    session.register_attachment(b);
    session.set_watched_source(Some(watched));
    shared.update(&tabs).unwrap();
    shared.update(&mode(true)).unwrap();
    shared.env_mut().client_id = b;
    shared.update(&mode(false)).unwrap();
    shared.env_mut().client_id = watched;
    assert!(!shared.update(&mode(true)).unwrap());
    let assets = draw(&mut shared, &[a, b]);
    assert_eq!(
        assets.iter().map(|f| f.client_id).collect::<Vec<_>>(),
        [a, b, watched]
    );
    for frame in assets {
        assert_eq!(frame.ribbon_arrows, Some(false));
        assert!(!String::from_utf8_lossy(&frame.bytes).contains(''));
    }
    let mut other = start("quit-confirmation", a, false);
    other.update(&mode(false)).unwrap();
    assert_eq!(draw(&mut other, &[])[0].ribbon_arrows, None);
}

/// The link builtin with the filesystem root as its folder, as after its `ChangeHostFolder`.
fn start_link(root: &std::path::Path) -> RunningPlugin {
    let mut link = start_builtin_on(root, "link", ClientId::new(1), true, Surface::Headless);
    link.env_mut().set_host_folder("/".into());
    link
}

/// A folder whose name is not UTF-8, or a command that printed more than a plugin can be sent,
/// says nothing about the plugin. It must stay available and see what comes next.
#[cfg(unix)]
#[test]
fn an_event_that_cannot_be_encoded_leaves_the_plugin_running() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    use yinz_types::{
        compact_bytes::MAX_BYTES,
        data::{PaneInfo, PaneManifest},
    };

    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let client = ClientId::new(1);
    let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7));
    let moved = |path: &OsStr| Event::CwdChanged(pane, PathBuf::from(path), vec![client]);
    let too_large = vec![0; MAX_BYTES + 1];
    for (name, event) in [
        ("path", moved(OsStr::from_bytes(b"/work/caf\xe9"))),
        (
            "output",
            Event::RunCommandResult(Some(0), too_large, vec![], Default::default()),
        ),
    ] {
        let mut link = start_link(root.path());
        let (sender, screen) = yinz_runtime::channels::unbounded();
        link.env_mut().senders.to_screen =
            Some(yinz_runtime::channels::SenderWithContext::new(sender));
        // The plugin follows the folder of a pane once it knows that the pane is on this machine.
        link.update(&Event::PaneUpdate(PaneManifest {
            panes: [(
                Default::default(),
                vec![PaneInfo {
                    id: pane,
                    ..Default::default()
                }],
            )]
            .into(),
        }))
        .unwrap();
        while screen.try_recv().is_ok() {}
        let senders = link.env().senders.clone();
        let batch = [event, moved(root.path().as_os_str())]
            .map(|event| (client, event, EventAdmission::Standard));
        let result = apply_events_to_plugin(
            link.env().plugin_id,
            &[],
            &mut link,
            batch,
            &mut vec![],
            senders,
        );
        assert!(
            !link.is_unavailable(),
            "{name}: the plugin was marked failed: {:#}",
            result.unwrap_err()
        );
        let highlighted = screen.try_iter().any(|(instruction, _)| {
            matches!(
                instruction,
                ScreenInstruction::SetPluginRegexHighlights { .. }
            )
        });
        assert!(highlighted, "{name}: the next event was not delivered");
    }
}

/// An event can be encoded and still not fit in a frame. Nothing was sent then either.
#[test]
fn an_event_that_does_not_fit_in_a_frame_leaves_the_plugin_running() {
    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let mut link = start_link(root.path());
    // JSON writes each of these characters as six bytes.
    let text = "\u{1}".repeat(yinz_plugin_protocol::v1::MAX_FRAME / 6 + 1);
    let large = Event::CustomMessage("large".into(), text);
    let generation = link.generation();
    for _ in 0..2 {
        assert!(!link.update(&large).unwrap());
    }
    link.update(&Event::ConfigWasWrittenToDisk).unwrap();
    link.check_running().unwrap();
    assert_eq!(link.generation(), generation);
    assert!(!link.is_unavailable());
}

/// Only an event that was not sent is skipped. A plugin that dies on an event has failed.
#[test]
fn a_plugin_that_dies_on_an_event_is_marked_failed() {
    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap().join("plugin.kdl");
    // The script reads the event, calls the host and panics.
    let process = crate::plugin_process::PluginProcess::start(
        crate::plugin_process::peer::spec(&path, "host-interrupt"),
        crate::test_env::test_env(),
        Default::default(),
    )
    .unwrap();
    let mut plugin = RunningPlugin::new(process, 5, 40);
    let event = (
        ClientId::new(1),
        Event::ConfigWasWrittenToDisk,
        EventAdmission::Standard,
    );
    let senders = plugin.env().senders.clone();
    let id = plugin.env().plugin_id;
    apply_events_to_plugin(id, &[], &mut plugin, [event], &mut vec![], senders).unwrap_err();
    assert!(plugin.is_unavailable());
}

/// `/tmp` in text that a program printed is the host's `/tmp`, not the plugin's own.
#[test]
fn a_clicked_file_in_the_temporary_folder_is_the_file_that_opens() {
    use yinz_bus::pty::PtyInstruction;
    use yinz_types::input::command::TerminalAction;

    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let shared = tempfile::tempdir_in("/tmp").unwrap();
    let file = shared.path().join("note.txt");
    std::fs::write(&file, "kept").unwrap();
    let mut link = start_link(root.path());
    let (sender, pty) = yinz_runtime::channels::unbounded();
    link.env_mut().senders.to_pty = Some(yinz_runtime::channels::SenderWithContext::new(sender));
    let editor = std::thread::spawn(move || {
        let (instruction, _) = pty
            .recv_timeout(crate::reply_verifier::default_timeout())
            .unwrap();
        let PtyInstruction::SpawnTerminal(Some(TerminalAction::OpenFile(opened)), ..) = instruction
        else {
            panic!("expected an editor, got {instruction:?}");
        };
        opened.path
    });
    deliver(
        &mut link,
        ClientId::new(1),
        Event::HighlightClicked {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
            pattern: String::new(),
            matched_string: file.to_str().unwrap().into(),
            context: Default::default(),
        },
    );
    let opened = editor.join().unwrap();
    assert_eq!(
        std::fs::read_to_string(&opened).ok().as_deref(),
        Some("kept"),
        "the click on {} opened {}",
        file.display(),
        opened.display()
    );
}

#[test]
fn status_bar_session_usage_survives_builtin_delivery() {
    use yinz_types::data::{PaneInfo, PaneManifest, TabInfo};

    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let mut bar = start_builtin(root.path(), "status-bar", ClientId::new(1), false);
    let tab = TabInfo {
        active: true,
        ..Default::default()
    };
    let mut pane = PaneInfo {
        id: PaneId::from_legacy(7, false),
        ..Default::default()
    };
    pane.focus.is_focused = true;
    pane.process.agent = Some(agent_proto::agents::registered_agent("demo-agent", None));
    let position = tab.position;
    bar.update(&Event::TabUpdate(vec![tab])).unwrap();
    for usage in [
        serde_json::json!({"total_tokens":10,"cost":{"micros":50,"currency":"USD","estimated":false}}),
        serde_json::json!({"total_tokens":20}),
        serde_json::Value::Null,
    ] {
        pane.process.session_usage = serde_json::from_value(usage).unwrap();
        let event = Event::PaneUpdate(PaneManifest {
            panes: [(position, vec![pane.clone()])].into(),
        });
        assert!(bar.update(&event).unwrap());
        assert!(!bar.update(&event).unwrap());
    }
}
