//! A running macro on its way between the screen and the thread that performs a step.
use crate::route::NotificationEnd;
use std::collections::VecDeque;
use yinz_config::macros::{Macro, Step};
use yinz_types::internal_ids::ClientId;

/// The steps that are left. Each one is aimed at what the client has focused when its turn comes,
/// so a step acts on the pane or tab that the one before it opened.
#[derive(Clone, Debug)]
pub struct MacroRun {
    pub client_id: ClientId,
    pub name: String,
    pub steps: VecDeque<Step>,
    /// The step that runs or ran last, counted from one.
    pub step: usize,
    /// Why the step that ran last failed, which ends the macro.
    pub error: Option<String>,
    /// Whether to notify the user when every step is done.
    pub announce: bool,
    /// Answers the command line when the macro ends.
    pub completion: Option<NotificationEnd>,
}

impl MacroRun {
    pub fn new(
        client_id: ClientId,
        name: String,
        steps: Vec<Step>,
        completion: Option<NotificationEnd>,
    ) -> Self {
        Self {
            client_id,
            name,
            steps: steps.into(),
            step: 0,
            error: None,
            announce: false,
            completion,
        }
    }

    /// Answer with success from now on if every step is done. The last one can end the session, and
    /// with it whoever would continue the macro.
    pub fn confirm_if_done(&mut self) {
        if self.steps.is_empty()
            && self.error.is_none()
            && let Some(completion) = &mut self.completion
        {
            completion.confirm();
        }
    }

    /// Move the run out, for whoever continues it. A clone would leave the completion behind.
    pub fn take(&mut self) -> Self {
        Self {
            client_id: self.client_id,
            name: std::mem::take(&mut self.name),
            steps: std::mem::take(&mut self.steps),
            step: self.step,
            error: self.error.take(),
            announce: self.announce,
            completion: self.completion.take(),
        }
    }
}

/// A change of the configured macros on its way to the server and back.
#[derive(Clone, Debug)]
pub struct MacroEdit {
    pub client_id: ClientId,
    /// Identifies the palette page that waits for the answer.
    pub request: uuid::Uuid,
    /// What the change is called in messages.
    pub label: String,
    /// The macro that is gone afterwards.
    pub removed: Option<String>,
    /// The macro that is there afterwards.
    pub stored: Option<(String, Macro)>,
    /// Whether the server confirmed the change, or why it refused.
    pub result: Result<bool, String>,
}
