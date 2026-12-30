use super::*;
use crate::test_support::fake_os_api::FakeClientOsApi;

#[test]
fn stopping_an_exhausted_announcer_releases_the_client_input() {
    // The worker owns the only receiver; its closure tells us that shutdown
    // released the old client's I/O, even when there is no host to wake it.
    for _ in 0..32 {
        let (input, receiver) = yinz_runtime::channels::bounded(0);
        let announcer = NestedReannounce::spawn(
            Box::new(FakeClientOsApi::new().with_signals(receiver)),
            SessionName::from("stopped-client"),
        );
        *announcer.scheduler.lock().unwrap() =
            ReannounceScheduler::with_settings(Instant::now(), Duration::ZERO, 1);
        announcer.wakeup.notify_all();
        announcer.stop();
        let result = input.send_timeout(
            crate::os_input_output::SignalEvent::Quit,
            Duration::from_secs(10),
        );
        assert!(
            result.is_err_and(|error| error.is_disconnected()),
            "stopped announcer retained the client's input"
        );
    }
}
