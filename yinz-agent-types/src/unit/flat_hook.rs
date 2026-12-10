//! Test-only call shapes for fixtures written as the flat struct.
//!
//! Tests inside this crate still build hooks as [`HookEvent`] literals, because the flat struct
//! is the shape the existing fixtures and goldens were written in. These helpers read such a
//! fixture through the model, which is what the production API takes, so a test's assertions
//! stay as they were when the API took the flat struct.

use super::HookEvent;
use crate::hook_model::AgentHook;
use std::borrow::Cow;

/// A flat fixture read as the model, and the removed flat-struct methods, each of which reads
/// the model and converts its result back.
pub(crate) trait FlatHook {
    fn model(&self) -> AgentHook;
    fn pruned(&self) -> HookEvent;
    fn pruned_to(&self, budget: usize) -> HookEvent;
    fn broadcast(&self, json: String) -> (Cow<'_, HookEvent>, String);
    fn broadcast_json(&self, json: String) -> String;
    fn is_claude_interruption(&self) -> bool;
    fn is_worker(&self) -> bool;
}

impl FlatHook for HookEvent {
    fn model(&self) -> AgentHook {
        AgentHook::from(self)
    }

    fn pruned(&self) -> HookEvent {
        HookEvent::from(&self.model().pruned())
    }

    fn pruned_to(&self, budget: usize) -> HookEvent {
        HookEvent::from(&self.model().pruned_to(budget))
    }

    fn broadcast(&self, json: String) -> (Cow<'_, HookEvent>, String) {
        let model = self.model();
        match model.broadcast(json) {
            (Cow::Borrowed(_), raw) => (Cow::Borrowed(self), raw),
            (Cow::Owned(bounded), raw) => (Cow::Owned(HookEvent::from(&bounded)), raw),
        }
    }

    fn broadcast_json(&self, json: String) -> String {
        self.model().broadcast_json(json)
    }

    fn is_claude_interruption(&self) -> bool {
        self.model().is_claude_interruption()
    }

    fn is_worker(&self) -> bool {
        self.model().is_worker()
    }
}
