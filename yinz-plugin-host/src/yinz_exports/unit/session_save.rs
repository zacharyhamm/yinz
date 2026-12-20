use super::*;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yinz_runtime::channels::{self, Receiver, SenderWithContext};
use yinz_types::diagnostics::ErrorContext;

const ANSWER: Duration = Duration::from_secs(30);
const UNCONFIRMED: &str = "Session save was not confirmed in time; it may not have been saved";

type Screen = Receiver<(ScreenInstruction, ErrorContext)>;

/// A save that the palette asked for and that the disk has not finished when the wait ends.
fn unconfirmed(request: Option<Arc<AtomicBool>>) -> (Screen, NotificationEnd) {
    let mut env = crate::test_env::test_env();
    let (to_screen, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    env.palette_request = request;
    let error = save_session_within(&env, Duration::from_millis(50)).unwrap_err();
    assert_eq!(format!("{error:#}"), UNCONFIRMED);
    let Ok((ScreenInstruction::SaveSession(_, Some(completion)), _)) = screen.try_recv() else {
        panic!("expected a save with a completion");
    };
    // The environment is dropped here, so the screen's channel closes when nothing is left to
    // report.
    (screen, completion)
}

#[test]
fn a_late_save_takes_back_the_palettes_error_after_it_is_shown() {
    let request = Arc::new(AtomicBool::new(true));
    let (screen, mut completion) = unconfirmed(Some(request.clone()));
    let (retry_screen, mut retry) = unconfirmed(Some(Arc::new(AtomicBool::new(false))));
    completion.confirm();
    drop(completion);
    // The plugin's reply has not reached the screen, so there is no error to take back yet.
    assert!(screen.recv_timeout(Duration::from_millis(200)).is_err());
    request.store(false, Ordering::Release);
    let (resolved, _) = screen.recv_timeout(ANSWER).unwrap();
    assert!(
        matches!(
            &resolved,
            ScreenInstruction::CommandPalette(Instruction::ErrorResolved { error, request: origin, .. })
                if error == UNCONFIRMED && Arc::ptr_eq(origin, &request)
        ),
        "{resolved:?}"
    );
    let (notice, _) = screen.recv_timeout(ANSWER).unwrap();
    assert!(
        matches!(&notice, ScreenInstruction::Notify(text, ..) if text == "Earlier session save completed"),
        "{notice:?}"
    );
    retry.set_error_message("No space left on device".into());
    drop(retry);
    assert_eq!(
        retry_screen.recv_timeout(ANSWER).unwrap_err(),
        channels::RecvTimeoutError::Disconnected
    );
}

#[test]
fn a_late_save_outside_the_palette_reports_nothing_more() {
    let (screen, mut completion) = unconfirmed(None);
    completion.confirm();
    drop(completion);
    assert_eq!(
        screen.recv_timeout(ANSWER).unwrap_err(),
        channels::RecvTimeoutError::Disconnected
    );
}
