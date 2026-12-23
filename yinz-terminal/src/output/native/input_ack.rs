//! When a native client learns that the server has finished with its input.
use super::*;

/// How old a client's newest input is when its count goes out. A program that answers within
/// this time has its answer in the same frame or an earlier one.
pub const INPUT_ACK_DELAY: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct InputAck {
    /// The newest handled count and when it arrived. A newer one replaces it, so typing on
    /// delays the acknowledgement.
    waiting: Option<(u64, Instant)>,
    /// A count old enough for the client's next frame. It has no deadline, so a client whose
    /// frames are held back does not keep waking the screen.
    due: Option<u64>,
}

impl InputAck {
    /// The count for the frame being built, which no later frame repeats.
    pub(super) fn take_due(&mut self) -> Option<u64> {
        self.due.take()
    }
}

impl NativeRenderState {
    /// The server finished with the client's first `count` inputs at `now`.
    pub fn note_handled_input(&mut self, count: u64, now: Instant) {
        if self.agreement.features & caps::INPUT_ACKS != 0 {
            self.input_ack.waiting = Some((count, now));
        }
    }

    /// When the newest handled input is old enough to acknowledge.
    pub fn input_ack_deadline(&self) -> Option<Instant> {
        self.input_ack
            .waiting
            .map(|(_, handled)| handled + INPUT_ACK_DELAY)
    }

    /// Make the newest handled input due if it is old enough at `now`. Returns whether it
    /// became due, which calls for a render pass.
    pub fn expire_input_ack(&mut self, now: Instant) -> bool {
        if self
            .input_ack_deadline()
            .is_none_or(|deadline| deadline > now)
        {
            return false;
        }
        self.input_ack.due = self.input_ack.waiting.take().map(|(count, _)| count);
        true
    }

    /// Whether the client's next frame carries an acknowledgement.
    pub fn owes_input_ack(&self) -> bool {
        self.input_ack.due.is_some()
    }
}
