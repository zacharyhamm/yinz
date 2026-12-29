//! A sample belongs to the phase in which the key was sent, even if its echo comes later.
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use yinz_test_support::remote_link::Profile;

#[derive(Default)]
pub(super) struct Trace(Vec<Key>);

struct Key {
    pressed: Instant,
    appeared: Option<Duration>,
    confirmed: Option<Duration>,
    blocked: &'static str,
}

impl Trace {
    pub(super) fn press(&mut self, pressed: Instant, blocked: Option<&'static str>) {
        self.0.push(Key {
            pressed,
            appeared: None,
            confirmed: None,
            blocked: blocked.unwrap_or("overlay-not-visible"),
        });
    }

    pub(super) fn observe(&mut self, now: Instant, drawn: usize, applied: usize) -> bool {
        for (index, key) in self.0.iter_mut().enumerate() {
            let delay = now.duration_since(key.pressed);
            if index < drawn {
                key.appeared.get_or_insert(delay);
            }
            if index < applied {
                key.confirmed.get_or_insert(delay);
            }
        }
        drawn == self.0.len() && applied == drawn
    }

    fn phases(&self) -> (&[Key], &[Key]) {
        self.0.split_at(12)
    }

    pub(super) fn report(&self, profile: Profile, switched: bool, prediction: bool) {
        let start = if switched { "Clean->" } else { "" };
        let first = if switched { "transition" } else { "startup" };
        let (early, steady) = self.phases();
        for (phase, keys) in [(first, early), ("steady", steady)] {
            let stats = summarize(keys);
            println!(
                "QUIC {start}{profile:?} predictive_echo={prediction} {phase} median/p95 ms \
                 appearance={:.2}/{:.2} confirmation={:.2}/{:.2} preview={}/{} \
                 longest_miss={} missed_at_press={:?}",
                stats.appearance[0],
                stats.appearance[1],
                stats.confirmation[0],
                stats.confirmation[1],
                stats.previewed,
                keys.len(),
                stats.longest,
                stats.reasons
            );
        }
    }
}

struct Stats {
    appearance: [f64; 2],
    confirmation: [f64; 2],
    previewed: usize,
    longest: usize,
    reasons: BTreeMap<&'static str, usize>,
}

fn summarize(keys: &[Key]) -> Stats {
    let percentiles = |delay: fn(&Key) -> Option<Duration>| {
        let mut ms: Vec<_> = keys
            .iter()
            .map(|key| delay(key).unwrap().as_secs_f64() * 1000.)
            .collect();
        ms.sort_unstable_by(f64::total_cmp);
        let n = ms.len();
        [
            (ms[(n - 1) / 2] + ms[n / 2]) / 2.,
            ms[(95 * n).div_ceil(100) - 1],
        ]
    };
    let mut stats = Stats {
        appearance: percentiles(|key| key.appeared),
        confirmation: percentiles(|key| key.confirmed),
        previewed: 0,
        longest: 0,
        reasons: BTreeMap::new(),
    };
    let mut streak = 0;
    for key in keys {
        if key.appeared < key.confirmed {
            stats.previewed += 1;
            streak = 0;
        } else {
            *stats.reasons.entry(key.blocked).or_default() += 1;
            streak += 1;
            stats.longest = stats.longest.max(streak);
        }
    }
    stats
}

#[test]
fn batches_credit_each_key_once_and_ties_miss() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut trace = Trace::default();
    for ms in [0, 10, 20, 30] {
        trace.press(at(ms), Some("fast-link"));
    }
    assert!(!trace.observe(at(40), 3, 2));
    trace.observe(at(45), 1, 1);
    assert!(trace.observe(at(50), 4, 4));
    let stats = summarize(&trace.0);
    assert_eq!(stats.appearance, [25., 40.]);
    assert_eq!(stats.confirmation, [30., 40.]);
    assert_eq!(stats.previewed, 1);
    assert_eq!(stats.longest, 2);
    assert_eq!(stats.reasons["fast-link"], 3);
}

#[test]
fn batch_across_phase_boundary_resets_streak() {
    let mut trace = Trace::default();
    let now = Instant::now();
    for _ in 0..14 {
        trace.press(now, Some("inactive"));
    }
    trace.observe(now, 14, 14);
    let (early, steady) = trace.phases();
    assert_eq!(summarize(early).longest, 12);
    assert_eq!(summarize(steady).longest, 2);
}
