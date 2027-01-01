use super::*;
use yinz_types::geometry::Direction::*;

fn tile(x: u16, y: u16, cols: u16, rows: u16) -> PaneRect {
    PaneRect {
        x,
        y,
        cols,
        rows,
        flags: PANE_SELECTABLE,
        ..Default::default()
    }
}

fn split(echo: bool, panes: Vec<PaneRect>) -> Remote {
    let mut r = Remote::open(Some(echo), forwarded(), caps::PANE_GRIDS | caps::NAVIGATION);
    // Exercise older peers explicitly. Navigation requests counts even with echo off.
    if !echo {
        let mut offer = r.offer();
        offer.features &= !caps::INPUT_ACKS;
        r.app.handshake = session::Handshake::Selected(offer.select(None).unwrap(), None);
    }
    r.number_panes(&(1..=panes.len() as u64).collect::<Vec<_>>());
    r.panes = panes;
    r
}

fn pair(echo: bool) -> Remote {
    split(echo, vec![tile(0, 0, 9, ROWS), tile(9, 0, 15, ROWS)])
}

fn frame(r: &mut Remote, focus: usize, handled: u64) {
    prompt_frame(r, focus, handled, None);
}

fn prompt_frame(r: &mut Remote, focus: usize, handled: u64, prompt: Option<&str>) {
    routed_frame(
        r,
        focus,
        handled,
        prompt,
        Some(&["Alt Right", "Alt l", "p", "q"]),
    );
}

fn routed_frame(
    r: &mut Remote,
    focus: usize,
    handled: u64,
    prompt: Option<&str>,
    redirects: Option<&[&str]>,
) {
    let shortcuts = [
        ("h", Left),
        ("l", Right),
        ("k", Up),
        ("j", Down),
        ("Alt Down", Down),
    ]
    .into_iter()
    .map(|(k, d)| (k.parse().unwrap(), NavigationAction::Focus(d)))
    .chain([("n".parse().unwrap(), NavigationAction::NextTab)])
    .collect();
    navigation_frame(
        r,
        ("a", focus),
        handled,
        prompt,
        redirects,
        shortcuts,
        false,
    );
}

fn navigation_frame(
    r: &mut Remote,
    (active, focus): (&str, usize),
    handled: u64,
    prompt: Option<&str>,
    redirects: Option<&[&str]>,
    shortcuts: Vec<(yinz_types::keys::KeyWithModifier, NavigationAction)>,
    held_prefix: bool,
) {
    for pane in &mut r.panes {
        pane.flags &= !PANE_FOCUSED;
    }
    r.panes[focus].flags |= PANE_FOCUSED;
    let mut b = r.build();
    if let Some(text) = prompt {
        b.push_row(0, 0, &cells(text, |_| {}));
        b.set_cursor(CursorState {
            x: text.len() as u16,
            visible: true,
            ..Default::default()
        });
    }
    if handled > 0 && r.app.handshake_agreed_to_acks() {
        b.push_input_ack(handled);
    }
    let mut bytes = b.finish();
    Navigation {
        quic_tooltip: false,
        active: active.into(),
        order: vec!["a".into(), "b".into()],
        non_navigation_plugins: vec![],
        bars: vec![],
        redirects: redirects.map(|keys| keys.iter().map(|key| key.parse().unwrap()).collect()),
        shortcuts,
        held_prefix,
    }
    .append(&mut bytes);
    r.app
        .handle_frame(&bytes, || Instant::now() + SLOW)
        .unwrap();
}

fn outline(r: &Remote) -> Option<(u16, u16)> {
    let scene = r.app.focus_outline(Instant::now())?;
    assert_eq!(scene.rects.len(), 4);
    let first = scene.rects[0];
    let cell = r.app.cache.metrics();
    Some((
        first.x as u16 / cell.width as u16,
        first.y as u16 / cell.height as u16,
    ))
}

#[test]
fn directions_use_the_only_touching_selectable_neighbor() {
    for (key, focus, target) in [('h', 1, 0), ('l', 0, 1), ('k', 3, 1), ('j', 1, 3)] {
        let mut r = split(
            false,
            vec![
                tile(0, 0, 9, 1),
                tile(9, 0, 15, 1),
                tile(0, 1, 9, 2),
                tile(9, 1, 15, 2),
            ],
        );
        frame(&mut r, focus, 0);
        r.key(key);
        r.redraws();
        let to = r.panes[target];
        assert_eq!(outline(&r), Some((to.x, to.y)));
        assert!(r.app.state.geometry().panes[focus].focused());
        assert!(!r.app.state.cursor_is_visible());
        frame(&mut r, target, 0);
        assert_eq!(outline(&r), None);
    }
}

#[test]
fn rapid_vertical_moves_defer_at_stack_sources_only() {
    for (key, start, end) in [('j', 0, 2), ('k', 2, 0)] {
        for top in [1, 5] {
            let mut r = split(
                true,
                vec![
                    tile(0, 0, COLS, 3),
                    PaneRect {
                        top,
                        flags: PANE_SELECTABLE | PANE_FRAMED,
                        ..tile(0, 3, COLS, 8)
                    },
                    tile(0, 11, COLS, 3),
                ],
            );
            r.panes[start].flags |= PANE_FOCUSED;
            let mut b = FrameBuilder::new(COLS, 14, 1);
            b.set_full_repaint(true);
            b.push_geometry(&GeometryRecord {
                panes: r.panes.clone(),
            });
            b.push_pane_grids(r.grids.as_ref().unwrap());
            let mut bytes = b.finish();
            Navigation {
                quic_tooltip: false,
                active: "a".into(),
                order: vec!["a".into()],
                shortcuts: vec![
                    ("k".parse().unwrap(), NavigationAction::Focus(Up)),
                    ("j".parse().unwrap(), NavigationAction::Focus(Down)),
                ],
                redirects: Some(vec![]),
                non_navigation_plugins: vec![],
                bars: vec![],
                held_prefix: false,
            }
            .append(&mut bytes);
            r.app.handle_frame(&bytes, Instant::now).unwrap();
            r.key(key);
            assert_eq!(outline(&r), Some((0, 3)));
            r.key(key);
            assert_eq!(outline(&r), (top == 1).then_some((0, r.panes[end].y)));
        }
    }
}

fn alt(r: &mut Remote, key: Key) {
    let press = keyboard::Press::new(key, ModifiersState::ALT);
    r.app.key_pressed(&press, false).unwrap();
}

