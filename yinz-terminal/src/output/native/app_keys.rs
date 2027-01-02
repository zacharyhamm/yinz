//! Which keys Yinz takes from a native client that runs an app with a pane in the session.
use super::*;
use std::sync::Arc;

/// What a client's frames say about its keys. The keys are shared, as most frames leave them as
/// they are.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppKeysReport {
    pub keys: Option<Arc<KeySet>>,
    /// Everything but the keys.
    pub rest: AppKeys,
}

impl NativeRenderState {
    pub fn takes_app_keys(&self) -> bool {
        self.agreement.features & caps::APP_KEYS != 0
    }

    /// The client's next frame says this, unless the last one that did said the same.
    pub fn set_app_keys(&mut self, report: AppKeysReport) {
        self.app_keys = report;
    }

    /// Whether the client has to hear this. At first it takes the report to be empty.
    pub fn owes_app_keys(&self, report: &AppKeysReport) -> bool {
        self.takes_app_keys() && self.app_keys_sent != *report
    }

    /// What the frame being built says about the keys.
    pub(super) fn take_app_keys(&mut self) -> Option<AppKeys> {
        if !self.owes_app_keys(&self.app_keys) {
            return None;
        }
        let sent = std::mem::replace(&mut self.app_keys_sent, self.app_keys.clone());
        let keys = &self.app_keys.keys;
        let same_keys = keys.is_some() && sent.keys == *keys;
        Some(AppKeys {
            same_keys,
            keys: keys.as_deref().filter(|_| !same_keys).cloned(),
            ..self.app_keys.rest.clone()
        })
    }
}
