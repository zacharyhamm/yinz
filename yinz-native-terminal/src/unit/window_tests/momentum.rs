//! Scrolling that goes on after a trackpad flick, through the window's events and frames and with
//! a clock that the test moves.
use super::*;
use winit::event::{DeviceId, TouchPhase};

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

/// A window with the pointer on its left pane, whose token is 6.
struct Flick {
    fixture: Fixture,
    start: Instant,
}

impl Flick {
    fn new() -> Self {
        Self::on(Fixture::new())
    }

    fn on(mut fixture: Fixture) -> Self {
        let app = &mut fixture.app;
        let agreement = caps::Offer::reader(None).select(None).unwrap();
        app.handshake = session::Handshake::Selected(agreement, None);
        app.connection_geometry.received_frame = true;
        app.focused = true;
        point_at(app, 2, 2);
        Self {
            fixture,
            start: Instant::now(),
        }
    }

    fn event(&mut self, at: u64, event: WindowEvent) {
        self.fixture
            .app
            .event_at(event, self.start + ms(at), || panic!("the window exited"))
            .unwrap();
    }

    fn touch(&mut self, at: u64, phase: TouchPhase, cells: f64) {
        let height = f64::from(self.fixture.app.cache.metrics().height);
        self.event(
            at,
            WindowEvent::MouseWheel {
                device_id: DeviceId::dummy(),
                delta: MouseScrollDelta::PixelDelta((0.0, cells * height).into()),
                phase,
            },
        );
    }

    /// The next frame, which says that the scrollback of these panes moved.
    fn frame(&mut self, moved: &[u16]) {
        let fixture = &mut self.fixture;
        fixture.seq += 1;
        fixture.grids.metrics.epoch = fixture.seq;
        let mut builder = FrameBuilder::new(20, 6, fixture.seq);
        builder.push_links(&crate::testing::painter::link_record(&[(1, URI)]));
        builder.push_geometry(&fixture.geometry);
        builder.push_pane_grids(&fixture.grids);
        let mut scroll = ScrollRecord::default();
        for pane in moved {
            scroll.add(*pane, 1);
        }
        if !scroll.is_empty() {
            builder.push_scroll(&scroll);
        }
        let frame = ServerToClientMsg::RenderFrame {
            frame: builder.finish(),
        };
        fixture
            .app
            .handle_message(frame, || panic!("the window exited"))
            .unwrap();
    }

    /// Swipe for 50 ms, with this many cells every 10 ms, and lift the fingers 5 ms later.
    fn swipe(&mut self, from: u64, cells: f64, moved: &[u16]) {
        self.touch(from, TouchPhase::Started, cells);
        for step in 1..=5 {
            self.touch(from + 10 * step, TouchPhase::Moved, cells);
        }
        self.frame(moved);
        self.touch(from + 55, TouchPhase::Ended, 0.0);
    }

    fn gliding(&self) -> bool {
        self.fixture.app.momentum.is_gliding()
    }
}

#[test]
fn momentum_starts_only_on_wayland() {
    assert!(momentum_is_ours(Platform::Linux, false));
    assert!(!momentum_is_ours(Platform::Linux, true));
    assert!(!momentum_is_ours(Platform::MacOs, false));
    for x11 in [false, true] {
        let mut flick = Flick::new();
        flick.fixture.app.x11 = x11;
        flick.swipe(0, 2.0, &[0]);
        assert_eq!(flick.gliding(), cfg!(target_os = "linux") && !x11);
    }
}

#[cfg(target_os = "linux")]
mod wayland {
    use super::*;

    impl Flick {
        /// A window that scrolls on after a fast flick up, from 55 ms on.
        fn gliding_up() -> Self {
            let mut flick = Self::new();
            flick.glide_up();
            flick
        }

        fn glide_up(&mut self) {
            self.swipe(0, 2.0, &[0]);
            assert!(self.gliding());
            wheel_events(&mut self.fixture);
        }