#[test]
fn unadvertised_shortcut_defers_relative_moves_until_ack_or_expiry() {
    for acks in [false, true] {
        for first in [Key::Named(NamedKey::ArrowRight), Key::Character("l".into())] {
            let mut r = split(
                acks,
                vec![
                    tile(0, 0, 9, 1),
                    tile(9, 0, 15, 1),
                    tile(0, 1, 9, 2),
                    tile(9, 1, 15, 2),
                ],
            );
            assert_eq!(r.app.handshake_agreed_to_acks(), acks);
            frame(&mut r, 0, 0);
            alt(&mut r, first);
            assert_eq!(outline(&r), None);
            alt(&mut r, Key::Named(NamedKey::ArrowDown));
            assert_eq!(outline(&r), None);
            r.key('1');
            assert!(r.app.shown_preedit().is_none());
            frame(&mut r, 1, 1);
            assert!(r.app.focus_expiry().is_some());
            frame(&mut r, 3, 2);
            if !acks {
                let expiry = r.app.focus_expiry().unwrap();
                r.app.schedule_due_redraws(expiry);
            }
            assert!(r.app.focus_expiry().is_none());
            r.key('2');
            r.key('k');
            assert_eq!(outline(&r), Some((9, 0)));
        }
    }
}

#[test]
fn printable_redirect_defers_relative_preview_through_intermediate_focus() {
    for acks in [false, true] {
        for first in ['p', 'q'] {
            let mut r = split(
                acks,
                vec![
                    tile(0, 0, 8, ROWS),
                    tile(8, 0, 8, ROWS),
                    tile(16, 0, 8, ROWS),
                ],
            );
            frame(&mut r, 0, 0);
            r.key(first);
            assert!(r.app.focus_expiry().is_some());
            r.key('l');
            assert_eq!(outline(&r), None);
            frame(&mut r, 1, 1);
            assert!(r.app.focus_expiry().is_some());
            frame(&mut r, 2, 2);
            if !acks {
                let expiry = r.app.focus_expiry().unwrap();
                r.app.schedule_due_redraws(expiry);
            }
            assert!(r.app.focus_expiry().is_none());
            r.key('h');
            assert_eq!(outline(&r), Some((8, 0)));
        }
    }
}

#[test]
fn held_focus_continuation_cannot_outlive_cancellation_or_consumption() {
    for acks in [false, true] {
        for cancel in [true, false] {
            let mut r = split(acks, (0..4).map(|i| tile(i * 6, 0, 6, ROWS)).collect());
            let normal = |r: &mut Remote, focus, handled| {
                navigation_frame(
                    r,
                    ("a", focus),
                    handled,
                    None,
                    Some(&["g"]),
                    vec![("l".parse().unwrap(), NavigationAction::Focus(Left))],
                    false,
                );
            };
            normal(&mut r, 1, 0);
            r.sent();
            r.key('g');
            let prefix = r.sent();
            assert_eq!(prefix.len(), 1);
            assert!(prefix[0].contains("raw_bytes: [103]"));
            // The layer's g l moves right, but only until the next key.
            let held = |r: &mut Remote| {
                navigation_frame(
                    r,
                    ("a", 1),
                    1,
                    None,
                    Some(&[]),
                    vec![("l".parse().unwrap(), NavigationAction::Focus(Right))],
                    true,
                );
            };
            held(&mut r);
            r.sent(); // Frame acknowledgement.
            if !acks {
                // Expiry alone cannot confirm the held routing.
                r.app.schedule_due_redraws(r.app.focus_expiry().unwrap());
            }
            if cancel {
                alt(&mut r, Key::Named(NamedKey::ArrowRight));
            } else {
                r.key('l');
            }
            let expected = (acks && !cancel).then_some((12, 0));
            assert_eq!(outline(&r), expected);
            let sent = r.sent();
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert!(sent[0].contains(if cancel { "Right" } else { "raw_bytes: [108]" }));
            if cancel {
                // The mismatch must consume routing even after the hint expires.
                r.app.schedule_due_redraws(r.app.focus_expiry().unwrap());
            }
            held(&mut r); // Repaint still only acknowledges g.
            r.sent();
            assert_eq!(outline(&r), expected);
            r.key('l');
            r.redraws();
            assert_eq!(outline(&r), None);
            let sent = r.sent();
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert!(sent[0].contains("raw_bytes: [108]"));

            normal(&mut r, if cancel { 1 } else { 2 }, 2);
            assert!(r.app.focus_expiry().is_some());
            normal(&mut r, if cancel { 0 } else { 1 }, 3);
            if !acks {
                r.app.schedule_due_redraws(r.app.focus_expiry().unwrap());
            }
            assert!(r.app.focus_expiry().is_none());
            normal(&mut r, 1, 3);
            r.key('l');
            assert_eq!(outline(&r), Some((0, 0)));
        }
    }
}

#[test]
fn missing_redirect_metadata_preserves_typing_and_defers_relative_hints() {
    let mut r = pair(true);
    routed_frame(&mut r, 0, 0, Some("$ "), None);
    r.key('a');
    routed_frame(&mut r, 0, 1, Some("$ a"), None);
    r.key('p');
    assert!(r.app.shown_preedit().is_some());
    r.key('l');
    assert_eq!(outline(&r), None);
    assert!(r.app.shown_preedit().is_none());
}

#[test]
fn reversal_refusal_and_expiry() {
    let mut r = pair(true);
    frame(&mut r, 0, 0);
    r.key('l');
    frame(&mut r, 0, 0);
    assert_eq!(outline(&r), Some((9, 0)));
    r.key('h');
    frame(&mut r, 1, 1);
    assert_eq!(outline(&r), Some((0, 0)));
    frame(&mut r, 1, 2);
    assert_eq!(outline(&r), None);
    r.key('h');
    let expiry = r.app.focus_expiry().unwrap();
    r.app.schedule_due_redraws(expiry);
    assert_eq!(outline(&r), None);
}

