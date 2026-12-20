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

#[test]
fn tab_bar_ribbon_assets_follow_the_rendering_generation() {
    use crate::plugin_process::{PluginProcess, Recipe, RunnerSpec};
    use yinz_types::data::{ModeInfo, TabInfo};

    let _owner = crate::reply_verifier::direct();
    let root = tempfile::tempdir().unwrap();
    let a = ClientId::new(1);
    let b = ClientId::new(2);
    let watched = ClientId::new(3);
    let start = |tag: &'static str, client, shared| {
        let mut env = crate::test_env::test_env();
        env.client_id = client;
        env.owner_client_id = client;
        env.senders.session.register_attachment(client);
        env.plugin_own_data_dir = root.path().canonicalize().unwrap();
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
    };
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
