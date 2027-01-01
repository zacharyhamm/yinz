use super::*;

struct Clock {
    pacing: RenderPacing,
    start: Instant,
}

impl Clock {
    fn new() -> Self {
        Clock {
            pacing: RenderPacing::default(),
            start: Instant::now(),
        }
    }

    /// A pass that ran long ago, so the next request finds an idle screen.
    fn idle() -> Self {
        let clock = Clock::new();
        clock.finish(0);
        clock
    }

    fn at(&self, micros: u64) -> Instant {
        self.start + Duration::from_micros(micros)
    }

    fn request(&self, micros: u64) -> bool {
        self.pacing.request(self.at(micros))
    }

    fn typed(&self, micros: u64) {
        self.pacing.input_typed(self.at(micros));
    }

    /// The echo of input typed at the same moment.
    fn echo(&self, micros: u64) -> bool {
        self.typed(micros);
        self.request(micros)
    }

    fn hold_back(&self, micros: u64) -> bool {
        self.pacing.hold_pass_back(self.at(micros))
    }

    fn finish(&self, micros: u64) {
        self.pacing.pass_finished(self.at(micros));
    }

    /// Asks at `micros`; `Some` is when to ask again.
    fn wait(&self, micros: u64) -> Option<u64> {
        match self.pacing.turn(self.at(micros)) {
            RenderTurn::Wait(until) => Some((until - self.start).as_micros() as u64),
            RenderTurn::Send => None,
        }
    }
}

#[test]
fn an_echo_waits_only_for_the_quiet_period() {
    let clock = Clock::new();
    assert!(clock.echo(0));
    assert_eq!(clock.wait(0), Some(1_000), "the first pass of a session");
    let clock = Clock::idle();
    assert!(clock.echo(50_000));
    assert_eq!(clock.wait(50_000), Some(51_000));
    assert_eq!(clock.wait(51_000), None);
}

#[test]
fn output_nobody_typed_for_waits_the_repaint_delay() {
    let clock = Clock::new();
    assert!(clock.request(0));
    assert_eq!(clock.wait(0), Some(10_000), "the first pass of a session");
    let clock = Clock::idle();
    assert!(clock.request(50_000));
    assert_eq!(clock.wait(50_000), Some(60_000));
    assert_eq!(clock.wait(60_000), None);
}

#[test]
fn image_completion_starts_the_quiet_period_before_its_render_job_arrives() {
    for (at, due) in [(3_000, 4_000), (9_500, 10_000)] {
        let clock = Clock::new();
        assert!(clock.request(0));
        assert_eq!(clock.wait(0), Some(10_000));
        clock.pacing.image_updated(clock.at(at));
        assert_eq!(clock.wait(at), Some(due));
        assert!(!clock.request(at));
        assert_eq!(clock.wait(at), Some(due));
        assert_eq!(clock.wait(due), None);
    }
}

#[test]
fn completed_images_share_a_quiet_period_and_count_upload_time_towards_the_gap() {
    let clock = Clock::new();
    assert!(clock.request(0));
    assert_eq!(clock.wait(0), Some(10_000));
    clock.pacing.image_updated(clock.at(500));
    assert!(!clock.request(500));
    assert_eq!(clock.wait(500), Some(1_500));
    assert_eq!(clock.wait(1_500), None);
    // The first render took 7 ms. The second one can start 10 ms after the first.
    clock.finish(8_500);
    clock.pacing.image_updated(clock.at(9_000));
    assert!(clock.request(9_000));
    assert_eq!(clock.wait(9_000), Some(11_500));
    assert_eq!(clock.wait(11_500), None);
    clock.finish(12_000);
    // The hint lasts one pass and an independent text update waits as usual.
    assert!(clock.request(30_000));
    assert_eq!(clock.wait(30_000), Some(40_000));
}

#[test]
fn a_clear_still_waits_for_the_rest_of_the_redraw_after_an_image() {
    let clock = Clock::new();
    clock.pacing.image_updated(clock.at(0));
    assert!(clock.request(0));
    assert_eq!(clock.wait(0), Some(1_000));
    clock.pacing.redraw_started();
    assert_eq!(clock.wait(1_000), Some(10_000));
    assert_eq!(clock.wait(10_000), None);
}

