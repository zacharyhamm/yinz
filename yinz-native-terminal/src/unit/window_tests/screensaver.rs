use super::*;
use std::rc::Rc;
use winit::event::{DeviceId, Ime};
use winit::keyboard::KeyCode;
use yinz_client::splash::FRAME_INTERVAL;

const GRID: Size = Size { rows: 24, cols: 80 };
const EXTENT: (u32, u32) = (840, 540);
const ORIGIN: (i32, i32) = (7, 5);

fn scene(app: &mut App, now: Instant) -> Option<Rc<RowScene>> {
    app.screensaver_scene(now, Some(GRID), EXTENT, ORIGIN, false)
}

#[test]
fn idle_deadline_animates_both_phases_and_yields_to_notices_and_small_grids() {
    let mut app = switch_app(Default::default());
    let now = Instant::now();
    app.connection_geometry.received_frame = false;
    assert!(scene(&mut app, now).is_none());
    assert_eq!(app.artwork_wake(), None);

    app.connection_geometry.received_frame = true;
    assert!(scene(&mut app, now).is_none());
    let start = now + Duration::from_secs(60);
    assert_eq!(app.next_wake(now, Decision::Idle), Some(start));
    app.pacer.drawn(now);
    app.schedule_due_redraws(start - FRAME_INTERVAL);
    assert_eq!(app.pacer.decide(start), Decision::Idle);
    app.schedule_due_redraws(start);
    assert_eq!(app.pacer.decide(start), Decision::Now);

    let first = scene(&mut app, start).unwrap();
    let background = first.rects[0];
    assert_eq!((background.x, background.y), (-ORIGIN.0, -ORIGIN.1));
    assert_eq!((background.width, background.height), EXTENT);
    assert!(first.rects.len() > 1 && !first.glyphs.is_empty());
    assert_eq!(
        app.next_wake(start, Decision::Idle),
        Some(start + FRAME_INTERVAL)
    );
    assert!(Rc::ptr_eq(
        &first,
        &scene(&mut app, start + FRAME_INTERVAL / 2).unwrap()
    ));
    assert_ne!(
        first.rects,
        scene(&mut app, start + Duration::from_millis(300))
            .unwrap()
            .rects
    );
    scene(&mut app, start + Duration::from_secs(1)).unwrap();
    assert_eq!(app.artwork_wake(), Some(start + Duration::from_secs(4)));
    let bounce = start + Duration::from_secs(12);
    let letter = scene(&mut app, bounce).unwrap();
    assert!(letter.glyphs.len() < first.glyphs.len() && !letter.glyphs.is_empty());
    assert_ne!(
        letter.rects,
        scene(&mut app, bounce + Duration::from_secs(1))
            .unwrap()
            .rects
    );

    let next = start + Duration::from_secs(72);
    assert_eq!(scene(&mut app, next).unwrap(), first);
    let small = Size { rows: 9, cols: 28 };
    let short = app
        .screensaver_scene(next, Some(small), EXTENT, ORIGIN, false)
        .unwrap();
    assert!(short.glyphs.len() < letter.glyphs.len() && !short.glyphs.is_empty());
    let tiny = Size { rows: 8, ..small };
    assert!(app
        .screensaver_scene(next, Some(tiny), EXTENT, ORIGIN, false)
        .is_none());
    assert_eq!(app.artwork_wake(), None);
    assert!(app
        .screensaver_scene(next + FRAME_INTERVAL, Some(tiny), EXTENT, ORIGIN, false)
        .is_none());
    assert_eq!(app.artwork_wake(), None);
    assert!(scene(&mut app, next + FRAME_INTERVAL).is_none());
    let due = app.artwork_wake().unwrap();
    assert!(app
        .screensaver_scene(due, Some(GRID), EXTENT, ORIGIN, true)
        .is_none());
    assert_eq!(app.artwork_wake(), None);
}

#[test]
fn mouse_postpones_but_does_not_wake_and_the_wake_key_stays_local() {
    let mut app = startup_app(
        Default::default(),
        None,
        Options {
            screensaver_idle_timeout: Some(2),
            disable_splash_screen: Some(true),
            ..Default::default()
        },
    );
    assert!(app.splash.is_none());
    let (sender, mut peer) = switch_peer();
    app.sender = Some(sender);
    app.mouse_mode = false;
    let now = Instant::now();
    assert!(scene(&mut app, now).is_none());
    let second = Duration::from_secs(1);
    let motion = |app: &mut App, at| {
        app.event_at(
            WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: (100.0, 100.0).into(),
            },
            at,
            || panic!(),
        )
        .unwrap();
    };
    motion(&mut app, now + second);
    let start = now + second * 3;
    assert_eq!(app.artwork_wake(), Some(start));
    assert!(scene(&mut app, now + second * 2).is_none());
    scene(&mut app, start).unwrap();
    motion(&mut app, start + FRAME_INTERVAL);

    let frame = crate::testing::painter::Painter::frame(2, 18, |p| p.text(0, 0, "updated"));
    app.handle_frame(&frame, || start + FRAME_INTERVAL).unwrap();
    assert!(matches!(
        peer.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::RenderFrameAck { .. }
    ));
    assert!(scene(&mut app, start + second).is_some());
    app.pacer.drawn(start + second);
    let key = keyboard::Press::new(Key::Character("x".into()), ModifiersState::empty());
    let wake = start + second * 2;
    let dispatch = |app: &mut App, synthetic, repeat| {
        app.dispatch_key(
            PhysicalKey::Code(KeyCode::KeyX),
            ElementState::Pressed,
            synthetic,
            repeat,
            &key,
            wake,
        )
        .unwrap();
    };
    dispatch(&mut app, true, false);
    assert!(scene(&mut app, wake).is_some());
    dispatch(&mut app, false, false);
    dispatch(&mut app, false, true);
    assert_eq!(app.pacer.decide(wake), Decision::Now);
    assert!(scene(&mut app, wake).is_none());
    assert_eq!(app.state.screen().cell(0, 0).character(), 'u');
    app.event_at(
        WindowEvent::Ime(Ime::Commit("next".into())),
        wake,
        || panic!(),
    )
    .unwrap();
    assert!(
        matches!(peer.recv_client_msg().msg().unwrap().0, ClientToServerMsg::Text(text) if text == "next")
    );
}

