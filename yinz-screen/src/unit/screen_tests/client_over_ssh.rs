//! How each client reached the session, which only the plugins drawn for that client are told.
use super::*;
use yinz_types::internal_ids::TabId;

const FIRST: ClientId = ClientId::new(1);
const SECOND: ClientId = ClientId::new(2);
const TAB: TabId = TabId::new(0);
const BAR: crate::PluginId = crate::PluginId::new(77);

/// What the plugin was told for each client since the last call.
fn told(capture: &ThemeCapture) -> BTreeMap<ClientId, Vec<Option<bool>>> {
    let mut told: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (plugin, client, event) in capture.drain_plugin_updates() {
        if let Event::ModeUpdate(mode_info) = event {
            assert_eq!(plugin, Some(BAR));
            let client = client.expect("a mode update is for one client");
            told.entry(client).or_default().push(mode_info.over_ssh);
        }
    }
    told
}

/// Checks that these clients, and no others, were told their value every time.
#[track_caller]
fn assert_told(capture: &ThemeCapture, expected: &[(ClientId, Option<bool>)]) {
    let told = told(capture);
    let clients: Vec<_> = expected.iter().map(|(client, _)| client).collect();
    assert_eq!(told.keys().collect::<Vec<_>>(), clients, "{told:?}");
    for (client, over_ssh) in expected {
        assert!(
            told[client].iter().all(|value| value == over_ssh),
            "client {client} is {over_ssh:?}: {told:?}"
        );
    }
}

/// A session with a plugin pane, opened by a client that is connected like this. As in the server,
/// the value comes before the first tab.
fn opened_by(over_ssh: Option<bool>) -> (Screen, ThemeCapture) {
    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    screen.set_client_connection(FIRST, over_ssh, None);
    new_tab(&mut screen, 1, TAB);
    add_pane_to_tab(&mut screen, TAB, PaneId::Plugin(BAR), false);
    capture.drain_plugin_updates();
    (screen, capture)
}

/// Attaches a client as the server does. Its configuration follows, and with it the first mode
/// update that the tab's plugins get for it.
fn attach(screen: &mut Screen, over_ssh: Option<bool>) {
    screen.set_client_connection(SECOND, over_ssh, None);
    screen.add_client(SECOND).unwrap();
    configure(screen, SECOND, InputMode::Normal);
}

fn configure(screen: &mut Screen, client: ClientId, default_mode: InputMode) {
    let mut config = test_screen_config();
    config.default_mode = Some(default_mode);
    screen
        .reconfigure(config, Keybinds::default(), client)
        .unwrap();
}

#[test]
fn over_ssh_reaches_each_client_in_its_own_mode_updates() {
    let (mut screen, capture) = opened_by(Some(false));
    attach(&mut screen, Some(true));
    let both = [(FIRST, Some(false)), (SECOND, Some(true))];
    assert_told(&capture, &both);
    for changed in [FIRST, SECOND] {
        for mode in [InputMode::Pane, InputMode::Normal] {
            screen.change_mode(mode, None, changed).unwrap();
            let told = told(&capture);
            assert!(told.contains_key(&changed), "{told:?}");
            for (client, over_ssh) in both {
                let mut values = told.get(&client).into_iter().flatten();
                assert!(values.all(|value| *value == over_ssh), "{told:?}");
            }
        }
    }
    for client in [FIRST, SECOND] {
        configure(&mut screen, client, InputMode::Locked);
    }
    assert_told(&capture, &both);
    assert_eq!(screen.core.default_mode_info.over_ssh, None);
}

#[test]
fn over_ssh_is_known_before_the_first_tab_opens() {
    for over_ssh in [Some(true), Some(false), None] {
        let (mut screen, capture) = opened_by(over_ssh);
        let tab = screen.get_active_tab_mut(FIRST).unwrap();
        tab.update_input_modes().unwrap();
        assert_told(&capture, &[(FIRST, over_ssh)]);
        // A later client does not inherit it.
        attach(&mut screen, None);
        assert_told(&capture, &[(FIRST, over_ssh), (SECOND, None)]);
    }
}