#[test]
fn a_redraw_that_pauses_is_drawn_whole() {
    // A clear, or a resize, and the rest of the redraw after a pause.
    for pause in [1_500, 3_000, 6_000, 9_000] {
        let clock = Clock::idle();
        assert!(clock.request(50_000));
        assert!(
            !clock.request(50_000 + pause),
            "one pass covers both parts after {pause}"
        );
        assert_eq!(clock.wait(50_000 + pause), Some(60_000));
    }
}

#[test]
fn typed_input_makes_one_pass_prompt() {
    let clock = Clock::idle();
    clock.typed(50_000);
    // The echo of Enter, then the command it ran clearing the screen and printing.
    assert!(clock.request(50_300));
    assert_eq!(clock.wait(51_300), None);
    clock.finish(51_400);
    assert!(clock.request(65_000));
    assert_eq!(clock.wait(66_000), Some(75_000));
    assert!(!clock.request(70_000));
    assert_eq!(clock.wait(75_000), None);
}

#[test]
fn a_redraw_after_typed_input_is_drawn_whole() {
    // The clear arrives with the echo of Enter, or answers the key itself.
    for (echo, clear) in [(Some(50_300), 50_900), (None, 50_300)] {
        for pause in [1_500, 3_000, 6_000, 9_000] {
            let clock = Clock::idle();
            clock.typed(50_000);
            if let Some(echo) = echo {
                assert!(clock.request(echo));
                assert_eq!(clock.wait(echo), Some(echo + 1_000));
            }
            clock.pacing.redraw_started();
            clock.request(clear);
            let due = echo.unwrap_or(clear) + 10_000;
            assert_eq!(clock.wait(clear + 1_000), Some(due));
            if clear + pause < due {
                assert!(!clock.request(clear + pause), "one pass covers both parts");
            }
            assert_eq!(clock.wait(due - 1), Some(due));
            assert_eq!(clock.wait(due), None);
            // The next echo is prompt again.
            clock.finish(due + 100);
            assert!(clock.echo(90_000));
            assert_eq!(clock.wait(90_000), Some(91_000));
        }
    }
}

#[test]
fn a_redraw_that_overtakes_its_pass_holds_it_back() {
    // The background thread hears of the redraw before the screen thread gets to the pass, or
    // only after.
    for heard_first in [true, false] {
        let clock = Clock::idle();
        assert!(clock.echo(50_000));
        assert_eq!(clock.wait(51_000), None);
        clock.pacing.redraw_started();
        if heard_first {
            assert!(clock.request(51_050));
            assert_eq!(clock.wait(51_050), Some(61_050));
        }
        assert!(clock.hold_back(51_100));
        clock.finish(51_100);
        assert_eq!(clock.request(51_150), !heard_first);
        assert_eq!(clock.wait(51_150), Some(60_000), "the echo waits no longer");
        assert_eq!(clock.wait(60_000), None);
        // It has waited long enough, even if the screen was cleared again.
        clock.pacing.redraw_started();
        assert!(!clock.hold_back(60_000));
        clock.finish(60_100);
        // The time of the request that was held back does not carry over.
        assert!(clock.request(70_000));
        assert_eq!(clock.wait(70_000), Some(80_000));
    }
}

#[test]
fn a_pass_without_a_later_redraw_is_not_held_back() {
    let clock = Clock::new();
    clock.pacing.redraw_started();
    assert!(!clock.hold_back(0), "no pass was sent");
    let clock = Clock::idle();
    clock.pacing.redraw_started();
    assert!(clock.echo(50_000));
    assert_eq!(clock.wait(60_000), None);
    assert!(!clock.hold_back(60_000), "the pass is for that redraw");
    clock.finish(60_100);
    assert!(clock.echo(80_000));
    assert_eq!(clock.wait(81_000), None);
    assert!(!clock.hold_back(81_100));
}

