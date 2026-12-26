use super::*;

const DURATION: Duration = Duration::from_millis(200);
const INTERVAL: Duration = Duration::from_millis(16);

#[test]
fn sessions_lie_in_the_order_of_their_numbers() {
    assert_eq!(EnterFrom::between(Some(1), 2), EnterFrom::Right);
    assert_eq!(EnterFrom::between(Some(9), 2), EnterFrom::Left);
    assert_eq!(EnterFrom::between(None, 1), EnterFrom::Right);
}

#[test]
fn a_swipe_moves_both_sessions_together_until_the_new_one_fills_the_window() {
    let now = Instant::now();
    for entry in [EnterFrom::Right, EnterFrom::Left] {
        let mut swipe = Swipe::new(entry, DURATION);
        // The time runs from the first frame, however long that took to build.
        assert!(!swipe.finished(now + DURATION * 10));
        let mut last = 0;
        for step in 0..=20 {
            let at = now + DURATION * step / 20;
            let (outgoing, incoming) = swipe.columns(at, INTERVAL, 1001);
            assert_eq!((outgoing - incoming).abs(), 1001, "no gap and no overlap");
            assert_eq!(outgoing <= 0, entry == EnterFrom::Right);
            assert!(outgoing.abs() >= last.max(1), "{entry:?} at step {step}");
            last = outgoing.abs();
        }
        assert_eq!(last, 1001);
        assert!(!swipe.finished(now));
        assert!(swipe.finished(now + DURATION));
    }
}