#[test]
fn mapped_printable_input_does_not_echo_in_the_source() {
    for echo in [true, false] {
        let mut r = pair(echo);
        prompt_frame(&mut r, 0, 0, Some("$ "));
        r.key('a');
        prompt_frame(&mut r, 0, 1, Some("$ a"));
        r.key('b');
        assert_eq!(r.app.shown_preedit().is_some(), echo);
        r.sent();
        r.key('l');
        assert_eq!(outline(&r), Some((9, 0)));
        assert!(r.app.shown_preedit().is_none());
        r.key('z');
        assert_eq!(outline(&r), None);
        assert!(r.app.shown_preedit().is_none());
        let sent = r.sent();
        assert_eq!(sent.len(), 2);
        assert!(sent[0].contains("raw_bytes: [108]"));
        assert!(sent[1].contains("raw_bytes: [122]"));
    }
}

fn point(r: &mut Remote) {
    let cell = r.app.cache.metrics();
    let origin = r.app.content_origin((0, 0));
    r.app.pointer = (
        f64::from(origin.0) + 12.5 * f64::from(cell.width),
        f64::from(origin.1) + 1.5 * f64::from(cell.height),
    );
}

fn press(r: &mut Remote) {
    point(r);
    r.app.buttons.0 = true;
    r.app
        .mouse(MouseEventType::Press, (false, false, false, false))
        .unwrap();
}

#[cfg(target_os = "linux")]
fn start_gated_paste(
    r: &mut Remote,
    result: Option<&str>,
) -> (mpsc::Sender<()>, mpsc::Receiver<u64>) {
    r.sent(); // Frame acknowledgement.
    r.app.mouse_mode = true;
    let (wake, wakes) = mpsc::channel();
    r.app.wake_reader = Arc::new(move |id| wake.send(id).is_ok());
    let (read, release) = deferred_paste::gated(result);
    r.app.start_paste(read);
    (release, wakes)
}

