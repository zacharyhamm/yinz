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
    screen.set_client_over_ssh(FIRST, over_ssh);
    new_tab(&mut screen, 1, TAB);
    add_pane_to_tab(&mut screen, TAB, PaneId::Plugin(BAR), false);
    capture.drain_plugin_updates();
    (screen, capture)
}

/// Attaches a client as the server does. Its configuration follows, and with it the first mode
/// update that the tab's plugins get for it.
fn attach(screen: &mut Screen, over_ssh: Option<bool>) {
    screen.set_client_over_ssh(SECOND, over_ssh);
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
    screen.set_client_over_ssh(SECOND, Some(true));
    let refused = screen.register_client_transaction(SECOND, None, None, true);
    assert!(refused.is_err());
    assert!(!screen.core.mode_info.contains_key(&SECOND));
}
