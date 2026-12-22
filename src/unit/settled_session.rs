//! Waits for a real session to have nothing pending before a test transfers its terminals.
//!
//! A pane is listed, and its command can even have run, before the server has recorded the end
//! of its startup. Until then the server refuses to prepare or release the terminals and asks for
//! a retry. A test that starts a transfer right after creating a session, or after opening a pane,
//! must therefore wait first, as the update coordinator does: `PrepareUpdate` answers with the
//! work that is still pending until there is none.
use std::time::Instant;
use yinz_types::{
    session_migration::{MigrationPreparation, PreparationWork, SessionMigrationInventory},
    session_update::Command,
};

/// Prepare the update until the server reports that nothing is pending, and leave it prepared.
///
/// `request` sends one command for the caller's operation and must panic on a refusal: pending
/// work is an ordinary answer here, so every error is a real one. Each poll is a round trip through
/// the server's threads, so the loop needs no pause. `waiting` sees the work each poll reported.
pub(super) fn prepare_update(
    deadline: Instant,
    mut request: impl FnMut(Command) -> serde_json::Value,
    mut waiting: impl FnMut(&[PreparationWork]),
) -> SessionMigrationInventory {
    loop {
        match serde_json::from_value(request(Command::PrepareUpdate)).unwrap() {
            MigrationPreparation::Ready(inventory) => return inventory,
            MigrationPreparation::Waiting(work) => {
                assert!(
                    Instant::now() < deadline,
                    "the session did not settle; still pending: {work:?}"
                );
                waiting(&work);
            },
        }
    }
}

/// Wait until nothing is pending, then reopen the session as if no update had been prepared, so
/// the test's own first request meets an ordinary session.
pub(super) fn settle(
    deadline: Instant,
    mut request: impl FnMut(Command) -> serde_json::Value,
    waiting: impl FnMut(&[PreparationWork]),
) {
    prepare_update(deadline, &mut request, waiting);
    request(Command::AbortMigration);
}