        /// Take the step that is due next. Returns when that is, and the lines it scrolled.
        fn step(&mut self) -> Option<(Duration, i32)> {
            let app = &mut self.fixture.app;
            let at = app.momentum.wake()?;
            let before = at - ms(1);
            assert_eq!(app.next_wake(before, Decision::Idle), Some(at));
            app.advance_momentum(before).unwrap();
            app.advance_momentum(at).unwrap();
            let events = wheel_events(&mut self.fixture);
            // An event without a count is a notch.
            let lines = events.iter().map(|(direction, count)| match count {
                0 => direction * NOTCH_LINES,
                count => direction * i32::from(*count),
            });
            Some((at - self.start, lines.sum()))
        }

        /// Glide to the end, and answer each scroll. Returns the lines of every step.
        fn finish(&mut self) -> Vec<i32> {
            let mut steps = Vec::new();
            while let Some((_, lines)) = self.step() {
                if lines != 0 {
                    self.frame(&[0]);
                }
                steps.push(lines);
            }
            steps
        }

        #[track_caller]
        fn assert_stopped(&mut self, why: &str) {
            assert!(!self.gliding(), "{why}");
            wheel_events(&mut self.fixture);
            let later = self.start + ms(200);
            self.fixture.app.advance_momentum(later).unwrap();
            assert_eq!(wheel_events(&mut self.fixture), [], "{why}");
        }

        fn reload(&mut self, change: impl FnOnce(&mut TerminalConfig)) {
            let mut config = Config {
                terminal: self.fixture.app.settings.clone(),
                ..Default::default()
            };
            change(&mut config.terminal);
            self.fixture
                .app
                .apply_reload(config, Options::default(), FontRefresh::Skipped)
                .unwrap();
        }

        fn press(&mut self, state: ElementState) {
            let press = press("a", ModifiersState::empty());
            let code = PhysicalKey::Code(winit::keyboard::KeyCode::KeyA);
            self.fixture
                .app
                .dispatch_key(code, state, false, false, &press, self.start + ms(60))
                .unwrap();
        }
    }

    #[test]
    fn momentum_scrolls_on_slows_down_and_ends() {
        for direction in [1, -1] {
            let mut flick = Flick::new();
            flick.swipe(0, 2.0 * f64::from(direction), &[0]);
            wheel_events(&mut flick.fixture);
            let steps = flick.finish();
            // From 200 lines per second to 5, with a friction of 2.
            let total: i32 = steps.iter().sum();
            assert!((96..=98).contains(&(total * direction)), "{total}");
            assert!(steps.iter().all(|lines| lines * direction >= 0));
            let half = steps.len() / 2;
            let first: i32 = steps[..half].iter().sum();
            assert!((total - first) * direction < first * direction / 2);
            flick.assert_stopped("the end");
        }
    }

    #[test]
    fn momentum_follows_a_swipe_that_turns_around() {
        let mut flick = Flick::new();
        flick.touch(0, TouchPhase::Started, 2.0);
        for step in 1..=20 {
            let cells = if step < 8 { 2.0 } else { -2.0 };
            flick.touch(10 * step, TouchPhase::Moved, cells);
        }
        flick.frame(&[0]);
        flick.touch(205, TouchPhase::Ended, 0.0);
        wheel_events(&mut flick.fixture);
        assert!(flick.finish().iter().sum::<i32>() < -90);

        // A swipe against a glide.
        flick.swipe(5_000, 2.0, &[0]);
        flick.step();
        flick.touch(5_100, TouchPhase::Started, -2.0);
        flick.assert_stopped("a swipe the other way");
        flick.swipe(5_200, -2.0, &[0]);
        wheel_events(&mut flick.fixture);
        assert!(flick.finish().iter().sum::<i32>() < -90);
    }

