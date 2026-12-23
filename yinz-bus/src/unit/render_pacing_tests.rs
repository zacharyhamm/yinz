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
