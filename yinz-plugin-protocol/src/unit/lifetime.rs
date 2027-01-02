//! Bounds the life of a fixture child, even if the test that owns it dies.
use std::{process::Command, time::Duration};
use yinz_sys::child::{ChildSetup, Step};

/// Ends the child with SIGALRM after this many seconds. The alarm survives exec.
pub(crate) fn end_after(command: &mut Command, seconds: u32) {
    command.child_setup([Step::EndAfter(Duration::from_secs(seconds.into()))]);
}