    #[test]
    fn momentum_needs_a_fast_swipe_that_moved_the_scrollback() {
        let cases: [(&str, f64, &[u16], bool); 5] = [
            ("fast", 2.0, &[0], true),
            ("slow", 0.1, &[0], false),
            (
                "no movement, as in a program that reads the mouse",
                2.0,
                &[],
                false,
            ),
            ("movement of another pane", 2.0, &[1], false),
            ("both panes moved", 2.0, &[0, 1], true),
        ];
        for (name, cells, moved, glides) in cases {
            let mut flick = Flick::new();
            flick.swipe(0, cells, moved);
            assert_eq!(flick.gliding(), glides, "{name}");
        }
        for held in [ModifiersState::CONTROL, ModifiersState::ALT] {
            let mut flick = Flick::new();
            flick.fixture.app.modifiers = held;
            flick.swipe(0, 2.0, &[0]);
            flick.assert_stopped("a modifier");
        }
        // The fingers rest before they lift.
        let mut flick = Flick::new();
        flick.touch(0, TouchPhase::Started, 2.0);
        flick.touch(10, TouchPhase::Moved, 2.0);
        flick.frame(&[0]);
        flick.touch(300, TouchPhase::Ended, 0.0);
        flick.assert_stopped("a rest");
    }

    #[test]
    fn momentum_in_a_pane_with_scaled_text() {
        for percent in [50, 200] {
            let mut flick = Flick::on(Fixture::scaled(percent));
            point_at(&mut flick.fixture.app, 2, 14);
            flick.swipe(0, 2.0, &[1]);
            assert!(flick.gliding(), "{percent}");
            wheel_events(&mut flick.fixture);
            let mut total = 0;
            while let Some((_, lines)) = flick.step() {
                total += lines;
                flick.frame(&[1]);
            }
            assert!((96..=98).contains(&total), "{percent}: {total}");
        }
    }

    #[test]
    fn momentum_sends_notches_to_an_older_server() {
        let mut flick = Flick::on(Fixture::without_wheel_lines());
        flick.glide_up();
        let steps = flick.finish();
        let total: i32 = steps.iter().sum();
        assert!((93..=99).contains(&total), "{total}");
    }

    #[test]
    fn momentum_survives_frames_from_another_pane_and_late_answers() {
        // Each answer comes this long after its scroll, and the other pane has output all the time.
        for delay in [0, 300, 700] {
            let mut flick = Flick::gliding_up();
            let mut answers = std::collections::VecDeque::new();
            let mut total = 0;
            while let Some((at, lines)) = flick.step() {
                total += lines;
                if lines != 0 {
                    answers.push_back(at + ms(delay));
                }
                flick.frame(&[]);
                flick.frame(&[1]);
                while answers.pop_front_if(|answer| *answer <= at).is_some() {
                    flick.frame(&[0]);
                }
            }
            assert!((96..=98).contains(&total), "{delay}: {total}");
        }
    }

    #[test]
    fn momentum_ends_at_the_end_of_the_scrollback() {
        let mut flick = Flick::gliding_up();
        for _ in 0..3 {
            flick.step();
            flick.frame(&[0]);
        }
        let mut times = Vec::new();
        while let Some((at, _)) = flick.step() {
            flick.frame(&[]);
            times.push(at);
        }
        let waited = *times.last().unwrap() - times[0];
        let limit = crate::input::momentum::ANSWER_LIMIT;
        assert!(waited >= limit && waited < limit + ms(40), "{waited:?}");
        flick.assert_stopped("no answer");
    }

