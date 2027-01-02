//! Whether a native client is in Locked mode, which its window cannot see by itself.
use super::*;

impl NativeRenderState {
    /// The client's next frame says whether it is in Locked mode, unless the last one that did
    /// said the same.
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    /// Whether the client has to hear that it is in Locked mode, or that it is not.
    pub fn owes_locked(&self, locked: bool) -> bool {
        self.agreement.features & caps::LOCKED_MODE != 0 && self.locked_sent != Some(locked)
    }

    /// What the frame being built says about Locked mode.
    pub(super) fn take_locked(&mut self) -> Option<bool> {
        let owed = self.owes_locked(self.locked).then_some(self.locked);
        self.locked_sent = owed.or(self.locked_sent);
        owed
    }
}