#[test]
fn over_ssh_of_a_departed_or_refused_client_is_forgotten() {
    let (mut screen, capture) = opened_by(Some(false));
    attach(&mut screen, Some(true));
    screen.remove_client(SECOND).unwrap();
    capture.drain_plugin_updates();
    // An older client that gets the same ID does not say how it is connected.
    attach(&mut screen, None);
    assert_told(&capture, &[(FIRST, Some(false)), (SECOND, None)]);

    let (mut screen, _capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    screen.set_client_connection(SECOND, Some(true), None);
    let refused = screen.register_client_transaction(SECOND, None, None, true);
    assert!(refused.is_err());
    assert!(!screen.core.mode_info.contains_key(&SECOND));
}

/// The transport and the prediction that a plugin was last told for this client.
fn last_connection(
    capture: &ThemeCapture,
    client: ClientId,
) -> Option<(Option<bool>, Option<bool>)> {
    let mut updates = capture.drain_plugin_updates().into_iter().rev();
    updates.find_map(|(_, to, event)| match event {
        Event::ModeUpdate(mode) if to == Some(client) => {
            Some((mode.over_quic, mode.predictive_echo))
        },
        _ => None,
    })
}

#[test]
fn transport_and_predictive_echo_reach_the_plugins_of_a_client_over_ssh() {
    for (over_ssh, over_quic, told) in [
        // A client that names its transport reports later that it predicts, and until then it does not.
        (Some(true), Some(true), (Some(true), Some(false))),
        (Some(true), Some(false), (Some(false), Some(false))),
        // An older client says neither.
        (Some(true), None, (None, None)),
        (Some(false), None, (None, None)),
        // Only a client over SSH has a transport.
        (Some(false), Some(true), (None, None)),
    ] {
        let (mut screen, capture) = opened_by(Some(false));
        screen.set_client_connection(SECOND, over_ssh, over_quic);
        screen.add_client(SECOND).unwrap();
        configure(&mut screen, SECOND, InputMode::Normal);
        assert_eq!(last_connection(&capture, SECOND), Some(told));

        let mut report = |active| {
            screen.update_predictive_echo(SECOND, active).unwrap();
            last_connection(&capture, SECOND)
        };
        if over_ssh != Some(true) {
            assert_eq!(report(true), None);
            continue;
        }
        assert_eq!(report(true), Some((told.0, Some(true))));
        assert_eq!(report(true), None, "nothing changed");
        assert_eq!(report(false), Some((told.0, Some(false))));
    }
}

#[test]
fn predictive_echo_of_a_departed_client_is_ignored() {
    let (mut screen, _capture) = opened_by(Some(false));
    screen.set_client_connection(SECOND, Some(true), Some(true));
    screen.add_client(SECOND).unwrap();
    screen.remove_client(SECOND).unwrap();
    screen.update_predictive_echo(SECOND, true).unwrap();
    assert!(!screen.core.mode_info.contains_key(&SECOND));
}

/// A background plugin is in no tab, and only its own client's connection concerns it.
#[test]
fn predictive_echo_reaches_background_plugins_of_its_client() {
    let (mut screen, capture) = opened_by(Some(false));
    screen.set_client_connection(SECOND, Some(true), Some(true));
    screen.add_client(SECOND).unwrap();
    let background = crate::PluginId::new(99);
    for client in [FIRST, SECOND] {
        screen
            .core
            .background_plugin_subscriptions
            .insert((background, client), HashSet::from([EventType::ModeUpdate]));
    }
    capture.drain_plugin_updates();
    screen.update_predictive_echo(SECOND, true).unwrap();
    let told: Vec<_> = capture
        .drain_plugin_updates()
        .into_iter()
        .filter(|(plugin, ..)| *plugin == Some(background))
        .collect();
    let [(_, client, Event::ModeUpdate(mode))] = told.as_slice() else {
        panic!("{told:?}")
    };
    assert_eq!((*client, mode.predictive_echo), (Some(SECOND), Some(true)));
}

fn enable_hover(screen: &mut Screen) -> Position {
    let tab = screen.get_active_tab_mut(SECOND).unwrap();
    let bar = tab.get_pane_with_id(PaneId::Plugin(BAR)).unwrap();
    let on_bar = Position::new(bar.get_content_y() as i32, bar.get_content_x() as u16);
    let mut effects = tab.mouse_options();
    effects.mouse_hover_effects.plugins = true;
    tab.update_mouse_hover_effects(effects.mouse_hover_effects);
    on_bar
}

#[test]
fn quic_stats_only_reach_the_requesting_bar_and_client_during_hover() {
    use yinz_types::{
        mouse::MouseEvent,
        tab_bar::{BarLayout, QuicStats},
    };
    let (mut screen, capture) = opened_by(Some(false));
    screen.set_client_connection(SECOND, Some(true), Some(true));
    screen.add_client(SECOND).unwrap();
    configure(&mut screen, SECOND, InputMode::Normal);
    let on_bar = enable_hover(&mut screen);
    let stats = QuicStats {
        rtt_us: 41_000,
        min_rtt_us: 27_000,
        sent_packets: 123,
        lost_packets: 1,
    };
    for client in [FIRST, SECOND] {
        screen.handle_mouse_event(MouseEvent::new_buttonless_motion(on_bar), client);
    }
    capture.drain_plugin_updates();
    screen.update_quic_stats(SECOND, stats).unwrap();
    assert!(capture.drain_plugin_updates().is_empty(), "no request");
    let tab = screen.get_active_tab_mut(SECOND).unwrap();
    let active = tab.agent_tab_incarnation().to_owned();
    let bar = tab.get_pane_with_id_mut(PaneId::Plugin(BAR)).unwrap();
    let size = (bar.get_content_columns(), bar.get_content_rows());
    for client in [FIRST, SECOND] {
        bar.plugin_control_mut().unwrap().set_bar_layout(
            client,
            Some(BarLayout {
                size,
                active: active.clone(),
                positions: vec![(0, active.clone())],
                group_order: None,
                hits: vec![],
                quic_tooltip: true,
            }),
        );
    }
    screen.update_quic_stats(FIRST, stats).unwrap();
    assert!(capture.drain_plugin_updates().is_empty(), "local client");
    screen.update_quic_stats(SECOND, stats).unwrap();
    let updates = capture.drain_plugin_updates();
    let [(Some(BAR), Some(SECOND), Event::CustomMessage(name, payload))] = updates.as_slice()
    else {
        panic!("{updates:?}");
    };
    assert_eq!(name, QuicStats::MESSAGE);
    assert_eq!(serde_json::from_str::<QuicStats>(payload).unwrap(), stats);
    screen.pointer_left(SECOND);
    capture.drain_plugin_updates();
    screen.update_quic_stats(SECOND, stats).unwrap();
    assert!(capture.drain_plugin_updates().is_empty(), "late sample");
}

/// The tooltip on the icon goes when the pointer leaves the window, for that client alone.
#[test]
fn hover_of_a_client_over_ssh_ends_when_its_pointer_leaves_the_window() {
    use yinz_types::data::Mouse;
    use yinz_types::mouse::MouseEvent;
    let (mut screen, capture) = opened_by(Some(false));
    attach(&mut screen, Some(true));
    let on_bar = enable_hover(&mut screen);
    let hovers = |capture: &ThemeCapture| -> Vec<_> {
        let updates = capture.drain_plugin_updates().into_iter();
        updates
            .filter_map(|(plugin, client, event)| match event {
                Event::Mouse(mouse) => {
                    assert_eq!(plugin, Some(BAR));
                    Some((client.unwrap(), mouse))
                },
                _ => None,
            })
            .collect()
    };
    hovers(&capture);
    for client in [FIRST, SECOND] {
        screen.handle_mouse_event(MouseEvent::new_buttonless_motion(on_bar), client);
    }
    let on_it = Mouse::Hover(0, 0);
    assert_eq!(hovers(&capture), [(FIRST, on_it), (SECOND, on_it)]);

    screen.pointer_left(SECOND);
    let gone = Mouse::Hover(0, usize::from(u16::MAX));
    assert_eq!(hovers(&capture), [(SECOND, gone)]);
    screen.pointer_left(SECOND);
    assert_eq!(hovers(&capture), [], "it is told once");
}