#[test]
fn paste_and_ime_wake_without_sending_text() {
    let mut app = switch_app(Default::default());
    let (sender, mut peer) = switch_peer();
    app.sender = Some(sender);
    app.set_clipboard("private".into());
    let mut now = Instant::now();
    for ime in [false, true] {
        assert!(scene(&mut app, now).is_none());
        now += Duration::from_secs(60);
        scene(&mut app, now).unwrap();
        if ime {
            app.event_at(WindowEvent::Ime(Ime::Commit("文".into())), now, || panic!())
                .unwrap();
        } else {
            for key in [
                Key::Named(NamedKey::Control),
                Key::Named(NamedKey::Shift),
                Key::Character("v".into()),
            ] {
                app.key_pressed_at(
                    &keyboard::Press::new(key, ModifiersState::CONTROL | ModifiersState::SHIFT),
                    false,
                    now,
                )
                .unwrap();
            }
        }
        assert!(scene(&mut app, now).is_none());
    }
    // A middle-click paste can arrive without a keyboard shortcut.
    now += Duration::from_secs(60);
    scene(&mut app, now).unwrap();
    app.paste_from(ClipboardTarget::Regular).unwrap();
    assert!(scene(&mut app, now).is_none());
    app.paste().unwrap();
    assert!(
        matches!(peer.recv_client_msg().msg().unwrap().0, ClientToServerMsg::Paste(text) if text == "private")
    );
    app.send(ClientToServerMsg::RequestSessionList).unwrap();
    assert!(matches!(
        peer.recv_client_msg().msg().unwrap().0,
        ClientToServerMsg::RequestSessionList
    ));
}

#[test]
fn reload_applies_saver_only_edits_and_recolors_an_active_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    let mut app = switch_app(CliArgs {
        config: Some(path.clone()),
        config_dir: Some(dir.path().to_owned()),
        ..Default::default()
    });
    let reload = |app: &mut App, source, settings: &str| {
        std::fs::write(
            &path,
            format!("terminal {{ system_fonts false; }}\n{settings}\n"),
        )
        .unwrap();
        app.reload_with(source, || panic!("no font changes"))
            .unwrap();
    };
    let now = Instant::now();
    reload(&mut app, ReloadSource::Server, "screensaver false");
    assert!(scene(&mut app, now).is_none());
    assert_eq!(app.artwork_wake(), None);
    reload(&mut app, ReloadSource::Local, "screensaver_idle_timeout 7");
    assert!(scene(&mut app, now).is_none());
    assert_eq!(app.artwork_wake(), Some(now + Duration::from_secs(7)));
    reload(&mut app, ReloadSource::Server, "screensaver_idle_timeout 2");
    let start = now + Duration::from_secs(2);
    assert_eq!(app.artwork_wake(), Some(start));
    scene(&mut app, start).unwrap();
    let bounce = start + Duration::from_secs(13);
    let dark = scene(&mut app, bounce).unwrap();
    reload(&mut app, ReloadSource::Local, "screensaver_idle_timeout 0");
    assert!(Rc::ptr_eq(&dark, &scene(&mut app, bounce).unwrap()));
    reload(
        &mut app,
        ReloadSource::Local,
        "screensaver_idle_timeout 2\ntheme \"ayu-light\"",
    );
    let light = scene(&mut app, bounce).unwrap();
    assert_ne!(dark.rects[0].color, light.rects[0].color);
    assert!(dark
        .rects
        .iter()
        .map(|r| (r.x, r.y))
        .eq(light.rects.iter().map(|r| (r.x, r.y))));
    reload(
        &mut app,
        ReloadSource::Server,
        "screensaver_idle_timeout 30",
    );
    assert!(scene(&mut app, bounce).is_none());
    let later = now + Duration::from_secs(30);
    assert_eq!(app.artwork_wake(), Some(later));
    scene(&mut app, later).unwrap();
    reload(
        &mut app,
        ReloadSource::Local,
        "screensaver false\ntheme \"ayu-light\"",
    );
    assert!(scene(&mut app, later).is_none());
    assert_eq!(app.artwork_wake(), None);
}