#[test]
fn an_echo_is_expected_only_for_a_while() {
    for (after, due) in [(100_000, 151_000), (100_100, 160_100)] {
        let clock = Clock::idle();
        clock.typed(50_000);
        assert!(clock.request(50_000 + after));
        assert_eq!(clock.wait(50_000 + after), Some(due));
    }
    // Input that nothing followed does not add to later input.
    let clock = Clock::idle();
    clock.typed(50_000);
    clock.typed(200_000);
    assert!(clock.request(200_100));
    assert_eq!(clock.wait(200_100), Some(201_100));
}

#[test]
fn a_burst_is_drawn_once_it_pauses_and_never_later_than_the_repaint_delay() {
    let clock = Clock::idle();
    assert!(clock.echo(50_000));
    for at in [50_600, 51_200, 51_800] {
        assert!(!clock.request(at), "one task times the whole burst");
    }
    assert_eq!(clock.wait(51_800), Some(52_800));
    for at in (52_000..60_000).step_by(500) {
        clock.request(at);
        assert!(clock.wait(at).is_some_and(|until| until <= 60_000));
    }
    assert_eq!(clock.wait(60_000), None);
}

#[test]
fn sustained_output_keeps_the_repaint_delay_between_passes() {
    let clock = Clock::idle();
    clock.echo(50_000);
    assert_eq!(clock.wait(51_000), None);
    // The gap counts from the end of a slow pass.
    clock.finish(56_000);
    assert!(clock.request(56_000));
    assert_eq!(clock.wait(56_000), Some(66_000));
    clock.request(65_900);
    assert_eq!(clock.wait(66_000), None);
    // Typing does not shorten it.
    clock.finish(66_500);
    assert!(clock.echo(66_500));
    assert_eq!(clock.wait(66_500), Some(76_500));
}

#[test]
fn an_echo_soon_after_a_pass_waits_out_the_rest_of_the_gap() {
    let clock = Clock::idle();
    clock.echo(50_000);
    assert_eq!(clock.wait(51_000), None);
    clock.finish(51_100);
    clock.echo(57_000);
    assert_eq!(clock.wait(57_000), Some(61_100));
}

#[test]
fn a_request_during_a_pass_waits_at_most_the_repaint_delay() {
    let clock = Clock::idle();
    clock.echo(50_000);
    assert_eq!(clock.wait(51_000), None);
    assert!(clock.echo(52_000), "the pass in flight took the first");
    assert_eq!(clock.wait(52_000), Some(62_000));
    clock.finish(55_000);
    assert_eq!(clock.wait(55_000), Some(62_000));
    // A pass that never reports its end holds nothing back.
    let clock = Clock::idle();
    clock.echo(50_000);
    assert_eq!(clock.wait(51_000), None);
    clock.request(52_000);
    assert_eq!(clock.wait(62_000), None);
}

#[test]
fn no_request_waits_longer_than_the_fixed_delay_did() {
    // Requests, pass lengths, typing and polls in many phases against one another.
    for (period, typing) in [300, 900, 1_700, 4_100, 9_900, 13_000]
        .into_iter()
        .flat_map(|period| [None, Some(7_300), Some(31_000)].map(|typing| (period, typing)))
    {
        for pass in [100, 2_000, 9_000, 25_000] {
            let clock = Clock::idle();
            let (mut first, mut finish, mut next) = (None, None, 50_000);
            for now in (50_000..400_000).step_by(100) {
                if finish.is_some_and(|at| at <= now) {
                    clock.finish(now);
                    finish = None;
                }
                if typing.is_some_and(|every| now % every == 0) {
                    clock.typed(now);
                }
                if next <= now {
                    next = now + period;
                    if clock.request(now) {
                        assert_eq!(first, None);
                        first = Some(now);
                    }
                }
                let Some(waiting_since) = first else {
                    continue;
                };
                assert!(now - waiting_since <= 10_000, "{period} {pass} at {now}");
                if clock.wait(now).is_none() {
                    first = None;
                    finish = Some(now + pass);
                }
            }
        }
    }
}
