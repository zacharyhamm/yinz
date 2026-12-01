//! The remote run's single attach state and its signal coordinator, with injected signals.
use crate::remote::{coordinate, headless, Attachment, Ended};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    /// A published status, and whether the flag was already raised when it was published.
    Publish(i32, bool),
    Wake(bool),
    Terminate(i32),
}

/// Run `coordinate` over `signals`, recording every hook in order.
fn coordinated(attachment: &Attachment, signals: &[i32], grace: Option<Duration>) -> Vec<Event> {
    let events = Mutex::new(Vec::new());
    coordinate(
        signals.iter().copied(),
        attachment,
        &|status| {
            events.lock().unwrap().push(Event::Publish(
                status,
                attachment.cancelled.load(Ordering::Acquire),
            ))
        },
        // Production terminates the process; recording and returning stands in for that.
        &|status| events.lock().unwrap().push(Event::Terminate(status)),
        &|| {
            events
                .lock()
                .unwrap()
                .push(Event::Wake(attachment.cancelled.load(Ordering::Acquire)))
        },
        grace,
        std::thread::sleep,
    );
    events.into_inner().unwrap()
}

#[test]
fn a_signal_before_attach_publishes_first_and_only_cancels_the_preparation() {
    let attachment = Attachment::default();
    let events = coordinated(&attachment, &[libc::SIGTERM], Some(Duration::ZERO));
    assert_eq!(events, [Event::Publish(143, false), Event::Wake(true)]);
    assert_eq!(attachment.cancelled_status(), Some(143));
    // The main thread's attach then loses, so it releases what it prepared.
    assert!(!attachment.attach());
}

#[test]
fn a_signal_after_a_headless_attach_terminates_at_once() {
    let attachment = Attachment::default();
    assert!(attachment.attach());
    let events = coordinated(&attachment, &[libc::SIGHUP], None);
    assert_eq!(events, [Event::Publish(129, false), Event::Terminate(129)]);
}

#[test]
fn a_signal_after_a_windowed_attach_wakes_and_terminates_after_the_grace() {
    let attachment = Attachment::default();
    assert!(attachment.attach());
    let grace = Duration::from_millis(50);
    let started = Instant::now();
    let events = coordinated(&attachment, &[libc::SIGTERM], Some(grace));
    assert!(started.elapsed() >= grace);
    assert_eq!(
        events,
        [
            Event::Publish(143, false),
            Event::Wake(true),
            Event::Terminate(143)
        ]
    );
    // The window sees the cancellation on its wake.
    assert_eq!(attachment.cancelled_status(), Some(143));
}

#[test]
fn a_second_signal_publishes_nothing_new() {
    let attachment = Attachment::default();
    assert!(attachment.attach());
    let events = coordinated(&attachment, &[libc::SIGINT, libc::SIGTERM], None);
    assert_eq!(events, [Event::Publish(130, false), Event::Terminate(130)]);
}

/// PR6: a signal between a finished preparation and the attach transition is never lost.
/// Whichever side moves the shared state first decides, and the other observes it.
#[test]
fn a_signal_between_preparation_and_attach_is_never_lost() {
    for signal_first in [true, false] {
        let attachment = Arc::new(Attachment::default());
        let events = if signal_first {
            let events = coordinated(&attachment, &[libc::SIGTERM], None);
            // The main thread's attach after the signal fails, and it ends as cancelled.
            assert!(!attachment.attach());
            events
        } else {
            assert!(attachment.attach());
            coordinated(&attachment, &[libc::SIGTERM], None)
        };
        let expected = if signal_first {
            vec![Event::Publish(143, false), Event::Wake(true)]
        } else {
            vec![Event::Publish(143, false), Event::Terminate(143)]
        };
        assert_eq!(events, expected, "signal first: {signal_first}");
    }
    // Racing for real: exactly one of the two outcomes, never neither.
    for _ in 0..200 {
        let attachment = Arc::new(Attachment::default());
        let signaller = {
            let attachment = attachment.clone();
            std::thread::spawn(move || coordinated(&attachment, &[libc::SIGTERM], None))
        };
        let attached = attachment.attach();
        let events = signaller.join().unwrap();
        let terminated = events.contains(&Event::Terminate(143));
        assert_eq!(attached, terminated, "{events:?}");
        assert_eq!(attachment.cancelled_status(), Some(143));
    }
}

#[test]
fn a_cancelled_headless_run_never_connects() {
    let attachment = Attachment::default();
    attachment.cancel(143);
    let args = yinz_cli::args::TerminalArgs {
        headless: true,
        ..Default::default()
    };
    let ended = headless(
        &args,
        "host",
        Box::new(|cancelled, _| {
            anyhow::ensure!(!cancelled.load(Ordering::Acquire), "startup cancelled");
            unreachable!("a raised flag stops the preparation")
        }),
        &attachment,
        Instant::now(),
        None,
    )
    .unwrap();
    assert_eq!(ended, Ended::Cancelled(143));
}

#[test]
fn a_bounded_headless_run_counts_the_connection_time() {
    let attachment = Attachment::default();
    let args = yinz_cli::args::TerminalArgs {
        headless: true,
        duration_secs: Some(1),
        record: Some("/missing/capture.frames".into()),
        ..Default::default()
    };
    let started = Instant::now();
    let limit = started + Duration::from_millis(200);
    let seen = Arc::new(Mutex::new(None));
    let error = headless(
        &args,
        "host",
        Box::new({
            let seen = seen.clone();
            move |_, limit| {
                *seen.lock().unwrap() = limit;
                std::thread::sleep(limit.unwrap().saturating_duration_since(Instant::now()));
                anyhow::bail!("Remote attachment deadline expired")
            }
        }),
        &attachment,
        started,
        Some(limit),
    )
    .unwrap_err();
    assert_eq!(*seen.lock().unwrap(), Some(limit));
    assert_eq!(
        error.to_string(),
        "Capture duration elapsed before the first repaint. No frames were written to /missing/capture.frames"
    );
}