#[cfg(target_os = "linux")]
#[test]
fn paste_and_held_enter_precede_a_click_even_on_timeout() {
    for grid in [false, true] {
        for result in [Some("pasted"), None] {
            let mut r = pair(true);
            if grid {
                frame(&mut r, 0, 0);
            } else {
                r.app.handshake = session::Handshake::Selected(Default::default(), None);
                r.grids = None;
                r.line("$ ", 0);
            }
            let (release, wakes) = start_gated_paste(&mut r, result);
            r.app.type_text("command".into()).unwrap();
            r.named(NamedKey::Enter);
            point(&mut r);
            left_button(&mut r, ElementState::Pressed);
            left_button(&mut r, ElementState::Released);
            assert!(r.sent().is_empty());
            deferred_paste::resolve(&mut r.app, release, &wakes);
            r.app.send(ClientToServerMsg::RequestRepaint).unwrap();
            let mut next = || r.peer.recv_client_msg().msg().unwrap().0;
            if result.is_some() {
                assert!(matches!(next(), ClientToServerMsg::Paste(s) if s == "pasted"));
            }
            assert!(matches!(next(), ClientToServerMsg::Text(s) if s == "command"));
            assert!(
                matches!(next(), ClientToServerMsg::Key { key, .. } if key.bare_key == BareKey::Enter)
            );
            for kind in [MouseEventType::Press, MouseEventType::Release] {
                let event = match next() {
                    ClientToServerMsg::PaneMouse(m) if grid => m.event,
                    ClientToServerMsg::Mouse { event, .. }
                    | ClientToServerMsg::Action {
                        action: Action::MouseEvent { event },
                        ..
                    } if !grid => event,
                    other => panic!("unexpected mouse report {other:?}"),
                };
                assert_eq!(event.event_type, kind);
                assert_eq!(event.position.column(), 12);
            }
            assert!(matches!(next(), ClientToServerMsg::RequestRepaint));
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn paste_holds_a_resize_behind_the_click_and_command() {
    // Shrinking excludes column 12. Growing keeps the column but changes the grid epoch.
    for (cols, full) in [(12, false), (32, false), (14, true)] {
        let mut r = pair(true);
        frame(&mut r, 0, 0);
        let epoch = r.grids.as_ref().unwrap().metrics.epoch;
        let (release, wakes) = start_gated_paste(&mut r, None);
        point(&mut r);
        left_button(&mut r, ElementState::Pressed);
        left_button(&mut r, ElementState::Released);
        r.app.type_text("command".into()).unwrap();
        r.named(NamedKey::Enter);
        let cell = r.app.cache.metrics();
        let geometry = Geometry::calculate(
            cols * cell.width,
            u32::from(ROWS) * cell.height,
            uniform(0),
            cell,
        )
        .unwrap();
        if full {
            // The gate holds both mouse reports, text and Enter. Fill the rest with empty pastes.
            for _ in 4..paste::MAX_HELD_INPUT {
                r.app.paste().unwrap();
            }
            let mut first = geometry;
            first.grid.cols += 1;
            r.app.publish_geometry(first).unwrap();
        }
        r.app.publish_geometry(geometry).unwrap();
        assert_eq!(r.app.last_measured_geometry, Some(geometry));
        r.redraws();
        assert!(r.sent().is_empty());
        deferred_paste::resolve(&mut r.app, release, &wakes);
        r.app.send(ClientToServerMsg::RequestRepaint).unwrap();
        let mut next = || r.peer.recv_client_msg().msg().unwrap().0;
        for kind in [MouseEventType::Press, MouseEventType::Release] {
            let ClientToServerMsg::PaneMouse(m) = next() else {
                panic!("expected a measured click");
            };
            assert_eq!(m.epoch, epoch);
            assert_eq!(m.event.event_type, kind);
            assert_eq!(m.event.position.column(), 12);
        }
        assert!(matches!(next(), ClientToServerMsg::Text(s) if s == "command"));
        assert!(
            matches!(next(), ClientToServerMsg::Key { key, .. } if key.bare_key == BareKey::Enter)
        );
        assert!(
            matches!(next(), ClientToServerMsg::TerminalPixelDimensions { pixel_dimensions }
            if pixel_dimensions.text_area_grid_size == Some(geometry.grid))
        );
        assert!(
            matches!(next(), ClientToServerMsg::TerminalResize { new_size } if new_size == geometry.grid)
        );
        assert_eq!(next(), ClientToServerMsg::TopRowCutout { columns: None });
        assert!(matches!(next(), ClientToServerMsg::RequestRepaint));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn paste_keeps_a_click_after_a_held_resize_on_the_displayed_grid() {
    for (cols, rows) in [(32, ROWS), (COLS, ROWS + 4)] {
        let mut r = pair(true);
        frame(&mut r, 0, 0);
        let (release, wakes) = start_gated_paste(&mut r, None);
        updates::point_at(&mut r.app, 1, 2);
        let cell = r.app.cache.metrics();
        let geometry = Geometry::calculate(
            u32::from(cols) * cell.width,
            u32::from(rows) * cell.height,
            uniform(0),
            cell,
        )
        .unwrap();
        r.app.publish_geometry(geometry).unwrap();
        updates::point_at(&mut r.app, 1, 19);
        left_button(&mut r, ElementState::Pressed);
        left_button(&mut r, ElementState::Released);
        r.app.type_text("command".into()).unwrap();
        r.named(NamedKey::Enter);
        assert!(r.sent().is_empty());
        deferred_paste::resolve(&mut r.app, release, &wakes);
        r.app.send(ClientToServerMsg::RequestRepaint).unwrap();

        // The peer focuses only on a press accepted by its current grid.
        let grids = r.grids.unwrap();
        let mut focused = grids.panes[0].token;
        let mut recipients = Vec::new();
        let mut resized = false;
        loop {
            match r.peer.recv_client_msg().msg().unwrap().0 {
                ClientToServerMsg::RequestRepaint => break,
                ClientToServerMsg::TerminalResize { new_size } => {
                    assert_eq!(new_size, geometry.grid);
                    resized = true;
                },
                ClientToServerMsg::TerminalPixelDimensions { .. }
                | ClientToServerMsg::TopRowCutout { .. } => {},
                ClientToServerMsg::PaneMouse(m) => {
                    assert!(!resized && grids.accepts(r.app.state.geometry(), m));
                    if m.event.event_type == MouseEventType::Press {
                        focused = m.token;
                    }
                },
                ClientToServerMsg::Text(s) if s == "command" => {
                    recipients.push((focused, "command"));
                },
                ClientToServerMsg::Key { key, .. } if key.bare_key == BareKey::Enter => {
                    recipients.push((focused, "Enter"));
                },
                other => panic!("unexpected message {other:?}"),
            }
        }
        assert_eq!(recipients, [(2, "command"), (2, "Enter")]);
        assert!(resized);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn paste_holds_pointer_exit_behind_hover_motion() {
    let mut r = pair(true);
    frame(&mut r, 0, 0);
    let (release, wakes) = start_gated_paste(&mut r, Some("pasted"));
    updates::point_at(&mut r.app, 1, 12);
    let device_id = winit::event::DeviceId::dummy();
    r.app
        .event(WindowEvent::CursorLeft { device_id }, || panic!())
        .unwrap();
    assert!(r.app.last_mouse.is_none());
    assert!(r.sent().is_empty());
    deferred_paste::resolve(&mut r.app, release, &wakes);
    r.app.send(ClientToServerMsg::RequestRepaint).unwrap();
    let mut next = || r.peer.recv_client_msg().msg().unwrap().0;
    assert!(matches!(next(), ClientToServerMsg::Paste(s) if s == "pasted"));
    assert!(
        matches!(next(), ClientToServerMsg::PaneMouse(m) if m.event.event_type == MouseEventType::Motion)
    );
    assert_eq!(next(), ClientToServerMsg::PointerLeft);
    assert_eq!(next(), ClientToServerMsg::RequestRepaint);
}

#[cfg(target_os = "linux")]
#[test]
fn paste_drops_held_window_reports_without_delaying_the_new_connection() {
    let mut r = pair(true);
    frame(&mut r, 0, 0);
    let (release, wakes) = start_gated_paste(&mut r, None);
    updates::point_at(&mut r.app, 1, 12);
    let device_id = winit::event::DeviceId::dummy();
    r.app
        .event(WindowEvent::CursorLeft { device_id }, || panic!())
        .unwrap();
    assert!(r.sent().is_empty());
    r.app.connection_id += 1;
    r.app
        .event(WindowEvent::CursorLeft { device_id }, || panic!())
        .unwrap();
    assert_eq!(r.sent(), ["PointerLeft"]);
    deferred_paste::resolve(&mut r.app, release, &wakes);
    assert!(r.sent().is_empty());
}

#[test]
fn scaled_click_is_uncounted_even_when_a_key_is_acknowledged() {
    let mut r = pair(true);
    let grids = r.grids.as_mut().unwrap();
    let g = &mut grids.panes[1];
    g.scale = TextScale::COMPACT;
    g.size = grids.metrics.capacity(&r.panes[1], g.scale).unwrap();
    g.cells = vec![WireCell::BLANK; usize::from(g.size.0) * usize::from(g.size.1)];
    frame(&mut r, 0, 0);
    r.key('a');
    press(&mut r);
    r.redraws();
    frame(&mut r, 0, 1);
    assert_eq!(outline(&r), Some((9, 0)));
    frame(&mut r, 1, 1);
    assert_eq!(outline(&r), None);
}

#[test]
fn uncertain_or_stale_destinations_defer_to_the_server() {
    let mut r = split(
        true,
        vec![tile(0, 0, 9, 3), tile(9, 0, 15, 1), tile(9, 1, 15, 2)],
    );
    frame(&mut r, 0, 0);
    for key in ['h', 'l', 'x'] {
        r.key(key);
        assert_eq!(outline(&r), None);
    }
    for flag in [PANE_WANTS_MOUSE, PANE_FLOATING, PANE_PLUGIN_UI] {
        let mut r = pair(true);
        r.panes[1].flags |= flag;
        frame(&mut r, 0, 0);
        press(&mut r);
        assert_eq!(outline(&r), None);
    }
    let mut r = pair(true);
    frame(&mut r, 0, 0);
    r.key('l');
    r.panes[1].cols -= 1;
    frame(&mut r, 0, 0);
    assert_eq!(outline(&r), None);
    r.panes.push(tile(10, 0, 4, 3));
    r.grids.as_mut().unwrap().panes.push(PaneGrid {
        token: 3,
        ..Default::default()
    });
    frame(&mut r, 0, 0);
    press(&mut r);
    assert_eq!(outline(&r), None);
}

#[test]
fn drag_and_release_keep_their_place_among_keys() {
    use MouseEventType::{Motion, Press, Release};
    let mut r = pair(true);
    frame(&mut r, 0, 0);
    r.sent();
    press(&mut r);
    assert_eq!(outline(&r), Some((9, 0)));
    r.key('a');
    assert!(r.app.shown_preedit().is_none());
    r.app.pointer.0 += f64::from(r.app.cache.metrics().width);
    for kind in [Motion, Release] {
        r.app.mouse(kind, (false, false, false, false)).unwrap();
    }
    r.app.buttons.0 = false;
    r.key('b');
    r.app.send(ClientToServerMsg::RequestRepaint).unwrap();
    let mut sent = vec![];
    loop {
        match r.peer.recv_client_msg().msg().unwrap().0 {
            ClientToServerMsg::RequestRepaint => break,
            ClientToServerMsg::Key { raw_bytes, .. } => sent.push((raw_bytes, None)),
            ClientToServerMsg::PaneMouse(m) => {
                assert_eq!(m.token, 2);
                assert!(m.event.left);
                sent.push((
                    vec![],
                    Some((m.event.event_type, m.event.position.column())),
                ));
            },
            other => panic!("unexpected message {other:?}"),
        }
    }
    assert_eq!(
        sent,
        vec![
            (vec![], Some((Press, 12))),
            (vec![b'a'], None),
            (vec![], Some((Motion, 13))),
            (vec![], Some((Release, 13))),
            (vec![b'b'], None)
        ]
    );
}

#[test]
fn uncounted_reversal_and_server_driven_focus_change() {
    let mut r = triple(false);
    r.key('l');
    r.key('h');
    assert_eq!(outline(&r), Some((0, 0)));
    frame(&mut r, 1, 0);
    assert_eq!(outline(&r), Some((0, 0)));
    frame(&mut r, 2, 0);
    assert_eq!(outline(&r), None);
}

#[test]
fn quick_click_survives_release_but_drops_speculative_text() {
    let mut r = pair(true);
    prompt_frame(&mut r, 0, 0, Some("$ "));
    r.key('a');
    prompt_frame(&mut r, 0, 1, Some("$ a"));
    r.key('b');
    assert!(r.app.shown_preedit().is_some());
    press(&mut r);
    r.app
        .mouse(MouseEventType::Release, (false, false, false, false))
        .unwrap();
    r.app.buttons.0 = false;
    assert_eq!(outline(&r), Some((9, 0)));
    assert!(r.app.shown_preedit().is_none());
    r.key('c');
    assert!(r.app.shown_preedit().is_none());
}

#[test]
fn resize_selection_and_overlays_invalidate_the_outline() {
    let mut r = pair(false);
    frame(&mut r, 0, 0);
    r.key('l');
    r.app.resize_to(PhysicalSize::new(600, 400)).unwrap();
    assert_eq!(outline(&r), None);
    r.app.start_selection();
    press(&mut r);
    assert_eq!(outline(&r), None);
    r.app.clear_selection();
    r.app.buttons.0 = false;
    r.app.switch_notice = Some("switching".into());
    r.key('l');
    assert_eq!(outline(&r), None);
}

#[test]
fn token_survives_reordering_until_a_covering_ack_or_replacement() {
    let mut r = pair(true);
    frame(&mut r, 0, 0);
    r.key('a');
    r.key('l');
    r.panes.reverse();
    r.grids.as_mut().unwrap().panes.reverse();
    frame(&mut r, 1, 1);
    assert_eq!(outline(&r), Some((9, 0)));
    frame(&mut r, 0, 2);
    assert_eq!(outline(&r), None);
    r.key('h');
    assert_eq!(outline(&r), Some((0, 0)));
    r.grids.as_mut().unwrap().panes[1].token = 10;
    frame(&mut r, 0, 2);
    assert_eq!(outline(&r), None);
}

fn triple(acks: bool) -> Remote {
    let mut r = split(
        acks,
        vec![tile(0, 0, 8, 3), tile(8, 0, 8, 3), tile(16, 0, 8, 3)],
    );
    frame(&mut r, 0, 0);
    assert_eq!(r.app.handshake_agreed_to_acks(), acks);
    r
}

#[test]
fn click_after_shortcut_needs_a_confirmed_grid() {
    for acks in [false, true] {
        // The new focus can render before the shortcut acknowledgement.
        for handled in [None, Some(0), Some(1)] {
            let confirmed = handled.is_some_and(|count| !acks || count == 1);
            let mut r = triple(acks);
            point(&mut r);
            r.app.pointer.0 += 8.0 * f64::from(r.app.cache.metrics().width);
            r.sent();
            r.key('l');
            assert_eq!(outline(&r), Some((8, 0)));
            if let Some(count) = handled {
                frame(&mut r, 1, count);
            }
            let epoch = r.grids.as_ref().unwrap().metrics.epoch;
            r.app.buttons.0 = true;
            for kind in [MouseEventType::Press, MouseEventType::Release] {
                r.app.mouse(kind, (false, false, false, false)).unwrap();
                assert_eq!(outline(&r), confirmed.then_some((16, 0)));
            }
            r.app.buttons.0 = false;
            let mut sent = r.sent();
            sent.retain(|msg| !msg.starts_with("RenderFrameAck"));
            assert_eq!(sent.len(), 3, "{sent:?}");
            assert!(sent[0].contains("raw_bytes: [108]"));
            for (message, kind) in sent[1..].iter().zip(["Press", "Release"]) {
                assert!(message.contains(&format!("epoch: {epoch},")));
                assert!(message.contains("token: 3,"));
                assert!(message.contains(kind));
            }
            if handled.is_none() {
                // B was rendered before the press, so the server dropped the old-grid hit.
                frame(&mut r, 1, 1);
                assert_eq!(outline(&r), None);
                r.key('h');
                assert_eq!(outline(&r), None);
            }
        }
    }
}

#[test]
fn rapid_moves_survive_earlier_frames() {
    for acks in [false, true] {
        for (keys, target) in [("ll", 2), ("lh", 0)] {
            let mut r = triple(acks);
            r.type_text(keys);
            for focus in [0, 1] {
                frame(&mut r, focus, focus as u64);
                assert_eq!(outline(&r), Some((target * 8, 0)));
            }
            frame(&mut r, usize::from(target), 2);
            assert_eq!(outline(&r), None);
        }
    }
}

#[test]
fn intervening_input_and_tab_switch_defer_fresh_guesses() {
    for acks in [false, true] {
        for keys in ["l1l", "nl"] {
            let mut r = triple(acks);
            r.type_text(keys);
            assert_eq!(outline(&r), None);
            frame(&mut r, 0, 0);
            assert_eq!(outline(&r), None);
            if acks {
                frame(&mut r, 2, keys.len() as u64);
                r.key('h');
                assert_eq!(outline(&r), Some((8, 0)));
            }
        }
        let mut r = triple(acks);
        r.type_text("l1");
        frame(&mut r, 1, 2);
        r.key('l');
        assert_eq!(outline(&r), Some((16, 0)));
    }
}

#[test]
fn blur_redraws_a_presented_outline_with_no_visible_cursor() {
    let mut r = pair(false);
    frame(&mut r, 0, 0);
    r.app.settings.cursor_unfocused_hollow = Some(false);
    assert!(!r.app.state.cursor_is_visible());
    assert!(r.app.pane_cursor_area().is_none());
    r.key('l');
    assert_eq!(outline(&r), Some((9, 0)));
    let expiry = r.app.focus_expiry().unwrap();
    r.app.pacer.drawn(Instant::now());
    assert_eq!(r.app.pacer.decide(Instant::now()), Decision::Idle);
    r.app
        .event(WindowEvent::Focused(false), || panic!())
        .unwrap();
    r.redraws();
    assert_eq!(outline(&r), None);
    assert_eq!(r.app.focus_expiry(), Some(expiry));
}

#[test]
fn refocus_does_not_restart_navigation_from_stale_focus() {
    for acks in [false, true] {
        for reply_before_second_key in [false, true] {
            let mut r = triple(acks);
            r.sent();
            r.key('l');
            assert_eq!(outline(&r), Some((8, 0)));
            for focused in [false, true] {
                r.app
                    .event(WindowEvent::Focused(focused), || panic!())
                    .unwrap();
                assert_eq!(outline(&r), None);
            }
            if reply_before_second_key {
                frame(&mut r, 1, 1);
            }
            r.key('l');
            assert_eq!(outline(&r), reply_before_second_key.then_some((16, 0)));
            let mut sent = r.sent();
            sent.retain(|msg| !msg.starts_with("RenderFrameAck"));
            assert_eq!(sent.len(), 4, "{sent:?}");
            assert!(sent[0].contains("raw_bytes: [108]"));
            assert_eq!(sent[1], "HostTerminalFocusChanged { focused: false }");
            assert_eq!(sent[2], "HostTerminalFocusChanged { focused: true }");
            assert!(sent[3].contains("raw_bytes: [108]"));
        }
    }
}

fn unpreviewed_pointer(acks: bool, captured_click: bool) -> Remote {
    let mut r = triple(acks);
    if captured_click {
        r.panes[1].flags |= PANE_WANTS_MOUSE;
        frame(&mut r, 0, 0);
        press(&mut r);
        r.app
            .mouse(MouseEventType::Release, (false, false, false, false))
            .unwrap();
        r.app.buttons.0 = false;
    } else {
        point(&mut r);
        r.app
            .mouse(MouseEventType::Motion, (false, false, false, false))
            .unwrap();
    }
    assert_eq!(outline(&r), None);
    r
}

#[test]
fn hover_after_release_preserves_confirmation_only_on_the_clicked_pane() {
    for acks in [false, true] {
        for same_pane in [true, false] {
            let mut r = triple(acks);
            press(&mut r);
            r.app
                .mouse(MouseEventType::Release, (false, false, false, false))
                .unwrap();
            r.app.buttons.0 = false;
            assert_eq!(outline(&r), Some((8, 0)));
            let width = f64::from(r.app.cache.metrics().width);
            for offset in [if same_pane { 1.0 } else { 8.0 }, 1.0] {
                r.app.pointer.0 += offset * width;
                r.app
                    .mouse(MouseEventType::Motion, (false, false, false, false))
                    .unwrap();
                assert_eq!(outline(&r), None);
            }
            frame(&mut r, 0, 0);
            assert!(r.app.focus_expiry().is_some());
            frame(&mut r, 1, 0);
            r.key('l');
            assert_eq!(outline(&r), same_pane.then_some((16, 0)));
        }
    }
}

#[test]
fn pointer_confirmation_restores_directional_previews() {
    for acks in [false, true] {
        for captured_click in [false, true] {
            let mut r = unpreviewed_pointer(acks, captured_click);
            frame(&mut r, 0, 0);
            assert!(r.app.focus_expiry().is_some());
            frame(&mut r, 1, 0);
            r.key('l');
            assert_eq!(outline(&r), Some((16, 0)));
        }
    }
}

#[test]
fn pointer_before_shortcut_defers_until_ack_or_expiry() {
    for acks in [false, true] {
        for captured_click in [false, true] {
            let mut r = unpreviewed_pointer(acks, captured_click);
            r.key('l');
            assert_eq!(outline(&r), None);
            frame(&mut r, 1, 0);
            assert!(r.app.focus_expiry().is_some());
            frame(&mut r, 2, 1);
            if !acks {
                let expiry = r.app.focus_expiry().unwrap();
                r.app.schedule_due_redraws(expiry);
            }
            assert!(r.app.focus_expiry().is_none());
            r.key('h');
            assert_eq!(outline(&r), Some((8, 0)));
        }
    }
}

#[test]
fn click_requires_a_single_matching_hover_target() {
    use MouseEventType::{Motion, Press, Release};
    for acks in [false, true] {
        for (hovers, matched) in [
            // Offsets from the middle of B. Both 8 and 9 land inside C.
            (&[8, 9][..], true),
            (&[0][..], false),
            (&[0, 8][..], false),
            (&[0, 8, 9, 0, 8][..], false),
        ] {
            let mut r = triple(acks);
            point(&mut r);
            let middle = r.app.pointer.0;
            let width = f64::from(r.app.cache.metrics().width);
            r.sent();
            for &offset in hovers {
                r.app.pointer.0 = middle + f64::from(offset) * width;
                r.app.mouse(Motion, (false, false, false, false)).unwrap();
            }
            r.app.pointer.0 = middle + 8.0 * width;
            r.app.buttons.0 = true;
            for kind in [Press, Release] {
                r.app.mouse(kind, (false, false, false, false)).unwrap();
                assert_eq!(outline(&r), matched.then_some((16, 0)), "{hovers:?}");
            }
            r.app.buttons.0 = false;
            r.key('z');
            assert!(r.app.shown_preedit().is_none());
            let sent = r.sent();
            let n = hovers.len();
            assert_eq!(sent.len(), n + 3);
            assert!(sent[n].contains("Press") && sent[n].contains("token: 3,"));
            assert!(sent[n + 1].contains("Release") && sent[n + 1].contains("token: 3,"));
            assert!(sent[n + 2].contains("raw_bytes: [122]"));

            // The first hover changed focus before the server saw the remaining hits.
            frame(&mut r, if matched { 2 } else { 1 }, 1);
            assert_eq!(outline(&r), None);
            if !matched {
                r.app.mouse(Motion, (false, false, false, false)).unwrap();
                r.app.buttons.0 = true;
                for kind in [Press, Release] {
                    r.app.mouse(kind, (false, false, false, false)).unwrap();
                    assert_eq!(outline(&r), None);
                }
                r.app.buttons.0 = false;
            }
            r.key('h');
            assert_eq!(outline(&r), matched.then_some((8, 0)));
        }
    }
}

#[test]
fn hover_allows_a_measured_click_and_same_pane_reports_allow_navigation() {
    for focus in [0, 1] {
        let mut r = pair(false);
        frame(&mut r, focus, 0);
        point(&mut r);
        r.app
            .mouse(MouseEventType::Motion, (false, false, false, false))
            .unwrap();
        assert_eq!(r.app.focus_expiry().is_some(), focus == 0);
        press(&mut r);
        r.app
            .mouse(MouseEventType::Release, (false, false, false, false))
            .unwrap();
        r.app.buttons.0 = false;
        if focus == 0 {
            assert_eq!(outline(&r), Some((9, 0)));
        } else {
            r.key('h');
            assert_eq!(outline(&r), Some((0, 0)));
        }
    }
}

fn left_button(r: &mut Remote, state: ElementState) {
    mouse_button(r, MouseButton::Left, state);
}

fn mouse_button(r: &mut Remote, button: MouseButton, state: ElementState) {
    r.app
        .event(
            WindowEvent::MouseInput {
                device_id: winit::event::DeviceId::dummy(),
                state,
                button,
            },
            || panic!(),
        )
        .unwrap();
}

#[test]
fn screensaver_blocks_focus_until_a_fresh_visible_click() {
    let mut r = pair(false);
    r.app.endpoint = session::Endpoint::Forwarded(None);
    r.app.mouse_mode = true;
    frame(&mut r, 0, 0);
    point(&mut r);
    r.sent();
    let now = screensaver::show_saver(&mut r.app);
    left_button(&mut r, ElementState::Pressed);
    left_button(&mut r, ElementState::Released);
    r.key('x');
    left_button(&mut r, ElementState::Pressed);
    r.app.frame_presented(now, false, None).unwrap();
    left_button(&mut r, ElementState::Released);
    assert_eq!(outline(&r), None);
    assert!(r.sent().is_empty());
    left_button(&mut r, ElementState::Pressed);
    left_button(&mut r, ElementState::Released);
    assert_eq!(outline(&r), Some((9, 0)));
    let sent = r.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains("Press") && sent[1].contains("Release"));
}

#[test]
fn suppressed_presses_defer_right_until_the_hit_is_confirmed() {
    for acks in [false, true] {
        for (button, modifiers, padding) in [
            (MouseButton::Left, ModifiersState::empty(), true),
            (MouseButton::Right, ModifiersState::empty(), false),
            (MouseButton::Right, ModifiersState::CONTROL, false),
            (MouseButton::Middle, ModifiersState::empty(), false),
            (MouseButton::Left, ModifiersState::ALT, false),
        ] {
            for confirmed in [false, true] {
                let mut r = triple(acks);
                r.app.mouse_mode = true;
                r.app.settings.middle_click_paste = Some(false);
                r.app.settings.padding_left = Some(6.0);
                frame(&mut r, 1, 0);
                point(&mut r);
                if padding {
                    r.app.pointer.0 = 2.0;
                    assert!(r.app.pointer_past_grid());
                    assert_eq!(r.app.cell(), (1, 0));
                } else {
                    r.app.pointer.0 -= 8.0 * f64::from(r.app.cache.metrics().width);
                }
                r.sent();
                r.app.modifiers = modifiers;
                for state in [ElementState::Pressed, ElementState::Released] {
                    mouse_button(&mut r, button, state);
                    assert_eq!(outline(&r), None);
                }
                r.app.modifiers = ModifiersState::empty();
                if confirmed {
                    frame(&mut r, 1, 0);
                    assert!(r.app.focus_expiry().is_some());
                    frame(&mut r, 0, 0);
                }
                r.key('l');
                assert_eq!(outline(&r), confirmed.then_some((8, 0)), "{button:?}");
                r.key('z');
                assert!(r.app.shown_preedit().is_none());
                let mut sent = r.sent();
                sent.retain(|msg| !msg.starts_with("RenderFrameAck"));
                assert_eq!(sent.len(), 4, "{sent:?}");
                assert!(sent[0].contains("Press") && sent[0].contains("token: 1,"));
                assert!(sent[1].contains("Release") && sent[1].contains("token: 1,"));
                assert!(sent[2].contains("raw_bytes: [108]"));
                assert!(sent[3].contains("raw_bytes: [122]"));
            }
        }
    }
}

#[test]
fn same_pane_wheel_and_ctrl_wheel_allow_directional_previews() {
    for acks in [false, true] {
        for (x, y, ctrl, changeable) in [
            (1.0, 0.0, false, false),
            (0.0, 1.0, false, false),
            (0.0, 1.0, true, false),
            (0.0, 1.0, true, true),
        ] {
            let mut r = triple(acks);
            r.grids.as_mut().unwrap().panes[1].changeable = changeable;
            frame(&mut r, 1, 0);
            point(&mut r);
            r.sent();
            if ctrl {
                r.app.modifiers = ModifiersState::CONTROL;
            }
            r.app
                .event(
                    WindowEvent::MouseWheel {
                        device_id: winit::event::DeviceId::dummy(),
                        delta: MouseScrollDelta::LineDelta(x, y),
                        phase: winit::event::TouchPhase::Moved,
                    },
                    || panic!(),
                )
                .unwrap();
            r.app.modifiers = ModifiersState::empty();
            assert_eq!(outline(&r), None);
            r.key('l');
            assert_eq!(outline(&r), Some((16, 0)));
            let sent = r.sent();
            let (key, wheel) = sent.split_last().unwrap();
            assert!(key.contains("raw_bytes: [108]"));
            if ctrl && !changeable {
                assert!(wheel.is_empty());
            } else if ctrl {
                assert_eq!(wheel, ["PaneTextSize(Larger)"]);
            } else {
                assert_eq!(wheel.len(), 1, "{sent:?}");
                assert!(wheel[0].contains("token: 2,"));
                assert!(wheel[0].contains(if x > 0.0 {
                    "wheel_right: true"
                } else {
                    "wheel_up: true"
                }));
            }

            frame(&mut r, 2, 1);
            r.key('h');
            assert_eq!(outline(&r), Some((8, 0)));
        }
    }
}

#[test]
fn same_pane_menu_and_unmeasured_mouse_reports_leave_routing_uncertain() {
    for acks in [false, true] {
        let mut r = triple(acks);
        r.app.mouse_mode = true;
        frame(&mut r, 1, 0);
        point(&mut r);
        mouse_button(&mut r, MouseButton::Right, ElementState::Pressed);
        mouse_button(&mut r, MouseButton::Right, ElementState::Released);
        r.key('l');
        assert_eq!(outline(&r), None);

        // Exercise the legacy Action path with a previewable layout so that
        // missing geometry alone cannot make the assertion pass.
        let mut r = triple(acks);
        let position = Position::new(1, 12);
        for event in [
            MouseEvent::new_left_press_event(position),
            MouseEvent::new_left_release_event(position),
        ] {
            r.app.action(Action::MouseEvent { event }).unwrap();
        }
        frame(&mut r, 0, 0);
        r.key('l');
        assert_eq!(outline(&r), None);
        frame(&mut r, 2, 1);
        if !acks {
            let expiry = r.app.focus_expiry().unwrap();
            r.app.schedule_due_redraws(expiry);
        }
        r.key('h');
        assert_eq!(outline(&r), Some((8, 0)));
    }
}

#[test]
fn completed_selection_keeps_click_pending_until_shortcut_reconciles() {
    for acks in [false, true] {
        let mut r = triple(acks);
        r.app.mouse_mode = true;
        r.sent();
        point(&mut r);
        let width = f64::from(r.app.cache.metrics().width);
        r.app.pointer.0 -= 10.0 * width;
        r.app.modifiers = ModifiersState::SHIFT;
        left_button(&mut r, ElementState::Pressed);
        r.app.pointer.0 += 2.0 * width;
        r.app.extend_selection();
        left_button(&mut r, ElementState::Released);
        r.app.modifiers = ModifiersState::empty();
        assert!(!r.app.selection_dragging());

        point(&mut r);
        for state in [ElementState::Pressed, ElementState::Released] {
            left_button(&mut r, state);
            assert!(r.app.has_local_selection());
            assert_eq!(outline(&r), None);
        }
        r.key('l');
        assert!(!r.app.has_local_selection());
        assert_eq!(outline(&r), None);
        r.key('z');
        assert!(r.app.shown_preedit().is_none());
        let sent = r.sent();
        assert_eq!(sent.len(), 4, "{sent:?}");
        assert!(sent[0].contains("Press") && sent[0].contains("token: 2,"));
        assert!(sent[1].contains("Release") && sent[1].contains("token: 2,"));
        assert!(sent[2].contains("raw_bytes: [108]"));
        assert!(sent[3].contains("raw_bytes: [122]"));

        frame(&mut r, 1, 0);
        assert!(r.app.focus_expiry().is_some());
        frame(&mut r, 2, 2);
        if !acks {
            let expiry = r.app.focus_expiry().unwrap();
            r.app.schedule_due_redraws(expiry);
        }
        r.key('h');
        assert_eq!(outline(&r), Some((8, 0)));
    }
}

#[test]
fn transient_notice_hides_click_without_forgetting_its_target() {
    for acks in [false, true] {
        for confirmed in [false, true] {
            let mut r = triple(acks);
            press(&mut r);
            assert_eq!(outline(&r), Some((8, 0)));
            r.app.switch_notice = Some("switching".into());
            assert_eq!(outline(&r), None);
            r.app
                .mouse(MouseEventType::Release, (false, false, false, false))
                .unwrap();
            r.app.buttons.0 = false;
            frame(&mut r, usize::from(confirmed), 0);
            r.app.switch_notice = None;
            assert_eq!(outline(&r), None);
            r.key('l');
            assert_eq!(outline(&r), confirmed.then_some((16, 0)));
        }
    }
}

#[test]
fn tab_preview_and_focus_share_one_input_sequence() {
    let mut r = pair(true);
    let update = |r: &mut Remote, active, handled, held| {
        navigation_frame(
            r,
            (active, 0),
            handled,
            None,
            Some(&[]),
            vec![
                ("l".parse().unwrap(), NavigationAction::Focus(Right)),
                ("n".parse().unwrap(), NavigationAction::NextTab),
            ],
            held,
        );
    };
    for tab in ["b", "a"] {
        update(&mut r, tab, 0, false);
        let app = &mut r.app;
        let size = PIXELS.unwrap();
        assert_eq!(app.tabs.prepare(&app.state, size, true), Some(tab));
        assert!(app.prepare_tab_capture(size, (0, 0), None));
    }
    r.sent();
    r.key('l');
    assert_eq!(outline(&r), Some((9, 0)));
    r.key('n');
    assert_eq!(outline(&r), None);
    assert_eq!(r.app.tabs.preview(), Some("b"));
    assert_eq!(r.sent().len(), 2);
    update(&mut r, "a", 1, false);
    assert_eq!(r.app.tabs.preview(), Some("b"));
    r.sent();
    r.type_text("lx");
    assert_eq!(r.sent().len(), 2);
    assert_eq!(r.app.connection_geometry.sent.get(), 4);
    assert_eq!(r.app.tabs.preview(), None);
    assert_eq!(outline(&r), None);
    assert!(r.app.shown_preedit().is_none());
    update(&mut r, "b", 4, true);
    r.key('n');
    assert_eq!(r.app.tabs.preview(), Some("a"));
    // An intervening repaint cannot rearm the one-shot binding.
    update(&mut r, "b", 4, true);
    r.key('n');
    assert_eq!(r.app.tabs.preview(), None);
    update(&mut r, "b", 6, false);
    r.key('l');
    assert_eq!(outline(&r), Some((9, 0)));
}