    #[test]
    fn momentum_stops_when_something_else_happens() {
        type Change = fn(&mut Flick);
        let changes: [(&str, Change); 19] = [
            ("a key", |flick| flick.press(ElementState::Pressed)),
            ("typed text", |flick| {
                flick.event(60, WindowEvent::Ime(winit::event::Ime::Commit("é".into())));
            }),
            ("a button", |flick| {
                left_button(&mut flick.fixture.app, ElementState::Pressed);
            }),
            ("a wheel notch", |flick| {
                wheel(
                    &mut flick.fixture.app,
                    MouseScrollDelta::LineDelta(0.0, 1.0),
                );
            }),
            ("a new swipe", |flick| {
                flick.touch(60, TouchPhase::Started, 0.1);
            }),
            ("a modifier", |flick| {
                let held = ModifiersState::CONTROL.into();
                flick.event(60, WindowEvent::ModifiersChanged(held));
            }),
            ("focus loss", |flick| {
                flick.event(60, WindowEvent::Focused(false));
            }),
            ("a resize", |flick| {
                flick.event(60, WindowEvent::Resized(PhysicalSize::new(700, 400)));
            }),
            ("a scale change", |flick| {
                flick.fixture.app.change_scale(1.0, 2.0).unwrap();
            }),
            ("a font change", |flick| {
                flick.reload(|terminal| terminal.font_size = Some(20.0));
            }),
            ("the setting", |flick| {
                flick.reload(|terminal| terminal.scroll_momentum = Some(false));
            }),
            ("another pane", |flick| {
                point_at(&mut flick.fixture.app, 2, 14);
            }),
            ("outside", |flick| {
                let device_id = DeviceId::dummy();
                flick.event(60, WindowEvent::CursorLeft { device_id });
            }),
            ("another pane with the same outline", |flick| {
                flick.fixture.grids.panes[0].token = 99;
                flick.frame(&[0]);
            }),
            ("a popup under the pointer", |flick| {
                flick.fixture.geometry.panes.push(PaneRect {
                    cols: 9,
                    rows: 5,
                    flags: PANE_POPUP,
                    ..Default::default()
                });
                flick.fixture.grids.panes.push(PaneGrid::default());
                flick.frame(&[0]);
            }),
            ("another attachment", |flick| {
                let app = &mut flick.fixture.app;
                let now = Instant::now();
                let (sender, _peer) = switch_peer();
                let frames = stage_test_switch(app, 2, now, Ok(("destination".into(), sender)));
                app.receive_switch(2, now).unwrap();
                frames.send(Ok(destination_frame())).unwrap();
                app.receive_switch(2, now).unwrap();
                assert_eq!(app.connection_id, 2);
            }),
            ("the screensaver", |flick| {
                flick.fixture.app.saver_display = SaverDisplay::AwaitingWake;
                flick.step();
            }),
            ("the session picker", |flick| {
                let (_sender, results) = mpsc::channel();
                flick.fixture.app.picker = Some(picker::Picker::ConnectingLocal(results));
                flick.step();
            }),
            ("a recovery", |flick| {
                flick.fixture.app.awaiting_live_presentation = true;
                flick.step();
            }),
        ];
        for (name, change) in changes {
            let mut flick = Flick::gliding_up();
            flick.step();
            change(&mut flick);
            assert!(!flick.gliding(), "{name}");
        }
    }

    #[test]
    fn momentum_goes_on_when_nothing_ends_it() {
        type Change = fn(&mut Flick);
        let changes: [(&str, Change); 5] = [
            ("a move in the pane", |flick| {
                point_at(&mut flick.fixture.app, 3, 4);
            }),
            ("a released key", |flick| {
                flick.press(ElementState::Released)
            }),
            ("a released button", |flick| {
                left_button(&mut flick.fixture.app, ElementState::Released);
            }),
            ("a new size of the pane", |flick| {
                flick.fixture.move_split_right(1);
                flick.fixture.fill(0);
                flick.frame(&[]);
            }),
            ("a reload without a change", |flick| flick.reload(|_| {})),
        ];
        for (name, change) in changes {
            let mut flick = Flick::gliding_up();
            change(&mut flick);
            assert!(flick.gliding(), "{name}");
            assert!(flick.step().unwrap().1 > 0, "{name}");
        }
    }

    #[test]
    fn momentum_settings_apply_on_reload() {
        let mut flick = Flick::new();
        flick.reload(|terminal| terminal.smooth_scrolling = Some(false));
        flick.glide_up();
        let gentle: i32 = flick.finish().iter().sum();
        assert!((96..=98).contains(&gentle), "{gentle}");

        flick.reload(|terminal| terminal.scroll_momentum_friction = Some(10.0));
        flick.swipe(5_000, 2.0, &[0]);
        wheel_events(&mut flick.fixture);
        let firm: i32 = flick.finish().iter().sum();
        assert!((18..=20).contains(&firm), "{firm}");

        flick.reload(|terminal| terminal.scroll_momentum = Some(false));
        flick.swipe(10_000, 2.0, &[0]);
        assert!(!flick.gliding());
        flick.reload(|terminal| terminal.scroll_momentum = None);
        flick.swipe(15_000, 2.0, &[0]);
        assert!(flick.gliding());
    }
}
